//! Slice an Arrangement or Session audio clip directly from its resident
//! original PCM without redundant disk I/O. Device starts are absolute
//! original-rate source frames; MIDI note times are relative musical beats
//! projected through the tempo map at each boundary.
use crate::{Session, SessionError, native_assets::NativeAssetDestination};
use hex_devices::sampler::{
    Envelope, GateMode, MAX_SLICES, Region,
    state::{AuthoredMode, SamplerState},
    v4::MAX_FADE_MS,
};
use hex_project::{BeatTime, ClipId, InstrumentLoadDestination, MidiNoteInsert};
use std::sync::atomic::{AtomicBool, Ordering};

const SLICE_MICRO_FADE_IN_MS: f64 = 1.0;
const SLICE_MICRO_FADE_OUT_MS: f64 = 2.0;

struct SliceWindow {
    asset: hex_project::AssetId,
    /// Timeline start frame in project-rate coordinates (Arrangement clip start, or 0 for Session).
    timeline_start: u64,
    /// Start offset in project-rate playback frames.
    playback_start: u64,
    /// Exclusive end offset in project-rate playback frames.
    playback_end: u64,
    gain_linear: f64,
    fade_in_ms: f64,
    fade_out_ms: f64,
}

fn resolve_slice_window(
    project: &hex_project::Project,
    id: ClipId,
) -> Result<SliceWindow, SessionError> {
    let project_rate = project.sample_rate();
    if let Some(clip) = project.clip(id) {
        if !clip.active() {
            return Err(SessionError::Invalid(
                "cannot slice a muted clip · unmute first",
            ));
        }
        let gain_linear = f64::from(clip.gain().linear());
        if !gain_linear.is_finite() || gain_linear > 4.0 {
            return Err(SessionError::Invalid(
                "clip gain exceeds sampler range · bounce first",
            ));
        }
        let fade = clip.fade();
        let fade_in_ms = fade.fade_in() as f64 * 1000.0 / f64::from(project_rate);
        let fade_out_ms = fade.fade_out() as f64 * 1000.0 / f64::from(project_rate);
        if fade_in_ms > MAX_FADE_MS || fade_out_ms > MAX_FADE_MS {
            return Err(SessionError::Invalid(
                "clip fade exceeds sampler range · bounce first",
            ));
        }
        let playback_end = clip
            .source_offset()
            .checked_add(clip.duration())
            .ok_or(SessionError::Invalid("invalid slice end"))?;
        return Ok(SliceWindow {
            asset: clip.asset(),
            timeline_start: clip.start(),
            playback_start: clip.source_offset(),
            playback_end,
            gain_linear,
            fade_in_ms,
            fade_out_ms,
        });
    }
    if let Some(clip) = project.session_audio_clip(id) {
        if !clip.active() {
            return Err(SessionError::Invalid(
                "cannot slice a muted clip · unmute first",
            ));
        }
        let gain_linear = f64::from(clip.gain().linear());
        if !gain_linear.is_finite() || gain_linear > 4.0 {
            return Err(SessionError::Invalid(
                "clip gain exceeds sampler range · bounce first",
            ));
        }
        return Ok(SliceWindow {
            asset: clip.asset(),
            timeline_start: 0,
            playback_start: clip.source_start(),
            playback_end: clip.source_end(),
            gain_linear,
            fade_in_ms: 0.0,
            fade_out_ms: 0.0,
        });
    }
    Err(SessionError::Invalid("source clip changed"))
}

fn project_frame_to_source(pb_frame: u64, project_rate: u32, source_rate: u32) -> usize {
    if source_rate == project_rate {
        pb_frame as usize
    } else {
        let num = u128::from(pb_frame) * u128::from(source_rate) + u128::from(project_rate) / 2;
        (num / u128::from(project_rate)) as usize
    }
}

fn source_delta_to_project(src_delta: usize, project_rate: u32, source_rate: u32) -> u64 {
    if source_rate == project_rate {
        src_delta as u64
    } else {
        let num = (src_delta as u128) * u128::from(project_rate) + u128::from(source_rate) / 2;
        (num / u128::from(source_rate)) as u64
    }
}

/// Score an onset candidate by its local peak jump so >128 transient clips keep
/// the strongest musical hits instead of failing.
fn onset_strength(samples: &[[f32; 2]], rel: usize, window: usize) -> f32 {
    let end = (rel + window).min(samples.len());
    let pre_start = rel.saturating_sub(window / 2);
    let mut attack_peak = 0.0_f32;
    for &[l, r] in &samples[rel..end] {
        attack_peak = attack_peak.max(l.abs().max(r.abs()));
    }
    let mut pre_peak = 0.0_f32;
    for &[l, r] in &samples[pre_start..rel] {
        pre_peak = pre_peak.max(l.abs().max(r.abs()));
    }
    (attack_peak - pre_peak * 0.5).max(attack_peak * 0.25)
}

