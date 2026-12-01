//! Text that participants send and everyone is shown.

/// Characters that change how text around them is shown without showing themselves:
/// direction overrides, zero-width characters, the soft hyphen. They let one text pass
/// for another (`host` and `host` with a zero-width space look the same).
pub(crate) fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{180E}'
        | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2069}'
        | '\u{FEFF}')
}

/// `text` as one line of at most `max` characters: line breaks and other control
/// characters become spaces, invisible ones are dropped, the ends are trimmed.
pub(crate) fn one_line(text: &str, max: usize) -> String {
    let cleaned: String = text
        .chars()
        .filter(|c| !is_invisible(*c))
        .map(|c| if c.is_control() || c == '\u{2028}' || c == '\u{2029}' { ' ' } else { c })
        .collect();
    cleaned.trim().chars().take(max).collect::<String>().trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_short_visible_line() {
        assert_eq!(one_line(" a\nb\tc\u{202E}d\u{200B}e ", 100), "a b cde");
        assert_eq!(one_line("abcdef", 3), "abc");
        assert_eq!(one_line("ab cd", 3), "ab");
        assert_eq!(one_line("\u{2028}x", 5), "x");
    }
}
