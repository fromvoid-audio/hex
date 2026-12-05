//! Shared single-line text buffer, grapheme cursor/selection movement, and UTF-16 IME editing core.
//!
//! Both [`crate::TextInput`] and [`crate::NumericControl`] embed [`TextEditCore`] so selection,
//! grapheme navigation, deletion, and platform UTF-16 IME range conversions follow one contract.
use crate::TextCase;
use crate::text_grapheme;
use crate::text_utf16::{
    byte_offset_to_utf16, map_range, range_bytes_to_utf16, range_utf16_to_bytes,
};
use gpui::UTF16Selection;
use std::borrow::Cow;
use std::ops::Range;

/// Policy controlling normalization, bounds, and character rejection during text replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextEditPolicy {
    pub max_bytes: usize,
    /// Normalize inserted text through this case (`TextCase::Lowercase` for search queries,
    /// `TextCase::Preserve` for source-preserving values and numeric drafts).
    pub normalize_case: TextCase,
    /// Reject Unicode control characters after normalization (used by `TextInputKind::Value`).
    pub reject_control_chars: bool,
    /// Reject line breaks (`\n`, `\r`) during marked IME composition rather than replacing with spaces.
    pub reject_marked_line_breaks: bool,
}

/// Reason a replacement or marked composition was refused without mutating the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextReplaceReject {
    InvalidRange,
    MaxBytesExceeded,
    RejectedText,
}

/// Result of a committed or marked replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextReplaceOutcome {
    /// Whether either the replaced slice or the replacement text was non-empty.
    pub changed: bool,
}

/// Pure single-line text editing state shared by native text and numeric inputs.
///
/// Invariant: `selected` and `marked` are always valid UTF-8 char-boundary ranges
/// within `0..=text.len()` with `start <= end`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextEditCore {
    text: String,
    selected: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
}

