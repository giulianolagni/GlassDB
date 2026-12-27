//! Runs statements and meta-commands against a file-backed database.

use std::io::{self, BufRead, Write};

use glassdb_engine::{Database, FileBackend, FileWalBackend, PageSource, TraceEvent};

use crate::args::{wal_path, Options};
use crate::bench;
use crate::error::CliError;
use crate::render;
use crate::script::{split, Segment};

pub type Db = Database<FileBackend, FileWalBackend>;

const META_HELP: &str = "\
Meta-commands:
  .tree                  B+Tree structure
  .pages                 page map (disk vs RAM) and buffer pool statistics
  .wal                   write-ahead log timeline
  .hex <page> [ram|disk] hexdump of a page (default ram)
  .checkpoint            write dirty pages to the database and empty the log
  .crash                 simulate a power failure
  .recover               recover after .crash
  .bench <n>             insert, look up and scan n rows of table 'bench'
  .help                  this list
  .exit, .quit           leave

SQL: CREATE TABLE, INSERT, SELECT, DELETE, BEGIN, COMMIT, ROLLBACK,
CHECKPOINT and EXPLAIN. Separate statements with ';'. In the shell a statement
must fit on one line.
";

/// Whether to keep reading input.
#[derive(Debug, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Exit,
}

pub struct Shell {
    db: Db,
}

fn parse_hex<'a>(mut args: impl Iterator<Item = &'a str>) -> Result<(u32, PageSource), CliError> {
    let usage = || CliError::Usage("usage: .hex <page_id> [ram|disk]".to_owned());
    let page_id = args.next().and_then(|t| t.parse().ok()).ok_or_else(usage)?;
    let source = match args.next().map(str::to_ascii_lowercase).as_deref() {
        None | Some("ram") => PageSource::Ram,
        Some("disk") => PageSource::Disk,
        Some(_) => return Err(usage()),
    };
    match args.next() {
        None => Ok((page_id, source)),
        Some(_) => Err(usage()),
    }
}

impl Shell {
    /// Opens or creates the database, replaying its log.
    pub fn open(options: &Options) -> Result<Self, CliError> {
        let storage = FileBackend::open(&options.db)?;
        let wal = FileWalBackend::open(wal_path(&options.db))?;
        Ok(Self {
            db: Database::open(storage, wal, options.config)?,
        })
    }

    pub fn in_transaction(&self) -> bool {
        self.db.in_transaction()
    }

    /// What to tell the user if opening had to cut a damaged log.
    pub fn damaged_log_warning(&self) -> Option<String> {
        let report = self.db.last_recovery_report()?;
        report.corrupt_tail_detected.then(|| {
            format!(
                "the log had a damaged tail: {} byte(s) were discarded",
                report.truncated_bytes
            )
        })
    }

    /// Runs a whole script, stopping at the first error.
    pub fn run_script(&mut self, script: &str, out: &mut impl Write) -> Result<Flow, CliError> {
        for segment in split(script) {
            if self.run_segment(&segment, out)? == Flow::Exit {
                return Ok(Flow::Exit);
            }
        }
        Ok(Flow::Continue)
    }

