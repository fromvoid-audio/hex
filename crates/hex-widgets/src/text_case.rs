//! Caller-selected text presentation; editing, parsing and storage retain source text.

/// Visual casing only. The product chooses its policy at the styling boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextCase {
    Preserve,
    Lowercase,
}

impl TextCase {
    pub fn present(self, source: &str) -> String {
        match self {
            Self::Preserve => source.to_owned(),
            Self::Lowercase => source.to_lowercase(),
        }
    }

    /// Map a source UTF-8 boundary into the shaped presentation, including case
    /// expansions. Native selection and clipboard offsets remain source-based.
    pub fn display_offset(self, source: &str, offset: usize) -> usize {
        if self == Self::Preserve {
            return source.floor_char_boundary(offset);
        }
        let limit = offset.min(source.len());
        if source.as_bytes()[..limit].is_ascii() {
            return limit;
        }
        source
            .char_indices()
            .take_while(|(index, character)| index + character.len_utf8() <= offset)
            .map(|(_, character)| character.to_lowercase().map(char::len_utf8).sum::<usize>())
            .sum()
    }

    /// Map a shaped UTF-8 hit to a source boundary. An interior hit in a case
    /// expansion resolves to its nearest source endpoint, never an invalid byte.
    pub fn source_offset(self, source: &str, offset: usize) -> usize {
        if self == Self::Preserve {
            return source.floor_char_boundary(offset);
        }
        let limit = offset.min(source.len());
        if source.as_bytes()[..limit].is_ascii() {
            return limit;
        }
        let mut display_start = 0;
        for (index, character) in source.char_indices() {
            let length = character.to_lowercase().map(char::len_utf8).sum::<usize>();
            if offset <= display_start {
                return index;
            }
            if offset < display_start + length {
                return if (offset - display_start) * 2 < length {
                    index
                } else {
                    index + character.len_utf8()
                };
            }
            display_start += length;
        }
        source.len()
    }
}

#[cfg(test)]
mod tests {
    use super::TextCase;

    #[test]
    fn preserved_offsets_round_down_inside_scalars_and_clamp_at_the_end() {
        let case = TextCase::Preserve;
        let source = "Aé🎹Z";
        for (offset, expected) in [0, 1, 1, 3, 3, 3, 3, 7, 8, 8].into_iter().enumerate() {
            assert_eq!(case.display_offset(source, offset), expected);
            assert_eq!(case.source_offset(source, offset), expected);
        }
        for source in ["", "abc", source] {
            assert_eq!(case.display_offset(source, usize::MAX), source.len());
            assert_eq!(case.source_offset(source, usize::MAX), source.len());
        }
    }

    #[test]
    fn lowercase_offsets_cross_from_ascii_to_expanded_and_contracted_text() {
        let case = TextCase::Lowercase;
        let source = "ABİKZ";
        assert_eq!(case.present(source), "abi\u{307}kz");
        for (offset, expected) in [0, 1, 2, 2, 5, 5, 5, 6, 7, 7].into_iter().enumerate() {
            assert_eq!(case.display_offset(source, offset), expected);
        }
        for (offset, expected) in [0, 1, 2, 2, 4, 4, 7, 8, 8].into_iter().enumerate() {
            assert_eq!(case.source_offset(source, offset), expected);
        }
        for source in ["", "ASCII only"] {
            for offset in [0, 3, source.len(), usize::MAX] {
                assert_eq!(
                    case.display_offset(source, offset),
                    offset.min(source.len())
                );
                assert_eq!(case.source_offset(source, offset), offset.min(source.len()));
            }
        }
    }

    #[test]
    fn lowercase_presentation_maps_source_boundaries_without_changing_values() {
        for source in [
            "Verse S 🎹",
            "İA",
            "Ⱥİ🎛Z",
            "ΟΣ",
            "A\u{301}",
            "/Samples/Kick.WAV",
            "1E3",
        ] {
            let display = TextCase::Lowercase.present(source);
            assert_eq!(display, source.to_lowercase());
            for offset in source
                .char_indices()
                .map(|(index, _)| index)
                .chain([source.len()])
            {
                let shown = TextCase::Lowercase.display_offset(source, offset);
                assert!(display.is_char_boundary(shown));
                assert_eq!(TextCase::Lowercase.source_offset(source, shown), offset);
            }
            for offset in 0..=display.len() + 1 {
                assert!(source.is_char_boundary(TextCase::Lowercase.source_offset(source, offset)));
            }
            assert_eq!(TextCase::Preserve.present(source), source);
        }
    }
}
