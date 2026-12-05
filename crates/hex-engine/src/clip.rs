//! Validated tempo, audio buffer, clip scheduling, and prepared clip view types.
use crate::{
    Frame, Invalid, PreparedTrackMix, SparseFrameMap, StreamedSourceMetadata, audio_transform,
    pcm_arc,
};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub struct Tempo(f64);
impl Tempo {
    pub fn new(bpm: f64) -> Result<Self, Invalid> {
        if !bpm.is_finite() || bpm <= 0.0 {
            return Err(Invalid("tempo must be finite and positive"));
        }
        Ok(Self(bpm))
    }
    /// Convert quarter-note beats to frames, rounded to the nearest frame.
    pub fn frames_at(self, beats: f64, sample_rate: u32) -> Result<u64, Invalid> {
        if sample_rate == 0 || !beats.is_finite() || beats < 0.0 {
            return Err(Invalid("invalid beat position or sample rate"));
        }
        let frames = (beats * 60.0 / self.0 * f64::from(sample_rate)).round();
        if !frames.is_finite() || frames >= u64::MAX as f64 {
            return Err(Invalid("frame position overflow"));
        }
        Ok(frames as u64)
    }
}

#[derive(Debug, Clone)]
pub struct Audio {
    pub(crate) sample_rate: u32,
    pub(crate) frames: Arc<AudioData>,
    pub(crate) pcm_arc_receipt: Option<pcm_arc::PcmArcReceipt>,
}
#[derive(Debug)]
pub(crate) struct AudioData {
    pub(crate) values: Vec<Frame>,
    pub(crate) _derived: Option<audio_transform::Reservation>,
}
impl std::ops::Deref for AudioData {
    type Target = [Frame];
    fn deref(&self) -> &Self::Target {
        &self.values
    }
}
impl Audio {
    pub(crate) fn from_derived(
        sample_rate: u32,
        frames: Vec<Frame>,
        reservation: audio_transform::Reservation,
    ) -> Result<Self, Invalid> {
        if frames.is_empty() || !all_finite_frames(&frames) {
            return Err(Invalid("prepared audio must contain finite samples"));
        }
        Ok(Self {
            sample_rate,
            pcm_arc_receipt: None,
            frames: Arc::new(AudioData {
                values: frames,
                _derived: Some(reservation),
            }),
        })
    }
    /// Source rate; compilation currently requires an exact project-rate match.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    /// Shared immutable stereo PCM, available for import validation and analysis.
    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }
    /// Control-side capacity of the retained PCM buffer, in stereo frames.
    /// This excludes owner/graph metadata and is not a resource-admission proof.
    pub fn pcm_capacity_frames(&self) -> usize {
        self.frames.values.capacity()
    }
    /// True when two audio handles retain the same immutable PCM allocation.
    /// Exact retained PCM identity for control-side cache/summary reuse.
    pub fn shares_pcm_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.frames, &other.frames)
    }
    pub fn new(sample_rate: u32, frames: Vec<Frame>) -> Result<Self, Invalid> {
        if sample_rate == 0 || frames.is_empty() {
            return Err(Invalid("audio needs a sample rate and frames"));
        }
        if !all_finite_frames(&frames) {
            return Err(Invalid("audio must contain finite samples"));
        }
        Ok(Self {
            sample_rate,
            pcm_arc_receipt: None,
            frames: Arc::new(AudioData {
                values: frames,
                _derived: None,
            }),
        })
    }
}

/// Exact branchless finiteness check across stereo `f32` frames.
///
/// For any IEEE-754 `f32`, `(bits & 0x7f80_0000).wrapping_add(0x0080_0000)` sets
/// bit 31 if and only if the biased exponent is `0xff` (`±inf` or any `NaN`),
/// independent of FTZ/DAZ state.
#[inline]
pub fn all_finite_frames(frames: &[Frame]) -> bool {
    const EXP_MASK: u32 = 0x7f80_0000;
    const EXP_STEP: u32 = 0x0080_0000;
    const SIGN_BIT: u32 = 0x8000_0000;

    let samples = frames.as_flattened();
    let chunks = samples.chunks_exact(16);
    let remainder = chunks.remainder();
    let mut acc = [0_u32; 16];
    for chunk in chunks {
        for i in 0..16 {
            acc[i] |= (chunk[i].to_bits() & EXP_MASK).wrapping_add(EXP_STEP);
        }
    }
    let mut non_finite = 0_u32;
    for lane in acc {
        non_finite |= lane;
    }
    for &s in remainder {
        non_finite |= (s.to_bits() & EXP_MASK).wrapping_add(EXP_STEP);
    }
    (non_finite & SIGN_BIT) == 0
}

