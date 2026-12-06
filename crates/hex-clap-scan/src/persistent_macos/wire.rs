//! Binary length-delimited wire encoding/decoding (`HCLPPQ01`/`HCLPPR01`) and
//! pre-dispatch request/GUI validation for persistent CLAP sessions.

use super::*;
use std::num::NonZeroU64;

/// Wire writer for `HCLPPQ01` payloads.
pub(super) struct WireWriter {
    buf: Vec<u8>,
}

impl WireWriter {
    pub(super) fn new(instance_gen: u64, op_gen: u64, opcode: u8) -> Self {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(&instance_gen.to_le_bytes());
        buf.extend_from_slice(&op_gen.to_le_bytes());
        buf.push(opcode);
        Self { buf }
    }

    pub(super) fn push_u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    pub(super) fn push_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub(super) fn push_i16(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub(super) fn push_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub(super) fn push_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub(super) fn push_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub(super) fn push_f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    pub(super) fn push_f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    pub(super) fn push_blob(&mut self, bytes: &[u8]) -> Result<(), PersistentError> {
        let len = u32::try_from(bytes.len())
            .map_err(|_| PersistentError::Validation("blob length overflow".into()))?;
        self.push_u32(len);
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    pub(super) fn into_framed(self) -> Result<Vec<u8>, PersistentError> {
        if self.buf.len() > MAX_FRAME_PAYLOAD {
            return Err(PersistentError::Validation(
                "request frame exceeds payload ceiling".into(),
            ));
        }
        let len = u32::try_from(self.buf.len())
            .map_err(|_| PersistentError::Validation("request frame length overflow".into()))?;
        let mut frame = Vec::with_capacity(12 + self.buf.len());
        frame.extend_from_slice(REQ_MAGIC);
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(&self.buf);
        Ok(frame)
    }
}

pub(super) struct WireReader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> WireReader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], PersistentError> {
        let end = self
            .at
            .checked_add(n)
            .ok_or_else(|| PersistentError::Protocol("wire offset overflow".into()))?;
        let slice = self
            .bytes
            .get(self.at..end)
            .ok_or_else(|| PersistentError::Protocol("truncated response frame".into()))?;
        self.at = end;
        Ok(slice)
    }

    pub(super) fn u8(&mut self) -> Result<u8, PersistentError> {
        let b = self.take(1)?;
        Ok(b[0])
    }

    pub(super) fn u16(&mut self) -> Result<u16, PersistentError> {
        let b: [u8; 2] = self
            .take(2)?
            .try_into()
            .map_err(|_| PersistentError::Protocol("u16 width".into()))?;
        Ok(u16::from_le_bytes(b))
    }

    pub(super) fn u32(&mut self) -> Result<u32, PersistentError> {
        let b: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| PersistentError::Protocol("u32 width".into()))?;
        Ok(u32::from_le_bytes(b))
    }

    pub(super) fn u64(&mut self) -> Result<u64, PersistentError> {
        let b: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| PersistentError::Protocol("u64 width".into()))?;
        Ok(u64::from_le_bytes(b))
    }

    pub(super) fn f32(&mut self) -> Result<f32, PersistentError> {
        Ok(f32::from_bits(self.u32()?))
    }

    pub(super) fn f64(&mut self) -> Result<f64, PersistentError> {
        Ok(f64::from_bits(self.u64()?))
    }

    pub(super) fn blob(&mut self, limit: usize) -> Result<Vec<u8>, PersistentError> {
        let len = self.u32()? as usize;
        if len > limit {
            return Err(PersistentError::Protocol(
                "response blob exceeds cap".into(),
            ));
        }
        Ok(self.take(len)?.to_vec())
    }

    pub(super) fn text(&mut self, limit: usize) -> Result<String, PersistentError> {
        let bytes = self.blob(limit)?;
        let s = String::from_utf8(bytes)
            .map_err(|_| PersistentError::Protocol("invalid UTF-8 in response".into()))?;
        if s.contains('\0') {
            return Err(PersistentError::Protocol(
                "embedded NUL in response string".into(),
            ));
        }
        Ok(s)
    }

    pub(super) fn string_list(
        &mut self,
        max_items: usize,
        max_len: usize,
    ) -> Result<Vec<String>, PersistentError> {
        let count = self.u32()? as usize;
        if count > max_items {
            return Err(PersistentError::Protocol(
                "response list exceeds cap".into(),
            ));
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.text(max_len)?);
        }
        Ok(out)
    }

    pub(super) fn finish(self) -> Result<(), PersistentError> {
        if self.at != self.bytes.len() {
            return Err(PersistentError::Protocol("trailing response bytes".into()));
        }
        Ok(())
    }
}

