//! Occurrence validation, shared musical loop planning, and tiled window placement for audio views.

use super::*;

pub(in super::super) fn validate_copy(
    clip: &hex_project::Clip,
    occurrence: AudioViewOccurrence,
) -> Result<(), Invalid> {
    validate_copy_lengths(occurrence)?;
    if occurrence.destination_start < clip.start()
        || occurrence.destination_end
            > clip
                .start()
                .checked_add(clip.duration())
                .ok_or(Invalid("audio placement end overflow"))?
    {
        return Err(Invalid(
            "audio placement requires an unsupported processing rebase",
        ));
    }
    Ok(())
}

pub(in super::super) fn validate_copy_lengths(
    occurrence: AudioViewOccurrence,
) -> Result<(), Invalid> {
    let source = occurrence
        .root_end
        .checked_sub(occurrence.root_start)
        .filter(|length| *length > 0)
        .ok_or(Invalid("audio placement has an empty processing crop"))?;
    let destination = occurrence
        .destination_end
        .checked_sub(occurrence.destination_start)
        .ok_or(Invalid("audio placement destination is reversed"))?;
    if source != destination {
        return Err(Invalid(
            "audio placement requires an unsupported processing rebase",
        ));
    }
    Ok(())
}

pub(in super::super) fn occurrence_edit(
    edit: &AudioClipEdit,
    origin: i128,
    preparation: &AudioTransformPreparation,
    current_tempo: &hex_project::TempoMap,
) -> Result<AudioClipEdit, Invalid> {
    bind_occurrence_clock(edit, origin, || {
        preparation.shared_tempo(edit.processing_tempo(current_tempo))
    })
}

pub(in super::super) fn bind_occurrence_clock(
    edit: &AudioClipEdit,
    origin: i128,
    tempo: impl FnOnce() -> Result<Arc<hex_project::TempoMap>, Invalid>,
) -> Result<AudioClipEdit, Invalid> {
    let mut root = edit.clone();
    root.content_view = None;
    root.view_start = 0;
    root.view_end = root.domain.clock.length();
    root.placement = None;
    root.loop_range = None;
    root.repeat_lead_in = None;
    if let AudioDomainClock::Beats(_) = edit.domain.clock {
        match &mut root.timing {
            AudioClipTiming::Musical(_) => {
                root.processing_projection = Some(Arc::new(AudioProcessingProjection {
                    tempo: tempo()?,
                    origin_beat_raw: origin,
                }));
            }
            AudioClipTiming::Frozen {
                reference_start_raw,
                ..
            } => {
                *reference_start_raw = origin;
            }
            AudioClipTiming::Frames => return Err(Invalid("musical audio placement has no clock")),
        }
    }
    Ok(root)
}

impl AudioTransformPreparation {
    /// Prepare each musical occurrence root (translation-free origins share one
    /// cached render). Only when all of them are that one PCM can the placement
    /// play it as a loop; otherwise the caller materializes as before, reusing
    /// the roots prepared here through the cache.
    pub(super) fn shared_musical_root(
        &self,
        target: ViewCompileTarget<'_>,
        source: &Audio,
        window_offset: u64,
        projection: &AudioViewProjection,
    ) -> Result<Option<(Audio, RootLoop)>, Invalid> {
        let ViewCompileTarget {
            tempo_map,
            clip,
            edit,
            asset,
        } = target;
        let mut shared: Option<Audio> = None;
        for index in 0..projection.occurrence_count() {
            if self.cancelled() {
                return Err(Invalid("audio preparation cancelled"));
            }
            let occurrence = projection.occurrence(index)?;
            let root_edit = occurrence_edit(edit, occurrence.root_origin, self, tempo_map)?;
            let root = self.prepare_audio_at_tempo_with_window(
                tempo_map,
                &root_edit,
                asset,
                source,
                window_offset,
            )?;
            match &shared {
                Some(first) if !first.shares_pcm_with(&root) => return Ok(None),
                Some(_) => {}
                None => shared = Some(root),
            }
        }
        let Some(root) = shared else {
            return Ok(None);
        };
        Ok(occurrence_loop(clip, projection)?.map(|shape| (root, shape)))
    }
}

/// Loop geometry of a placement whose output equals its processing root's crop
/// window `[offset, offset + period)` looped from `phase`.
#[derive(Clone, Copy)]
pub(in super::super) struct RootLoop {
    offset: u64,
    period: u64,
    phase: u64,
    root_frames: u64,
}

