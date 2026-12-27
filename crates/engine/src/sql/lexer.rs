//! Splits SQL text into tokens.

use std::iter::Peekable;
use std::str::CharIndices;

use crate::error::{GlassError, Result};

/// Where a token starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// Byte offset from the start of the statement.
    pub pos: usize,
    /// Line, from 1.
    pub line: usize,
    /// Column in characters, from 1.
    pub col: usize,
}

impl std::fmt::Display for Position {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "line {}, column {} (byte {})",
            self.line, self.col, self.pos
        )
    }
}

macro_rules! keywords {
    ($($variant:ident => $text:literal),+ $(,)?) => {
        /// Words with a meaning in the grammar.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Keyword {
            $($variant),+
        }

        impl Keyword {
            /// Recognises a word, ignoring case.
            pub fn from_word(word: &str) -> Option<Self> {
                $(if word.eq_ignore_ascii_case($text) {
                    return Some(Self::$variant);
                })+
                None
            }

            /// Upper case spelling.
            pub fn text(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }
    };
}

keywords!(
    And => "AND",
    Begin => "BEGIN",
    Bool => "BOOL",
    Checkpoint => "CHECKPOINT",
    Commit => "COMMIT",
    Create => "CREATE",
    Delete => "DELETE",
    Explain => "EXPLAIN",
    False => "FALSE",
    From => "FROM",
    Insert => "INSERT",
    Int => "INT",
    Into => "INTO",
    Key => "KEY",
    Primary => "PRIMARY",
    Rollback => "ROLLBACK",
    Select => "SELECT",
    Table => "TABLE",
    Text => "TEXT",
    True => "TRUE",
    Values => "VALUES",
    Where => "WHERE",
);

impl Keyword {
    /// Whether the word cannot be used as a table or column name.
    pub fn is_reserved(self) -> bool {
        !matches!(
            self,
            Self::Begin
                | Self::Bool
                | Self::Checkpoint
                | Self::Commit
                | Self::Explain
                | Self::Int
                | Self::Key
                | Self::Rollback
                | Self::Text
        )
    }
}

/// Kind and value of a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    Keyword(Keyword),
    Identifier,
    Integer(i64),
    /// Content with `''` already unescaped.
    Text(String),
    Eq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    LeftParen,
    RightParen,
    Comma,
    Semicolon,
    Star,
    /// End of the statement.
    End,
}

/// One token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token<'a> {
    pub kind: TokenKind,
    /// The source text of the token.
    pub text: &'a str,
    pub position: Position,
}

impl Token<'_> {
    /// How error messages quote the token.
    pub fn describe(&self) -> String {
        match self.kind {
            TokenKind::End => "end of statement".to_owned(),
            _ => format!("'{}'", self.text),
        }
    }
}

struct Lexer<'a> {
    source: &'a str,
    chars: Peekable<CharIndices<'a>>,
    line: usize,
    col: usize,
}

impl<'a> Lexer<'a> {
    fn position(&mut self) -> Position {
        let pos = self.offset();
        Position {
            pos,
            line: self.line,
            col: self.col,
        }
    }

    /// Byte offset of the next character.
    fn offset(&mut self) -> usize {
        self.chars.peek().map_or(self.source.len(), |&(at, _)| at)
    }

    fn peek(&mut self) -> Option<char> {
        self.chars.peek().map(|&(_, c)| c)
    }

    /// The character after the next one.
    fn peek_second(&self) -> Option<char> {
        self.chars.clone().nth(1).map(|(_, c)| c)
    }

    fn bump(&mut self) -> Option<char> {
        let (_, c) = self.chars.next()?;
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn bump_while(&mut self, wanted: impl Fn(char) -> bool) {
        while self.peek().is_some_and(&wanted) {
            self.bump();
        }
    }

    fn skip_blank(&mut self) {
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    self.bump();
                }
                Some('-') if self.peek_second() == Some('-') => self.bump_while(|c| c != '\n'),
                _ => return,
            }
        }
    }

    fn slice_from(&mut self, start: usize) -> &'a str {
        let end = self.offset();
        &self.source[start..end]
    }

    fn error(&mut self, message: &str, start: Position) -> GlassError {
        GlassError::SyntaxError {
            message: message.to_owned(),
            position: start,
            token: format!("'{}'", self.slice_from(start.pos)),
        }
    }

    /// The content of a string whose opening quote was consumed.
    fn string(&mut self, start: Position) -> Result<String> {
        let mut content = String::new();
        loop {
            match self.bump() {
                Some('\'') if self.peek() == Some('\'') => {
                    self.bump();
                    content.push('\'');
                }
                Some('\'') => return Ok(content),
                Some(c) => content.push(c),
                None => return Err(self.error("unterminated string", start)),
            }
        }
    }

    /// Consumes `=` if it is next.
    fn followed_by_equals(&mut self) -> bool {
        let found = self.peek() == Some('=');
        if found {
            self.bump();
        }
        found
    }

    fn token(&mut self) -> Result<Token<'a>> {
        self.skip_blank();
        let position = self.position();
        let Some(first) = self.bump() else {
            return Ok(Token {
                kind: TokenKind::End,
                text: "",
                position,
            });
        };
        let kind = match first {
            '=' => TokenKind::Eq,
            '(' => TokenKind::LeftParen,
            ')' => TokenKind::RightParen,
            ',' => TokenKind::Comma,
            ';' => TokenKind::Semicolon,
            '*' => TokenKind::Star,
            '<' if self.followed_by_equals() => TokenKind::Le,
            '<' => TokenKind::Lt,
            '>' if self.followed_by_equals() => TokenKind::Ge,
            '>' => TokenKind::Gt,
            '!' if self.followed_by_equals() => TokenKind::NotEq,
            '\'' => TokenKind::Text(self.string(position)?),
            c if c.is_ascii_digit()
                || (c == '-' && self.peek().is_some_and(|n| n.is_ascii_digit())) =>
            {
                self.bump_while(|c| c.is_alphanumeric() || c == '_');
                let digits = self.slice_from(position.pos);
                match digits.parse() {
                    Ok(number) => TokenKind::Integer(number),
                    Err(_) => return Err(self.error("invalid or out of range integer", position)),
                }
            }
            c if c.is_alphabetic() || c == '_' => {
                self.bump_while(|c| c.is_alphanumeric() || c == '_');
                Keyword::from_word(self.slice_from(position.pos))
                    .map_or(TokenKind::Identifier, TokenKind::Keyword)
            }
            _ => return Err(self.error("unexpected character", position)),
        };
        Ok(Token {
            kind,
            text: self.slice_from(position.pos),
            position,
        })
    }
}

/// Tokenizes a whole statement. The last token is always [`TokenKind::End`].
pub fn tokenize(source: &str) -> Result<Vec<Token<'_>>> {
    let mut lexer = Lexer {
        source,
        chars: source.char_indices().peekable(),
        line: 1,
        col: 1,
    };
    let mut tokens = Vec::new();
    loop {
        let token = lexer.token()?;
        let end = token.kind == TokenKind::End;
        tokens.push(token);
        if end {
            return Ok(tokens);
        }
    }
}
