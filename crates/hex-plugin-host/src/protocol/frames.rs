//! Control/epoch/PCM wire framing helpers and bounded binary reader.
use super::*;

pub fn control(magic: [u8; 8], body: &[u8]) -> Result<Vec<u8>> {
    let mut out = control_prefix(magic, body.len())?;
    out.extend_from_slice(body);
    finish_control(out)
}

pub(crate) fn buffer(capacity: usize) -> Result<Vec<u8>> {
    if capacity > PACKET_LIMIT {
        return Err(Error::Protocol("protocol allocation exceeds frame bound"));
    }
    let mut out = Vec::new();
    out.try_reserve_exact(capacity)
        .map_err(|_| Error::Protocol("protocol allocation refused"))?;
    if out.capacity() != capacity {
        return Err(Error::Protocol("protocol allocation bound differs"));
    }
    Ok(out)
}

pub(super) fn control_prefix(magic: [u8; 8], body_len: usize) -> Result<Vec<u8>> {
    if body_len > control_limit(&magic) {
        return Err(Error::Protocol("control frame exceeds bound"));
    }
    let mut out = buffer(12 + body_len)?;
    out.extend(magic);
    out.extend((body_len as u32).to_le_bytes());
    Ok(out)
}
pub(super) fn finish_control(out: Vec<u8>) -> Result<Vec<u8>> {
    let size = out
        .get(8..12)
        .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
        .map(u32::from_le_bytes)
        .and_then(|size| usize::try_from(size).ok())
        .and_then(|size| size.checked_add(12));
    if size != Some(out.len()) || out.capacity() != out.len() {
        return Err(Error::Protocol("control construction extent differs"));
    }
    Ok(out)
}
pub fn stop(binding: Binding, sequence: u64, frames: u64) -> [u8; 64] {
    let mut out = [0; 64];
    out[..4].copy_from_slice(b"HXVE");
    out[4..6].copy_from_slice(&1_u16.to_le_bytes());
    for (n, value) in [
        binding.root,
        binding.instance,
        binding.graph,
        binding.epoch,
        sequence,
        frames,
    ]
    .iter()
    .enumerate()
    {
        out[16 + n * 8..24 + n * 8].copy_from_slice(&value.to_le_bytes());
    }
    out
}

/// Quiesce only after the exact acknowledged PCM prefix. This is not a final
/// retirement request, nor authority to reuse an old callback/ring owner.
pub fn quiesce(config: &Configuration, sequence: u64) -> Result<[u8; 64]> {
    config.validate()?;
    let frames = sequence
        .checked_mul(u64::from(config.quantum))
        .ok_or(Error::Protocol("instance position exhausted"))?;
    let mut out = stop(config.binding, sequence, frames);
    out[..4].copy_from_slice(b"HXVQ");
    Ok(out)
}

/// Stopped restoration discards the old graph's held input notes. The helper
/// releases its accepted notes without extending the acknowledged PCM prefix.
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
pub(crate) fn quiesce_for_stopped_restore(
    config: &Configuration,
    sequence: u64,
) -> Result<[u8; 64]> {
    let mut out = quiesce(config, sequence)?;
    out[4..6].copy_from_slice(&2_u16.to_le_bytes());
    Ok(out)
}

/// Explicit stopped component reactivation, distinct from ordinary quiescence.
pub fn reactivate(config: &Configuration, sequence: u64, operation: u64) -> Result<[u8; 72]> {
    if operation == 0 {
        return Err(Error::Protocol("reactivation operation must be nonzero"));
    }
    let mut out = [0; 72];
    out[..64].copy_from_slice(&quiesce(config, sequence)?);
    out[..4].copy_from_slice(b"HXVA");
    out[64..].copy_from_slice(&operation.to_le_bytes());
    Ok(out)
}

