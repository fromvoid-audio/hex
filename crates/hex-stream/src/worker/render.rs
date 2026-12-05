//! Per-page WAV/pitch/repitch rendering, error mapping, and bounded hold-queue flushing.
#[cfg(test)]
use super::TestReadGate;
use super::catalog::Source;
use crate::{
    endpoint::PageBuffer,
    types::{PageKey, StreamFailure, StreamFailureKind},
};
use hex_media::VerifiedWavReader;
use rtrb::{Producer, PushError};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct RenderScratch<'a> {
    pub(super) source: &'a mut [[f32; 2]],
    pub(super) pitch: &'a mut [[f32; 2]],
}

pub(super) fn render_page(
    source: &mut Source,
    reader: &mut VerifiedWavReader,
    key: PageKey,
    page: &mut PageBuffer,
    scratch: RenderScratch<'_>,
    stop: &AtomicBool,
    #[cfg(test)] read_gate: Option<&TestReadGate>,
) -> Result<(), StreamFailureKind> {
    let RenderScratch {
        source: source_scratch,
        pitch: pitch_scratch,
    } = scratch;
    let output_start = key
        .page_index
        .checked_mul(hex_engine::STREAM_PAGE_FRAMES as u64)
        .ok_or(StreamFailureKind::DecodeFailed)?;
    let output_frames = source.definition.metadata.playback_frames();
    if output_start >= output_frames {
        return Err(StreamFailureKind::DecodeFailed);
    }
    let count =
        usize::try_from((output_frames - output_start).min(hex_engine::STREAM_PAGE_FRAMES as u64))
            .map_err(|_| StreamFailureKind::DecodeFailed)?;
    if source.pitch.is_some() || source.repitch.is_some() {
        let range = if let Some(pitch) = &source.pitch {
            pitch.required_source_range(output_start, count)
        } else if let Some(repitch) = &source.repitch {
            repitch.required_source_range(output_start, count)
        } else {
            return Err(StreamFailureKind::UnknownSource);
        }
        .map_err(map_pitch_error)?;
        let needed = usize::try_from(range.end - range.start)
            .map_err(|_| StreamFailureKind::CapacityExhausted)?;
        if needed > pitch_scratch.len() {
            return Err(StreamFailureKind::CapacityExhausted);
        }
        page.frames.fill([0.0; 2]);
        for (index, chunk) in pitch_scratch[..needed]
            .chunks_mut(hex_engine::STREAM_PAGE_FRAMES)
            .enumerate()
        {
            let start = range.start + (index * hex_engine::STREAM_PAGE_FRAMES) as u64;
            let (first, last) = source
                .plan
                .required_source_range(start, chunk.len())
                .map_err(map_import_error)?;
            let n =
                usize::try_from(last - first).map_err(|_| StreamFailureKind::CapacityExhausted)?;
            if n > source_scratch.len() || n > reader.max_window_frames() {
                return Err(StreamFailureKind::CapacityExhausted);
            }
            #[cfg(test)]
            let read_gate = read_gate.filter(|gate| gate.key == key && !gate.used.get());
            #[cfg(test)]
            if let Some(after) = read_gate.and_then(|gate| gate.failure_after_page_reads) {
                reader.fail_page_read_after(after);
            }
            #[cfg(test)]
            let mut checks = 0;
            reader
                .read_frames_into_with_cancel(first, &mut source_scratch[..n], || {
                    #[cfg(test)]
                    if let Some(gate) = read_gate {
                        checks += 1;
                        if checks == gate.after_checks {
                            gate.wait(stop);
                        }
                    }
                    stop.load(Ordering::Acquire)
                })
                .map_err(map_import_error)?;
            source
                .plan
                .render_window(first, &source_scratch[..n], start, chunk)
                .map_err(map_import_error)?;
        }
        let result = if let Some(pitch) = &source.pitch {
            pitch.render(
                output_start,
                range.start,
                &pitch_scratch[..needed],
                &mut page.frames[..count],
                &mut || stop.load(Ordering::Acquire),
            )
        } else if let Some(repitch) = &mut source.repitch {
            repitch.render(
                output_start,
                range.start,
                &pitch_scratch[..needed],
                &mut page.frames[..count],
                &mut || stop.load(Ordering::Acquire),
            )
        } else {
            return Err(StreamFailureKind::UnknownSource);
        };
        if let Err(error) = result {
            page.frames.fill([0.0; 2]);
            return Err(map_pitch_error(error));
        }
        page.key = Some(key.into());
        page.valid_frames = count;
        return Ok(());
    }
    let (source_start, source_end) = source
        .plan
        .required_source_range(output_start, count)
        .map_err(map_import_error)?;
    let source_count =
        usize::try_from(source_end - source_start).map_err(|_| StreamFailureKind::DecodeFailed)?;
    if source_count > source_scratch.len() || source_count > reader.max_window_frames() {
        return Err(StreamFailureKind::CapacityExhausted);
    }
    #[cfg(test)]
    let read_gate = read_gate.filter(|gate| gate.key == key && !gate.used.get());
    #[cfg(test)]
    if let Some(after) = read_gate.and_then(|gate| gate.failure_after_page_reads) {
        reader.fail_page_read_after(after);
    }
    #[cfg(test)]
    let mut checks = 0;
    let identity_direct = source.plan.source_rate() == source.plan.target_rate()
        && source_start == output_start
        && source_count == count;
    if identity_direct {
        if let Err(error) =
            reader.read_frames_into_with_cancel(source_start, &mut page.frames[..count], || {
                #[cfg(test)]
                if let Some(gate) = read_gate.filter(|gate| gate.key == key) {
                    checks += 1;
                    if checks == gate.after_checks {
                        gate.wait(stop);
                    }
                }
                stop.load(Ordering::Acquire)
            })
        {
            page.frames.fill([0.0; 2]);
            return Err(map_import_error(error));
        }
    } else {
        let input = &mut source_scratch[..source_count];
        reader
            .read_frames_into_with_cancel(source_start, input, || {
                #[cfg(test)]
                if let Some(gate) = read_gate.filter(|gate| gate.key == key) {
                    checks += 1;
                    if checks == gate.after_checks {
                        gate.wait(stop);
                    }
                }
                stop.load(Ordering::Acquire)
            })
            .map_err(map_import_error)?;
        if let Err(error) =
            source
                .plan
                .render_window(source_start, input, output_start, &mut page.frames[..count])
        {
            page.frames.fill([0.0; 2]);
            return Err(map_import_error(error));
        }
    }
    if count < page.frames.len() {
        page.frames[count..].fill([0.0; 2]);
    }
    if !frames_all_finite(&page.frames[..count]) {
        page.frames.fill([0.0; 2]);
        return Err(StreamFailureKind::DecodeFailed);
    }
    page.key = Some(key.into());
    page.valid_frames = count;
    Ok(())
}

