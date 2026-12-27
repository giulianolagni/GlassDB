//! Native GlassDB command-line interface.

use std::io::{self, Write};
use std::process::ExitCode;

fn run(out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "GlassDB v{}", glassdb_engine::engine_version())?;
    writeln!(out, "ping: {}", glassdb_engine::ping())?;
    out.flush()
}

fn main() -> ExitCode {
    match run(&mut io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("glassdb: failed to write to stdout: {error}");
            ExitCode::FAILURE
        }
    }
}
