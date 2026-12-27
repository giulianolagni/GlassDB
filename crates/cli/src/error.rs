//! Errors of the command-line interface.

use std::fmt;
use std::io;

use glassdb_engine::GlassError;

#[derive(Debug)]
pub enum CliError {
    /// The engine rejected an operation.
    Engine(GlassError),
    /// A meta-command was misused.
    Usage(String),
    /// The terminal (not the database) failed.
    Io(io::Error),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Engine(error) => write!(f, "{error}"),
            Self::Usage(message) => f.write_str(message),
            Self::Io(error) => write!(f, "terminal I/O failed: {error}"),
        }
    }
}

impl From<GlassError> for CliError {
    fn from(error: GlassError) -> Self {
        Self::Engine(error)
    }
}

impl From<io::Error> for CliError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
