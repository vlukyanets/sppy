//! Command-line arguments in a text field: words apart by spaces, and quotes around what
//! has a space in it. A backslash is no more than itself, as Windows paths are full of them.

/// The arguments typed.
pub fn split(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    // `None` between words: `""` is a word as well.
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => words.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    if let Some(q) = quote {
        return Err(format!("A quote ({q}) is not closed"));
    }
    words.extend(word);
    Ok(words)
}

/// The text [`split`] makes these arguments of.
pub fn join(words: &[String]) -> String {
    words.iter().map(|w| quoted(w)).collect::<Vec<_>>().join(" ")
}

fn quoted(word: &str) -> String {
    if !word.is_empty() && !word.contains(|c: char| c.is_whitespace() || c == '"' || c == '\'') {
        return word.to_owned();
    }
    if !word.contains('"') {
        return format!("\"{word}\"");
    }
    // Quotes of the one kind stand in quotes of the other.
    word.split_inclusive('"')
        .map(|part| match part.strip_suffix('"') {
            Some("") => "'\"'".to_owned(),
            Some(before) => format!("\"{before}\"'\"'"),
            None => format!("\"{part}\""),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_keep_a_word_together() {
        for (text, words) in [
            ("--volume=70  --mute", &["--volume=70", "--mute"][..]),
            (r#"--title="two words""#, &["--title=two words"]),
            (r#"--a 'it is "it"' """#, &["--a", r#"it is "it""#, ""]),
            (r#""C:\My films\a.srt""#, &[r"C:\My films\a.srt"]),
            ("  ", &[]),
        ] {
            assert_eq!(split(text).unwrap(), words, "{text}");
        }
        assert!(split("--title=it's").unwrap_err().contains('\''));
    }

    #[test]
    fn what_is_shown_is_read_back_the_same() {
        for word in
            ["--mute", "--title=two words", "", "it's", r#"say "hi""#, r#""'" ' "#, r"C:\a b\"]
        {
            let words = ["--first".to_owned(), word.to_owned(), "last".to_owned()];
            assert_eq!(split(&join(&words)).unwrap(), words, "{}", join(&words));
        }
        assert_eq!(join(&["--volume=70".into(), "--mute".into()]), "--volume=70 --mute");
    }
}