/// Decoded response header + validated body cursor.
pub(super) enum ParsedResponse<'a> {
    Ok(WireReader<'a>),
    Err {
        code: HelperErrorCode,
        faulted: bool,
        message: String,
        lifecycle: Vec<String>,
    },
}

pub(super) fn parse_response_payload<'a>(
    payload: &'a [u8],
    expected_instance_gen: u64,
    expected_op_gen: u64,
    expected_opcode: u8,
) -> Result<ParsedResponse<'a>, PersistentError> {
    let mut r = WireReader::new(payload);
    let inst = r.u64()?;
    let op = r.u64()?;
    let code = r.u8()?;
    let ok = r.u8()?;
    if inst != expected_instance_gen || op != expected_op_gen || code != expected_opcode {
        return Err(PersistentError::StaleGeneration {
            expected: expected_instance_gen,
            actual: inst,
        });
    }
    if ok == 0 {
        let err_code = HelperErrorCode::from_u16(r.u16()?);
        let faulted = r.u8()? != 0;
        let message = r.text(512)?;
        let lifecycle = r.string_list(256, 512)?;
        r.finish()?;
        return Ok(ParsedResponse::Err {
            code: err_code,
            faulted,
            message,
            lifecycle,
        });
    }
    if ok != 1 {
        return Err(PersistentError::Protocol("invalid response ok byte".into()));
    }
    Ok(ParsedResponse::Ok(r))
}

pub(super) fn validate_process_request(
    req: &ProcessBlockRequest<'_>,
) -> Result<u32, PersistentError> {
    if req.left.len() != req.right.len() {
        return Err(PersistentError::Validation(
            "left and right channel lengths must match".into(),
        ));
    }
    let frames = u32::try_from(req.left.len())
        .map_err(|_| PersistentError::Validation("frame count overflow".into()))?;
    if frames == 0 || frames > MAX_BLOCK_FRAMES {
        return Err(PersistentError::Validation(format!(
            "block frames {frames} outside 1..={MAX_BLOCK_FRAMES}"
        )));
    }
    if req.events.len() > MAX_BLOCK_EVENTS {
        return Err(PersistentError::Validation(format!(
            "event count {} exceeds {MAX_BLOCK_EVENTS}",
            req.events.len()
        )));
    }
    if req.is_drain && !req.events.is_empty() {
        return Err(PersistentError::Validation(
            "drain block must not contain events".into(),
        ));
    }
    let mut prev_offset = 0u32;
    for (idx, ev) in req.events.iter().enumerate() {
        let offset = ev.offset();
        if offset >= frames || (idx > 0 && offset < prev_offset) {
            return Err(PersistentError::Validation(
                "event offset out of bounds or non-monotonic".into(),
            ));
        }
        prev_offset = offset;
        match *ev {
            PersistentEvent::ParamValue { value, .. } => {
                if !value.is_finite() {
                    return Err(PersistentError::Validation(
                        "non-finite parameter value".into(),
                    ));
                }
            }
            PersistentEvent::Midi { port_index, .. } => {
                if port_index != 0 {
                    return Err(PersistentError::Validation(
                        "MIDI event port index out of range".into(),
                    ));
                }
            }
            PersistentEvent::NoteOn {
                port_index,
                channel,
                key,
                velocity,
                ..
            }
            | PersistentEvent::NoteOff {
                port_index,
                channel,
                key,
                velocity,
                ..
            } => {
                if port_index != 0
                    || !(0..=15).contains(&channel)
                    || !(0..=127).contains(&key)
                    || !velocity.is_finite()
                    || !(0.0..=1.0).contains(&velocity)
                {
                    return Err(PersistentError::Validation(
                        "CLAP note event fields out of range".into(),
                    ));
                }
            }
        }
    }
    for &sample in req.left.iter().chain(req.right.iter()) {
        if !sample.is_finite() {
            return Err(PersistentError::Validation("non-finite input PCM".into()));
        }
        if req.is_drain && sample != 0.0 {
            return Err(PersistentError::Validation(
                "drain input PCM must be strictly zero".into(),
            ));
        }
    }
    Ok(frames)
}