/// Quiescent state restoration for a stopped scratch instance. Validates the
/// asset-free state envelope against `config.identity` before framing.
pub fn restore_state_request(
    config: &Configuration,
    sequence: u64,
    operation: u64,
    state: &NativeDeviceState,
) -> Result<Vec<u8>> {
    if operation == 0 {
        return Err(Error::Protocol("restore operation must be nonzero"));
    }
    state
        .require_asset_free_processing()
        .map_err(|_| Error::Protocol("restore state must be asset free"))?;
    hex_plugin_state::available(state, Some(config.identity)).map_err(Error::State)?;
    let payload = state.payload();
    if payload.len() < 96 || payload.len() > hex_plugin_state::MAX_ENVELOPE_BYTES {
        return Err(Error::Protocol("restore state extent refused"));
    }
    let mut header = quiesce(config, sequence)?;
    header[..4].copy_from_slice(b"HXVW");
    let mut out = buffer(76 + payload.len())?;
    out.extend_from_slice(&header);
    out.extend_from_slice(&operation.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

pub fn validate_resume(previous: Binding, next: Binding) -> Result<()> {
    if [
        previous.root,
        previous.instance,
        previous.graph,
        previous.epoch,
    ]
    .contains(&0)
        || next.root != previous.root
        || next.instance != previous.instance
        || next.graph < previous.graph
        || next.epoch <= previous.epoch
    {
        return Err(Error::Protocol(
            "resume requires the same source owner and a newer epoch",
        ));
    }
    Ok(())
}

/// Resume keeps the original source/rate/buses/quantum. Only the two requested
/// binding words differ; the header still names the acknowledged old binding.
pub fn resume_request(
    config: &Configuration,
    next: Binding,
    plan: impl Into<PresentationPlan>,
) -> Result<Vec<u8>> {
    let plan = plan.into();
    let presentation = plan.wire_values();
    config.validate()?;
    validate_resume(config.binding, next)?;
    let mut header = stop(config.binding, next.graph, next.epoch);
    header[..4].copy_from_slice(b"HXVR");
    header[10] = plan.flag();
    let mut out = buffer(64 + usize::from(presentation.is_some()) * 8)?;
    out.extend(header);
    if let Some(value) = presentation {
        out.extend(value.input_frames.to_le_bytes());
        out.extend(value.output_frames.to_le_bytes());
    }
    Ok(out)
}

fn epoch_facts<'a>(
    body: &'a [u8],
    config: &Configuration,
    sequence: u64,
) -> Result<(Facts, Reader<'a>)> {
    // Current fixed facts plus the exact optional original startup envelope.
    config.validate()?;
    let size = 146_usize
        .checked_add(
            config
                .restore
                .as_ref()
                .map_or(0, |state| state.payload().len()),
        )
        .ok_or(Error::Protocol("epoch facts extent overflow"))?;
    let facts = Facts::decode(
        body.get(..size)
            .ok_or(Error::Protocol("truncated epoch facts"))?,
        config,
    )?;
    let mut rest = Reader::new(
        body.get(size..)
            .ok_or(Error::Protocol("truncated epoch facts"))?,
    );
    let frames = sequence
        .checked_mul(u64::from(config.quantum))
        .ok_or(Error::Protocol("instance position exhausted"))?;
    if u64::from_le_bytes(rest.array()?) != sequence || u64::from_le_bytes(rest.array()?) != frames
    {
        return Err(Error::Protocol(
            "quiescent PCM prefix differs from actual completion",
        ));
    }
    Ok((facts, rest))
}

pub fn quiescent_facts(body: &[u8], config: &Configuration, sequence: u64) -> Result<Facts> {
    let (facts, rest) = epoch_facts(body, config, sequence)?;
    rest.end()?;
    Ok(facts)
}

pub fn reactivated_facts(
    body: &[u8],
    config: &Configuration,
    sequence: u64,
    operation: u64,
) -> Result<Facts> {
    let (facts, mut rest) = epoch_facts(body, config, sequence)?;
    if operation == 0 || u64::from_le_bytes(rest.array()?) != operation {
        return Err(Error::Protocol("reactivation operation differs"));
    }
    rest.end()?;
    Ok(facts)
}

/// Decode a quiescent `HXVIWR01` restore acknowledgement. `config.restore` must
/// hold the exact requested `NativeDeviceState` so `Facts::decode` verifies the
/// echoed envelope bytes.
pub fn restored_facts(
    body: &[u8],
    config: &Configuration,
    sequence: u64,
    operation: u64,
) -> Result<Facts> {
    if config.restore.is_none() {
        return Err(Error::Protocol(
            "restore acknowledgement requires restored configuration",
        ));
    }
    let (facts, mut rest) = epoch_facts(body, config, sequence)?;
    if operation == 0 || u64::from_le_bytes(rest.array()?) != operation {
        return Err(Error::Protocol("restore operation differs"));
    }
    rest.end()?;
    Ok(facts)
}

pub fn resumed(
    body: &[u8],
    config: &Configuration,
    sequence: u64,
    expected: Facts,
    presentation: impl Into<PresentationPlan>,
) -> Result<Presentation> {
    let presentation = presentation.into();
    let (facts, mut rest) = epoch_facts(body, config, sequence)?;
    if facts != expected {
        return Err(Error::Protocol(
            "native facts changed before resumed acknowledgement",
        ));
    }
    let result = presentation_ack(&mut rest, presentation)?;
    rest.end()?;
    if result != presentation.expected(facts.presentation_available)? {
        return Err(Error::Protocol(
            "resumed presentation differs from actual plan",
        ));
    }
    Ok(result)
}
/// Decode a native PCM reply for the expected instance and sequence. Counted
/// v3 replies may carry up to the callback output limit of gate and polyphonic
/// pressure events with block-relative offsets and optional note identities.
pub fn pcm(bytes: &[u8], config: &Configuration, sequence: u64) -> Result<Block> {
    // An event-bearing reply uses the bounded native v3 layout. Older
    // event-free packets retain the copied decoder's original admission.
    if let Some(header) = bytes.first_chunk::<{ crate::transport::wire::HEADER_BYTES }>()
        && header[8..10] != [0; 2]
    {
        pcm_packet_extent(header)?;
    }
    read_pcm(Cursor::new(bytes), config, sequence)
}
pub(super) fn read_pcm(
    mut reader: impl std::io::Read,
    config: &Configuration,
    sequence: u64,
) -> Result<Block> {
    config.validate()?;
    let block = crate::transport::wire::read_native_reply(&mut reader)
        .map_err(Error::Io)?
        .ok_or(Error::Protocol("missing instance PCM reply"))?;
    if reader.read(&mut [0]).map_err(Error::Io)? != 0
        || block.binding != config.binding
        || block.sequence != sequence
        || block.frames != config.quantum
        || sequence.checked_mul(u64::from(config.quantum)) != Some(block.first_frame)
        || block
            .events
            .as_slice()
            .iter()
            .any(|event| match event.bytes[0] & 0xf0 {
                0x80 | 0x90 | 0xa0 => false,
                // VST3 legacy channel events never carry an SDK note ID.
                0xb0 | 0xc0 | 0xd0 | 0xe0 => event.note_id.is_some(),
                _ => true,
            })
        || (config.output_channels == 1
            && block.pcm[..usize::from(config.quantum)]
                .iter()
                .any(|v| v[1] != 0.0))
    {
        return Err(Error::Protocol(
            "instance PCM reply identity or extent mismatch",
        ));
    }
    Ok(block)
}
pub fn error(body: &[u8], binding: Binding) -> Result<u32> {
    let mut r = Reader::new(body);
    if u16::from_le_bytes(r.array()?) != 1 {
        return Err(Error::Protocol("error frame version"));
    }
    match r.byte()? {
        0 => {}
        1 => {
            if r.ids()? != binding {
                return Err(Error::Protocol("error frame identity"));
            }
        }
        _ => return Err(Error::Protocol("error frame presence")),
    }
    let code = u32::from_le_bytes(r.array()?);
    r.end()?;
    Ok(code)
}
pub fn stamp(out: &mut Vec<u8>, binding: Binding) {
    out.extend(1_u16.to_le_bytes());
    for n in [binding.root, binding.instance, binding.graph, binding.epoch] {
        out.extend(n.to_le_bytes());
    }
}
pub(super) struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }
    pub(super) fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(n)
            .ok_or(Error::Protocol("frame offset overflow"))?;
        let bytes = self
            .bytes
            .get(self.at..end)
            .ok_or(Error::Protocol("truncated control frame"))?;
        self.at = end;
        Ok(bytes)
    }
    pub(super) fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| Error::Protocol("truncated field"))
    }
    pub(super) fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }
    pub(super) fn binding(&mut self) -> Result<Binding> {
        if u16::from_le_bytes(self.array()?) != 1 {
            return Err(Error::Protocol("instance protocol version"));
        }
        self.ids()
    }
    pub(super) fn ids(&mut self) -> Result<Binding> {
        let b = Binding {
            root: u64::from_le_bytes(self.array()?),
            instance: u64::from_le_bytes(self.array()?),
            graph: u64::from_le_bytes(self.array()?),
            epoch: u64::from_le_bytes(self.array()?),
        };
        if [b.root, b.instance, b.graph, b.epoch].contains(&0) {
            return Err(Error::Protocol("missing instance binding"));
        }
        Ok(b)
    }
    pub(super) fn end(&self) -> Result<()> {
        if self.at == self.bytes.len() {
            Ok(())
        } else {
            Err(Error::Protocol("trailing control bytes"))
        }
    }
}
