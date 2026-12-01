//! Text that participants send and everyone is shown: nicknames, chat, reported texts.

/// Characters that change how text around them is shown without showing themselves:
/// direction overrides, zero-width characters, the soft hyphen. They let one text pass
/// for another (`host` and `host` with a zero-width space look the same).
pub fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{180E}'
        | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2069}'
        | '\u{FEFF}')
}

/// The nickname `raw` stands for (trimmed), or `None` if it may not be one: empty, longer
/// than [`sppy_proto::MAX_NICKNAME_CHARS`], or with line breaks, other control characters or
/// invisible ones, which would let one participant pass for another.
pub fn nickname(raw: &str) -> Option<&str> {
    let nick = raw.trim();
    let len = nick.chars().count();
    let plain = !nick
        .chars()
        .any(|c| c.is_control() || is_invisible(c) || matches!(c, '\u{2028}' | '\u{2029}'));
    (plain && (1..=sppy_proto::MAX_NICKNAME_CHARS).contains(&len)).then_some(nick)
}

/// `text` as one line of at most `max` characters: line breaks and other control
/// characters become spaces, invisible ones are dropped, the ends are trimmed.
pub fn one_line(text: &str, max: usize) -> String {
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
    fn nicknames_are_plain_and_short() {
        assert_eq!(nickname("  bob "), Some("bob"));
        assert_eq!(nickname("Анна Мария"), Some("Анна Мария"));
        for bad in ["", "   ", "host\u{200B}", "\u{202E}tsoh", "bob\nalice: hi", "a\u{0}"] {
            assert_eq!(nickname(bad), None, "{bad:?}");
        }
        assert_eq!(nickname(&"x".repeat(sppy_proto::MAX_NICKNAME_CHARS + 1)), None);
    }

    #[test]
    fn one_short_visible_line() {
        assert_eq!(one_line(" a\nb\tc\u{202E}d\u{200B}e ", 100), "a b cde");
        assert_eq!(one_line("abcdef", 3), "abc");
        assert_eq!(one_line("ab cd", 3), "ab");
        assert_eq!(one_line("\u{2028}x", 5), "x");
    }
}
