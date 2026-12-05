//! Post-render bounce media preparation (resident PCM or verified streamed file).
use super::parallel::PreparedBounceMedia;
use crate::{
    DocumentAudioMode, PreparedImport, SourcePlanReservation, VerifiedAudioFile,
    resident_import::{IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT},
};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

/// Shared resident/streamed preparation context for bounce worker threads.
pub(crate) struct BounceMediaContext<'a> {
    pub(crate) sample_rate: u32,
    pub(crate) audio_mode: DocumentAudioMode,
    pub(crate) source_reservation: Option<SourcePlanReservation>,
    pub(crate) dense: bool,
    pub(crate) remaining_resident_frames: &'a AtomicU64,
}

/// Prepare media for one newly rendered float32 WAV: resident PCM if it fits
/// per-file caps and the remaining resident frame budget; otherwise verified
/// streamed `VerifiedAudioFile` when the session has a source reservation.
pub(crate) fn prepare_bounce_media(
    path: &Path,
    frames: u64,
    context: &BounceMediaContext<'_>,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<PreparedBounceMedia, String> {
    if cancelled() {
        return Err("bounce cancelled".into());
    }
    let file_bytes = fs::metadata(path)
        .map_err(|e| format!("could not inspect rendered bounce wav: {e}"))?
        .len();
    let fits_resident_file = context.audio_mode == DocumentAudioMode::Resident
        && file_bytes <= IMPORT_FILE_LIMIT as u64
        && frames <= IMPORT_FRAME_LIMIT as u64;
    if fits_resident_file && try_reserve_resident_frames(context.remaining_resident_frames, frames)
    {
        let decoded = hex_media::decode_wav_file(
            path,
            hex_media::Limits::new(IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT),
        )
        .map_err(|e| e.to_string())?;
        let prepared = PreparedImport::new(decoded).map_err(|e| e.to_string())?;
        let actual = prepared.retained_pcm_frames().map_err(|e| e.to_string())?;
        let extra = actual.saturating_sub(frames);
        if extra == 0 || try_reserve_resident_frames(context.remaining_resident_frames, extra) {
            return Ok(PreparedBounceMedia::Resident(prepared));
        }
        // Decoded Vec capacity exceeded remaining resident headroom: refund and
        // spill this output into a content-verified streamed source instead.
        context
            .remaining_resident_frames
            .fetch_add(frames, Ordering::AcqRel);
        drop(prepared);
    }
    if let Some(reservation) = context.source_reservation {
        let want_waveform = context.audio_mode == DocumentAudioMode::Resident;
        let source = VerifiedAudioFile::inspect_with_waveform_and_peaks(
            path.to_path_buf(),
            crate::audio_sources::VerifiedAudioInspectOptions {
                project_rate: context.sample_rate,
                conversion: None,
                limits: reservation.reader,
                prepare_waveform: want_waveform,
                dense: context.dense,
            },
            cancelled,
            |_, _| {},
            &mut |_: &hex_media::waveform::PeakBuilder| {},
        )
        .map_err(|e| e.to_string())?;
        if let Some(dir) = hex_storage::wav_analysis::cache_directory() {
            let _ = source.publish_analysis(&dir, cancelled);
        }
        return Ok(PreparedBounceMedia::Verified(source));
    }
    Err("bounce exceeds resident frame limit".into())
}

fn try_reserve_resident_frames(remaining: &AtomicU64, frames: u64) -> bool {
    remaining
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |available| {
            available.checked_sub(frames)
        })
        .is_ok()
}
