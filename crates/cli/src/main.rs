//! Native GlassDB command-line interface.

mod args;
mod bench;
mod error;
mod render;
mod script;
mod shell;

use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

use args::{Command, Options, HELP};
use error::CliError;
use shell::Shell;

fn run(command: Command) -> Result<(), CliError> {
    let mut out = io::stdout().lock();
    match command {
        Command::Help => write!(out, "{HELP}")?,
        Command::Version => writeln!(out, "glassdb {}", env!("CARGO_PKG_VERSION"))?,
        Command::Run(options) => run_database(&options, &mut out)?,
    }
    out.flush()?;
    Ok(())
}

fn run_database(options: &Options, out: &mut impl Write) -> Result<(), CliError> {
    let mut shell = Shell::open(options)?;
    if let Some(warning) = shell.damaged_log_warning() {
        eprintln!("glassdb: warning: {warning}");
    }
    let outcome = match &options.command {
        Some(script) => shell.run_script(script, out).map(|_| ()),
        None => {
            let stdin = io::stdin();
            let interactive = stdin.is_terminal();
            shell.repl(&mut stdin.lock(), out, interactive)
        }
    };
    if shell.in_transaction() {
        eprintln!("glassdb: warning: the open transaction was not committed and is discarded");
    }
    outcome
}

fn main() -> ExitCode {
    let command = match args::parse(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("glassdb: {message}\nTry 'glassdb --help'.");
            return ExitCode::from(2);
        }
    };
    match run(command) {
        Ok(()) => ExitCode::SUCCESS,
        // The reader went away (`| head`): nothing worth saying.
        Err(CliError::Io(error)) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("glassdb: {error}");
            ExitCode::FAILURE
        }
    }
}
