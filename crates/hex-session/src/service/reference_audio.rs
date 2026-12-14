//! Bounded reference-track import inspection, relink verification, and
//! cancellable background PCM + waveform peak loading for the reference player.
use crate::service::absolute_document_path;
use crate::service::missing_media::verify_relink_fingerprint;
use hex_engine::Audio;
use hex_export::{ExportControl, measure_integrated_lufs};
use hex_media::{Limits, ResampleLimits, ResampleVersion};
use hex_project::{
    Asset, AssetId, Command, IDENTITY_CONVERSION, Project, REFERENCE_GAIN_MAX_MILLIDB,
    REFERENCE_GAIN_MIN_MILLIDB, ReferenceTrackAssetImport, SINC_CONVERSION_V2, TrackCommand,
    converted_frame_count,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Maximum encoded file size admitted for a project reference track (256 MiB).
pub const MAX_REFERENCE_FILE_BYTES: usize = 256 * 1024 * 1024;
/// Maximum decoded/resampled stereo frames admitted for a reference track
/// (~11.1 minutes at 48 kHz).
pub const MAX_REFERENCE_FRAMES: usize = 32_000_000;
/// Maximum uniform peak columns computed for the reference player waveform.
pub const REFERENCE_PEAK_BINS: usize = 2048;

const CANCEL_CHECK_STRIDE: usize = 32_768;
const LUFS_FLOOR_GATE: f32 = -70.0;

/// Decoded output-rate stereo audio, downsampled peak overview, and BS.1770-4
/// integrated loudness for the UI reference player.
#[derive(Clone, Debug)]
pub struct LoadedReferenceAudio {
    pub audio: Arc<Audio>,
    pub peaks: Arc<[f32]>,
    pub total_frames: u64,
    pub sample_rate: u32,
    pub integrated_lufs: Option<f32>,
}

/// Resolve a project reference asset path against the saved project's parent folder.
pub fn resolve_reference_asset_path(asset: &Asset, project_path: Option<&Path>) -> PathBuf {
    if asset.path().is_absolute() {
        asset.path().to_path_buf()
    } else if let Some(base) = project_path.and_then(Path::parent) {
        base.join(asset.path())
    } else {
        asset.path().to_path_buf()
    }
}

/// Decode, resample to `output_rate`, and compute uniform waveform peaks for a
/// reference track file on a background thread.
pub fn load_reference_audio(
    path: &Path,
    output_rate: u32,
    cancel: &AtomicBool,
) -> Result<LoadedReferenceAudio, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("reference track load cancelled".into());
    }
    if !(8_000..=192_000).contains(&output_rate) {
        return Err(format!(
            "unsupported reference output sample rate {output_rate} hz"
        ));
    }
    let decoded = hex_media::decode_audio_file_cancellable(
        path,
        Limits::new(MAX_REFERENCE_FILE_BYTES, MAX_REFERENCE_FRAMES),
        cancel,
    )
    .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))?;
    if cancel.load(Ordering::Relaxed) {
        return Err("reference track load cancelled".into());
    }
    if decoded.frames() == 0 {
        return Err("reference track audio must not be empty".into());
    }
    let audio = if decoded.sample_rate() == output_rate {
        decoded.into_audio()
    } else {
        hex_media::resample_cancellable(
            decoded.audio(),
            output_rate,
            ResampleLimits {
                max_source_frames: MAX_REFERENCE_FRAMES,
                max_output_frames: MAX_REFERENCE_FRAMES,
            },
            ResampleVersion::V2,
            cancel,
        )
        .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))?
    };
    if cancel.load(Ordering::Relaxed) {
        return Err("reference track load cancelled".into());
    }
    let total_frames = u64::try_from(audio.frames().len())
        .map_err(|_| "reference track frame count overflow".to_owned())?;
    let peaks = compute_peaks(audio.frames(), REFERENCE_PEAK_BINS, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("reference track load cancelled".into());
    }
    let integrated_lufs =
        measure_integrated_lufs(audio.frames(), output_rate, &ExportControl::default())
            .ok()
            .flatten()
            .filter(|value| value.is_finite())
            .map(|value| value as f32);
    if cancel.load(Ordering::Relaxed) {
        return Err("reference track load cancelled".into());
    }
    Ok(LoadedReferenceAudio {
        audio: Arc::new(audio),
        peaks: Arc::from(peaks),
        total_frames,
        sample_rate: output_rate,
        integrated_lufs,
    })
}

