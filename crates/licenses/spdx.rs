//! The license expressions of manifests (`MIT OR Apache-2.0`, `(MIT OR Apache-2.0) AND
//! Unicode-3.0`, the old `MIT/Apache-2.0`): which licenses they name, and whether sppy
//! may be built with a library under one. Used by the build script; tested in the crate.

/// The licenses sppy accepts for what is built into it: they let it be shipped as a
/// program under MIT or Apache 2.0 when their texts go with it. MPL-2.0 too: it covers
/// only the library's own files, which stay as they are. Not GPL, AGPL or LGPL: their
/// terms reach beyond the library itself. Adding one is the owner's decision.
pub const ACCEPTED: [&str; 16] = [
    "0BSD",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "CC0-1.0",
    "CDLA-Permissive-2.0",
    "ISC",
    "MIT",
    "MIT-0",
    "MPL-2.0",
    "OFL-1.1",
    "Ubuntu-font-1.0",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
];

/// Exceptions that only add permissions (`Apache-2.0 WITH LLVM-exception`).
pub const ACCEPTED_EXCEPTIONS: [&str; 1] = ["LLVM-exception"];

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Open,
    Close,
    And,
    Or,
    With,
    Id(String),
}

fn tokens(expression: &str) -> Vec<Token> {
    let spaced = expression.replace('(', " ( ").replace(')', " ) ").replace('/', " / ");
    spaced
        .split_whitespace()
        .map(|word| match word {
            "(" => Token::Open,
            ")" => Token::Close,
            "AND" => Token::And,
            "OR" | "/" => Token::Or,
            "WITH" => Token::With,
            id => Token::Id(id.to_string()),
        })
        .collect()
}

/// The license ids an expression names, in order, each once; exceptions not included.
pub fn ids(expression: &str) -> Vec<String> {
    let tokens = tokens(expression);
    let mut ids: Vec<String> = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        let after_with = i > 0 && tokens[i - 1] == Token::With;
        if let Token::Id(id) = token
            && !after_with
        {
            let id = id.trim_end_matches('+').to_string();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

/// Whether the library may be used under the accepted licenses alone: one side of each
/// OR is enough, every side of an AND is needed. `Err` for what is not an expression.
pub fn accepted(expression: &str) -> Result<bool, String> {
    let tokens = tokens(expression);
    let mut parser = Parser { tokens: &tokens, at: 0 };
    let ok = parser.or()?;
    if parser.at != tokens.len() {
        return Err(format!("unexpected {:?} in {expression:?}", tokens[parser.at]));
    }
    Ok(ok)
}

struct Parser<'t> {
    tokens: &'t [Token],
    at: usize,
}

impl Parser<'_> {
    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.at).cloned();
        self.at += 1;
        token
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn or(&mut self) -> Result<bool, String> {
        let mut ok = self.and()?;
        while self.peek() == Some(&Token::Or) {
            self.at += 1;
            ok |= self.and()?;
        }
        Ok(ok)
    }

    fn and(&mut self) -> Result<bool, String> {
        let mut ok = self.license()?;
        while self.peek() == Some(&Token::And) {
            self.at += 1;
            ok &= self.license()?;
        }
        Ok(ok)
    }

    fn license(&mut self) -> Result<bool, String> {
        match self.next() {
            Some(Token::Open) => {
                let ok = self.or()?;
                match self.next() {
                    Some(Token::Close) => Ok(ok),
                    other => Err(format!("expected ), found {other:?}")),
                }
            }
            Some(Token::Id(id)) => {
                let mut ok = ACCEPTED.contains(&id.as_str());
                if self.peek() == Some(&Token::With) {
                    self.at += 1;
                    match self.next() {
                        Some(Token::Id(exception)) => {
                            ok &= ACCEPTED_EXCEPTIONS.contains(&exception.as_str());
                        }
                        other => return Err(format!("expected an exception, found {other:?}")),
                    }
                }
                Ok(ok)
            }
            other => Err(format!("expected a license, found {other:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_accepted_side_of_an_or_is_enough() {
        assert_eq!(accepted("MIT OR Apache-2.0"), Ok(true));
        assert_eq!(accepted("Apache-2.0 OR GPL-2.0-only"), Ok(true), "self_cell");
        assert_eq!(accepted("MIT/Apache-2.0"), Ok(true), "the old form");
        assert_eq!(accepted("Apache-2.0 / MIT"), Ok(true));
        assert_eq!(accepted("GPL-3.0-only OR AGPL-3.0-only"), Ok(false));
    }

    #[test]
    fn every_side_of_an_and_is_needed() {
        assert_eq!(accepted("(MIT OR Apache-2.0) AND Unicode-3.0"), Ok(true));
        assert_eq!(accepted("MIT AND LGPL-2.1-only"), Ok(false));
        assert_eq!(accepted("(MIT OR GPL-3.0-only) AND (LGPL-2.1-or-later OR ISC)"), Ok(true));
        assert_eq!(accepted("MIT AND (GPL-2.0-only OR LGPL-3.0-only)"), Ok(false));
        // AND binds closer than OR.
        assert_eq!(accepted("GPL-3.0-only AND MIT OR ISC"), Ok(true));
        assert_eq!(accepted("ISC OR GPL-3.0-only AND MIT"), Ok(true));
    }

    #[test]
    fn exceptions_must_be_known_too() {
        assert_eq!(accepted("Apache-2.0 WITH LLVM-exception"), Ok(true));
        assert_eq!(accepted("GPL-2.0-only WITH Classpath-exception-2.0"), Ok(false));
        assert_eq!(accepted("Apache-2.0 WITH Some-new-exception"), Ok(false));
        assert_eq!(accepted("GPL-2.0+"), Ok(false));
    }

    #[test]
    fn what_is_not_an_expression_is_an_error() {
        for bad in ["", "MIT OR", "(MIT", "MIT Apache-2.0", "AND MIT", "MIT WITH"] {
            assert!(accepted(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn ids_lists_the_licenses_without_exceptions() {
        assert_eq!(
            ids("Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT"),
            ["Apache-2.0", "MIT"]
        );
        assert_eq!(ids("(MIT OR Apache-2.0) AND OFL-1.1"), ["MIT", "Apache-2.0", "OFL-1.1"]);
        assert_eq!(ids("MIT/Apache-2.0"), ["MIT", "Apache-2.0"]);
    }
}