#[derive(Debug, Clone)]
pub struct Clip {
    pub(crate) active: bool,
    pub(crate) audio: Option<Audio>,
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) looping: bool,
    pub(crate) source_offset: usize,
    pub(crate) source_length: usize,
    pub(crate) metadata: Option<Box<ClipMetadata>>,
}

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

/// Control-owned uncommon playback state; neutral clips keep their compact stride.
#[derive(Debug, Clone)]
pub(crate) struct ClipMetadata {
    pub(crate) gain: f32,
    pub(crate) source_phase: u64,
    pub(crate) reversed: bool,
    pub(crate) fade: Option<hex_project::ClipFade>,
    pub(crate) streamed: Option<Arc<StreamedSourceMetadata>>,
    pub(crate) sparse: Option<Arc<SparseFrameMap>>,
    pub(crate) musical_repeat: Option<MusicalRepeat>,
}
impl Clip {
    /// The frame range outside which this clip never renders.
    pub(crate) fn index_bounds(&self) -> (u64, u64) {
        (self.start, self.end)
    }

    /// The timeline interval is [start, start + duration). Loops repeat the entire source.
    pub fn new(audio: Audio, start: u64, duration: u64, looping: bool) -> Result<Self, Invalid> {
        if duration == 0 {
            return Err(Invalid("clip duration must be positive"));
        }
        let source_length = audio.frames.len();
        Self::region_with_fade(
            audio,
            start,
            duration,
            0,
            source_length as u64,
            looping,
            hex_project::ClipFade::neutral(duration).map_err(|error| Invalid(error.0))?,
        )
    }
    /// Compile a validated source region without copying its PCM buffer.
    pub fn region(
        audio: Audio,
        start: u64,
        duration: u64,
        source_offset: u64,
        source_length: u64,
        looping: bool,
    ) -> Result<Self, Invalid> {
        if duration == 0 || source_length == 0 {
            return Err(Invalid("clip and source lengths must be positive"));
        }
        let fade = hex_project::ClipFade::neutral(duration).map_err(|error| Invalid(error.0))?;
        Self::region_with_fade(
            audio,
            start,
            duration,
            source_offset,
            source_length,
            looping,
            fade,
        )
    }

