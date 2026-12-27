//! Recursive descent parser: one method per grammar rule (see [`super`]).

use super::ast::{CompareOp, Condition, Statement};
use super::lexer::{tokenize, Keyword, Token, TokenKind};
use crate::catalog::{ColumnDef, ColumnType, SqlValue, TableSchema};
use crate::error::{GlassError, Result};

struct Parser<'a> {
    tokens: Vec<Token<'a>>,
    next: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> &Token<'a> {
        // The lexer ends every list with `End`, which is never passed.
        &self.tokens[self.next.min(self.tokens.len() - 1)]
    }

    fn advance(&mut self) -> Token<'a> {
        let token = self.peek().clone();
        self.next += 1;
        token
    }

    /// An error at the token not yet consumed.
    fn unexpected(&self, expected: &str) -> GlassError {
        let token = self.peek();
        GlassError::SyntaxError {
            message: format!("expected {expected}"),
            position: token.position,
            token: token.describe(),
        }
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        let found = self.peek().kind == *kind;
        if found {
            self.next += 1;
        }
        found
    }

    fn eat_keyword(&mut self, keyword: Keyword) -> bool {
        self.eat(&TokenKind::Keyword(keyword))
    }

    fn require(&mut self, kind: &TokenKind, expected: &str) -> Result<()> {
        if self.eat(kind) {
            Ok(())
        } else {
            Err(self.unexpected(expected))
        }
    }

    fn keyword(&mut self, keyword: Keyword) -> Result<()> {
        self.require(&TokenKind::Keyword(keyword), keyword.text())
    }

    /// A table or column name.
    fn name(&mut self, expected: &str) -> Result<String> {
        match self.peek().kind {
            TokenKind::Identifier => {}
            TokenKind::Keyword(keyword) if !keyword.is_reserved() => {}
            _ => return Err(self.unexpected(expected)),
        }
        Ok(self.advance().text.to_owned())
    }

    /// `"(" item ("," item)* ")"`
    fn list<T>(&mut self, item: impl Fn(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        self.require(&TokenKind::LeftParen, "'('")?;
        let mut items = vec![item(self)?];
        while self.eat(&TokenKind::Comma) {
            items.push(item(self)?);
        }
        self.require(&TokenKind::RightParen, "',' or ')'")?;
        Ok(items)
    }

    fn value(&mut self) -> Result<SqlValue> {
        let value = match &self.peek().kind {
            TokenKind::Integer(number) => SqlValue::Int(*number),
            TokenKind::Text(text) => SqlValue::Text(text.clone()),
            TokenKind::Keyword(Keyword::True) => SqlValue::Bool(true),
            TokenKind::Keyword(Keyword::False) => SqlValue::Bool(false),
            _ => return Err(self.unexpected("a value (integer, 'text', TRUE or FALSE)")),
        };
        self.next += 1;
        Ok(value)
    }

    fn column(&mut self) -> Result<ColumnDef> {
        let name = self.name("a column name")?;
        let col_type = match self.peek().kind {
            TokenKind::Keyword(Keyword::Int) => ColumnType::Int,
            TokenKind::Keyword(Keyword::Text) => ColumnType::Text,
            TokenKind::Keyword(Keyword::Bool) => ColumnType::Bool,
            _ => return Err(self.unexpected("a column type (INT, TEXT or BOOL)")),
        };
        self.next += 1;
        let is_primary_key = self.eat_keyword(Keyword::Primary);
        if is_primary_key {
            self.keyword(Keyword::Key)?;
        }
        Ok(ColumnDef {
            name,
            col_type,
            is_primary_key,
        })
    }

    fn condition(&mut self) -> Result<Condition> {
        let column = self.name("a column name")?;
        let op = match self.peek().kind {
            TokenKind::Eq => CompareOp::Eq,
            TokenKind::NotEq => CompareOp::NotEq,
            TokenKind::Lt => CompareOp::Lt,
            TokenKind::Le => CompareOp::Le,
            TokenKind::Gt => CompareOp::Gt,
            TokenKind::Ge => CompareOp::Ge,
            _ => return Err(self.unexpected("a comparison operator")),
        };
        self.next += 1;
        Ok(Condition {
            column,
            op,
            value: self.value()?,
        })
    }

    fn create_table(&mut self) -> Result<Statement> {
        self.keyword(Keyword::Table)?;
        let name = self.name("a table name")?;
        let columns = self.list(Self::column)?;
        Ok(Statement::CreateTable(TableSchema { name, columns }))
    }

    fn insert(&mut self) -> Result<Statement> {
        self.keyword(Keyword::Into)?;
        let table = self.name("a table name")?;
        let columns = if self.peek().kind == TokenKind::LeftParen {
            Some(self.list(|p| p.name("a column name"))?)
        } else {
            None
        };
        self.keyword(Keyword::Values)?;
        Ok(Statement::Insert {
            table,
            columns,
            values: self.list(Self::value)?,
        })
    }

    fn select(&mut self) -> Result<Statement> {
        self.require(&TokenKind::Star, "'*'")?;
        self.keyword(Keyword::From)?;
        let table = self.name("a table name")?;
        let mut conditions = Vec::new();
        if self.eat_keyword(Keyword::Where) {
            conditions.push(self.condition()?);
            while self.eat_keyword(Keyword::And) {
                conditions.push(self.condition()?);
            }
        }
        Ok(Statement::Select { table, conditions })
    }

    fn delete(&mut self) -> Result<Statement> {
        self.keyword(Keyword::From)?;
        let table = self.name("a table name")?;
        self.keyword(Keyword::Where)?;
        let column = self.name("a column name")?;
        self.require(&TokenKind::Eq, "'='")?;
        Ok(Statement::Delete {
            table,
            column,
            value: self.value()?,
        })
    }

    fn command(&mut self) -> Result<Statement> {
        const COMMANDS: &str =
            "CREATE, INSERT, SELECT, DELETE, BEGIN, COMMIT, ROLLBACK, CHECKPOINT or EXPLAIN";
        let TokenKind::Keyword(keyword) = self.peek().kind else {
            return Err(self.unexpected(COMMANDS));
        };
        let statement = match keyword {
            Keyword::Create => {
                self.next += 1;
                self.create_table()?
            }
            Keyword::Insert => {
                self.next += 1;
                self.insert()?
            }
            Keyword::Select => {
                self.next += 1;
                self.select()?
            }
            Keyword::Delete => {
                self.next += 1;
                self.delete()?
            }
            Keyword::Begin => {
                self.next += 1;
                Statement::Begin
            }
            Keyword::Commit => {
                self.next += 1;
                Statement::Commit
            }
            Keyword::Rollback => {
                self.next += 1;
                Statement::Rollback
            }
            Keyword::Checkpoint => {
                self.next += 1;
                Statement::Checkpoint
            }
            _ => return Err(self.unexpected(COMMANDS)),
        };
        Ok(statement)
    }
}

/// Parses exactly one statement, with an optional trailing `;`.
pub fn parse(sql: &str) -> Result<Statement> {
    let mut parser = Parser {
        tokens: tokenize(sql)?,
        next: 0,
    };
    let explain = parser.eat_keyword(Keyword::Explain);
    let mut statement = parser.command()?;
    if explain {
        statement = Statement::Explain(Box::new(statement));
    }
    parser.eat(&TokenKind::Semicolon);
    parser.require(&TokenKind::End, "end of statement")?;
    Ok(statement)
}
