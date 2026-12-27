//! Command-line argument parsing.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use glassdb_engine::DbConfig;

pub const HELP: &str = "\
GlassDB command-line interface

Usage:
  glassdb --db <file.db> [options]            interactive shell
  glassdb --db <file.db> -c \"<commands>\"      run commands and exit

Options:
  --db <path>        database file, created if missing. The write-ahead log
                     is <path>.wal (foo.db -> foo.db.wal)
  -c <commands>      SQL statements and meta-commands separated by ';'
  --max-keys <n>     maximum keys per B+Tree node, at least 2. Stored when the
                     database is created; on reopen the stored value wins
  --pool-size <n>    buffer pool frames, at least 1 (default 64)
  -h, --help         show this help
  -v, --version      show the version

Run '.help' inside the shell (or with -c) to list the meta-commands.
";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Version,
    Run(Options),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub db: PathBuf,
    /// Script of `-c`; `None` starts the interactive shell.
    pub command: Option<String>,
    pub config: DbConfig,
}

/// The log of the database at `db`: the same path with `.wal` appended, so
/// that `foo.db` and `foo.other` never share a log.
pub fn wal_path(db: &Path) -> PathBuf {
    let mut path = db.as_os_str().to_owned();
    path.push(".wal");
    path.into()
}

fn number<T: std::str::FromStr>(flag: &str, value: &OsString) -> Result<T, String> {
    value
        .to_str()
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| format!("{flag} needs a positive integer, got {value:?}"))
}

fn set<T>(slot: &mut Option<T>, flag: &str, value: T) -> Result<(), String> {
    match slot.replace(value) {
        None => Ok(()),
        Some(_) => Err(format!("{flag} was given twice")),
    }
}

/// Parses the arguments that follow the program name.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut args = args.into_iter();
    let (mut db, mut command, mut max_keys, mut pool_size) = (None, None, None, None);
    while let Some(arg) = args.next() {
        let flag = arg.to_string_lossy().into_owned();
        let mut value = || args.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "-v" | "--version" => return Ok(Command::Version),
            "--db" => set(&mut db, &flag, PathBuf::from(value()?))?,
            "-c" => {
                let script = value()?
                    .into_string()
                    .map_err(|_| "-c needs valid Unicode text".to_owned())?;
                set(&mut command, &flag, script)?;
            }
            "--max-keys" => set(&mut max_keys, &flag, number(&flag, &value()?)?)?,
            "--pool-size" => set(&mut pool_size, &flag, number(&flag, &value()?)?)?,
            _ => return Err(format!("unknown argument '{flag}'")),
        }
    }
    let db = db
        .filter(|path: &PathBuf| !path.as_os_str().is_empty())
        .ok_or_else(|| "missing --db <file.db>".to_owned())?;
    let defaults = DbConfig::default();
    let config = DbConfig {
        max_keys_per_node: max_keys.unwrap_or(defaults.max_keys_per_node),
        buffer_pool_capacity: pool_size.unwrap_or(defaults.buffer_pool_capacity),
    };
    // Before any file is created.
    config.validate().map_err(|error| error.to_string())?;
    Ok(Command::Run(Options {
        db,
        command,
        config,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn parses_every_flag() {
        let args = [
            "--db",
            "a.db",
            "-c",
            ".tree",
            "--max-keys",
            "4",
            "--pool-size",
            "8",
        ];
        assert_eq!(
            parsed(&args),
            Ok(Command::Run(Options {
                db: "a.db".into(),
                command: Some(".tree".to_owned()),
                config: DbConfig {
                    max_keys_per_node: 4,
                    buffer_pool_capacity: 8
                },
            }))
        );
        assert!(matches!(
            parsed(&["--db", "a.db"]),
            Ok(Command::Run(Options { command: None, .. }))
        ));
    }

    #[test]
    fn help_and_version_need_no_database() {
        for flag in ["-h", "--help"] {
            assert_eq!(parsed(&[flag]), Ok(Command::Help));
        }
        for flag in ["-v", "--version"] {
            assert_eq!(parsed(&[flag]), Ok(Command::Version));
        }
    }

    #[test]
    fn rejects_bad_arguments() {
        let bad: [&[&str]; 8] = [
            &[],
            &["--db"],
            &["--db", ""],
            &["--db", "a", "--db", "b"],
            &["--db", "a", "--nope"],
            &["--db", "a", "--max-keys", "1"],
            &["--db", "a", "--pool-size", "0"],
            &["--db", "a", "--pool-size", "-3"],
        ];
        for args in bad {
            assert!(parsed(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn the_log_path_appends_to_the_whole_name() {
        assert_eq!(wal_path(Path::new("foo.db")), PathBuf::from("foo.db.wal"));
        assert_eq!(wal_path(Path::new("foo")), PathBuf::from("foo.wal"));
    }
}
