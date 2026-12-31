//! Text the other side declared (an app's name, developer and purpose; a host's name) is shown
//! only after control and bidirectional-override characters are removed (§1.4). In a terminal
//! this also keeps escape sequences out.

/// Removes control characters (Unicode `Cc`, which includes line breaks and ESC), the
/// bidirectional embedding, override and isolate characters and marks, the line and paragraph
/// separators, and characters that show nothing: zero-width spaces and joiners, the word
/// joiner and invisible operators, the byte order mark, and tag characters. The spec names
/// only the first two groups; the rest keep a declared name from hiding text or looking like
/// another name.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{2028}' | '\u{2029}' | '\u{200B}'..='\u{200D}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}' | '\u{E0000}'..='\u{E007F}')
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
        assert_eq!(
            clean("p\u{200B}a\u{200D}y\u{2060}p\u{2064}a\u{FEFF}l\u{E0041}\u{E007F}!"),
            "paypal!"
        );
    }
}
