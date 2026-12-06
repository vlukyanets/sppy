//! Numbers typed into plain text fields of the settings. The limits of the sync
//! thresholds and the rules between them live in `sppy_sync::SyncParams`.

/// What is typed into one number field while the settings are open.
pub struct Draft {
    pub text: String,
    /// Why the text is not a valid value; the setting keeps its last valid value meanwhile.
    pub error: Option<String>,
}

/// The text without the unit the field shows next to it anyway (`100 ms`, `8 %`).
fn strip_unit<'a>(text: &'a str, unit: &str) -> &'a str {
    let text = text.trim();
    text.strip_suffix(unit).unwrap_or(text).trim_end()
}

/// A whole number of at least `min`, and at most `max` when there is a limit.
pub fn whole(text: &str, unit: &str, min: u64, max: Option<u64>) -> Result<u64, String> {
    let text = strip_unit(text, unit);
    if text.is_empty() {
        return Err("Enter a number".into());
    }
    let v: u64 = text.parse().map_err(|_| "Enter a whole number".to_owned())?;
    match max {
        Some(max) if !(min..=max).contains(&v) => Err(format!("From {min} to {max}")),
        None if v < min => Err(format!("At least {min}")),
        _ => Ok(v),
    }
}

/// A whole number from `-max` to `max`, with or without a sign (`+250`, `-250`, `−250`).
pub fn signed(text: &str, unit: &str, max: i64) -> Result<i64, String> {
    let text = strip_unit(text, unit).replace('\u{2212}', "-");
    if text.is_empty() {
        return Err("Enter a number".into());
    }
    let out_of_range = || format!("From -{max} to {max}");
    let digits = text.trim_start_matches(['+', '-']);
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err("Enter a whole number".into());
    }
    let v: i64 = text.parse().map_err(|_| out_of_range())?;
    if !(-max..=max).contains(&v) {
        return Err(out_of_range());
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_numbers_with_or_without_the_unit() {
        assert_eq!(whole(" 100 ", "ms", 10, None), Ok(100));
        assert_eq!(whole("100 ms", "ms", 10, None), Ok(100));
        assert_eq!(whole("100ms", "ms", 10, None), Ok(100));
        assert_eq!(whole("", "ms", 10, None), Err("Enter a number".into()));
        assert_eq!(whole("1.5", "ms", 10, None), Err("Enter a whole number".into()));
        assert_eq!(whole("-5", "ms", 10, None), Err("Enter a whole number".into()));
        assert_eq!(whole("5", "ms", 10, None), Err("At least 10".into()));
        assert_eq!(whole("999999999", "ms", 10, None), Ok(999_999_999));
        assert_eq!(whole("0", "", 1, Some(65_535)), Err("From 1 to 65535".into()));
        assert_eq!(whole("65536", "", 1, Some(65_535)), Err("From 1 to 65535".into()));
        assert_eq!(whole("8080", "", 1, Some(65_535)), Ok(8080));
    }

    #[test]
    fn signed_numbers_with_or_without_a_sign() {
        assert_eq!(signed("250", "ms", 1000), Ok(250));
        assert_eq!(signed("+250 ms", "ms", 1000), Ok(250));
        assert_eq!(signed(" -3000", "ms", 5000), Ok(-3000));
        assert_eq!(signed("\u{2212}3000", "ms", 5000), Ok(-3000), "a typographic minus");
        assert_eq!(signed("", "ms", 1000), Err("Enter a number".into()));
        assert_eq!(signed("1.5", "ms", 1000), Err("Enter a whole number".into()));
        assert_eq!(signed("-1001", "ms", 1000), Err("From -1000 to 1000".into()));
        assert_eq!(signed("99999999999999999999", "ms", 1000), Err("From -1000 to 1000".into()));
    }
}