/// One reservation and playback decision for the compiler and native slots.
pub(crate) struct SharedLoopPlan {
    pub(crate) root_frames: u64,
    pub(crate) work_frames: u64,
    pub(crate) reserved_phase: Option<std::num::NonZeroU64>,
    playback: Playback,
}

enum Playback {
    Window(RootLoop),
    Scheduled(RepeatSchedule),
}

impl SharedLoopPlan {
    pub(super) fn scheduled(root_frames: u64, repeat: RepeatSchedule) -> Self {
        Self {
            root_frames,
            work_frames: root_frames,
            reserved_phase: None,
            playback: Playback::Scheduled(repeat),
        }
    }
    pub(crate) fn schedule(&self) -> Option<&RepeatSchedule> {
        match &self.playback {
            Playback::Window(_) => None,
            Playback::Scheduled(s) => Some(s),
        }
    }
    pub(crate) fn into_schedule(self) -> Option<RepeatSchedule> {
        match self.playback {
            Playback::Window(_) => None,
            Playback::Scheduled(s) => Some(s),
        }
    }
    pub(in super::super) fn attach(
        self,
        root: Audio,
        clip: &hex_project::Clip,
    ) -> Result<Clip, Invalid> {
        match self.playback {
            Playback::Window(shape) => looped_clip(root, clip, shape),
            Playback::Scheduled(schedule) => {
                musical_looped_clip(root, clip, self.root_frames, schedule)
            }
        }
    }
}

/// Frame-clock occurrences read one identical processing root through the
/// edit's crop window. When they tile the whole clip contiguously, each
/// starting where the previous one wrapped inside that window, the outer output
/// equals the window looped. Checked in O(1) without iterating occurrences.
pub(in super::super) fn root_loop(
    clip: &hex_project::Clip,
    edit: &AudioClipEdit,
    projection: &AudioViewProjection,
) -> Result<Option<RootLoop>, Invalid> {
    if !matches!(edit.domain.clock, AudioDomainClock::Frames(_))
        || edit.content_view.is_some()
        || edit.repeat_lead_in.is_some()
        || projection.has_silent_repeat_gap()
        || projection.occurrence_count() == 0
    {
        return Ok(None);
    }
    tiled_window_fast(clip, projection, edit.view_start, edit.view_end)
}

fn exact_integer_beat_span(tempo: &hex_project::TempoMap, ticks: i128) -> bool {
    let ([point], Ok(raw)) = (tempo.points(), u64::try_from(ticks)) else {
        return false;
    };
    if point.beat() != hex_project::BeatTime::ZERO {
        return false;
    }
    let factor = 60_000_000_u128 * u128::from(tempo.sample_rate());
    let denom = u128::from(point.tempo().micro_bpm()) << 32;
    u128::from(raw)
        .checked_mul(factor)
        .is_some_and(|scaled| scaled % denom == 0)
}

fn constant_tempo_point(tempo: &hex_project::TempoMap) -> Option<hex_project::Tempo> {
    let [point] = tempo.points() else {
        return None;
    };
    (point.beat() == hex_project::BeatTime::ZERO).then_some(point.tempo())
}

/// O(1) exact shared-root loop check for constant-tempo musical placements
/// whose initial origin and repeat cycle both fall on exact integer frames.
pub(in super::super) fn constant_tempo_musical_root_loop(
    tempo_map: &hex_project::TempoMap,
    clip: &hex_project::Clip,
    edit: &AudioClipEdit,
    projection: &AudioViewProjection,
) -> Result<Option<RootLoop>, Invalid> {
    if !matches!(edit.domain.clock, AudioDomainClock::Beats(_))
        || edit.content_view.is_some()
        || projection.has_silent_repeat_gap()
        || projection.occurrence_count() == 0
    {
        return Ok(None);
    }
    let processing_tempo = edit.processing_tempo(tempo_map);
    let placement_tempo = projection.placement_tempo();
    let count = projection.occurrence_count();
    let first = projection.occurrence(0)?;
    if first.root_frame_length > MAX_AUDIO_DOMAIN_FRAMES
        || !exact_integer_beat_span(processing_tempo, first.root_origin)
        || !exact_integer_beat_span(placement_tempo, first.root_origin)
    {
        return Ok(None);
    }
    let (start, end) = if count == 1 {
        (first.root_start, first.root_end)
    } else {
        let second = projection.occurrence(1)?;
        let Some(cycle_raw) = second
            .root_origin
            .checked_sub(first.root_origin)
            .filter(|n| *n > 0)
        else {
            return Ok(None);
        };
        if !exact_integer_beat_span(processing_tempo, cycle_raw)
            || !exact_integer_beat_span(placement_tempo, cycle_raw)
        {
            return Ok(None);
        }
        (second.root_start, first.root_end)
    };
    tiled_window_fast(clip, projection, start, end)
}

