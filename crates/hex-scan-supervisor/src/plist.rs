//! Bounded XML and binary (`bplist00`) macOS `Info.plist` string extraction.
//!
//! Extracts only `CFBundleIdentifier` and `CFBundleExecutable` from the
//! top-level dictionary with strict nesting, object-count, and string-length
//! bounds. Never executes code or follows external entities.

const MAX_PLIST_STRING_BYTES: usize = 256;
const MAX_BPLIST_OBJECTS: u64 = 65_536;
const MAX_BPLIST_DICT_ENTRIES: usize = 16_384;

fn valid_plist_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PLIST_STRING_BYTES || trimmed.contains('\0') {
        return None;
    }
    Some(trimmed.to_string())
}

fn unescape_xml_entities(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        let semi = after_amp.find(';')?;
        let entity = &after_amp[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            num if num.starts_with('#') => {
                let code =
                    if let Some(hex) = num.strip_prefix("#x").or_else(|| num.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok()?
                    } else {
                        num[1..].parse::<u32>().ok()?
                    };
                if code == 0 {
                    return None;
                }
                out.push(char::from_u32(code)?);
            }
            _ => return None,
        }
        rest = &after_amp[semi + 1..];
    }
    out.push_str(rest);
    Some(out)
}

#[derive(Debug)]
enum XmlToken<'a> {
    Open(&'a str),
    Close(&'a str),
    SelfClosing(&'a str),
    Text,
}

struct XmlCursor<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> XmlCursor<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn remaining(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn skip_ws_and_markup(&mut self) -> Option<()> {
        loop {
            let rem = self.remaining();
            let trimmed_len = rem.len() - rem.trim_start().len();
            self.pos += trimmed_len;
            let rem = self.remaining();
            if rem.starts_with("<!--") {
                let end = rem.find("-->")?;
                self.pos += end + 3;
            } else if rem.starts_with("<?") {
                let end = rem.find("?>")?;
                self.pos += end + 2;
            } else if rem.starts_with("<!") {
                let end = rem.find('>')?;
                self.pos += end + 1;
            } else {
                return Some(());
            }
        }
    }

    fn next_token(&mut self) -> Option<XmlToken<'a>> {
        self.skip_ws_and_markup()?;
        let rem = self.remaining();
        if rem.is_empty() {
            return None;
        }
        if rem.starts_with('<') {
            let close = rem.find('>')?;
            let inside = rem[1..close].trim();
            self.pos += close + 1;
            if let Some(name) = inside.strip_prefix('/') {
                return Some(XmlToken::Close(name.trim()));
            }
            if let Some(body) = inside.strip_suffix('/') {
                let name = body.split_whitespace().next()?;
                return Some(XmlToken::SelfClosing(name));
            }
            let name = inside.split_whitespace().next()?;
            Some(XmlToken::Open(name))
        } else {
            let end = rem.find('<').unwrap_or(rem.len());
            self.pos += end;
            Some(XmlToken::Text)
        }
    }

    fn read_simple_text(&mut self, tag: &str) -> Option<String> {
        let mut raw = String::new();
        loop {
            let rem = self.remaining();
            if rem.starts_with("<!--") {
                let end = rem.find("-->")?;
                self.pos += end + 3;
                continue;
            }
            if rem.starts_with('<') {
                let close = rem.find('>')?;
                let inside = rem[1..close].trim();
                self.pos += close + 1;
                if inside.strip_prefix('/').map(str::trim) == Some(tag) {
                    return unescape_xml_entities(&raw);
                }
                return None;
            }
            let next_lt = rem.find('<')?;
            raw.push_str(&rem[..next_lt]);
            self.pos += next_lt;
        }
    }

    fn skip_element(&mut self, open_tag: &str) -> Option<()> {
        let mut stack = vec![open_tag];
        while let Some(tok) = self.next_token() {
            match tok {
                XmlToken::Open(name) => {
                    if stack.len() >= 64 {
                        return None;
                    }
                    stack.push(name);
                }
                XmlToken::Close(name) => {
                    if stack.pop() != Some(name) {
                        return None;
                    }
                    if stack.is_empty() {
                        return Some(());
                    }
                }
                XmlToken::SelfClosing(_) | XmlToken::Text => {}
            }
        }
        None
    }
}

/// Extract `CFBundleIdentifier` and `CFBundleExecutable` from the top-level
/// `<dict>` of an XML macOS `Info.plist`, respecting strict key/value pairing
/// and XML entities.
pub fn parse_xml_plist_bundle_strings(plist: &str) -> (Option<String>, Option<String>) {
    let mut cursor = XmlCursor::new(plist);
    let mut in_plist = false;
    loop {
        match cursor.next_token() {
            Some(XmlToken::Open("plist")) => in_plist = true,
            Some(XmlToken::Open("dict")) if in_plist => break,
            Some(XmlToken::SelfClosing("dict")) if in_plist => return (None, None),
            Some(_) => {}
            None => return (None, None),
        }
    }

    let mut bundle_id = None;
    let mut exec_name = None;
    loop {
        match cursor.next_token() {
            Some(XmlToken::Close("dict")) | None => break,
            Some(XmlToken::Open("key")) => {
                let Some(key) = cursor.read_simple_text("key") else {
                    break;
                };
                let value = match cursor.next_token() {
                    Some(XmlToken::Open("string")) => cursor
                        .read_simple_text("string")
                        .and_then(|s| valid_plist_string(&s)),
                    Some(XmlToken::SelfClosing(_)) => None,
                    Some(XmlToken::Open(other)) => {
                        if cursor.skip_element(other).is_none() {
                            break;
                        }
                        None
                    }
                    _ => break,
                };
                if key == "CFBundleIdentifier" && bundle_id.is_none() {
                    bundle_id = value;
                } else if key == "CFBundleExecutable" && exec_name.is_none() {
                    exec_name = value;
                }
            }
            Some(XmlToken::SelfClosing("key")) => match cursor.next_token() {
                Some(XmlToken::SelfClosing(_)) => {}
                Some(XmlToken::Open(other)) => {
                    if cursor.skip_element(other).is_none() {
                        break;
                    }
                }
                _ => break,
            },
            _ => break,
        }
    }
    (bundle_id, exec_name)
}

fn read_be_uint(bytes: &[u8]) -> Option<u64> {
    match bytes.len() {
        1 => Some(u64::from(bytes[0])),
        2 => Some(u64::from(u16::from_be_bytes(bytes.try_into().ok()?))),
        4 => Some(u64::from(u32::from_be_bytes(bytes.try_into().ok()?))),
        8 => Some(u64::from_be_bytes(bytes.try_into().ok()?)),
        _ => None,
    }
}

fn read_bplist_count(bytes: &[u8], pos: usize, low_nibble: u8) -> Option<(usize, usize)> {
    if low_nibble < 0x0f {
        return Some((usize::from(low_nibble), pos));
    }
    let int_marker = *bytes.get(pos)?;
    if (int_marker & 0xf0) != 0x10 {
        return None;
    }
    let width_pow = int_marker & 0x0f;
    if width_pow > 3 {
        return None;
    }
    let width = 1_usize << width_pow;
    let start = pos.checked_add(1)?;
    let end = start.checked_add(width)?;
    let count = read_be_uint(bytes.get(start..end)?)?;
    usize::try_from(count).ok().map(|n| (n, end))
}

fn decode_bplist_string(bytes: &[u8], offset: usize, limit: usize) -> Option<String> {
    if offset < 8 || offset >= limit {
        return None;
    }
    let marker = *bytes.get(offset)?;
    let kind = marker & 0xf0;
    let low = marker & 0x0f;
    match kind {
        0x50 => {
            let (len, start) = read_bplist_count(bytes, offset.checked_add(1)?, low)?;
            let end = start.checked_add(len)?;
            if end > limit {
                return None;
            }
            let text = std::str::from_utf8(bytes.get(start..end)?).ok()?;
            Some(text.to_string())
        }
        0x60 => {
            let (units, start) = read_bplist_count(bytes, offset.checked_add(1)?, low)?;
            let byte_len = units.checked_mul(2)?;
            let end = start.checked_add(byte_len)?;
            if end > limit {
                return None;
            }
            let slice = bytes.get(start..end)?;
            let mut code_units = Vec::with_capacity(units);
            for chunk in slice.chunks_exact(2) {
                code_units.push(u16::from_be_bytes([chunk[0], chunk[1]]));
            }
            String::from_utf16(&code_units).ok()
        }
        _ => None,
    }
}

/// Extract `CFBundleIdentifier` and `CFBundleExecutable` from the top-level
/// dictionary of a macOS binary plist (`bplist00`).
pub fn parse_bplist_bundle_strings(bytes: &[u8]) -> (Option<String>, Option<String>) {
    if bytes.len() < 40 || !bytes.starts_with(b"bplist00") {
        return (None, None);
    }
    let trailer_start = bytes.len() - 32;
    let trailer = &bytes[trailer_start..];
    let offset_int_size = usize::from(trailer[6]);
    let object_ref_size = usize::from(trailer[7]);
    if !matches!(offset_int_size, 1 | 2 | 4 | 8) || !matches!(object_ref_size, 1 | 2 | 4 | 8) {
        return (None, None);
    }
    let Ok(num_objects) = trailer[8..16].try_into().map(u64::from_be_bytes) else {
        return (None, None);
    };
    let Ok(top_object) = trailer[16..24].try_into().map(u64::from_be_bytes) else {
        return (None, None);
    };
    let Ok(offset_table_offset) = trailer[24..32].try_into().map(u64::from_be_bytes) else {
        return (None, None);
    };
    if num_objects == 0 || num_objects > MAX_BPLIST_OBJECTS || top_object >= num_objects {
        return (None, None);
    }
    let Ok(offset_table_start) = usize::try_from(offset_table_offset) else {
        return (None, None);
    };
    let Some(offset_table_bytes) = usize::try_from(num_objects)
        .ok()
        .and_then(|n| n.checked_mul(offset_int_size))
    else {
        return (None, None);
    };
    let Some(offset_table_end) = offset_table_start.checked_add(offset_table_bytes) else {
        return (None, None);
    };
    if offset_table_start < 8 || offset_table_end > trailer_start {
        return (None, None);
    }

    let object_offset = |obj_index: u64| -> Option<usize> {
        if obj_index >= num_objects {
            return None;
        }
        let idx = usize::try_from(obj_index).ok()?;
        let at = offset_table_start.checked_add(idx.checked_mul(offset_int_size)?)?;
        let end = at.checked_add(offset_int_size)?;
        let raw = read_be_uint(bytes.get(at..end)?)?;
        let off = usize::try_from(raw).ok()?;
        (off >= 8 && off < offset_table_start).then_some(off)
    };

    let Some(root_off) = object_offset(top_object) else {
        return (None, None);
    };
    let Some(&root_marker) = bytes.get(root_off) else {
        return (None, None);
    };
    if (root_marker & 0xf0) != 0xd0 {
        return (None, None);
    }
    let Some((count, refs_start)) =
        read_bplist_count(bytes, root_off.saturating_add(1), root_marker & 0x0f)
    else {
        return (None, None);
    };
    if count > MAX_BPLIST_DICT_ENTRIES {
        return (None, None);
    }
    let Some(half_bytes) = count.checked_mul(object_ref_size) else {
        return (None, None);
    };
    let Some(total_ref_bytes) = half_bytes.checked_mul(2) else {
        return (None, None);
    };
    let Some(refs_end) = refs_start.checked_add(total_ref_bytes) else {
        return (None, None);
    };
    if refs_end > offset_table_start {
        return (None, None);
    }

    let mut bundle_id = None;
    let mut exec_name = None;
    for i in 0..count {
        let key_ref_at = refs_start + i * object_ref_size;
        let val_ref_at = refs_start + half_bytes + i * object_ref_size;
        let Some(key_idx) = read_be_uint(&bytes[key_ref_at..key_ref_at + object_ref_size]) else {
            return (bundle_id, exec_name);
        };
        let Some(val_idx) = read_be_uint(&bytes[val_ref_at..val_ref_at + object_ref_size]) else {
            return (bundle_id, exec_name);
        };
        let Some(key_off) = object_offset(key_idx) else {
            continue;
        };
        let Some(key) = decode_bplist_string(bytes, key_off, offset_table_start) else {
            continue;
        };
        if key == "CFBundleIdentifier" && bundle_id.is_none() {
            if let Some(val_off) = object_offset(val_idx) {
                bundle_id = decode_bplist_string(bytes, val_off, offset_table_start)
                    .and_then(|s| valid_plist_string(&s));
            }
        } else if key == "CFBundleExecutable"
            && exec_name.is_none()
            && let Some(val_off) = object_offset(val_idx)
        {
            exec_name = decode_bplist_string(bytes, val_off, offset_table_start)
                .and_then(|s| valid_plist_string(&s));
        }
    }
    (bundle_id, exec_name)
}

/// Extract `(CFBundleIdentifier, CFBundleExecutable)` from either XML or binary
/// (`bplist00`) macOS `Info.plist` bytes.
pub fn parse_info_plist_bundle_strings(bytes: &[u8]) -> (Option<String>, Option<String>) {
    if bytes.starts_with(b"bplist00") {
        parse_bplist_bundle_strings(bytes)
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        parse_xml_plist_bundle_strings(text)
    } else {
        (None, None)
    }
}
