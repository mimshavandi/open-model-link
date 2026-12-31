//! Text the other side declared (an app's name, developer and purpose; a host's name) is shown
//! only after control and bidirectional-override characters are removed (§1.4). In a terminal
//! this also keeps escape sequences out.

/// Removes control characters (Unicode `Cc`, which includes line breaks and ESC), the
/// bidirectional embedding, override and isolate characters, and the line and paragraph
/// separators.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{2028}' | '\u{2029}')
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn controls_and_direction_overrides_are_removed() {
        assert_eq!(clean("Good\u{1b}[2J App\u{202E}ppa\n\t"), "Good[2J Appppa");
        assert_eq!(clean("Café – ü 写作"), "Café – ü 写作");
        assert_eq!(clean("a\u{2066}b\u{2069}c\u{200F}d\u{0085}e"), "abcde");
    }
}