impl TextEditCore {
    pub(crate) fn new(text: String) -> Self {
        Self {
            text,
            selected: 0..0,
            reversed: false,
            marked: None,
        }
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn len(&self) -> usize {
        self.text.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub(crate) fn selected(&self) -> Range<usize> {
        self.selected.clone()
    }

    #[cfg(test)]
    pub(crate) fn reversed(&self) -> bool {
        self.reversed
    }

    pub(crate) fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    pub(crate) fn is_all_selected(&self) -> bool {
        !self.text.is_empty() && self.selected == (0..self.text.len())
    }

    pub(crate) fn selected_text(&self) -> Option<&str> {
        self.text
            .get(self.selected.clone())
            .filter(|text| !text.is_empty())
    }

    /// Active caret byte offset (the moving end of `selected`).
    pub(crate) fn cursor(&self) -> usize {
        if self.reversed {
            self.selected.start
        } else {
            self.selected.end
        }
    }

    /// Fixed selection anchor byte offset (the opposite end from `cursor`).
    pub(crate) fn anchor(&self) -> usize {
        if self.reversed {
            self.selected.end
        } else {
            self.selected.start
        }
    }

    /// Clear text, selection, and composition.
    pub(crate) fn clear(&mut self) {
        self.text.clear();
        self.selected = 0..0;
        self.reversed = false;
        self.marked = None;
    }

    /// Collapse selection to `0..0` and clear any IME mark without changing text.
    pub(crate) fn reset_selection(&mut self) {
        self.selected = 0..0;
        self.reversed = false;
        self.marked = None;
    }

    /// Replace the buffer text and reset selection/marked state to `0..0`.
    pub(crate) fn set_plain_text(&mut self, text: String) {
        self.text = text;
        self.selected = 0..0;
        self.reversed = false;
        self.marked = None;
    }

    /// Replace the buffer text, collapse the caret to the end, and clear any mark.
    /// Returns `true` if text, selection, direction, or marked range changed.
    pub(crate) fn set_text_collapsed_end(&mut self, text: &str) -> bool {
        let target_selected = text.len()..text.len();
        let changed = self.text != text
            || self.selected != target_selected
            || self.reversed
            || self.marked.is_some();
        if changed {
            self.text = text.to_owned();
            self.selected = target_selected;
            self.reversed = false;
            self.marked = None;
        }
        changed
    }

    /// Replace the buffer text, select all of it, and clear any mark.
    pub(crate) fn set_text_select_all(&mut self, text: String) {
        let len = text.len();
        self.text = text;
        self.selected = 0..len;
        self.reversed = false;
        self.marked = None;
    }

    /// Move the collapsed caret to `offset` (clamped to a valid char boundary within the text).
    pub(crate) fn move_to(&mut self, offset: usize) {
        let offset = self.text.floor_char_boundary(offset.min(self.text.len()));
        self.selected = offset..offset;
        self.reversed = false;
    }

    /// Extend or shrink the active selection end to `offset`, flipping `reversed` when crossing the anchor.
    pub(crate) fn select_to(&mut self, offset: usize) {
        let offset = self.text.floor_char_boundary(offset.min(self.text.len()));
        if self.reversed {
            self.selected.start = offset;
        } else {
            self.selected.end = offset;
        }
        if self.selected.end < self.selected.start {
            self.reversed = !self.reversed;
            self.selected = self.selected.end..self.selected.start;
        }
    }

    /// Select the entire buffer in forward direction.
    pub(crate) fn select_all(&mut self) {
        self.selected = 0..self.text.len();
        self.reversed = false;
    }

    /// Set selection directly from a drag `anchor` and current `offset`.
    /// Returns `true` if the selection range or direction changed.
    pub(crate) fn set_selection_from_anchor(&mut self, anchor: usize, offset: usize) -> bool {
        let anchor = self.text.floor_char_boundary(anchor.min(self.text.len()));
        let offset = self.text.floor_char_boundary(offset.min(self.text.len()));
        let selected = anchor.min(offset)..anchor.max(offset);
        let reversed = offset < anchor;
        let changed = self.selected != selected || self.reversed != reversed;
        self.selected = selected;
        self.reversed = reversed;
        changed
    }

    /// Move caret left by one grapheme cluster, or collapse a non-empty selection to its start.
    pub(crate) fn left(&mut self) {
        let target = if self.selected.is_empty() {
            text_grapheme::previous(&self.text, self.cursor())
        } else {
            self.selected.start
        };
        self.move_to(target);
    }

    /// Move caret right by one grapheme cluster, or collapse a non-empty selection to its end.
    pub(crate) fn right(&mut self) {
        let target = if self.selected.is_empty() {
            text_grapheme::next(&self.text, self.cursor())
        } else {
            self.selected.end
        };
        self.move_to(target);
    }

    /// Extend selection left by one grapheme cluster.
    pub(crate) fn select_left(&mut self) {
        let target = text_grapheme::previous(&self.text, self.cursor());
        self.select_to(target);
    }

    /// Extend selection right by one grapheme cluster.
    pub(crate) fn select_right(&mut self) {
        let target = text_grapheme::next(&self.text, self.cursor());
        self.select_to(target);
    }

    /// Move caret to the start of the line.
    pub(crate) fn home(&mut self) {
        self.move_to(0);
    }

    /// Move caret to the end of the line.
    pub(crate) fn end(&mut self) {
        self.move_to(self.text.len());
    }

    /// Delete the marked range, active selection, or previous grapheme cluster.
    pub(crate) fn backspace(
        &mut self,
        policy: TextEditPolicy,
    ) -> Result<TextReplaceOutcome, TextReplaceReject> {
        if self.selected.is_empty() && self.marked.is_none() {
            let cursor = self.cursor();
            let start = text_grapheme::previous(&self.text, cursor);
            self.selected = start..cursor;
        }
        self.replace_text_in_range(None, "", policy)
    }

    /// Delete the marked range, active selection, or next grapheme cluster.
    pub(crate) fn delete(
        &mut self,
        policy: TextEditPolicy,
    ) -> Result<TextReplaceOutcome, TextReplaceReject> {
        if self.selected.is_empty() && self.marked.is_none() {
            let cursor = self.cursor();
            let end = text_grapheme::next(&self.text, cursor);
            self.selected = cursor..end;
        }
        self.replace_text_in_range(None, "", policy)
    }

    /// Current selection in UTF-16 code units for platform IME.
    pub(crate) fn selected_utf16_range(&self) -> UTF16Selection {
        UTF16Selection {
            range: range_bytes_to_utf16(&self.text, self.selected.clone()),
            reversed: self.reversed,
        }
    }

    /// Active IME marked composition range in UTF-16 code units.
    pub(crate) fn marked_utf16_range(&self) -> Option<Range<usize>> {
        self.marked
            .as_ref()
            .map(|range| range_bytes_to_utf16(&self.text, range.clone()))
    }

    /// Return the actual clamped UTF-16 range and UTF-8 text slice for a platform IME query.
    pub(crate) fn text_for_range(&self, range: Range<usize>) -> (Range<usize>, Option<String>) {
        let byte_range = range_utf16_to_bytes(&self.text, range);
        let actual_utf16 = range_bytes_to_utf16(&self.text, byte_range.clone());
        let text = self.text.get(byte_range).map(str::to_owned);
        (actual_utf16, text)
    }

    /// Clear any active IME marked range without altering text or selection.
    pub(crate) fn unmark_text(&mut self) {
        self.marked = None;
    }

    /// Convert a UTF-16 range to UTF-8 byte offsets in the source buffer.
    pub(crate) fn byte_range_for_utf16(&self, range: Range<usize>) -> Range<usize> {
        range_utf16_to_bytes(&self.text, range)
    }

    /// Convert a source UTF-8 byte offset to a UTF-16 code-unit offset.
    pub(crate) fn utf16_offset_for_byte(&self, offset: usize) -> usize {
        byte_offset_to_utf16(&self.text, offset)
    }

    /// Replace an explicit UTF-16 range, the active IME marked range, or the current selection,
    /// committing the replacement and collapsing the caret to its end.
    pub(crate) fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        policy: TextEditPolicy,
    ) -> Result<TextReplaceOutcome, TextReplaceReject> {
        self.replace_text_in_range_checked(range, new_text, policy, |_| true)
    }

    /// Like [`Self::replace_text_in_range`], but also runs `validate` on the resulting candidate
    /// string whenever the replacement text is non-empty.
    pub(crate) fn replace_text_in_range_checked(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        policy: TextEditPolicy,
        validate: impl FnOnce(&str) -> bool,
    ) -> Result<TextReplaceOutcome, TextReplaceReject> {
        let (inserted, changed) =
            self.apply_replacement(range, new_text, false, policy, validate)?;
        self.selected = inserted.end..inserted.end;
        self.reversed = false;
        self.marked = None;
        Ok(TextReplaceOutcome { changed })
    }

    /// Replace a range and mark the inserted text as provisional IME composition with an optional
    /// UTF-16 sub-selection relative to `new_text`.
    pub(crate) fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected: Option<Range<usize>>,
        policy: TextEditPolicy,
    ) -> Result<TextReplaceOutcome, TextReplaceReject> {
        self.replace_and_mark_text_in_range_checked(range, new_text, new_selected, policy, |_| true)
    }

