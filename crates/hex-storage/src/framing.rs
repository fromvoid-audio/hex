//! Bounded JSON document framing, zero-allocation header inspection, and parse accounting.

use crate::{MAX_PROJECT_DOCUMENT_BYTES, StorageError};
use hex_project::Project;
use std::io;

pub(crate) struct DecodedDocument {
    pub(crate) project: Project,
    pub(crate) version: u32,
    pub(crate) capabilities: Option<Vec<String>>,
}

#[cfg(test)]
thread_local! {
    static JSON_PARSE_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
pub(crate) fn record_json_parse() {
    #[cfg(test)]
    JSON_PARSE_COUNT.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
pub(crate) fn reset_json_parse_count() {
    JSON_PARSE_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn json_parse_count() -> usize {
    JSON_PARSE_COUNT.with(std::cell::Cell::get)
}

/// Zero-allocation prefix scanner that extracts top-level `"format"` and `"version"`
/// scalar fields from the beginning of a JSON project document without parsing the
/// entire JSON tree. Returns `None` if fields are out of order, escaped, or preceded
/// by another key so callers cleanly fall back to full `serde_json` deserialization.
pub(crate) fn inspect_document_header(bytes: &[u8]) -> Option<(&str, u32)> {
    fn skip_ws(bytes: &[u8], mut pos: usize) -> usize {
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
            pos += 1;
        }
        pos
    }
    fn read_simple_str(bytes: &[u8], mut pos: usize) -> Option<(&str, usize)> {
        if *bytes.get(pos)? != b'"' {
            return None;
        }
        pos += 1;
        let start = pos;
        while pos < bytes.len() {
            let b = bytes[pos];
            if b == b'"' {
                let s = std::str::from_utf8(&bytes[start..pos]).ok()?;
                return Some((s, pos + 1));
            }
            if b == b'\\' || b < 0x20 {
                return None;
            }
            pos += 1;
        }
        None
    }
    fn read_u32(bytes: &[u8], mut pos: usize) -> Option<(u32, usize)> {
        let start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == start {
            return None;
        }
        // Reject leading zero followed by digits or fractional/exponent parts.
        if pos - start > 1 && bytes[start] == b'0' {
            return None;
        }
        if matches!(bytes.get(pos), Some(b'.' | b'e' | b'E')) {
            return None;
        }
        let s = std::str::from_utf8(&bytes[start..pos]).ok()?;
        let val = s.parse::<u32>().ok()?;
        Some((val, pos))
    }

    let mut pos = skip_ws(bytes, 0);
    if *bytes.get(pos)? != b'{' {
        return None;
    }
    pos += 1;

    let mut format: Option<&str> = None;
    let mut version: Option<u32> = None;
    for _ in 0..2 {
        pos = skip_ws(bytes, pos);
        let (key, next) = read_simple_str(bytes, pos)?;
        pos = skip_ws(bytes, next);
        if *bytes.get(pos)? != b':' {
            return None;
        }
        pos = skip_ws(bytes, pos + 1);
        match key {
            "format" if format.is_none() => {
                let (val, after) = read_simple_str(bytes, pos)?;
                format = Some(val);
                pos = after;
            }
            "version" if version.is_none() => {
                let (val, after) = read_u32(bytes, pos)?;
                version = Some(val);
                pos = after;
            }
            _ => return None,
        }
        pos = skip_ws(bytes, pos);
        if let (Some(fmt), Some(ver)) = (format, version) {
            if matches!(bytes.get(pos), Some(b',' | b'}')) {
                return Some((fmt, ver));
            }
            return None;
        }
        if *bytes.get(pos)? != b',' {
            return None;
        }
        pos += 1;
    }
    None
}

pub(crate) fn encode_document(document: &impl serde::Serialize) -> Result<Vec<u8>, StorageError> {
    encode_document_with_capacity(document, 0)
}

pub(crate) fn encode_document_with_capacity(
    document: &impl serde::Serialize,
    initial_capacity: usize,
) -> Result<Vec<u8>, StorageError> {
    encode_bounded::<MAX_PROJECT_DOCUMENT_BYTES>(document, initial_capacity)
}

fn encode_bounded<const LIMIT: usize>(
    document: &impl serde::Serialize,
    initial_capacity: usize,
) -> Result<Vec<u8>, StorageError> {
    struct Output<const LIMIT: usize>(Vec<u8>);
    impl<const LIMIT: usize> io::Write for Output<LIMIT> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let len = self.0.len();
            if bytes.len() > LIMIT - len {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            let needed = len + bytes.len();
            if needed > self.0.capacity() {
                // Preserve geometric growth without overshooting the ceiling.
                let capacity = self
                    .0
                    .capacity()
                    .saturating_mul(2)
                    .max(8)
                    .max(needed)
                    .min(LIMIT);
                self.0
                    .try_reserve_exact(capacity - len)
                    .map_err(io::Error::other)?;
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(initial_capacity.min(LIMIT))
        .map_err(io::Error::other)?;
    let mut output = Output::<LIMIT>(buffer);
    if let Err(error) = serde_json::to_writer(&mut output, document) {
        if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) {
            return Err(StorageError::Invalid(
                "project exceeds the 512 mib document limit; remove unused clips or assets",
            ));
        }
        return Err(error.into());
    }
    Ok(output.0)
}

#[test]
fn document_ceiling_stops_serialization_at_the_first_oversized_write() {
    let value = "a".repeat(29);
    let bytes = encode_bounded::<31>(&value, 17).unwrap();
    assert_eq!(bytes, serde_json::to_vec(&value).unwrap());
    assert_eq!(bytes.len(), 31);
    assert!(matches!(
        encode_bounded::<30>(&value, 64),
        Err(StorageError::Invalid(_))
    ));
    struct Unvisited;
    impl serde::Serialize for Unvisited {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            panic!("the writer should have stopped before visiting this field")
        }
    }
    assert!(matches!(
        encode_bounded::<16>(&(value, Unvisited), 0),
        Err(StorageError::Invalid(_))
    ));
}
