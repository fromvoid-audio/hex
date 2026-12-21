use super::*;

/// Exact constant-tempo beat-locked loop schedule over a single prepared root.
/// Used when a musical loop's cycle has a non-integer frame period (for example
/// 140 BPM or 130 BPM at 48 kHz) so arbitrarily long loops allocate zero outer
/// PCM, stay locked to exact `TempoMap` integer loop seams, and execute in O(1)
/// without callback allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MusicalRepeat {
    pub(crate) cycle_ticks: u64,
    pub(crate) phase_ticks: u64,
    pub(crate) first_read_ticks: u64,
    pub(crate) displacement: i128,
    pub(crate) frame_factor: u128,
    pub(crate) micro_bpm: u64,
    pub(crate) first_root_start: u64,
    pub(crate) cycle_root_start: u64,
    pub(crate) cycle_root_end: u64,
}

/// Direct reads into a raw source, relative to its media offset.
/// The first pass may begin before the loop or partway through it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameView {
    first: u64,
    end: u64,
    period: Option<std::num::NonZeroU64>,
}

impl FrameView {
    pub(crate) fn new(edit: &hex_project::AudioClipEdit) -> Option<Self> {
        if !edit.is_direct_frame_view() {
            return None;
        }
        let placement = edit.placement?;
        let first = edit
            .view_start
            .checked_sub(edit.repeat_lead_in.unwrap_or(0))?
            .checked_add(placement.cycle_phase)?;
        let end = edit.view_end;
        let period = (placement.mode == hex_project::AudioViewMode::Repeat)
            .then(|| std::num::NonZeroU64::new(end.checked_sub(edit.view_start)?))
            .flatten();
        Some(Self { first, end, period })
    }

    /// Source index and contiguous frames before the next wrap or silence.
    pub(crate) fn span(self, elapsed: u64) -> Option<(u64, u64)> {
        let first_len = self.end.checked_sub(self.first)?;
        let remaining = if elapsed < first_len {
            first_len - elapsed
        } else {
            let period = self.period?.get();
            period - (elapsed - first_len) % period
        };
        Some((self.end - remaining, remaining))
    }
}

impl MusicalRepeat {
    #[inline]
    pub(crate) fn dest_start(&self, clip_start: u64, occurrence: u64) -> Option<u64> {
        if occurrence == 0 {
            return Some(clip_start);
        }
        let span = u128::from(occurrence)
            .checked_mul(u128::from(self.cycle_ticks))?
            .checked_sub(u128::from(self.phase_ticks))?;
        let beat_raw = u128::from(self.first_read_ticks).checked_add(span)?;
        let q32 = beat_raw.checked_mul(self.frame_factor)? / u128::from(self.micro_bpm);
        let whole = q32 >> 32;
        let rounded = if (q32 & ((1_u128 << 32) - 1)) >= (1_u128 << 31) {
            whole.checked_add(1)?
        } else {
            whole
        };
        let frame = i128::try_from(rounded)
            .ok()?
            .checked_add(self.displacement)?;
        u64::try_from(frame).ok()
    }