/// O(1) constant-tempo beat-locked loop schedule for musical repeat placements
/// whose cycle has a fractional frame period (e.g. 140 BPM or 130 BPM at 48 kHz)
/// without needing one buffer for each occurrence.
pub(in super::super) fn constant_tempo_musical_repeat(
    tempo_map: &hex_project::TempoMap,
    clip: &hex_project::Clip,
    edit: &AudioClipEdit,
    projection: &AudioViewProjection,
) -> Result<Option<(u64, crate::MusicalRepeat)>, Invalid> {
    let Some(placement) = edit.placement else {
        return Ok(None);
    };
    if !matches!(edit.domain.clock, AudioDomainClock::Beats(_))
        || edit.content_view.is_some()
        || edit.repeat_lead_in.is_some()
        || placement.mode != hex_project::AudioViewMode::Repeat
        || projection.has_silent_repeat_gap()
        || projection.has_subframe_intro()
        || projection.occurrence_count() < 2
    {
        return Ok(None);
    }
    let processing_tempo = edit.processing_tempo(tempo_map);
    let placement_tempo = projection.placement_tempo();
    let (Some(_), Some(tempo_value)) = (
        constant_tempo_point(processing_tempo),
        constant_tempo_point(placement_tempo),
    ) else {
        return Ok(None);
    };
    let count = projection.occurrence_count();
    let first = projection.occurrence(0)?;
    let second = projection.occurrence(1)?;
    let last = projection.occurrence(count - 1)?;
    validate_copy(clip, first)?;
    validate_copy(clip, second)?;
    validate_copy(clip, last)?;
    if first.root_frame_length > MAX_AUDIO_DOMAIN_FRAMES
        || first.destination_start != clip.start()
        || second.destination_start != first.destination_end
        || Some(last.destination_end) != clip.start().checked_add(clip.duration())
    {
        return Ok(None);
    }
    let Some(cycle_ticks) = edit
        .view_end
        .checked_sub(edit.view_start)
        .filter(|n| *n > 0)
    else {
        return Ok(None);
    };
    let phase_ticks = placement.cycle_phase;
    if phase_ticks >= cycle_ticks {
        return Ok(None);
    }
    let Ok(first_read_ticks) = u64::try_from(projection.placement_reference()) else {
        return Ok(None);
    };
    let base_projected =
        hex_project::audio_projection_frame(placement_tempo, i128::from(first_read_ticks))?;
    let displacement = i128::from(projection.base_frame_at_elapsed(0)?) - base_projected;
    let cycle_root_end = first
        .root_end
        .max(second.root_end)
        .min(first.root_frame_length);
    let repeat = crate::MusicalRepeat {
        cycle_ticks,
        phase_ticks,
        first_read_ticks,
        displacement,
        frame_factor: 60_000_000_u128 * u128::from(placement_tempo.sample_rate()),
        micro_bpm: u64::from(tempo_value.micro_bpm()),
        first_root_start: first.root_start,
        cycle_root_start: second.root_start,
        cycle_root_end,
    };
    if repeat
        .validate(clip.start(), first.root_frame_length)
        .is_err()
    {
        return Ok(None);
    }
    if repeat.dest_start(clip.start(), 0) != Some(first.destination_start)
        || repeat.dest_start(clip.start(), 1) != Some(second.destination_start)
        || repeat.dest_start(clip.start(), count - 1) != Some(last.destination_start)
    {
        return Ok(None);
    }
    Ok(Some((first.root_frame_length, repeat)))
}