pub(super) fn validate_gui_query_api(api: &str) -> Result<(), PersistentError> {
    if api.is_empty() || api.len() > 32 || api.contains('\0') {
        return Err(PersistentError::Validation(
            "invalid CLAP GUI API identifier".into(),
        ));
    }
    Ok(())
}

pub(super) fn validate_gui_create_target(
    api: &str,
    is_floating: bool,
) -> Result<(), PersistentError> {
    validate_gui_query_api(api)?;
    if api != CLAP_GUI_API_COCOA {
        return Err(PersistentError::Validation(format!(
            "unsupported CLAP GUI API `{api}`; only `{CLAP_GUI_API_COCOA}` is supported"
        )));
    }
    if is_floating {
        return Err(PersistentError::Validation(
            "floating CLAP GUI windows are unsupported".into(),
        ));
    }
    Ok(())
}

pub(super) fn validate_gui_scale(scale: f64) -> Result<(), PersistentError> {
    if !scale.is_finite() || !(CLAP_GUI_MIN_SCALE..=CLAP_GUI_MAX_SCALE).contains(&scale) {
        return Err(PersistentError::Validation(format!(
            "CLAP GUI scale must be finite and within {CLAP_GUI_MIN_SCALE}..={CLAP_GUI_MAX_SCALE}"
        )));
    }
    Ok(())
}

pub(super) fn validate_gui_dimensions(width: u32, height: u32) -> Result<(), PersistentError> {
    if !(CLAP_GUI_MIN_DIMENSION..=CLAP_GUI_MAX_DIMENSION).contains(&width)
        || !(CLAP_GUI_MIN_DIMENSION..=CLAP_GUI_MAX_DIMENSION).contains(&height)
    {
        return Err(PersistentError::Validation(format!(
            "CLAP GUI dimensions {width}x{height} outside {CLAP_GUI_MIN_DIMENSION}..={CLAP_GUI_MAX_DIMENSION}"
        )));
    }
    Ok(())
}

pub(super) fn decode_gui_host_events(
    r: &mut WireReader<'_>,
    expected_gui_gen: Option<NonZeroU64>,
) -> Result<Vec<PersistentGuiHostEvent>, PersistentError> {
    let count = r.u32()? as usize;
    if count > MAX_GUI_HOST_EVENTS {
        return Err(PersistentError::Protocol(
            "GUI host event count exceeds ceiling".into(),
        ));
    }
    if expected_gui_gen.is_none() && count > 0 {
        return Err(PersistentError::StaleGeneration {
            expected: 0,
            actual: 1,
        });
    }
    let mut events = Vec::with_capacity(count);
    for _ in 0..count {
        let kind = r.u8()?;
        let raw_gen = r.u64()?;
        let width = r.u32()?;
        let height = r.u32()?;
        let was_destroyed = r.u8()? != 0;
        let expected = expected_gui_gen.map(NonZeroU64::get).unwrap_or(0);
        let Some(gui_gen) = NonZeroU64::new(raw_gen) else {
            return Err(PersistentError::StaleGeneration {
                expected,
                actual: 0,
            });
        };
        if raw_gen != expected {
            return Err(PersistentError::StaleGeneration {
                expected,
                actual: raw_gen,
            });
        }
        let ev = match kind {
            GUI_EV_REQUEST_RESIZE => {
                validate_gui_dimensions(width, height).map_err(|_| {
                    PersistentError::Protocol("helper emitted invalid GUI resize dimensions".into())
                })?;
                PersistentGuiHostEvent::RequestResize {
                    gui_gen,
                    width,
                    height,
                }
            }
            GUI_EV_REQUEST_SHOW => PersistentGuiHostEvent::RequestShow { gui_gen },
            GUI_EV_REQUEST_HIDE => PersistentGuiHostEvent::RequestHide { gui_gen },
            GUI_EV_CLOSED => PersistentGuiHostEvent::Closed {
                gui_gen,
                was_destroyed,
            },
            GUI_EV_RESIZE_HINTS_CHANGED => PersistentGuiHostEvent::ResizeHintsChanged { gui_gen },
            _ => {
                return Err(PersistentError::Protocol(
                    "unknown GUI host event kind".into(),
                ));
            }
        };
        events.push(ev);
    }
    Ok(events)
}