/// Prepare a fresh device-original `DecodedAudio` and Slice-mode `NativeAssetDestination`
/// directly from the session's resident original PCM without re-decoding from disk.
pub(super) fn prepare_resident_slice(
    session: &Session,
    id: ClipId,
    cancel: &AtomicBool,
) -> Result<(hex_media::DecodedAudio, NativeAssetDestination), SessionError> {
    let p = session.project();
    let window = resolve_slice_window(p, id)?;
    let asset = p
        .asset(window.asset)
        .ok_or(SessionError::Invalid("source clip asset unavailable"))?;
    let original = session
        .source_audio(window.asset)
        .ok_or(SessionError::Invalid("slice needs a resident original"))?;
    let mut stopped = || cancel.load(Ordering::Acquire) || session.shutdown.load(Ordering::Acquire);
    if stopped() {
        return Err(SessionError::Invalid("slicing cancelled"));
    }
    let project_rate = p.sample_rate();
    let source_rate = original.sample_rate();
    let total_frames = original.frames().len();
    if total_frames == 0 {
        return Err(SessionError::Invalid("slice needs non-empty audio"));
    }
    let first = project_frame_to_source(window.playback_start, project_rate, source_rate)
        .min(total_frames.saturating_sub(1));
    let end = project_frame_to_source(window.playback_end, project_rate, source_rate)
        .clamp(first.saturating_add(1), total_frames);
    let samples = original
        .frames()
        .get(first..end)
        .ok_or(SessionError::Invalid("clip exceeds original"))?;
    let hits = hex_engine::detect_transients(samples, source_rate, &mut stopped).map_err(|_| {
        SessionError::Invalid("slice detection cancelled or unavailable · try a shorter clip")
    })?;
    // Pull slightly ahead of each spectral peak so attacks belong to their key.
    let lead = (source_rate / 400) as usize;
    let mut candidates = Vec::new();
    for hit in hits {
        let at = first + (hit as usize).saturating_sub(lead);
        if at < end && at > first + lead && candidates.last().is_none_or(|&last| last < at) {
            candidates.push(at);
        }
    }
    if candidates.is_empty() {
        return Err(SessionError::Invalid("no additional transients found"));
    }
    if candidates.len() > MAX_SLICES - 1 {
        let attack_window = ((source_rate / 100) as usize).max(16);
        let mut ranked: Vec<(usize, f32)> = candidates
            .into_iter()
            .map(|at| (at, onset_strength(samples, at - first, attack_window)))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(MAX_SLICES - 1);
        ranked.sort_by_key(|&(at, _)| at);
        candidates = ranked.into_iter().map(|(at, _)| at).collect();
    }
    let mut starts = Vec::with_capacity(candidates.len() + 1);
    starts.push(first);
    starts.extend(candidates);

    let base_note = 36u8.min((128 - starts.len()) as u8);
    let at = |frame: usize| -> Result<BeatTime, SessionError> {
        let rel_pb = source_delta_to_project(frame - first, project_rate, source_rate);
        let absolute = window
            .timeline_start
            .checked_add(rel_pb)
            .ok_or(SessionError::Invalid("slice time overflow"))?;
        Ok(p.tempo_map().frame_to_beat(absolute)?)
    };
    let start = at(first)?;
    let length = BeatTime::from_raw(at(end)?.raw().saturating_sub(start.raw()).max(1));
    let mut notes = Vec::with_capacity(starts.len());
    for (i, &frame) in starts.iter().enumerate() {
        let onset = at(frame)?.raw();
        let tail = at(starts.get(i + 1).copied().unwrap_or(end))?.raw();
        if tail <= onset {
            return Err(SessionError::Invalid(
                "slice is too short for a midi trigger",
            ));
        }
        notes.push(MidiNoteInsert {
            active: true,
            start: BeatTime::from_raw(onset - start.raw()),
            duration: BeatTime::from_raw(tail - onset),
            pitch: base_note + i as u8,
            channel: 0,
            velocity: 127,
        });
    }
    let mut state = SamplerState::for_source_frames(total_frames)
        .map_err(|_| SessionError::Invalid("sampler cannot load this source length"))?;
    state.region = Region { start: first, end };
    state.gain = window.gain_linear;
    state.mode = AuthoredMode::Slice {
        starts,
        base_note,
        gate: GateMode::Trigger,
    };
    state.envelope = Envelope {
        attack_seconds: 0.,
        decay_seconds: 0.,
        sustain: 1.,
        release_seconds: 0.,
    };
    // Default to monophonic slice choke + click-free micro-fade (preserving larger clip fades).
    state.v4.choke_self = true;
    state.v4.fade_in_ms = window.fade_in_ms.max(SLICE_MICRO_FADE_IN_MS);
    state.v4.fade_out_ms = window.fade_out_ms.max(SLICE_MICRO_FADE_OUT_MS);
    let state = state
        .to_native()
        .map_err(|_| SessionError::Invalid("invalid sampler slice state"))?;
    let source_slot = hex_lattice_contract::DeviceAssetSlot::new(1)
        .map_err(|_| SessionError::Invalid("invalid sampler slot"))?;
    // Copy into a fresh exclusive `Audio` buffer so device-original ingress
    // retains independent custody without hitting disk or failing on relative paths.
    let mut frames_copy = Vec::new();
    frames_copy
        .try_reserve_exact(total_frames)
        .map_err(|_| SessionError::Invalid("out of memory copying slice audio"))?;
    for chunk in original.frames().chunks(4096) {
        if stopped() {
            return Err(SessionError::Invalid("slicing cancelled"));
        }
        frames_copy.extend_from_slice(chunk);
    }
    let owned_audio = hex_engine::Audio::new(source_rate, frames_copy)
        .map_err(|_| SessionError::Invalid("slice needs finite resident audio"))?;
    let decoded = hex_media::DecodedAudio::from_parts(
        asset.path().to_path_buf(),
        owned_audio,
        source_rate,
        total_frames,
        None,
    );
    Ok((
        decoded,
        NativeAssetDestination::NewInstrument {
            destination: InstrumentLoadDestination::PatternTrack {
                start,
                length,
                notes,
            },
            state,
            source_slot,
        },
    ))
}
