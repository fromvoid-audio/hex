//! Extended grapheme boundaries for local pointer and keyboard edits.
//! Platform text input keeps its separate UTF-16 selection contract.
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

pub(crate) fn previous(text: &str, offset: usize) -> usize {
    text[..text.floor_char_boundary(offset)]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(index, _)| index)
}

pub(crate) fn next(text: &str, offset: usize) -> usize {
    let offset = text.floor_char_boundary(offset);
    // The full string supplies the context for flags and joined clusters.
    GraphemeCursor::new(offset, text.len(), true)
        .next_boundary(text, 0)
        .ok()
        .flatten()
        .unwrap_or(offset)
}

/// Snap a shaped byte hit to the start of its cluster, retaining the end caret.
pub(crate) fn hit(text: &str, offset: usize) -> usize {
    if offset >= text.len() {
        return text.len();
    }
    previous(text, text.ceil_char_boundary(offset + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_and_hit_boundaries_match_full_segmentation() {
        let text = "e\u{301}🇫🇷🇪🇸👩🏽‍🎤क्‍षZ";
        let boundaries: Vec<_> = text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .chain([text.len()])
            .collect();
        for offset in 0..=text.len() {
            assert_eq!(
                next(text, offset),
                boundaries
                    .iter()
                    .copied()
                    .find(|&i| i > offset)
                    .unwrap_or(text.len())
            );
            assert_eq!(
                hit(text, offset),
                boundaries
                    .iter()
                    .rev()
                    .copied()
                    .find(|&i| i <= offset)
                    .unwrap()
            );
        }
        for pair in boundaries.windows(2) {
            assert_eq!(previous(text, pair[1]), pair[0]);
        }
    }
}
