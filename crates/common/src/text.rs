//! Text that participants send and everyone is shown: nicknames, chat, reported texts.

/// Characters that change how text around them is shown without showing themselves
/// (direction overrides, zero-width characters, the soft hyphen, tags), or that are drawn as
/// a blank (fillers). They let one text pass for another (`host` and `host` with a
/// zero-width space look the same).
pub fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}'
        | '\u{17B4}' | '\u{17B5}' | '\u{180B}'..='\u{180F}'
        | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}'
        | '\u{2800}' | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}'
        | '\u{FFF0}'..='\u{FFFB}'
        | '\u{1BCA0}'..='\u{1BCA3}'
        | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0000}'..='\u{E0FFF}')
}

/// Chooses between the plain and the colour look of the symbol before it, as phones type
/// emoji; after anything else it shows nothing.
fn is_emoji_selector(c: char) -> bool {
    matches!(c, '\u{FE0E}' | '\u{FE0F}')
}

/// Whether two nicknames read the same: but for case and emoji selectors.
pub fn same_nickname(a: &str, b: &str) -> bool {
    let read = |nick: &str| nick.replace(is_emoji_selector, "").to_lowercase();
    read(a) == read(b)
}

/// The nickname `raw` stands for (trimmed), or `None` if it may not be one: empty, longer
/// than [`sppy_proto::MAX_NICKNAME_CHARS`], or with line breaks, other control characters or
/// invisible ones, which would let one participant pass for another. Emoji selectors may stay:
/// [`same_nickname`] sees through them.
pub fn nickname(raw: &str) -> Option<&str> {
    let nick = raw.trim();
    let len = nick.chars().count();
    let plain = !nick.chars().any(|c| {
        c.is_control()
            || is_invisible(c)
            || matches!(c, '\u{2028}' | '\u{2029}' | '\u{FE00}'..='\u{FE0D}')
    }) && nick.chars().any(|c| !is_emoji_selector(c));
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
        assert_eq!(nickname("Bob \u{2764}\u{FE0F}"), Some("Bob \u{2764}\u{FE0F}"), "a red heart");
        // As phones type them: a keycap, letters as symbols.
        for emoji in
            ["1\u{FE0F}\u{20E3}", "\u{2139}\u{FE0F}", "\u{24C2}\u{FE0F}", "\u{1F170}\u{FE0F}"]
        {
            assert_eq!(nickname(emoji), Some(emoji));
        }
        for bad in
            ["", "   ", "host\u{200B}", "\u{202E}tsoh", "bob\nalice: hi", "a\u{0}", "\u{FE0F}"]
        {
            assert_eq!(nickname(bad), None, "{bad:?}");
        }
        // Drawn as nothing or as a blank: `host` with one of them passes for `host`.
        for c in [
            '\u{034F}',
            '\u{115F}',
            '\u{1160}',
            '\u{17B4}',
            '\u{180B}',
            '\u{2800}',
            '\u{3164}',
            '\u{FE00}',
            '\u{FFA0}',
            '\u{FFF9}',
            '\u{1D173}',
            '\u{E0061}',
            '\u{E0100}',
        ] {
            assert_eq!(nickname(&format!("host{c}")), None, "{c:?}");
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
