//! # Purpose
//! Own verbatim span markup and selective lowercase normalization for app-owned
//! status, label, and error text so case-sensitive paths, identifiers, and user
//! names survive lowercase UI presentation verbatim.
//!
//! # Dependencies
//! Uses only the Rust standard library.
//!
//! # Does not own
//! Does not own UI themes, fonts, GPUI types, storage serialization, or
//! localization.
//!
//! App-owned text is displayed lowercase, but paths and other user or OS names
//! inside a message are case-sensitive. [`verbatim`] wraps a raw value and
//! escapes literal protocol characters. [`verbatim_composed`] wraps text that
//! already contains marked spans without escaping those spans. Use it only for
//! composed markup, not raw user data. Consumers lowercase only outside spans
//! with [`lowercase_outside_verbatim`]; [`plain`] removes markup at the final
//! display or terminal boundary and restores escaped literal characters.
//! [`lowercase_plain`] combines both operations for final display.
//!
//! An unmatched start mark keeps the rest of the message verbatim; a stray end
//! mark is ordinary text. The escape mark has protocol meaning only inside a
//! span and before one of the three reserved marks. Repeated normalization of
//! marked text is idempotent. Plain text returned by [`plain`] is final output,
//! not marked text to normalize again.

const START: char = '\u{2068}';
const END: char = '\u{2069}';
const ESCAPE: char = '\u{2063}';

fn reserved(character: char) -> bool {
    matches!(character, START | END | ESCAPE)
}

/// Marks a raw value as case-sensitive, preserving literal protocol marks.
pub fn verbatim(value: impl std::fmt::Display) -> String {
    let formatted = format!("{START}{value}{END}");
    let Some(raw) = formatted
        .strip_prefix(START)
        .and_then(|text| text.strip_suffix(END))
    else {
        return formatted;
    };
    if !raw.chars().any(reserved) {
        return formatted;
    }
    let mut result = String::with_capacity(formatted.len());
    result.push(START);
    for character in raw.chars() {
        if reserved(character) {
            result.push(ESCAPE);
        }
        result.push(character);
    }
    result.push(END);
    result
}

/// Marks already composed text as case-sensitive without re-escaping its spans.
/// Raw user values inside `value` must already have been passed through
/// [`verbatim`]. This explicitly replaces wrapping composed markup in
/// [`verbatim`], which now treats its input as raw text.
pub fn verbatim_composed(value: impl std::fmt::Display) -> String {
    format!("{START}{value}{END}")
}