    /// Compile a validated source region and canonical fixed-domain envelope.
    pub fn region_with_fade(
        audio: Audio,
        start: u64,
        duration: u64,
        source_offset: u64,
        source_length: u64,
        looping: bool,
        fade: hex_project::ClipFade,
    ) -> Result<Self, Invalid> {
        if duration == 0 || source_length == 0 {
            return Err(Invalid("clip and source lengths must be positive"));
        }
        let end = start
            .checked_add(duration)
            .ok_or(Invalid("clip end overflow"))?;
        let source_end = source_offset
            .checked_add(source_length)
            .ok_or(Invalid("source end overflow"))?;
        if source_end > audio.frames.len() as u64 {
            return Err(Invalid("clip region exceeds audio"));
        }
        fade.validate_segment(duration)
            .map_err(|error| Invalid(error.0))?;
        let metadata = if fade.is_neutral() {
            None
        } else {
            Some(Box::new(ClipMetadata {
                gain: 1.0,
                source_phase: 0,
                reversed: false,
                fade: Some(fade),
                streamed: None,
                sparse: None,
                musical_repeat: None,
            }))
        };
        Ok(Self {
            active: true,
            audio: Some(audio),
            start,
            end,
            looping,
            source_offset: source_offset as usize,
            source_length: source_length as usize,
            metadata,
        })
    }
    /// Set the source-relative frame played at the clip's timeline start.
    /// One-shot clips require phase zero; loop phases must be inside the source region.
    /// This control-side builder may allocate/reclaim metadata; never call it in render.
    pub fn with_source_phase(mut self, phase: u64) -> Result<Self, Invalid> {
        if (!self.looping && phase != 0) || (self.looping && phase >= self.source_length as u64) {
            return Err(Invalid("clip source phase is outside its source interval"));
        }
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.source_phase = phase;
            if phase == 0
                && metadata.fade.is_none()
                && metadata.streamed.is_none()
                && metadata.sparse.is_none()
                && metadata.musical_repeat.is_none()
                && metadata.gain == 1.0
            {
                self.metadata = None;
            }
        } else if phase != 0 {
            self.metadata = Some(Box::new(ClipMetadata {
                gain: 1.0,
                source_phase: phase,
                reversed: false,
                fade: None,
                streamed: None,
                sparse: None,
                musical_repeat: None,
            }));
        }
        Ok(self)
    }

    /// Attach a validated constant-tempo beat-locked loop schedule on control.
    pub(crate) fn with_musical_repeat(mut self, repeat: MusicalRepeat) -> Result<Self, Invalid> {
        let root_len = self
            .audio
            .as_ref()
            .ok_or(Invalid("musical repeat requires resident audio"))?
            .frames
            .len() as u64;
        repeat.validate(self.start, root_len)?;
        self.looping = false;
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.source_phase = 0;
            metadata.musical_repeat = Some(repeat);
        } else {
            self.metadata = Some(Box::new(ClipMetadata {
                gain: 1.0,
                source_phase: 0,
                reversed: false,
                fade: None,
                streamed: None,
                sparse: None,
                musical_repeat: Some(repeat),
            }));
        }
        Ok(self)
    }
    /// Set the finite destination-clock envelope on control, outside render.
    /// Preserves source, gain, streamed and sparse metadata. This builder may
    /// allocate or reclaim metadata; never call it in the audio callback.
    pub fn with_fade(mut self, fade: hex_project::ClipFade) -> Result<Self, Invalid> {
        fade.validate_segment(self.end - self.start)
            .map_err(|error| Invalid(error.0))?;
        let fade = (!fade.is_neutral()).then_some(fade);
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.fade = fade;
            if fade.is_none()
                && metadata.source_phase == 0
                && !metadata.reversed
                && metadata.streamed.is_none()
                && metadata.sparse.is_none()
                && metadata.musical_repeat.is_none()
                && metadata.gain == 1.0
            {
                self.metadata = None;
            }
        } else if fade.is_some() {
            self.metadata = Some(Box::new(ClipMetadata {
                gain: 1.0,
                source_phase: 0,
                reversed: false,
                fade,
                streamed: None,
                sparse: None,
                musical_repeat: None,
            }));
        }
        Ok(self)
    }

    /// Control-side clip gain preparation, preserving the compact unity path.
    pub fn with_gain(self, gain: hex_project::ClipGain) -> Self {
        self.apply_linear_gain(gain.linear())
    }

    /// Control-side linear gain preparation for combined clip and uniform event gain.
    pub(crate) fn with_linear_gain(self, linear: f32) -> Result<Self, Invalid> {
        if !linear.is_finite() || linear < 0.0 {
            return Err(Invalid("clip gain must be finite and nonnegative"));
        }
        Ok(self.apply_linear_gain(linear))
    }

    fn apply_linear_gain(mut self, linear: f32) -> Self {
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.gain = linear;
            if linear == 1.0
                && metadata.source_phase == 0
                && metadata.fade.is_none()
                && metadata.streamed.is_none()
                && metadata.sparse.is_none()
                && metadata.musical_repeat.is_none()
            {
                self.metadata = None;
            }
        } else if linear != 1.0 {
            self.metadata = Some(Box::new(ClipMetadata {
                gain: linear,
                source_phase: 0,
                reversed: false,
                fade: None,
                streamed: None,
                sparse: None,
                musical_repeat: None,
            }));
        }
        self
    }

    pub(crate) fn sparse_region(
        audio: Audio,
        sparse: Arc<SparseFrameMap>,
        start: u64,
        duration: u64,
        source_offset: u64,
    ) -> Result<Self, Invalid> {
        let end = start
            .checked_add(duration)
            .ok_or(Invalid("clip end overflow"))?;
        let offset =
            usize::try_from(source_offset).map_err(|_| Invalid("sparse audio offset overflow"))?;
        let length =
            usize::try_from(duration).map_err(|_| Invalid("sparse audio duration overflow"))?;
        if length == 0
            || offset
                .checked_add(length)
                .is_none_or(|end| end > sparse.extent())
            || audio.frames().len() != sparse.packed_len()
        {
            return Err(Invalid("clip region exceeds sparse audio"));
        }
        Ok(Self {
            active: true,
            audio: Some(audio),
            start,
            end,
            looping: false,
            source_offset: offset,
            source_length: length,
            metadata: Some(Box::new(ClipMetadata {
                gain: 1.0,
                source_phase: 0,
                reversed: false,
                fade: None,
                streamed: None,
                sparse: Some(sparse),
                musical_repeat: None,
            })),
        })
    }

    pub(crate) fn at(&self, position: u64, source_phase: u64) -> Frame {
        if !self.active || position < self.start || position >= self.end {
            return [0.0; 2];
        }
        if let Some(repeat) = self.metadata.as_deref().and_then(|m| m.musical_repeat) {
            return self.audio.as_ref().map_or([0.0; 2], |audio| {
                repeat
                    .source_index(self.start, position)
                    .and_then(|index| audio.frames.get(index).copied())
                    .unwrap_or([0.0; 2])
            });
        }
        let offset = position - self.start;
        let length = self.source_length as u64;
        if !self.looping && offset >= length {
            return [0.0; 2];
        }
        let source_offset = if !self.looping {
            offset
        } else {
            let relative = offset % length;
            if source_phase == 0 {
                relative
            } else {
                let until_wrap = length - source_phase;
                if relative >= until_wrap {
                    relative - until_wrap
                } else {
                    relative + source_phase
                }
            }
        };
        self.audio.as_ref().map_or([0.0; 2], |audio| {
            let index = self.source_offset + source_offset as usize;
            if let Some(map) = self.metadata.as_ref().and_then(|m| m.sparse.as_ref()) {
                return map
                    .packed_index(index)
                    .map_or([0.0; 2], |i| audio.frames[i]);
            }
            audio.frames[index]
        })
    }

    /// Pure precondition check matching [`Self::render_neutral_overwrite`],
    /// used to verify wide offline wave blocks before mutating any PDC edges.
    pub(crate) fn can_render_neutral_overwrite(
        &self,
        position: u64,
        phase: u64,
        len: usize,
    ) -> bool {
        if !self.active {
            return false;
        }
        if let Some(metadata) = self.metadata.as_deref()
            && (metadata.gain != 1.0
                || metadata.reversed
                || metadata.fade.is_some()
                || metadata.sparse.is_some()
                || metadata.musical_repeat.is_some())
        {
            return false;
        }
        let Some(request_end) = position.checked_add(len as u64) else {
            return false;
        };
        if request_end > self.end {
            return false;
        }
        let Some(source) = self.audio.as_ref().and_then(|audio| {
            self.source_offset
                .checked_add(self.source_length)
                .and_then(|end| audio.frames().get(self.source_offset..end))
        }) else {
            return false;
        };
        let Ok(length) = u64::try_from(source.len()) else {
            return false;
        };
        if length == 0 || phase >= length {
            return false;
        }
        let Some(relative) = position.checked_sub(self.start) else {
            return false;
        };
        let offset = if self.looping {
            let relative = relative % length;
            let until_wrap = length - phase;
            if relative >= until_wrap {
                relative - until_wrap
            } else {
                relative + phase
            }
        } else {
            relative
        };
        let Ok(index) = usize::try_from(offset) else {
            return false;
        };
        index < source.len() && (self.looping || len <= source.len() - index)
    }

    // Track supplies an intersected, neutral, uncaptured interval. Admit the
    // source view before writing, then visit each contiguous piece in order.
    // No PCM owner is cloned or reclaimed, and no position modulo is needed
    // inside the per-frame mix loop.
    /// Overwrite `output` with this clip's unity-gain samples normalized as
    /// `0.0 + sample` (0-ULP bit-identical to zeroing `output` and calling
    /// `render_neutral_additive` with `PreparedTrackMix::identity()`), avoiding
    /// both the leading `bzero` and the read-modify-write of `output`.
    pub(crate) fn render_neutral_overwrite(
        &self,
        position: u64,
        phase: u64,
        mut output: &mut [Frame],
    ) -> bool {
        if !self.active {
            return false;
        }
        if let Some(metadata) = self.metadata.as_deref()
            && (metadata.gain != 1.0
                || metadata.reversed
                || metadata.fade.is_some()
                || metadata.sparse.is_some()
                || metadata.musical_repeat.is_some())
        {
            return false;
        }
        let Some(request_end) = position.checked_add(output.len() as u64) else {
            return false;
        };
        if request_end > self.end {
            return false;
        }
        let Some(source) = self.audio.as_ref().and_then(|audio| {
            self.source_offset
                .checked_add(self.source_length)
                .and_then(|end| audio.frames().get(self.source_offset..end))
        }) else {
            return false;
        };
        let Ok(length) = u64::try_from(source.len()) else {
            return false;
        };
        if length == 0 || phase >= length {
            return false;
        }
        let Some(relative) = position.checked_sub(self.start) else {
            return false;
        };
        let offset = if self.looping {
            let relative = relative % length;
            let until_wrap = length - phase;
            if relative >= until_wrap {
                relative - until_wrap
            } else {
                relative + phase
            }
        } else {
            relative
        };
        let Ok(mut index) = usize::try_from(offset) else {
            return false;
        };
        if index >= source.len() || (!self.looping && output.len() > source.len() - index) {
            return false;
        }
        while !output.is_empty() {
            let available = &source[index..];
            let count = output.len().min(available.len());
            let (chunk, tail) = output.split_at_mut(count);
            for (destination, &sample) in chunk
                .as_flattened_mut()
                .iter_mut()
                .zip(available[..count].as_flattened())
            {
                *destination = 0.0 + sample;
            }
            output = tail;
            index = 0;
        }
        true
    }

    pub(crate) fn render_neutral_additive(
        &self,
        position: u64,
        phase: u64,
        mut output: &mut [Frame],
        mix: PreparedTrackMix,
    ) -> bool {
        if self
            .metadata
            .as_deref()
            .is_some_and(|m| m.musical_repeat.is_some())
        {
            return false;
        }
        let Some(source) = self.audio.as_ref().and_then(|audio| {
            self.source_offset
                .checked_add(self.source_length)
                .and_then(|end| audio.frames().get(self.source_offset..end))
        }) else {
            return false;
        };
        let Ok(length) = u64::try_from(source.len()) else {
            return false;
        };
        if length == 0 || phase >= length {
            return false;
        }
        let Some(relative) = position.checked_sub(self.start) else {
            return false;
        };
        let offset = if self.looping {
            let relative = relative % length;
            let until_wrap = length - phase;
            if relative >= until_wrap {
                relative - until_wrap
            } else {
                relative + phase
            }
        } else {
            relative
        };
        let Ok(mut index) = usize::try_from(offset) else {
            return false;
        };
        if index >= source.len() || (!self.looping && output.len() > source.len() - index) {
            return false;
        }
        // All refusal paths precede mixing, so the caller can retain its
        // established scalar fallback without adding any frame twice.
        if let Some([gl, gr]) = mix.direct_channel_gains() {
            if gl == 1.0 && gr == 1.0 {
                while !output.is_empty() {
                    let available = &source[index..];
                    let count = output.len().min(available.len());
                    let (chunk, tail) = output.split_at_mut(count);
                    for (destination, &sample) in chunk
                        .as_flattened_mut()
                        .iter_mut()
                        .zip(available[..count].as_flattened())
                    {
                        *destination += sample;
                    }
                    output = tail;
                    index = 0;
                }
                return true;
            }
            if gl == gr {
                while !output.is_empty() {
                    let available = &source[index..];
                    let count = output.len().min(available.len());
                    let (chunk, tail) = output.split_at_mut(count);
                    for (destination, &sample) in chunk
                        .as_flattened_mut()
                        .iter_mut()
                        .zip(available[..count].as_flattened())
                    {
                        *destination += sample * gl;
                    }
                    output = tail;
                    index = 0;
                }
                return true;
            }
        }
        while !output.is_empty() {
            let available = &source[index..];
            let count = output.len().min(available.len());
            let (chunk, tail) = output.split_at_mut(count);
            for (destination, sample) in chunk.iter_mut().zip(available) {
                mix.add_frame(destination, *sample);
            }
            output = tail;
            index = 0;
        }
        true
    }

    /// Build a clip backed by a validated generation-scoped streamed source.
    pub fn streamed_region(
        source: Arc<StreamedSourceMetadata>,
        start: u64,
        duration: u64,
        source_offset: u64,
        source_length: u64,
        looping: bool,
    ) -> Result<Self, Invalid> {
        let fade = hex_project::ClipFade::neutral(duration).map_err(|error| Invalid(error.0))?;
        Self::streamed_region_with_fade(
            source,
            start,
            duration,
            source_offset,
            source_length,
            looping,
            fade,
        )
    }

    /// Build a reverse-reading streamed region. This is a playback boundary;
    /// it does not admit or change any saved clip edit.
    pub fn streamed_region_reversed(
        source: Arc<StreamedSourceMetadata>,
        start: u64,
        duration: u64,
        source_offset: u64,
        source_length: u64,
        looping: bool,
    ) -> Result<Self, Invalid> {
        let fade = hex_project::ClipFade::neutral(duration).map_err(|error| Invalid(error.0))?;
        Self::streamed_region_reversed_with_fade(
            source,
            start,
            duration,
            source_offset,
            source_length,
            looping,
            fade,
        )
    }

    /// Build a reverse-reading streamed region with a destination fade.
    pub fn streamed_region_reversed_with_fade(
        source: Arc<StreamedSourceMetadata>,
        start: u64,
        duration: u64,
        source_offset: u64,
        source_length: u64,
        looping: bool,
        fade: hex_project::ClipFade,
    ) -> Result<Self, Invalid> {
        let mut clip = Self::streamed_region_with_fade(
            source,
            start,
            duration,
            source_offset,
            source_length,
            looping,
            fade,
        )?;
        if let Some(metadata) = clip.metadata.as_mut() {
            metadata.reversed = true;
        }
        Ok(clip)
    }

    /// Build a streamed clip with the canonical fixed-domain fade envelope.
    pub fn streamed_region_with_fade(
        source: Arc<StreamedSourceMetadata>,
        start: u64,
        duration: u64,
        source_offset: u64,
        source_length: u64,
        looping: bool,
        fade: hex_project::ClipFade,
    ) -> Result<Self, Invalid> {
        if duration == 0 || source_length == 0 {
            return Err(Invalid("clip and source lengths must be positive"));
        }
        let end = start
            .checked_add(duration)
            .ok_or(Invalid("clip end overflow"))?;
        let source_end = source_offset
            .checked_add(source_length)
            .ok_or(Invalid("source end overflow"))?;
        if source_end > source.playback_frames() {
            return Err(Invalid("clip region exceeds streamed source"));
        }
        fade.validate_segment(duration)
            .map_err(|error| Invalid(error.0))?;
        Ok(Self {
            active: true,
            audio: None,
            start,
            end,
            looping,
            source_offset: usize::try_from(source_offset)
                .map_err(|_| Invalid("source offset exceeds addressable range"))?,
            source_length: usize::try_from(source_length)
                .map_err(|_| Invalid("source length exceeds addressable range"))?,
            metadata: Some(Box::new(ClipMetadata {
                gain: 1.0,
                source_phase: 0,
                reversed: false,
                fade: (!fade.is_neutral()).then_some(fade),
                streamed: Some(source),
                sparse: None,
                musical_repeat: None,
            })),
        })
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
            .is_none_or(|audio| audio.sample_rate == sample_rate)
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
        if source_end > audio.frames.len() as u64 {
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
                musical_repeat: None,
            })),
        })
    }
}

