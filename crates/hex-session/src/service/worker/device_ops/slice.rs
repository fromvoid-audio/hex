//! Slice the exact unedited Arrangement window of a resident original. Device
//! starts are absolute source frames. Note times are relative musical beats
//! projected separately through the tempo map at each boundary.
use crate::{Session, SessionError, native_assets::NativeAssetDestination};
use hex_devices::sampler::{
    Envelope, GateMode, MAX_SLICES, Region,
    state::{AuthoredMode, SamplerState},
};
use hex_project::{BeatTime, ClipId, InstrumentLoadDestination, MidiNoteInsert};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn destination(
    session: &Session,
    id: ClipId,
    decoded: &hex_media::DecodedAudio,
    cancel: &AtomicBool,
) -> Result<NativeAssetDestination, SessionError> {
    let p = session.project();
    let clip = p
        .clip(id)
        .ok_or(SessionError::Invalid("source clip changed"))?;
    let original = session
        .source_audio(clip.asset())
        .ok_or(SessionError::Invalid("slice needs a resident original"))?;
    let audio = decoded.audio();
    let rate = p.sample_rate();
    if p.asset(clip.asset())
        .is_none_or(|a| a.path() != decoded.path())
        || audio.sample_rate() != rate
        || original.sample_rate() != rate
        || audio.frames().len() != original.frames().len()
    {
        return Err(SessionError::Invalid(
            "slice needs an unchanged original at project rate · bounce first",
        ));
    }
    let mut stopped = || cancel.load(Ordering::Acquire) || session.shutdown.load(Ordering::Acquire);
    for (a, b) in audio
        .frames()
        .chunks(4096)
        .zip(original.frames().chunks(4096))
    {
        if stopped() {
            return Err(SessionError::Invalid("slicing cancelled"));
        }
        if a != b {
            return Err(SessionError::Invalid(
                "the sample changed on disk · reload or bounce first",
            ));
        }
    }
    let first = usize::try_from(clip.source_offset())
        .map_err(|_| SessionError::Invalid("invalid slice start"))?;
    let end = usize::try_from(clip.duration())
        .ok()
        .and_then(|n| first.checked_add(n))
        .ok_or(SessionError::Invalid("invalid slice end"))?;
    let samples = audio
        .frames()
        .get(first..end)
        .ok_or(SessionError::Invalid("clip exceeds original"))?;
    let hits = hex_engine::detect_transients(samples, rate, &mut stopped).map_err(|_| {
        SessionError::Invalid("slice detection cancelled or unavailable · try a shorter clip")
    })?;
    let mut starts = vec![first];
    // Pull slightly ahead of each spectral peak so attacks belong to their key.
    let lead = (rate / 400) as usize;
    for hit in hits {
        let at = first + (hit as usize).saturating_sub(lead);
        if at < end && at > first + lead && starts.last().is_some_and(|last| *last < at) {
            if starts.len() >= MAX_SLICES {
                return Err(SessionError::Invalid(
                    "more than 128 slices · shorten the clip",
                ));
            }
            starts.push(at);
        }
    }
    if starts.len() < 2 {
        return Err(SessionError::Invalid("no additional transients found"));
    }
    let base_note = 36u8.min((128 - starts.len()) as u8);
    let at = |frame: usize| -> Result<BeatTime, SessionError> {
        let absolute = clip
            .start()
            .checked_add((frame - first) as u64)
            .ok_or(SessionError::Invalid("slice time overflow"))?;
        Ok(p.tempo_map().frame_to_beat(absolute)?)
    };
    let start = at(first)?;
    let length = BeatTime::from_raw(at(end)?.raw() - start.raw());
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
    let mut state = SamplerState::for_source_frames(audio.frames().len())
        .map_err(|_| SessionError::Invalid("sampler cannot load this source length"))?;
    state.region = Region { start: first, end };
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
    let state = state
        .to_native()
        .map_err(|_| SessionError::Invalid("invalid sampler slice state"))?;
    let source_slot = hex_lattice_contract::DeviceAssetSlot::new(1)
        .map_err(|_| SessionError::Invalid("invalid sampler slot"))?;
    Ok(NativeAssetDestination::NewInstrument {
        destination: InstrumentLoadDestination::PatternTrack {
            start,
            length,
            notes,
        },
        state,
        source_slot,
    })
}