/// Shared reservation plan for native storage quoting and slot construction.
/// Returns the exact prepared root storage and its playback schedule.
pub(crate) fn shared_loop_plan(
    clip: &hex_project::Clip,
    tempo: &hex_project::TempoMap,
) -> Result<Option<SharedLoopPlan>, Invalid> {
    let Some(edit) = clip.audio_edit() else {
        return Ok(None);
    };
    if edit.content_view.is_some() {
        let projection = AudioViewProjection::new(clip, tempo)?;
        return runs::directed::plan(clip, edit, &projection, tempo);
    }
    if edit.placement.is_none()
        || super::instance_fade::materializes_musical_outer_fade(clip, tempo)?
    {
        return Ok(None);
    }
    let projection = AudioViewProjection::new(clip, tempo)?;
    playback_plan(clip, edit, tempo, &projection)
}
pub(super) fn playback_plan(
    clip: &hex_project::Clip,
    edit: &AudioClipEdit,
    tempo: &hex_project::TempoMap,
    projection: &AudioViewProjection,
) -> Result<Option<SharedLoopPlan>, Invalid> {
    let retimed = clip.projected_outer_fade(tempo)?.is_some_and(|fade| {
        fade.has_repeat_clock() && !fade.is_neutral() && fade.repeat_playback_envelope().is_none()
    });
    if retimed {
        return runs::plan(clip, edit, projection, true);
    }
    if let Some(shape) = root_loop(clip, edit, projection)?.or(constant_tempo_musical_root_loop(
        tempo, clip, edit, projection,
    )?) {
        let reserved_phase = (clip.duration() > shape.period - shape.phase)
            .then(|| std::num::NonZeroU64::new(shape.phase))
            .flatten();
        return Ok(Some(SharedLoopPlan {
            root_frames: shape.root_frames,
            work_frames: shape.root_frames,
            reserved_phase,
            playback: Playback::Window(shape),
        }));
    }
    if let Some((root_frames, repeat)) =
        constant_tempo_musical_repeat(tempo, clip, edit, projection)?
    {
        return Ok(Some(SharedLoopPlan::scheduled(root_frames, repeat.into())));
    }
    runs::plan(clip, edit, projection, false)
}

/// O(1) verification that a periodic projection tiles `[clip.start(), clip.end())`
/// by looping root window `[offset, end)` from `phase`.
fn tiled_window_fast(
    clip: &hex_project::Clip,
    projection: &AudioViewProjection,
    offset: u64,
    end: u64,
) -> Result<Option<RootLoop>, Invalid> {
    let count = projection.occurrence_count();
    if count == 0 {
        return Ok(None);
    }
    let first = projection.occurrence(0)?;
    validate_copy(clip, first)?;
    if first.root_frame_length > MAX_AUDIO_DOMAIN_FRAMES {
        return Ok(None);
    }
    let Some(period) = end.checked_sub(offset).filter(|n| *n > 0) else {
        return Ok(None);
    };
    let Some(phase) = first
        .root_start
        .checked_sub(offset)
        .filter(|phase| *phase < period)
    else {
        return Ok(None);
    };
    if end > first.root_frame_length || first.destination_start != clip.start() {
        return Ok(None);
    }
    let clip_end = clip
        .start()
        .checked_add(clip.duration())
        .ok_or(Invalid("audio placement end overflow"))?;
    let first_len = first.root_end - first.root_start;
    if count == 1 {
        if first.destination_end != clip_end || first_len != clip.duration() {
            return Ok(None);
        }
        return Ok(Some(RootLoop {
            offset,
            period,
            phase,
            root_frames: first.root_frame_length,
        }));
    }
    let second = projection.occurrence(1)?;
    let last = projection.occurrence(count - 1)?;
    validate_copy(clip, second)?;
    validate_copy(clip, last)?;
    let last_len = last.root_end - last.root_start;
    if first.root_end != end
        || first_len != period - phase
        || second.root_frame_length != first.root_frame_length
        || second.root_start != offset
        || second.destination_start != first.destination_end
        || last.root_frame_length != first.root_frame_length
        || last.root_start != offset
        || last.root_end > end
        || last.destination_end != clip_end
        || last.destination_start != clip_end - last_len
    {
        return Ok(None);
    }
    let middle_frames = u128::from(count - 2)
        .checked_mul(u128::from(period))
        .ok_or(Invalid("audio placement duration overflow"))?;
    let total = u128::from(first_len)
        .checked_add(middle_frames)
        .and_then(|n| n.checked_add(u128::from(last_len)))
        .ok_or(Invalid("audio placement duration overflow"))?;
    Ok((total == u128::from(clip.duration())).then_some(RootLoop {
        offset,
        period,
        phase,
        root_frames: first.root_frame_length,
    }))
}

