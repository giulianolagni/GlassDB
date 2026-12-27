//! Splits a script into SQL statements and meta-commands.

#[derive(Debug, PartialEq, Eq)]
pub enum Segment<'a> {
    /// One SQL statement, without its `;`.
    Sql(&'a str),
    /// A line starting with `.`, ended by `;` or a newline.
    Meta(&'a str),
}

/// Splits on `;`, ignoring those inside `'strings'` and `--` comments. Parts
/// holding only blanks and comments are dropped.
pub fn split(script: &str) -> Vec<Segment<'_>> {
    let mut segments = Vec::new();
    let mut chars = script.char_indices().peekable();
    let mut start = 0;
    // Whether the current part holds anything but blanks and comments.
    let mut has_code = false;
    while let Some((at, c)) = chars.next() {
        match c {
            '.' if !has_code => {
                let end = chars
                    .find(|&(_, c)| c == ';' || c == '\n')
                    .map_or(script.len(), |(end, _)| end);
                segments.push(Segment::Meta(script[at..end].trim()));
                start = (end + 1).min(script.len());
            }
            '-' if chars.peek().is_some_and(|&(_, next)| next == '-') => {
                // The newline stays part of the statement.
                while chars.next_if(|&(_, c)| c != '\n').is_some() {}
            }
            '\'' => {
                has_code = true;
                // `''` reads as two adjacent strings, which splits the same.
                // An unterminated string takes the rest, for the parser to
                // report.
                chars.find(|&(_, c)| c == '\'');
            }
            ';' => {
                if has_code {
                    segments.push(Segment::Sql(script[start..at].trim()));
                }
                start = at + 1;
                has_code = false;
            }
            c => has_code |= !c.is_whitespace(),
        }
    }
    if has_code {
        segments.push(Segment::Sql(script[start..].trim()));
    }
    segments
}

#[cfg(test)]
mod tests {
    use super::Segment::{Meta, Sql};
    use super::*;

    #[test]
    fn splits_statements_and_meta_commands() {
        assert_eq!(
            split("BEGIN; .tree;.hex 1 disk\nCOMMIT"),
            [
                Sql("BEGIN"),
                Meta(".tree"),
                Meta(".hex 1 disk"),
                Sql("COMMIT")
            ]
        );
        assert_eq!(split(".bench 20000"), [Meta(".bench 20000")]);
    }

    #[test]
    fn semicolons_in_strings_and_comments_do_not_split() {
        assert_eq!(
            split("INSERT INTO t VALUES (1, 'a;''b;'); -- c; d\nSELECT * FROM t"),
            [
                Sql("INSERT INTO t VALUES (1, 'a;''b;')"),
                Sql("-- c; d\nSELECT * FROM t")
            ]
        );
        assert_eq!(split("SELECT 'oops; x"), [Sql("SELECT 'oops; x")]);
    }

    #[test]
    fn blank_and_comment_parts_are_dropped() {
        assert_eq!(split(" ;; -- nothing\n ; "), []);
        assert_eq!(split("-- note\n.pages"), [Meta(".pages")]);
    }
}