/// Immutable control-side root/crop view for worker waveform preparation.
/// Audio retains the same PCM reservation as playback; never build summaries in render.
/// Without `repeat`, the clip plays `audio[offset..offset + length)` once. With it,
/// the clip's `length` frames loop `audio[offset..offset + period)` from `phase`.
#[derive(Debug, Clone)]
pub struct PreparedAudioClipView {
    pub clip: hex_project::ClipId,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tempo_and_invalid_positions() {
        let tempo = Tempo::new(120.0).unwrap();
        assert_eq!(tempo.frames_at(4.0, 48_000).unwrap(), 96_000);
        assert!(Tempo::new(f64::NAN).is_err());
        assert!(Tempo::new(0.0).is_err());
        assert!(tempo.frames_at(-1.0, 48_000).is_err());
        assert!(tempo.frames_at(f64::MAX, 48_000).is_err());
    }

    #[test]
    fn audio_and_clip_reject_bad_sources_and_overflow() {
        assert!(Audio::new(0, vec![[0.0; 2]]).is_err());
        assert!(Audio::new(48_000, vec![[f32::INFINITY; 2]]).is_err());
        let a = Audio::new(44_100, vec![[0.0; 2]]).unwrap();
        assert!(Clip::new(a, u64::MAX, 1, false).is_err());
    }