/// Branchless 8-float-wide finiteness check (exact across all 2^32 f32 bit patterns).
#[inline]
fn frames_all_finite(frames: &[[f32; 2]]) -> bool {
    let mut chunks = frames.chunks_exact(4);
    for chunk in &mut chunks {
        let mut bad = 0_u32;
        for frame in chunk {
            bad |= (frame[0].to_bits() & 0x7fff_ffff).wrapping_add(0x0080_0000);
            bad |= (frame[1].to_bits() & 0x7fff_ffff).wrapping_add(0x0080_0000);
        }
        if (bad & 0x8000_0000) != 0 {
            return false;
        }
    }
    chunks
        .remainder()
        .iter()
        .all(|frame| frame[0].is_finite() && frame[1].is_finite())
}

pub(super) fn map_pitch_error(error: hex_warp::Error) -> StreamFailureKind {
    match error {
        hex_warp::Error::Cancelled => StreamFailureKind::Cancelled,
        hex_warp::Error::Allocation
        | hex_warp::Error::WorkLimit
        | hex_warp::Error::ScratchLimit => StreamFailureKind::CapacityExhausted,
        hex_warp::Error::Invalid(_) => StreamFailureKind::DecodeFailed,
    }
}

pub(crate) fn map_import_error(error: hex_media::ImportError) -> StreamFailureKind {
    match error {
        hex_media::ImportError::SourceChanged => StreamFailureKind::SourceChanged,
        hex_media::ImportError::Cancelled => StreamFailureKind::Cancelled,
        hex_media::ImportError::LimitExceeded(_) | hex_media::ImportError::AllocationFailed => {
            StreamFailureKind::CapacityExhausted
        }
        _ => StreamFailureKind::DecodeFailed,
    }
}

pub(super) fn flush_held_pages(
    held: &mut Vec<Box<PageBuffer>>,
    ready: &mut Producer<Box<PageBuffer>>,
) {
    while let Some(page) = held.pop() {
        match ready.push(page) {
            Ok(()) => {}
            Err(PushError::Full(page)) => {
                held.push(page);
                break;
            }
        }
    }
}

pub(super) fn flush_held_failures(
    held: &mut Vec<StreamFailure>,
    failures: &mut Producer<StreamFailure>,
) {
    while let Some(failure) = held.pop() {
        match failures.push(failure) {
            Ok(()) => {}
            Err(PushError::Full(failure)) => {
                held.push(failure);
                break;
            }
        }
    }
}

pub(super) fn hold_failure(
    failure: StreamFailure,
    held: &mut Vec<StreamFailure>,
    queue: &mut Producer<StreamFailure>,
) {
    match queue.push(failure) {
        Ok(()) => {}
        Err(PushError::Full(failure)) => {
            if held.len() < held.capacity() {
                held.push(failure);
            }
        }
    }
}

/// Cached pages come from a completed verified decode. Never relabel raw
/// PCM as transformed audio. A failed local read falls back to verified
/// source reads; a changed original must still refuse playback.
pub(super) fn cached_page(
    source: &mut Source,
    key: PageKey,
    page: &mut PageBuffer,
    stop: &AtomicBool,
) -> Option<Result<(), StreamFailureKind>> {
    let (identity, cache) = source.definition.playback_cache.as_ref()?;
    let meta = &source.definition.metadata;
    let expected = hex_storage::playback_cache::PlaybackKey {
        fingerprint: meta.fingerprint(),
        frames: meta.playback_frames(),
        rate: meta.project_rate(),
        conversion: meta.conversion_version(),
    };
    if source.pitch.is_some() || source.repitch.is_some() || expected != cache.key() {
        return None;
    }
    if stop.load(Ordering::Acquire) {
        return Some(Err(StreamFailureKind::Cancelled));
    }
    let start = key
        .page_index
        .checked_mul(hex_engine::STREAM_PAGE_FRAMES as u64)?;
    let count = expected
        .frames
        .checked_sub(start)?
        .min(page.frames.len() as u64) as usize;
    if count == 0 {
        return None;
    }
    if hex_media::SourceFileIdentity::observe(&source.definition.path)
        .ok()
        .flatten()
        != Some(*identity)
    {
        return Some(Err(StreamFailureKind::SourceChanged));
    }
    if source
        .playback_window
        .read(cache, start, &mut page.frames[..count])
        .is_err()
    {
        source.definition.playback_cache = None;
        return None;
    }
    page.frames[count..].fill([0.; 2]);
    page.key = Some(key.into());
    page.valid_frames = count;
    Some(Ok(()))
}
