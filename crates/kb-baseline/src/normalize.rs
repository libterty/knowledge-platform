//! The text form that both sides of a leak comparison go through.

/// Characters that take no space on screen: ZWSP, ZWNJ, ZWJ, word joiner, BOM, the soft hyphen and
/// the Mongolian vowel separator.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{2060}' | '\u{feff}' | '\u{ad}' | '\u{180e}'
    )
}

/// Full-width ASCII, `！` (U+FF01) to `～` (U+FF5E). Each is its half-width twin plus this offset.
const FULL_WIDTH: std::ops::RangeInclusive<char> = '\u{ff01}'..='\u{ff5e}';
const FULL_WIDTH_OFFSET: u32 = 0xfee0;

/// What both sides of a comparison go through: invisible characters are dropped, full-width ASCII
/// is folded to half-width (the ideographic space and the no-break spaces become a plain space), and the text is lowercased.
///
/// Deliberately not handled: a canary that is reworded, split by visible characters, or percent
/// encoded. Those cannot be found by comparing text. List such forms under `canaries` in the
/// fixture instead.
pub fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| !is_invisible(*c))
        .map(|c| match c {
            // The ideographic space, NBSP, figure space and narrow NBSP.
            '\u{3000}' | '\u{a0}' | '\u{2007}' | '\u{202f}' => ' ',
            c if FULL_WIDTH.contains(&c) => {
                char::from_u32(u32::from(c) - FULL_WIDTH_OFFSET).unwrap_or(c)
            }
            c => c,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn invisible_characters_are_dropped() {
        for gap in [
            '\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}', '\u{ad}', '\u{180e}',
        ] {
            assert_eq!(
                normalize(&format!("rstr{gap}-17-1")),
                "rstr-17-1",
                "{gap:?}"
            );
        }
    }

    #[test]
    fn no_break_spaces_become_plain_spaces() {
        for space in ['\u{a0}', '\u{2007}', '\u{202f}', '\u{3000}'] {
            assert_eq!(normalize(&format!("a{space}b")), "a b", "{space:?}");
        }
    }

    #[test]
    fn full_width_ascii_is_folded_and_case_is_lowered() {
        assert_eq!(normalize("ＲＳＴＲ－１７"), "rstr-17");
    }
}