    /// Like [`Self::replace_and_mark_text_in_range`], with an additional candidate validator.
    pub(crate) fn replace_and_mark_text_in_range_checked(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected: Option<Range<usize>>,
        policy: TextEditPolicy,
        validate: impl FnOnce(&str) -> bool,
    ) -> Result<TextReplaceOutcome, TextReplaceReject> {
        if new_selected.as_ref().is_some_and(|r| r.start > r.end) {
            return Err(TextReplaceReject::InvalidRange);
        }
        let (inserted, changed) =
            self.apply_replacement(range, new_text, true, policy, validate)?;
        self.marked = (!inserted.is_empty()).then_some(inserted.clone());
        // Replacing each CR/LF with one space preserves both UTF-16 and UTF-8 offsets.
        self.selected = new_selected
            .map(|selection| {
                let offsets = match policy.normalize_case {
                    TextCase::Preserve => range_utf16_to_bytes(new_text, selection),
                    TextCase::Lowercase => {
                        map_range(selection, |offset| lowercase_utf16_offset(new_text, offset))
                    }
                };
                let start = (inserted.start + offsets.start).min(inserted.end);
                let end = (inserted.start + offsets.end).min(inserted.end);
                start..end
            })
            .unwrap_or(inserted.end..inserted.end);
        self.reversed = false;
        Ok(TextReplaceOutcome { changed })
    }

