//! The Mini-SQL front end: lexer, recursive descent parser and executor.
//!
//! ```text
//! statement := ( "EXPLAIN" )? command ( ";" )?
//! command   := "CREATE" "TABLE" name "(" column ( "," column )* ")"
//!            | "INSERT" "INTO" name ( "(" name ( "," name )* ")" )?
//!                  "VALUES" "(" value ( "," value )* ")"
//!            | "SELECT" "*" "FROM" name ( "WHERE" condition ( "AND" condition )* )?
//!            | "DELETE" "FROM" name "WHERE" name "=" value
//!            | "BEGIN" | "COMMIT" | "ROLLBACK" | "CHECKPOINT"
//! column    := name ( "INT" | "TEXT" | "BOOL" ) ( "PRIMARY" "KEY" )?
//! condition := name ( "=" | "!=" | "<" | "<=" | ">" | ">=" ) value
//! value     := integer | string | "TRUE" | "FALSE"
//! ```
//! Keywords and names ignore ASCII case. `WHERE` filters on the primary key
//! only.

pub mod ast;
mod executor;
pub mod lexer;
pub mod parser;
#[cfg(test)]
mod tests;

pub(crate) use executor::execute;
pub use executor::QueryResult;
pub use lexer::Position;
