//! Native UTF-16 selections address the original text. Interior offsets round
//! to the end of the scalar, and offsets beyond the text clamp to its end.
use std::ops::Range;

pub(super) fn utf16_to_byte(text: &str, offset: usize) -> usize {
    let limit = offset.min(text.len());
    if text.as_bytes()[..limit].is_ascii() {
        return limit;
    }
    let mut units = 0;
    for (index, character) in text.char_indices() {
        if units >= offset {
            return index;
        }
        units += character.len_utf16();
    }
    text.len()
}

pub(super) fn byte_offset_to_utf16(text: &str, offset: usize) -> usize {
    let prefix = &text[..text.ceil_char_boundary(offset)];
    if prefix.is_ascii() {
        prefix.len()
    } else {
        prefix.encode_utf16().count()
    }
}

pub(super) fn range_utf16_to_bytes(text: &str, range: Range<usize>) -> Range<usize> {
    map_range(range, |offset| utf16_to_byte(text, offset))
}

pub(super) fn range_bytes_to_utf16(text: &str, range: Range<usize>) -> Range<usize> {
    map_range(range, |offset| byte_offset_to_utf16(text, offset))
}

pub(super) fn map_range(range: Range<usize>, convert: impl Fn(usize) -> usize) -> Range<usize> {
    let start = convert(range.start);
    if range.start == range.end {
        start..start
    } else {
        start..convert(range.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_offsets_round_to_scalar_ends_and_preserve_range_direction() {
        let text = "a🎹éz";
        assert_eq!(
            (0..=6).map(|u| utf16_to_byte(text, u)).collect::<Vec<_>>(),
            [0, 1, 5, 5, 7, 8, 8]
        );
        assert_eq!(
            (0..=8)
                .map(|b| byte_offset_to_utf16(text, b))
                .collect::<Vec<_>>(),
            [0, 1, 3, 3, 3, 3, 4, 4, 5]
        );
        assert_eq!(range_utf16_to_bytes(text, 2..2), 5..5);
        assert_eq!(
            range_utf16_to_bytes(text, Range { start: 4, end: 1 }),
            Range { start: 7, end: 1 }
        );
        assert_eq!(range_bytes_to_utf16(text, 1..usize::MAX), 1..5);
        assert_eq!(range_utf16_to_bytes("abc", usize::MAX..usize::MAX), 3..3);
    }
}