    fn apply_replacement(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        marking: bool,
        policy: TextEditPolicy,
        validate: impl FnOnce(&str) -> bool,
    ) -> Result<(Range<usize>, bool), TextReplaceReject> {
        if range.as_ref().is_some_and(|r| r.start > r.end) {
            return Err(TextReplaceReject::InvalidRange);
        }
        if new_text.len() > policy.max_bytes {
            return Err(TextReplaceReject::MaxBytesExceeded);
        }
        if marking && policy.reject_marked_line_breaks && new_text.contains(['\n', '\r']) {
            return Err(TextReplaceReject::RejectedText);
        }
        let target = range
            .map(|r| range_utf16_to_bytes(&self.text, r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selected.clone());
        let selected_slice = self
            .text
            .get(target.clone())
            .ok_or(TextReplaceReject::InvalidRange)?;
        let selected_len = selected_slice.len();

        let replacement: Cow<'_, str> = match policy.normalize_case {
            TextCase::Preserve => {
                if new_text.contains(['\n', '\r']) {
                    Cow::Owned(new_text.replace(['\n', '\r'], " "))
                } else {
                    Cow::Borrowed(new_text)
                }
            }
            TextCase::Lowercase => {
                let mut presented = policy.normalize_case.present(new_text);
                if presented.contains(['\n', '\r']) {
                    presented = presented.replace(['\n', '\r'], " ");
                }
                Cow::Owned(presented)
            }
        };

        if self
            .text
            .len()
            .saturating_sub(selected_len)
            .checked_add(replacement.len())
            .is_none_or(|length| length > policy.max_bytes)
        {
            return Err(TextReplaceReject::MaxBytesExceeded);
        }
        if policy.reject_control_chars && replacement.chars().any(char::is_control) {
            return Err(TextReplaceReject::RejectedText);
        }
        if !replacement.is_empty() {
            let mut candidate = String::with_capacity(
                self.text.len().saturating_sub(selected_len) + replacement.len(),
            );
            candidate.push_str(&self.text[..target.start]);
            candidate.push_str(&replacement);
            candidate.push_str(&self.text[target.end..]);
            if !validate(&candidate) {
                return Err(TextReplaceReject::RejectedText);
            }
        }

        let changed = selected_len > 0 || !replacement.is_empty();
        let inserted = target.start..target.start + replacement.len();
        self.text.replace_range(target, &replacement);
        Ok((inserted, changed))
    }

    #[cfg(test)]
    pub(crate) fn set_marked_for_test(&mut self, marked: Option<Range<usize>>) {
        self.marked = marked;
    }
}