    pub(crate) fn validate(&self, clip_start: u64, root_len: u64) -> Result<(), Invalid> {
        if self.cycle_ticks == 0
            || self.phase_ticks >= self.cycle_ticks
            || self.micro_bpm == 0
            || self.frame_factor == 0
            || self.cycle_root_start >= self.cycle_root_end
            || self.first_root_start >= self.cycle_root_end
            || self.cycle_root_end > root_len
        {
            return Err(Invalid("invalid musical repeat schedule"));
        }
        let cycle_frames_q32 = u128::from(self.cycle_ticks)
            .checked_mul(self.frame_factor)
            .map(|n| n / u128::from(self.micro_bpm))
            .ok_or(Invalid("musical repeat cycle overflow"))?;
        if cycle_frames_q32 < (1_u128 << 32) {
            return Err(Invalid("musical repeat cycle is shorter than one frame"));
        }
        let first_end = self
            .dest_start(clip_start, 1)
            .ok_or(Invalid("musical repeat first boundary overflow"))?;
        if first_end <= clip_start {
            return Err(Invalid("musical repeat first cycle is empty"));
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn source_index(&self, clip_start: u64, position: u64) -> Option<usize> {
        let first_end = self.dest_start(clip_start, 1)?;
        if position < first_end {
            let offset = position.checked_sub(clip_start)?;
            let index = self
                .first_root_start
                .saturating_add(offset)
                .min(self.cycle_root_end - 1);
            return usize::try_from(index).ok();
        }
        let cycle_frames_q32 = u128::from(self.cycle_ticks).checked_mul(self.frame_factor)?
            / u128::from(self.micro_bpm);
        if cycle_frames_q32 == 0 {
            return None;
        }
        let base_q32 = u128::from(self.first_read_ticks).checked_mul(self.frame_factor)?
            / u128::from(self.micro_bpm);
        let phase_q32 = u128::from(self.phase_ticks).checked_mul(self.frame_factor)?
            / u128::from(self.micro_bpm);
        let unshifted = i128::from(position).checked_sub(self.displacement)?;
        let target_q32 = u128::try_from(unshifted).ok()?.checked_shl(32)?;
        let mut k = u64::try_from(
            target_q32.saturating_sub(base_q32).checked_add(phase_q32)? / cycle_frames_q32,
        )
        .ok()?
        .max(1);
        let mut start_k = self.dest_start(clip_start, k)?;
        while k > 1 && start_k > position {
            k -= 1;
            start_k = self.dest_start(clip_start, k)?;
        }
        while let Some(next_start) = self.dest_start(clip_start, k.checked_add(1)?)
            && next_start <= position
        {
            k += 1;
            start_k = next_start;
        }
        let offset = position.checked_sub(start_k)?;
        let index = self
            .cycle_root_start
            .saturating_add(offset)
            .min(self.cycle_root_end - 1);
        usize::try_from(index).ok()
    }
}

impl Clip {
    #[inline]
    pub(crate) fn is_streamed(&self) -> bool {
        self.metadata
            .as_deref()
            .is_some_and(|metadata| metadata.streamed.is_some())
    }

    #[inline]
    pub(crate) fn matches_sample_rate(&self, sample_rate: u32) -> bool {
        self.audio
            .as_ref()
            .is_none_or(|audio| audio.sample_rate() == sample_rate)
            && self
                .metadata
                .as_deref()
                .and_then(|metadata| metadata.streamed.as_deref())
                .is_none_or(|source| source.project_rate() == sample_rate)
    }

    /// Single-pass direct clip compilation for canonical clips without audio edits.
    /// Preserves the exact validation and compact metadata layout of
    /// `region_with_fade` + `with_gain` + `with_source_phase` in one pass.
    #[inline]
    pub(crate) fn direct_resident(audio: Audio, clip: &hex_project::Clip) -> Result<Self, Invalid> {
        let duration = clip.duration();
        let source_length = clip.source_length();
        if duration == 0 || source_length == 0 {
            return Err(Invalid("clip and source lengths must be positive"));
        }
        let start = clip.start();
        let end = start
            .checked_add(duration)
            .ok_or(Invalid("clip end overflow"))?;
        let source_offset = clip.source_offset();
        let source_end = source_offset
            .checked_add(source_length)
            .ok_or(Invalid("source end overflow"))?;
        if source_end > audio.frames().len() as u64 {
            return Err(Invalid("clip region exceeds audio"));
        }
        let fade = clip.fade();
        fade.validate_segment(duration)
            .map_err(|error| Invalid(error.0))?;
        let looping = clip.looping();
        let source_phase = clip.source_phase();
        if (!looping && source_phase != 0) || (looping && source_phase >= source_length) {
            return Err(Invalid("clip source phase is outside its source interval"));
        }
        let gain_linear = clip.gain().linear();
        let fade_opt = (!fade.is_neutral()).then_some(fade);
        let metadata = if fade_opt.is_none() && gain_linear == 1.0 && source_phase == 0 {
            None
        } else {
            Some(Box::new(ClipMetadata {
                gain: gain_linear,
                source_phase,
                reversed: false,
                fade: fade_opt,
                streamed: None,
                sparse: None,
                event_fades: None,
                frame_view: None,
                section_cycle: None,
                musical_repeat: None,
            }))
        };
        Ok(Self {
            active: clip.active(),
            audio: Some(audio),
            start,
            end,
            looping,
            source_offset: source_offset as usize,
            source_length: source_length as usize,
            metadata,
        })
    }

    /// Single-pass direct streamed clip compilation for canonical clips without audio edits.
    #[inline]
    pub(crate) fn direct_streamed(
        source: Arc<StreamedSourceMetadata>,
        clip: &hex_project::Clip,
    ) -> Result<Self, Invalid> {
        let duration = clip.duration();
        let source_length = clip.source_length();
        if duration == 0 || source_length == 0 {
            return Err(Invalid("clip and source lengths must be positive"));
        }
        let start = clip.start();
        let end = start
            .checked_add(duration)
            .ok_or(Invalid("clip end overflow"))?;
        let source_offset = clip.source_offset();
        let source_end = source_offset
            .checked_add(source_length)
            .ok_or(Invalid("source end overflow"))?;
        if source_end > source.playback_frames() {
            return Err(Invalid("clip region exceeds streamed source"));
        }
        let fade = clip.fade();
        fade.validate_segment(duration)
            .map_err(|error| Invalid(error.0))?;
        let looping = clip.looping();
        let source_phase = clip.source_phase();
        if (!looping && source_phase != 0) || (looping && source_phase >= source_length) {
            return Err(Invalid("clip source phase is outside its source interval"));
        }
        let source_offset_usize = usize::try_from(source_offset)
            .map_err(|_| Invalid("source offset exceeds addressable range"))?;
        let source_length_usize = usize::try_from(source_length)
            .map_err(|_| Invalid("source length exceeds addressable range"))?;
        Ok(Self {
            active: clip.active(),
            audio: None,
            start,
            end,
            looping,
            source_offset: source_offset_usize,
            source_length: source_length_usize,
            metadata: Some(Box::new(ClipMetadata {
                gain: clip.gain().linear(),
                source_phase,
                reversed: false,
                fade: (!fade.is_neutral()).then_some(fade),
                streamed: Some(source),
                sparse: None,
                event_fades: None,
                frame_view: None,
                section_cycle: None,
                musical_repeat: None,
            })),
        })
    }
}

/// Immutable control-side root/crop view for worker waveform preparation.
/// Audio retains the same PCM reservation as playback; never build summaries in render.
/// Section views retain the first source as an ownership anchor only. Their
/// destination waveform comes from `section_peaks`. Otherwise, without `repeat`,
/// the clip plays `audio[offset..offset + length)` once. With it,
/// the clip's `length` frames loop `audio[offset..offset + period)` from `phase`.
#[derive(Debug, Clone)]
pub struct PreparedAudioClipView {
    pub clip: hex_project::ClipId,
    pub section_peaks: Option<Arc<audio_transform::PeakSummary>>,
    pub audio: Audio,
    pub offset: u64,
    pub length: u64,
    pub repeat: Option<PreparedAudioRepeat>,
    /// Maps logical root frames to packed PCM for a non-repeating source.
    pub sparse: Option<Arc<SparseFrameMap>>,
    /// Unweighted destination bins for a musical outer fade, including before
    /// the first fade or after a reset. Empty means capture was unavailable.
    pub neutral_musical_peaks: Vec<PreparedAudioPeak>,
    /// Per-bin stereo mean-square energy paired with `neutral_musical_peaks`.
    pub neutral_musical_mean_squares: Vec<Frame>,
    /// True when every frame summarized into `neutral_musical_peaks` had identical L/R samples.
    pub neutral_musical_identical_channels: bool,
    /// Single-source transformed processing clock, before event and root fades.
    pub event_source_peaks: Option<Arc<audio_transform::PreparedEventSourcePeaks>>,
    /// Loop read of those event peaks when all musical occurrences share their
    /// processing root. This remains available before a baked instance fade.
    pub event_source_repeat: Option<PreparedAudioRepeat>,
    /// Per-occurrence source reads for a materialized forward musical view.
    pub event_source_occurrences: Option<Arc<audio_transform::PreparedEventOccurrences>>,
    /// Peak summaries for independent sources before their events.
    pub event_sources: Option<Arc<audio_transform::PreparedEventSources>>,
}

/// Exact extrema of one consecutive stereo destination range before outer
/// fade and clip gain. Bins partition the view's length as evenly as possible,
/// with one extra frame in each of the first `length % bins.len()` bins.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreparedAudioPeak {
    pub min: Frame,
    pub max: Frame,
}

/// Loop geometry of a prepared clip that plays a shared root instead of outer PCM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedAudioRepeat {
    pub offset: u64,
    pub period: u64,
    pub phase: u64,
}

impl PreparedAudioRepeat {
    pub(crate) fn from_clip(clip: &Clip) -> Option<Self> {
        clip.looping.then(|| Self {
            offset: clip.source_offset as u64,
            period: clip.source_length as u64,
            phase: clip.metadata.as_deref().map_or(0, |m| m.source_phase),
        })
    }
}
