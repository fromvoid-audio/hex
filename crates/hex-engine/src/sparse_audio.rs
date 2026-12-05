//! Engine-side constructors and storage accounting helpers for [`hex_pcm::SparseFrameMap`].
use crate::Invalid;
use hex_pcm::{SparseFrameMap, SparseFrameSpan};

/// Count occupied frames without allocating or visiting the gaps.
pub(crate) fn packing_size(
    extent: u64,
    events: &[hex_project::AudioEvent],
) -> Result<Option<(usize, usize)>, Invalid> {
    let extent = usize::try_from(extent).map_err(|_| Invalid("sparse audio extent overflow"))?;
    let mut packed_len = 0usize;
    let mut count = 0;
    for event in events.iter().filter(|event| event.active) {
        packed_len = packed_len
            .checked_add(
                usize::try_from(event.length())
                    .map_err(|_| Invalid("sparse event length overflow"))?,
            )
            .ok_or(Invalid("sparse audio length overflow"))?;
        count += 1;
    }
    // The PCM constructor requires a nonempty buffer even when no span
    // reads it. A single neutral frame carries the fully silent root.
    Ok((extent as u64 > hex_project::MAX_AUDIO_DOMAIN_FRAMES
        || (packed_len != 0 && extent.saturating_sub(packed_len) >= 8_192))
        .then_some((packed_len.max(1), count)))
}

/// Construct a layout from an already validated event inventory.
pub(crate) fn for_events(
    extent: u64,
    events: &[hex_project::AudioEvent],
) -> Result<Option<SparseFrameMap>, Invalid> {
    let Some((packed_len, count)) = packing_size(extent, events)? else {
        return Ok(None);
    };
    let extent = usize::try_from(extent).map_err(|_| Invalid("sparse audio extent overflow"))?;
    let mut spans = Vec::new();
    spans
        .try_reserve_exact(count)
        .map_err(|_| Invalid("sparse audio layout allocation failed"))?;
    let mut packed_start = 0;
    for event in events.iter().filter(|event| event.active) {
        let start =
            usize::try_from(event.start).map_err(|_| Invalid("sparse event start overflow"))?;
        let end = usize::try_from(event.end).map_err(|_| Invalid("sparse event end overflow"))?;
        let len = end
            .checked_sub(start)
            .ok_or(Invalid("sparse event range invalid"))?;
        spans.push(SparseFrameSpan {
            start,
            end,
            packed_start,
        });
        packed_start = packed_start
            .checked_add(len)
            .ok_or(Invalid("sparse audio length overflow"))?;
    }
    Ok(Some(
        SparseFrameMap::from_parts(extent, packed_len, spans).map_err(Invalid::from)?,
    ))
}

pub(crate) fn allocation_bytes(spans: usize) -> Option<usize> {
    let (payload, overhead) = crate::owned_shared::OwnedShared::<SparseFrameMap>::declared_parts()?;
    spans
        .checked_mul(size_of::<SparseFrameSpan>())?
        .checked_add(payload)?
        .checked_add(overhead)
}

pub(crate) fn retained_bytes(map: &SparseFrameMap) -> Option<usize> {
    allocation_bytes(map.span_capacity())
}