/// Musical occurrences carry their own projected window. When every occurrence
/// already resolved to one shared root, the window is read from the first two
/// occurrences (a lone occurrence is a crop) and verified like a frame window.
pub(in super::super) fn occurrence_loop(
    clip: &hex_project::Clip,
    projection: &AudioViewProjection,
) -> Result<Option<RootLoop>, Invalid> {
    let (start, end) = match projection.occurrence_count() {
        0 => return Ok(None),
        1 => {
            let only = projection.occurrence(0)?;
            (only.root_start, only.root_end)
        }
        _ => (
            projection.occurrence(1)?.root_start,
            projection.occurrence(0)?.root_end,
        ),
    };
    tiled_window(clip, projection, start, end)
}

/// Verify that occurrences tile the clip by looping root window `[offset, end)`.
fn tiled_window(
    clip: &hex_project::Clip,
    projection: &AudioViewProjection,
    offset: u64,
    end: u64,
) -> Result<Option<RootLoop>, Invalid> {
    let first = projection.occurrence(0)?;
    let Some(period) = end.checked_sub(offset).filter(|n| *n > 0) else {
        return Ok(None);
    };
    let Some(phase) = first
        .root_start
        .checked_sub(offset)
        .filter(|phase| *phase < period)
    else {
        return Ok(None);
    };
    if offset
        .checked_add(period)
        .is_none_or(|end| end > first.root_frame_length)
    {
        return Ok(None);
    }
    let mut elapsed = 0_u64;
    for index in 0..projection.occurrence_count() {
        let occurrence = projection.occurrence(index)?;
        let Some(remaining) = clip.duration().checked_sub(elapsed).filter(|n| *n > 0) else {
            return Ok(None);
        };
        // Both terms are below `period`, so the sum cannot overflow a u128.
        let at = ((u128::from(phase) + u128::from(elapsed % period)) % u128::from(period)) as u64;
        let length = (period - at).min(remaining);
        if occurrence.root_frame_length != first.root_frame_length
            || clip.start().checked_add(elapsed) != Some(occurrence.destination_start)
            || occurrence.root_start != offset + at
            || occurrence.root_end.checked_sub(occurrence.root_start) != Some(length)
        {
            return Ok(None);
        }
        elapsed += length;
    }
    Ok((elapsed == clip.duration()).then_some(RootLoop {
        offset,
        period,
        phase,
        root_frames: first.root_frame_length,
    }))
}

/// Play a shared processing root's window as the clip's loop, without outer
/// PCM. Split or duplicated placements of the same root share one buffer. A
/// window that never wraps is an ordinary crop of that root.
pub(in super::super) fn looped_clip(
    root: Audio,
    clip: &hex_project::Clip,
    shape: RootLoop,
) -> Result<Clip, Invalid> {
    if root.frames().len() as u64 != shape.root_frames {
        return Err(Invalid(
            "audio placement root projection differs from prepared pcm",
        ));
    }
    let compiled = if shape
        .phase
        .checked_add(clip.duration())
        .is_some_and(|end| end <= shape.period)
    {
        Clip::region(
            root,
            clip.start(),
            clip.duration(),
            shape.offset + shape.phase,
            clip.duration(),
            false,
        )?
    } else {
        Clip::region(
            root,
            clip.start(),
            clip.duration(),
            shape.offset,
            shape.period,
            true,
        )?
        .with_source_phase(shape.phase)?
    };
    Ok(compiled.with_gain(clip.gain()))
}

pub(in super::super) fn musical_looped_clip(
    root: Audio,
    clip: &hex_project::Clip,
    root_frames: u64,
    repeat: RepeatSchedule,
) -> Result<Clip, Invalid> {
    if root.frames().len() as u64 != root_frames {
        return Err(Invalid(
            "audio placement root projection differs from prepared pcm",
        ));
    }
    Clip::region(root, clip.start(), clip.duration(), 0, root_frames, false)?
        .with_musical_repeat(repeat)
        .map(|compiled| compiled.with_gain(clip.gain()))
}

pub(in super::super) fn placed_clip(
    audio: Audio,
    clip: &hex_project::Clip,
) -> Result<Clip, Invalid> {
    Clip::region(
        audio,
        clip.start(),
        clip.duration(),
        0,
        clip.duration(),
        false,
    )
    .map(|compiled| compiled.with_gain(clip.gain()))
}