    #[test]
    fn direct_resident_matches_chained_builders_and_preserves_compact_metadata() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
        let hex_project::Created::Imported { track, .. } = editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::ImportAudioTrack {
                    name: "a".into(),
                    path: "a.wav".into(),
                    sample_rate: 48_000,
                    frames: 64,
                },
            ))
            .unwrap()
        else {
            panic!("expected imported track");
        };
        let audio = Audio::new(48_000, vec![[0.25, -0.25]; 64]).unwrap();
        let plain_clip = &editor.project().track(track).unwrap().clips()[0];
        let direct = Clip::direct_resident(audio.clone(), plain_clip).unwrap();
        assert!(direct.metadata.is_none());
        assert_eq!(direct.active, plain_clip.active());
        assert_eq!(direct.start, plain_clip.start());
        assert_eq!(direct.end, plain_clip.start() + plain_clip.duration());
        assert!(direct.matches_sample_rate(48_000));
        assert!(!direct.matches_sample_rate(44_100));

        // Non-unity gain and non-zero fade allocate compact metadata matching the chained builders.
        let clip_id = plain_clip.id();
        editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::SetAudioClipGain {
                    clip: clip_id,
                    millidb: -6000,
                },
            ))
            .unwrap();
        editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::SetClipFades {
                    clip: clip_id,
                    fade_in: 8,
                    fade_out: 8,
                },
            ))
            .unwrap();
        editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::SetClipActive {
                    clip: clip_id,
                    active: false,
                },
            ))
            .unwrap();
        let edited = &editor.project().track(track).unwrap().clips()[0];
        let direct = Clip::direct_resident(audio.clone(), edited).unwrap();
        let mut chained = Clip::region_with_fade(
            audio.clone(),
            edited.start(),
            edited.duration(),
            edited.source_offset(),
            edited.source_length(),
            edited.looping(),
            edited.fade(),
        )
        .unwrap()
        .with_gain(edited.gain())
        .with_source_phase(edited.source_phase())
        .unwrap();
        chained.active = edited.active();
        assert_eq!(direct.active, chained.active);
        assert_eq!(direct.start, chained.start);
        assert_eq!(direct.end, chained.end);
        let dm = direct.metadata.as_deref().unwrap();
        let cm = chained.metadata.as_deref().unwrap();
        assert_eq!(dm.gain, cm.gain);
        assert_eq!(dm.source_phase, cm.source_phase);
        assert_eq!(dm.fade, cm.fade);

        // Reject audio shorter than clip source region.
        let short_audio = Audio::new(48_000, vec![[0.0; 2]; 16]).unwrap();
        assert!(Clip::direct_resident(short_audio, edited).is_err());
    }

    #[test]
    fn render_neutral_additive_fast_paths_match_scalar_add_frame_bitwise() {
        let pcm: Vec<Frame> = (0..19)
            .map(|i| {
                if i == 3 {
                    [-0.0, 0.0]
                } else {
                    [(i as f32 - 9.0) * 0.125, (9.0 - i as f32) * 0.0625]
                }
            })
            .collect();
        let audio = Audio::new(48_000, pcm).unwrap();
        let clip = Clip::new(audio, 10, 128, true).unwrap();
        for mix in [
            PreparedTrackMix::identity(),
            PreparedTrackMix::new(0.5, 0.0, false).unwrap(),
            PreparedTrackMix::new(0.75, 0.5, false).unwrap(),
            PreparedTrackMix::new(1.0, 0.0, true).unwrap(),
        ] {
            let mut got = [[0.0_f32, -0.0_f32]; 64];
            let mut expected = got;
            assert!(clip.render_neutral_additive(17, 5, &mut got, mix));
            for (i, dst) in expected.iter_mut().enumerate() {
                let sample = clip.at(17 + i as u64, 5);
                mix.add_frame(dst, sample);
            }
            assert_eq!(
                got.map(|f| [f[0].to_bits(), f[1].to_bits()]),
                expected.map(|f| [f[0].to_bits(), f[1].to_bits()]),
                "mix={mix:?}"
            );
        }
    }

    #[test]
    fn render_neutral_overwrite_matches_zeroed_additive_bitwise() {
        let pcm: Vec<Frame> = (0..19)
            .map(|i| {
                if i == 3 {
                    [-0.0, 0.0]
                } else {
                    [(i as f32 - 9.0) * 0.125, (9.0 - i as f32) * 0.0625]
                }
            })
            .collect();
        let audio = Audio::new(48_000, pcm).unwrap();
        for (looping, start, len, req_start, req_len) in [
            (false, 10_u64, 19_u64, 12_u64, 14_usize),
            (true, 10_u64, 128_u64, 17_u64, 64_usize),
        ] {
            let clip = Clip::new(audio.clone(), start, len, looping).unwrap();
            let mut got = vec![[123.0_f32, -456.0_f32]; req_len];
            let mut expected = vec![[0.0_f32; 2]; req_len];
            assert!(clip.render_neutral_overwrite(req_start, 5, &mut got));
            assert!(clip.render_neutral_additive(
                req_start,
                5,
                &mut expected,
                PreparedTrackMix::identity(),
            ));
            assert_eq!(
                got.iter()
                    .map(|f| [f[0].to_bits(), f[1].to_bits()])
                    .collect::<Vec<_>>(),
                expected
                    .iter()
                    .map(|f| [f[0].to_bits(), f[1].to_bits()])
                    .collect::<Vec<_>>(),
                "looping={looping}"
            );
        }

        // Rejects non-neutral gain clips and out-of-range requests without mutating output.
        let scaled = Clip::new(audio, 10, 19, false)
            .unwrap()
            .with_gain(hex_project::ClipGain::new(-6000).unwrap());
        let mut untouched = [[9.0_f32, -9.0_f32]; 8];
        assert!(!scaled.render_neutral_overwrite(10, 0, &mut untouched));
        assert_eq!(untouched, [[9.0_f32, -9.0_f32]; 8]);
    }

    #[test]
    fn all_finite_frames_covers_simd_lanes_edge_values_and_tail_remainder() {
        let edge_values = [
            0.0_f32,
            -0.0_f32,
            f32::MIN_POSITIVE,
            -f32::MIN_POSITIVE,
            f32::from_bits(1),
            f32::from_bits(0x8000_0001),
            f32::from_bits(0x007f_ffff),
            f32::MAX,
            f32::MIN,
        ];
        let base: Vec<Frame> = (0..13)
            .map(|i| {
                [
                    edge_values[i % edge_values.len()],
                    edge_values[(i + 3) % edge_values.len()],
                ]
            })
            .collect();
        assert!(Audio::new(48_000, base.clone()).is_ok());

        let non_finites = [
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            f32::from_bits(0x7f80_0001), // signaling NaN
            f32::from_bits(0xffff_ffff), // negative quiet NaN
        ];
        // Exercise every SIMD lane (0..16) and remainder lane (16..26).
        for sample_idx in 0..(base.len() * 2) {
            let bad = non_finites[sample_idx % non_finites.len()];
            let mut frames = base.clone();
            frames[sample_idx / 2][sample_idx % 2] = bad;
            assert!(
                Audio::new(48_000, frames).is_err(),
                "expected non-finite sample at flat index {sample_idx} ({bad:?}) to be rejected"
            );
        }
    }
}