/// Measure ITU-R BS.1770-4 integrated loudness of a clamped `[start_frame, end_frame)`
/// section of `audio` (with `end_frame == 0` meaning the end of the track).
/// Returns `None` for empty, silent, below-gate, or non-finite sections.
pub fn measure_reference_range_lufs(
    audio: &Audio,
    start_frame: u64,
    end_frame: u64,
) -> Option<f32> {
    let frames = audio.frames();
    let len = frames.len();
    if len == 0 {
        return None;
    }
    let start = usize::try_from(start_frame).unwrap_or(len).min(len);
    let end = if end_frame == 0 {
        len
    } else {
        usize::try_from(end_frame).unwrap_or(len).min(len)
    };
    if end <= start {
        return None;
    }
    measure_integrated_lufs(
        &frames[start..end],
        audio.sample_rate(),
        &ExportControl::default(),
    )
    .ok()
    .flatten()
    .filter(|value| value.is_finite())
    .map(|value| value as f32)
}

/// Compute the reference monitor trim gain in millidecibels required to match
/// a reference section measured at `ref_lufs` (at unity gain) to a project mix
/// measured at `mix_lufs`, clamped to the canonical `ReferenceTrack` gain bounds.
pub fn compute_lufs_match_gain_millidb(mix_lufs: f32, ref_lufs: f32) -> Option<i32> {
    if !mix_lufs.is_finite()
        || !ref_lufs.is_finite()
        || mix_lufs <= LUFS_FLOOR_GATE
        || ref_lufs <= LUFS_FLOOR_GATE
    {
        return None;
    }
    let delta_millidb = (f64::from(mix_lufs) - f64::from(ref_lufs)) * 1_000.0;
    if !delta_millidb.is_finite() {
        return None;
    }
    let clamped = delta_millidb.round().clamp(
        f64::from(REFERENCE_GAIN_MIN_MILLIDB),
        f64::from(REFERENCE_GAIN_MAX_MILLIDB),
    );
    Some(clamped as i32)
}

fn compute_peaks(
    frames: &[[f32; 2]],
    max_bins: usize,
    cancel: &AtomicBool,
) -> Result<Vec<f32>, String> {
    let total = frames.len();
    if total == 0 {
        return Ok(Vec::new());
    }
    let bins = max_bins.max(1).min(total);
    let mut peaks = vec![0.0_f32; bins];
    for (bin, slot) in peaks.iter_mut().enumerate() {
        if bin % 64 == 0 && cancel.load(Ordering::Relaxed) {
            return Err("reference track load cancelled".into());
        }
        let start = (bin as u128 * total as u128 / bins as u128) as usize;
        let end = (((bin + 1) as u128 * total as u128) / bins as u128) as usize;
        let end = end.max(start + 1).min(total);
        let mut peak = 0.0_f32;
        for (idx, chunk) in frames[start..end].chunks(CANCEL_CHECK_STRIDE).enumerate() {
            if idx > 0 && cancel.load(Ordering::Relaxed) {
                return Err("reference track load cancelled".into());
            }
            for frame in chunk {
                peak = peak.max(frame[0].abs()).max(frame[1].abs());
            }
        }
        *slot = peak.clamp(0.0, 1.0);
    }
    Ok(peaks)
}

/// True when `asset` is referenced exclusively by `project.reference_track()`
/// and is not used by any arrangement/session clip, frozen track, or device.
pub(crate) fn is_reference_only_asset(project: &Project, asset: AssetId) -> bool {
    if project
        .reference_track()
        .is_none_or(|reference| reference.asset != asset)
    {
        return false;
    }
    for track in project.tracks() {
        if track.frozen().is_some_and(|frozen| frozen.asset == asset) {
            return false;
        }
        for clip in track.clips() {
            if clip.asset() == asset
                || clip
                    .retained_audio_roots()
                    .any(|root| root.clip.asset() == asset)
            {
                return false;
            }
        }
        for device in track.midi_processor().into_iter().chain(track.devices()) {
            if device_uses_asset(device, asset) {
                return false;
            }
        }
    }
    for track in project.return_tracks() {
        for device in track.devices() {
            if device_uses_asset(device, asset) {
                return false;
            }
        }
    }
    for device in project.main_devices() {
        if device_uses_asset(device, asset) {
            return false;
        }
    }
    for source in project.native_sources() {
        for device in source.devices() {
            if device_uses_asset(device, asset) {
                return false;
            }
        }
    }
    for cell in project.session_cells() {
        if let hex_project::SessionCellContent::Audio(clip) = cell.content()
            && clip.asset() == asset
        {
            return false;
        }
    }
    true
}