/// Map a UTF-16 offset in raw `text` to the corresponding UTF-8 byte offset in `text.to_lowercase()`.
pub(crate) fn lowercase_utf16_offset(text: &str, offset: usize) -> usize {
    let limit = offset.min(text.len());
    if text.as_bytes()[..limit].is_ascii() {
        return limit;
    }

    let mut remaining = offset;
    let mut normalized_offset = 0;
    for character in text.chars() {
        if remaining == 0 {
            break;
        }
        remaining = remaining.saturating_sub(character.len_utf16());
        normalized_offset += character.to_lowercase().map(char::len_utf8).sum::<usize>();
    }
    normalized_offset
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preserve_policy(max_bytes: usize) -> TextEditPolicy {
        TextEditPolicy {
            max_bytes,
            normalize_case: TextCase::Preserve,
            reject_control_chars: false,
            reject_marked_line_breaks: false,
        }
    }

    fn search_policy(max_bytes: usize) -> TextEditPolicy {
        TextEditPolicy {
            max_bytes,
            normalize_case: TextCase::Lowercase,
            reject_control_chars: false,
            reject_marked_line_breaks: true,
        }
    }

    #[test]
    fn grapheme_cursor_selection_and_deletion_preserve_clusters() {
        let mut core = TextEditCore::new("e\u{301}🇫🇷Z".to_owned());
        core.end();
        assert_eq!(core.cursor(), core.len());

        core.left();
        assert_eq!(&core.text()[core.cursor()..], "Z");

        core.select_left();
        assert!(core.reversed());
        assert_eq!(core.selected_text(), Some("🇫🇷"));

        // Moving left collapses a selection to its start without stepping further.
        core.left();
        assert!(!core.reversed());
        assert_eq!(core.selected(), "e\u{301}".len().."e\u{301}".len());

        // Backspace removes the combining cluster atomically.
        let outcome = core.backspace(preserve_policy(64)).unwrap();
        assert!(outcome.changed);
        assert_eq!(core.text(), "🇫🇷Z");
        assert_eq!(core.cursor(), 0);

        // Delete removes the flag cluster atomically.
        let outcome = core.delete(preserve_policy(64)).unwrap();
        assert!(outcome.changed);
        assert_eq!(core.text(), "Z");
        assert_eq!(core.cursor(), 0);

        core.select_right();
        assert_eq!(core.selected_text(), Some("Z"));
        core.home();
        assert_eq!(core.selected(), 0..0);
        core.select_all();
        assert!(core.is_all_selected());
    }

    #[test]
    fn select_to_reverses_and_restores_anchor_cleanly() {
        let mut core = TextEditCore::new("abcdef".to_owned());
        core.move_to(3);
        core.select_to(5);
        assert_eq!(core.selected(), 3..5);
        assert!(!core.reversed());
        assert_eq!(core.anchor(), 3);
        assert_eq!(core.cursor(), 5);

        // Crossing back over the anchor flips `reversed`.
        core.select_to(1);
        assert_eq!(core.selected(), 1..3);
        assert!(core.reversed());
        assert_eq!(core.anchor(), 3);
        assert_eq!(core.cursor(), 1);

        // Crossing forward again restores forward direction.
        core.select_to(4);
        assert_eq!(core.selected(), 3..4);
        assert!(!core.reversed());
    }

    #[test]
    fn utf16_ime_composition_handles_supplementary_planes_and_lowercase_expansion() {
        let mut core = TextEditCore::new("a🎹z".to_owned());
        // UTF-16 offsets: a=0..1, 🎹=1..3, z=3..4
        assert_eq!(core.text_for_range(1..3), (1..3, Some("🎹".to_owned())));
        core.move_to(1);
        let selection = core.selected_utf16_range();
        assert_eq!(selection.range, 1..1);
        assert!(!selection.reversed);

        // Lowercase search composition with case expansion: "İA" -> "i\u{307}a"
        let mut search = TextEditCore::new(String::new());
        search
            .replace_and_mark_text_in_range(None, "İA", Some(1..2), search_policy(64))
            .unwrap();
        assert_eq!(search.text(), "i\u{307}a");
        assert_eq!(search.marked(), Some(0..4));
        assert_eq!(search.selected(), 3..4);
        assert_eq!(search.marked_utf16_range(), Some(0..3));
        assert_eq!(search.selected_utf16_range().range, 2..3);

        search.unmark_text();
        assert_eq!(search.marked_utf16_range(), None);
        assert_eq!(search.text(), "i\u{307}a");
    }

    #[test]
    fn replacement_enforces_max_bytes_ranges_control_chars_and_validator() {
        let value_policy = TextEditPolicy {
            max_bytes: 5,
            normalize_case: TextCase::Preserve,
            reject_control_chars: true,
            reject_marked_line_breaks: true,
        };
        let mut core = TextEditCore::new("abc".to_owned());
        core.end();

        assert_eq!(
            core.replace_text_in_range(Some(Range { start: 2, end: 1 }), "x", value_policy),
            Err(TextReplaceReject::InvalidRange)
        );
        assert_eq!(
            core.replace_text_in_range(None, "def", value_policy),
            Err(TextReplaceReject::MaxBytesExceeded)
        );
        assert_eq!(
            core.replace_text_in_range(None, "\t", value_policy),
            Err(TextReplaceReject::RejectedText)
        );
        assert_eq!(
            core.replace_and_mark_text_in_range(None, "a\nb", None, value_policy),
            Err(TextReplaceReject::RejectedText)
        );
        assert_eq!(core.text(), "abc");

        // Numeric-style line-break replacement + strict prefix validation.
        let mut numeric = TextEditCore::new("1.5".to_owned());
        numeric.end();
        assert_eq!(
            numeric.replace_text_in_range_checked(None, "x", preserve_policy(32), |c| {
                c.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
            }),
            Err(TextReplaceReject::RejectedText)
        );
        assert_eq!(numeric.text(), "1.5");

        numeric
            .replace_and_mark_text_in_range(None, "\r\n", Some(1..2), preserve_policy(32))
            .unwrap();
        assert_eq!(numeric.text(), "1.5  ");
        assert_eq!(numeric.marked(), Some(3..5));
        assert_eq!(numeric.selected(), 4..5);
    }

    #[test]
    fn lowercase_utf16_offset_tracks_case_expansion_and_surrogates() {
        let raw = "İA";
        let normalized = raw.to_lowercase();
        assert_eq!(normalized, "i\u{307}a");
        assert_eq!(lowercase_utf16_offset(raw, 1), "i\u{307}".len());
        assert_eq!(lowercase_utf16_offset(raw, 2), normalized.len());

        let emoji = "🎛A";
        assert_eq!(lowercase_utf16_offset(emoji, 1), "🎛".len());
        assert_eq!(lowercase_utf16_offset(emoji, 2), "🎛".len());
        assert_eq!(lowercase_utf16_offset(emoji, 3), "🎛a".len());
    }
}