    /// Reads lines until EOF or `.exit`. Errors are printed and the shell goes
    /// on, unless the terminal itself fails.
    pub fn repl(
        &mut self,
        input: &mut impl BufRead,
        out: &mut impl Write,
        interactive: bool,
    ) -> Result<(), CliError> {
        if interactive {
            writeln!(
                out,
                "GlassDB {} - .help lists the commands",
                env!("CARGO_PKG_VERSION")
            )?;
        }
        let mut line = String::new();
        loop {
            write!(out, "glassdb> ")?;
            out.flush()?;
            line.clear();
            match input.read_line(&mut line) {
                Ok(0) => {
                    writeln!(out)?;
                    return Ok(());
                }
                Ok(_) => {}
                // The bad line was consumed.
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    writeln!(out, "error: {error}")?;
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
            // Windows pipes may start with a byte order mark.
            match self.run_script(line.trim_start_matches('\u{feff}'), out) {
                Ok(Flow::Exit) => return Ok(()),
                Ok(Flow::Continue) => {}
                Err(error @ CliError::Io(_)) => return Err(error),
                Err(error) => writeln!(out, "error: {error}")?,
            }
        }
    }

    fn run_segment(
        &mut self,
        segment: &Segment<'_>,
        out: &mut impl Write,
    ) -> Result<Flow, CliError> {
        match *segment {
            Segment::Sql(sql) => {
                render::result(out, &self.db.execute(sql)?)?;
                Ok(Flow::Continue)
            }
            Segment::Meta(line) => self.run_meta(line, out),
        }
    }

    fn run_meta(&mut self, line: &str, out: &mut impl Write) -> Result<Flow, CliError> {
        let mut words = line.split_whitespace();
        let name = words.next().unwrap_or_default();
        match name {
            ".hex" => {
                let (page_id, source) = parse_hex(words)?;
                render::hex(out, &self.db.inspect_page_hex(page_id, source)?)?;
                return Ok(Flow::Continue);
            }
            ".bench" => {
                let rows = words
                    .next()
                    .and_then(|t| t.parse().ok())
                    .filter(|&n| n > 0 && words.next().is_none())
                    .ok_or_else(|| CliError::Usage("usage: .bench <n>, with n > 0".to_owned()))?;
                bench::run(&mut self.db, rows, out)?;
                return Ok(Flow::Continue);
            }
            _ => {}
        }
        if words.next().is_some() {
            return Err(CliError::Usage(format!("{name} takes no arguments")));
        }
        match name {
            ".tree" => render::tree(out, &self.db.inspect_state()?)?,
            ".pages" => render::pages(out, &self.db.inspect_state()?)?,
            ".wal" => render::wal(out, &self.db.inspect_state()?)?,
            ".checkpoint" => self.checkpoint(out)?,
            ".crash" => self.crash(out)?,
            ".recover" => render::recovery(out, &self.db.recover()?.0)?,
            ".help" => write!(out, "{META_HELP}")?,
            ".exit" | ".quit" => return Ok(Flow::Exit),
            _ => {
                return Err(CliError::Usage(format!(
                    "unknown command '{name}'; .help lists the commands"
                )))
            }
        }
        Ok(Flow::Continue)
    }

    fn checkpoint(&mut self, out: &mut impl Write) -> Result<(), CliError> {
        // Through SQL, which records the event with the figures.
        let result = self.db.execute("CHECKPOINT")?;
        for event in &result.events {
            if let TraceEvent::CheckpointFlush {
                pages_flushed,
                new_checkpoint_lsn,
            } = event
            {
                writeln!(
                    out,
                    "checkpoint complete: {pages_flushed} page(s) written, \
                     last_checkpoint_lsn = {new_checkpoint_lsn}"
                )?;
            }
        }
        Ok(())
    }

    fn crash(&mut self, out: &mut impl Write) -> Result<(), CliError> {
        for event in self.db.simulate_crash()? {
            if let TraceEvent::CrashSimulated {
                lost_dirty_pages, ..
            } = event
            {
                render::crash(out, &lost_dirty_pages)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use glassdb_engine::DbConfig;

    use super::*;

    /// A database path removed, with its log, on drop.
    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let name = format!(
                "glassdb-cli-shell-{}-{}.db",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let temp = Self(std::env::temp_dir().join(name));
            temp.remove();
            temp
        }

        fn remove(&self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_file(wal_path(&self.0));
        }

        fn open(&self) -> Shell {
            Shell::open(&Options {
                db: self.0.clone(),
                command: None,
                config: DbConfig {
                    max_keys_per_node: 3,
                    buffer_pool_capacity: 4,
                },
            })
            .unwrap()
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            self.remove();
        }
    }

    fn run(shell: &mut Shell, script: &str) -> String {
        let mut out = Vec::new();
        shell.run_script(script, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn fill(shell: &mut Shell, rows: i64) {
        run(shell, "CREATE TABLE t (id INT PRIMARY KEY, v TEXT)");
        for id in 1..=rows {
            run(shell, &format!("INSERT INTO t VALUES ({id}, 'v{id}')"));
        }
    }

    #[test]
    fn committed_rows_survive_reopening_the_files() {
        let temp = Temp::new();
        let mut shell = temp.open();
        fill(&mut shell, 10);
        run(&mut shell, "BEGIN; INSERT INTO t VALUES (99, 'lost')");
        drop(shell);
        let mut shell = temp.open();
        let out = run(&mut shell, "SELECT * FROM t");
        assert!(out.contains("| 10 | v10 |"), "{out}");
        assert!(out.contains("(10 row(s))"), "{out}");
    }

    #[test]
    fn inspection_commands_describe_the_database() {
        let temp = Temp::new();
        let mut shell = temp.open();
        fill(&mut shell, 5);
        let tree = run(&mut shell, ".tree");
        assert!(tree.contains("depth 2"), "{tree}");
        assert!(
            tree.contains("INTERNAL") && tree.contains("next_leaf="),
            "{tree}"
        );
        let pages = run(&mut shell, ".pages");
        assert!(
            pages.contains("out_of_sync") && pages.contains("buffer pool:"),
            "{pages}"
        );
        let wal = run(&mut shell, ".wal");
        assert!(
            wal.contains("PAGE_WRITE") && wal.contains("SYNCED"),
            "{wal}"
        );

        let hex = run(&mut shell, ".hex 0 disk");
        assert!(
            hex.contains("0000  47 4c 41 53 53 44 42 00") && hex.contains("|GLASSDB."),
            "{hex}"
        );
        assert!(hex.contains("\n0ff0  "), "{hex}");
        assert!(run(&mut shell, ".hex 1").contains("(ram): LEAF"));
        assert!(run(&mut shell, ".hex 500").contains("try '.hex 500 disk'"));
        assert!(run(&mut shell, ".help").contains(".bench <n>"));
    }

    #[test]
    fn checkpoint_crash_and_recover() {
        let temp = Temp::new();
        let mut shell = temp.open();
        fill(&mut shell, 3);
        let checkpoint = run(&mut shell, ".checkpoint");
        assert!(checkpoint.contains("page(s) written"), "{checkpoint}");
        assert!(run(&mut shell, ".wal").contains("CHECKPOINTED"));

        run(&mut shell, "INSERT INTO t VALUES (4, 'd')");
        let crash = run(&mut shell, ".crash");
        assert!(crash.contains("lost from RAM: [0, "), "{crash}");
        assert!(shell
            .run_script("SELECT * FROM t", &mut Vec::new())
            .is_err());
        let recover = run(&mut shell, ".recover");
        for field in [
            "replayed_txs",
            "replayed_pages",
            "discarded_txs",
            "truncated_bytes",
        ] {
            assert!(recover.contains(field), "{recover}");
        }
        assert!(run(&mut shell, "SELECT * FROM t").contains("(4 row(s))"));
    }

    #[test]
    fn bench_can_run_again_on_the_same_database() {
        let temp = Temp::new();
        let mut shell = temp.open();
        for total in [200, 400] {
            let out = run(&mut shell, ".bench 200");
            assert!(
                out.contains("range scan") && out.contains("page_count"),
                "{out}"
            );
            let rows = run(&mut shell, "SELECT * FROM bench");
            assert!(rows.contains(&format!("({total} row(s))")), "{total}");
        }
        shell.db.assert_tree_invariants().unwrap();
    }

    #[test]
    fn bench_refuses_other_tables_and_open_transactions() {
        let temp = Temp::new();
        let mut shell = temp.open();
        let fails = |shell: &mut Shell, script| {
            assert!(
                shell.run_script(script, &mut Vec::new()).is_err(),
                "{script}"
            );
        };
        for script in [
            ".bench 0",
            ".bench",
            ".bench x",
            ".bench 1 2",
            ".nope",
            ".tree x",
        ] {
            fails(&mut shell, script);
        }
        run(&mut shell, "BEGIN");
        fails(&mut shell, ".bench 5");
        run(&mut shell, "ROLLBACK; CREATE TABLE t (id INT PRIMARY KEY)");
        fails(&mut shell, ".bench 5");
    }

    #[test]
    fn repl_reports_errors_and_goes_on_until_exit() {
        let temp = Temp::new();
        let mut shell = temp.open();
        let input = "nonsense\nCREATE TABLE t (id INT PRIMARY KEY)\n.exit\n.help\n";
        let mut out = Vec::new();
        shell.repl(&mut input.as_bytes(), &mut out, false).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("glassdb> error: "), "{out}");
        assert!(out.contains("table 't' created"), "{out}");
        assert!(!out.contains("Meta-commands"), "{out}");
    }
}