/// Lowercases text outside verbatim spans and keeps the marks for later display.
pub fn lowercase_outside_verbatim(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut depth = 0usize;
    let mut characters = value.chars().peekable();
    while let Some(character) = characters.next() {
        if depth > 0 && character == ESCAPE && characters.peek().is_some_and(|c| reserved(*c)) {
            out.push(character);
            if let Some(escaped) = characters.next() {
                out.push(escaped);
            }
            continue;
        }
        match character {
            START => depth = depth.saturating_add(1),
            END => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth == 0 {
            out.extend(character.to_lowercase());
        } else {
            out.push(character);
        }
    }
    out
}

/// Removes span markup at the final display boundary and restores literal marks.
pub fn plain(value: &str) -> String {
    plain_with_case_policy(value, false)
}

/// Removes span markup and lowercases unmarked characters for final display.
pub fn lowercase_plain(value: &str) -> String {
    if value.is_ascii() {
        return value.to_ascii_lowercase();
    }
    if let Some(raw) = value
        .strip_prefix(START)
        .and_then(|text| text.strip_suffix(END))
        && (raw.is_ascii() || !raw.chars().any(reserved))
    {
        return raw.to_owned();
    }
    plain_with_case_policy(value, true)
}

fn plain_with_case_policy(value: &str, lowercase: bool) -> String {
    let mut out = String::with_capacity(value.len());
    let mut depth = 0usize;
    let mut characters = value.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            START => depth = depth.saturating_add(1),
            END if depth > 0 => depth -= 1,
            ESCAPE if depth > 0 && characters.peek().is_some_and(|c| reserved(*c)) => {
                if let Some(escaped) = characters.next() {
                    out.push(escaped);
                }
            }
            _ if lowercase && depth == 0 => out.extend(character.to_lowercase()),
            _ => out.push(character),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_text_outside_verbatim_spans_is_lowercased() {
        let message = format!(
            "Project Changed At {} · Retry {}",
            verbatim("/Users/Me/My Songs/A.hex"),
            verbatim("B")
        );
        let lowered = lowercase_outside_verbatim(&message);
        assert_eq!(
            plain(&lowered),
            "project changed at /Users/Me/My Songs/A.hex · retry B"
        );
        assert_eq!(lowercase_outside_verbatim(&lowered), lowered, "idempotent");
        // Nested and unmatched marks never drop ordinary characters; a stray end
        // mark outside any open span is preserved as ordinary text.
        assert_eq!(
            plain(&lowercase_outside_verbatim("A\u{2069}B")),
            "a\u{2069}b"
        );
        assert_eq!(plain("a\u{2069}b"), "a\u{2069}b");
        assert_eq!(plain(&lowercase_outside_verbatim("A\u{2068}B")), "aB");
        assert_eq!(
            plain(&lowercase_outside_verbatim("A\u{2068}B\u{2063}x")),
            "aB\u{2063}x"
        );
        let nested = format!("X{}Y", verbatim_composed(format!("P{}Q", verbatim("R"))));
        assert_eq!(plain(&lowercase_outside_verbatim(&nested)), "xPRQy");
    }

    #[test]
    fn verbatim_preserves_literal_direction_and_escape_marks() {
        for value in [
            "/Mixed\u{2069}Case/Output.WAV",
            "/Mixed\u{2068}Case/Output.WAV",
            "/Mixed\u{2063}Case/Output.WAV",
            "\u{2068}\u{2069}\u{2063}\u{2068}\u{2069}MixedCase",
        ] {
            let marked = verbatim(value);
            let lowered = lowercase_outside_verbatim(&format!("Path {marked} Done"));
            assert_eq!(plain(&lowered), format!("path {value} done"));
            assert_eq!(lowercase_outside_verbatim(&lowered), lowered);
            assert_eq!(plain(&marked), value);
        }
    }

    #[test]
    fn final_lowercase_display_matches_both_protocol_steps() {
        fn check(value: &mut String, remaining: usize) {
            assert_eq!(
                lowercase_plain(value),
                plain(&lowercase_outside_verbatim(value)),
                "input {value:?}"
            );
            if remaining > 0 {
                for character in ['A', 'İ', 'Σ', START, END, ESCAPE] {
                    value.push(character);
                    check(value, remaining - 1);
                    value.pop();
                }
            }
        }
        check(&mut String::new(), 4);
        for name in [
            "Échos/Toma 02.WAV",
            "楽器/東京セッション/高音.WAV",
            "E\u{301}chos/İSTANBUL.wav",
            "Échos/混合\u{2069}名.WAV",
        ] {
            assert_eq!(lowercase_plain(&verbatim(name)), name);
        }
    }

    #[test]
    fn composed_spans_and_reserved_character_pairs_round_trip() {
        let alphabet = ['A', 'b', '\u{2068}', '\u{2069}', '\u{2063}'];
        for first in alphabet {
            for second in alphabet {
                let value = format!("{first}{second}Tail");
                let message = format!(
                    "Outer {} Done",
                    verbatim_composed(format!("P{}Q", verbatim(&value)))
                );
                let lowered = lowercase_outside_verbatim(&message);
                assert_eq!(plain(&lowered), format!("outer P{value}Q done"));
                assert_eq!(lowercase_outside_verbatim(&lowered), lowered);
            }
        }
    }
}
