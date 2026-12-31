//! Text the other side declared (an app's name, developer and purpose; a host's name) is shown
//! only after control and bidirectional-override characters are removed (§1.4). In a terminal
//! this also keeps escape sequences out.

/// Removes control characters (Unicode `Cc`, which includes line breaks and ESC), the
/// bidirectional embedding, override and isolate characters and marks, the line and paragraph
/// separators, and characters that show nothing: zero-width spaces and joiners, the word
/// joiner and invisible operators, the byte order mark, tag characters, the soft hyphen, the
/// combining grapheme joiner, the Hangul fillers, the deprecated format characters
/// U+206A to U+206F, the variation selectors U+FE00 to U+FE0F and U+180B to U+180D, the
/// Mongolian vowel separator U+180E, the blank Braille pattern U+2800, the Khmer inherent
/// vowels U+17B4 and U+17B5, and the interlinear annotation marks. Of combining diacritics
/// in a row it keeps the first four. The spec names only the first two groups; the rest keep a declared name from hiding
/// text or looking like another name.
pub fn clean(text: &str) -> String {
    let mut marks_in_a_row = 0;
    text.chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{2028}' | '\u{2029}' | '\u{200B}'..='\u{200D}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}' | '\u{E0000}'..='\u{E007F}' | '\u{00AD}' | '\u{034F}' | '\u{115F}' | '\u{3164}' | '\u{206A}'..='\u{206F}' | '\u{FE00}'..='\u{FE0F}' | '\u{FFF9}'..='\u{FFFB}' | '\u{180B}'..='\u{180E}' | '\u{2800}' | '\u{17B4}' | '\u{17B5}')
        })
        .filter(|&c| {
            if is_combining_diacritic(c) {
                marks_in_a_row += 1;
                marks_in_a_row <= MAX_STACKED_MARKS
            } else {
                marks_in_a_row = 0;
                true
            }
        })
        .collect()
}

/// The most combining diacritics kept in a row. Real text stacks two or three; more is used
/// to draw over the lines above and below.
const MAX_STACKED_MARKS: usize = 4;

/// The blocks of combining diacritical marks. Marks that belong to one script's own block
/// (Arabic, Hebrew, Devanagari and others) are not counted.
fn is_combining_diacritic(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}')
}

/// [`clean`], and then at most `max_chars` characters of it. What was cut is said in plain
/// words, so that a long declared text can't push what the host itself says off the screen
/// without the reader knowing that something is missing.
pub fn shorten(text: &str, max_chars: usize) -> String {
    let cleaned = clean(text);
    let total = cleaned.chars().count();
    if total <= max_chars {
        return cleaned;
    }
    let kept: String = cleaned.chars().take(max_chars).collect();
    format!("{kept}… [{} more characters not shown]", total - max_chars)
}

#[cfg(test)]
mod tests {
    use super::{clean, shorten};

    #[test]
    fn a_long_text_is_cut_and_says_so() {
        assert_eq!(shorten("short", 5), "short");
        assert_eq!(shorten("a\u{1b}b\u{202e}c", 3), "abc");
        assert_eq!(shorten("abcdef", 4), "abcd… [2 more characters not shown]");
        assert_eq!(
            shorten(&"é".repeat(70_000), 2),
            "éé… [69998 more characters not shown]"
        );
        assert_eq!(shorten("abc", 0), "… [3 more characters not shown]");
    }

    #[test]
    fn characters_that_show_nothing_are_removed() {
        assert_eq!(
            clean(
                "s\u{00AD}o\u{034F}f\u{115F}t\u{3164}!\u{206A}\u{206F}\u{FE00}\u{FE0F}\u{FFF9}\u{FFFB}"
            ),
            "soft!"
        );
        assert_eq!(
            clean("m\u{180B}o\u{180E}n\u{2800}g\u{17B4}\u{17B5}!"),
            "mong!"
        );
        // Stacked marks: four stay, the rest go; the count starts again after a letter.
        let mark = "\u{0301}";
        let stacked = format!("a{}b{mark}", mark.repeat(50));
        assert_eq!(clean(&stacked), format!("a{}b{mark}", mark.repeat(4)));
        assert_eq!(clean("Việt e\u{0302}\u{0301}"), "Việt e\u{0302}\u{0301}");
        // Their neighbours stay.
        assert_eq!(
            clean("\u{00AC}\u{00AE}\u{FE10}\u{FFFC}"),
            "\u{00AC}\u{00AE}\u{FE10}\u{FFFC}"
        );
    }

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
