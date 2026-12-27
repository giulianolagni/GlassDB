//! Parsed statements.

use crate::catalog::{SqlValue, TableSchema};

/// Comparison operator of a `WHERE` condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOp {
    /// `=`
    Eq,
    /// `!=`
    NotEq,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

impl CompareOp {
    /// The SQL spelling.
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::NotEq => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
        }
    }
}

/// `column op value`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    pub column: String,
    pub op: CompareOp,
    pub value: SqlValue,
}

/// One statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    CreateTable(TableSchema),
    Insert {
        table: String,
        /// The explicit column list, if one was written.
        columns: Option<Vec<String>>,
        values: Vec<SqlValue>,
    },
    Select {
        table: String,
        /// Joined by `AND`; empty without a `WHERE`.
        conditions: Vec<Condition>,
    },
    Delete {
        table: String,
        column: String,
        value: SqlValue,
    },
    Begin,
    Commit,
    Rollback,
    Checkpoint,
    Explain(Box<Statement>),
}

impl Statement {
    /// The command name, as used in telemetry.
    pub fn command(&self) -> &'static str {
        match self {
            Self::CreateTable(_) => "CREATE TABLE",
            Self::Insert { .. } => "INSERT",
            Self::Select { .. } => "SELECT",
            Self::Delete { .. } => "DELETE",
            Self::Begin => "BEGIN",
            Self::Commit => "COMMIT",
            Self::Rollback => "ROLLBACK",
            Self::Checkpoint => "CHECKPOINT",
            Self::Explain(_) => "EXPLAIN",
        }
    }
}
