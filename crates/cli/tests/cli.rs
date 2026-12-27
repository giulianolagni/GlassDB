//! The `glassdb` binary, run as separate processes.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

/// A database path removed, with its log, on drop.
struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "glassdb-cli-process-{}-{}.db",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let temp = Self(std::env::temp_dir().join(name));
        temp.remove();
        temp
    }

    fn wal(&self) -> PathBuf {
        let mut path = self.0.clone().into_os_string();
        path.push(".wal");
        path.into()
    }

    fn remove(&self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.wal());
    }

    fn command(&self) -> Command {
        let mut command = glassdb();
        command.arg("--db").arg(&self.0);
        command
    }

    fn run(&self, script: &str) -> Output {
        self.command().args(["-c", script]).output().unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        self.remove();
    }
}

fn glassdb() -> Command {
    Command::new(env!("CARGO_BIN_EXE_glassdb"))
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn another_process_reads_what_was_committed() {
    let temp = Temp::new();
    stdout(&temp.run(
        "CREATE TABLE t (id INT PRIMARY KEY, v TEXT); \
         INSERT INTO t VALUES (1, 'a;b'); INSERT INTO t VALUES (2, 'it''s')",
    ));
    assert!(temp.wal().exists());
    let rows = stdout(&temp.run("SELECT * FROM t"));
    assert!(rows.contains("| 1  | a;b  |"), "{rows}");
    assert!(rows.contains("| 2  | it's |"), "{rows}");
}

#[test]
fn exiting_after_a_crash_loses_nothing() {
    let temp = Temp::new();
    let out =
        stdout(&temp.run("CREATE TABLE t (id INT PRIMARY KEY); INSERT INTO t VALUES (7); .crash"));
    assert!(out.contains("crash simulated"), "{out}");
    assert!(stdout(&temp.run("SELECT * FROM t")).contains("| 7  |"));
}

#[test]
fn errors_set_the_exit_code_and_stop_the_script() {
    let temp = Temp::new();
    for script in ["SELEC * FROM t", ".nope", ".hex", "SELECT * FROM missing"] {
        let output = temp.run(script);
        assert_eq!(output.status.code(), Some(1), "{script}");
        assert!(!output.stderr.is_empty(), "{script}");
    }
    let output = temp.run("CREATE TABLE t (id INT PRIMARY KEY); bad; INSERT INTO t VALUES (1)");
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&temp.run("SELECT * FROM t")).contains("(0 row(s))"));
}

#[test]
fn bad_arguments_create_no_files() {
    let temp = Temp::new();
    let output = temp.command().args(["--pool-size", "0"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(!temp.0.exists() && !temp.wal().exists());
    assert!(stdout(&glassdb().arg("--help").output().unwrap()).contains("--max-keys"));
    let version = stdout(&glassdb().arg("-v").output().unwrap());
    assert_eq!(
        version.trim(),
        format!("glassdb {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn bench_runs_from_the_command_line() {
    let temp = Temp::new();
    let out = stdout(&temp.run(".bench 200"));
    assert!(out.contains("point lookups"), "{out}");
    assert!(stdout(&temp.run("SELECT * FROM bench WHERE id = 200")).contains("row-200"));
}

#[test]
fn the_shell_ends_cleanly_at_end_of_input() {
    let temp = Temp::new();
    let mut child = temp
        .command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"CREATE TABLE t (id INT PRIMARY KEY)\nEXPLAIN SELECT * FROM t\n")
        .unwrap();
    let out = stdout(&child.wait_with_output().unwrap());
    assert!(out.contains("glassdb> table 't' created"), "{out}");
    assert!(out.contains("FullLeafScan"), "{out}");
}