fn device_uses_asset(device: &hex_project::Device, asset: AssetId) -> bool {
    device.authored_states().any(|state| {
        state
            .asset_references()
            .iter()
            .any(|reference| reference.asset.value() == asset.value())
    })
}

/// Verify an existing or relinked reference-only asset on disk without loading
/// clip PCM into `hex-engine`.
pub(crate) fn verify_reference_file(
    asset: &Asset,
    path: &Path,
    mut cancelled: impl FnMut() -> bool,
) -> Result<(), String> {
    if cancelled() {
        return Err("reference track verification cancelled".into());
    }
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("{}: {error}", hex_storage::text::verbatim(path.display())))?;
    if !metadata.is_file() {
        return Err(format!(
            "media is not a regular file: {}",
            hex_storage::text::verbatim(path.display())
        ));
    }
    if metadata.len() > MAX_REFERENCE_FILE_BYTES as u64 {
        return Err("reference track file exceeds the 256 mib limit".into());
    }
    verify_relink_fingerprint(asset, path, cancelled)?;
    let (frames, rate) =
        hex_media::source_duration_with_limits(path, MAX_REFERENCE_FILE_BYTES as u64, 4_096)
            .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))?;
    if rate != asset.source_sample_rate() || frames != asset.source_frames() {
        return Err(format!(
            "media {} rate or frame count differs from project metadata",
            hex_storage::text::verbatim(asset.path().display())
        ));
    }
    Ok(())
}

/// Validate and decode a user-selected reference audio file, then construct the
/// single undoable canonical command to attach it to `project`.
pub(crate) fn prepare_reference_import_command(
    project: &Project,
    path: &Path,
    cancel: &AtomicBool,
) -> Result<Command, String> {
    let abs_path = absolute_document_path(path)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("reference track import cancelled".into());
    }
    let metadata = std::fs::metadata(&abs_path).map_err(|error| {
        format!(
            "{}: {error}",
            hex_storage::text::verbatim(abs_path.display())
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "reference track is not a regular file: {}",
            hex_storage::text::verbatim(abs_path.display())
        ));
    }
    let byte_len = metadata.len();
    if byte_len > MAX_REFERENCE_FILE_BYTES as u64 {
        return Err("reference track exceeds the 256 mib file size limit".into());
    }
    let fingerprint =
        hex_media::source_file_fingerprint(&abs_path, byte_len, || cancel.load(Ordering::Relaxed))
            .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))?;
    let decoded = hex_media::decode_audio_file_cancellable(
        &abs_path,
        Limits::new(MAX_REFERENCE_FILE_BYTES, MAX_REFERENCE_FRAMES),
        cancel,
    )
    .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))?;
    let source_sample_rate = decoded.sample_rate();
    let source_frames = u64::try_from(decoded.frames())
        .map_err(|_| "reference track frame count overflow".to_owned())?;
    if source_frames == 0 {
        return Err("reference track audio must not be empty".into());
    }
    let project_rate = project.sample_rate();
    let playback_frames = converted_frame_count(source_frames, source_sample_rate, project_rate)
        .map_err(|error| error.to_string())?;
    if playback_frames == 0 || playback_frames > MAX_REFERENCE_FRAMES as u64 {
        return Err("reference track exceeds the maximum supported length".into());
    }
    let conversion_version = if source_sample_rate == project_rate {
        IDENTITY_CONVERSION
    } else {
        SINC_CONVERSION_V2
    };
    let name = abs_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "reference".into());

    if let Some(existing) = project.assets().find(|asset| {
        !project.asset_offline(asset.id())
            && asset.path() == abs_path.as_path()
            && asset.source_sample_rate() == source_sample_rate
            && asset.source_frames() == source_frames
            && asset.playback_frames() == playback_frames
            && asset.source_fingerprint() == Some(fingerprint)
    }) {
        return Ok(Command::from(TrackCommand::SetReferenceTrack {
            asset: existing.id(),
            name,
        }));
    }

    Ok(Command::from(TrackCommand::SetReferenceTrackWithAsset(
        Box::new(ReferenceTrackAssetImport {
            path: abs_path,
            source_sample_rate,
            source_frames,
            playback_frames,
            conversion_version,
            source_fingerprint: Some(fingerprint),
            original_source: None,
            name,
        }),
    )))
}

#[cfg(test)]
mod tests;
