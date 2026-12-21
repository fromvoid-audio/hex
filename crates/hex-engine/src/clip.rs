//! Validated tempo, audio buffer, clip scheduling, and prepared clip view types.
use crate::{
    Audio, Frame, Invalid, PreparedTrackMix, SparseFrameMap, StreamedSourceMetadata,
    audio_transform,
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

pub(crate) fn audio_from_derived(
    sample_rate: u32,
    frames: Vec<Frame>,
    reservation: audio_transform::Reservation,
) -> Result<Audio, Invalid> {
    Audio::from_custody(sample_rate, frames, Box::new(reservation)).map_err(Invalid::from)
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

mod views;
pub(crate) use views::{FrameView, MusicalRepeat};
pub use views::{PreparedAudioClipView, PreparedAudioPeak, PreparedAudioRepeat};

/// The last read of a repeated section program indexes the remaining span.
/// Its preceding reads are contiguous in the track's stored order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SectionCycle {
    pub(crate) count: usize,
    pub(crate) end: u64,
}

impl SectionCycle {
    pub(crate) fn at_end(parent: &hex_project::Clip, end: u64) -> Option<Self> {
        if !parent.repeats()
            || !parent.has_retained_audio_roots()
            || end
                != parent
                    .start()
                    .checked_add(parent.audio_edit()?.domain.clock.length())?
        {
            return None;
        }
        Some(Self {
            count: parent.audio_sections()?.len(),
            end: parent.start().checked_add(parent.duration())?,
        })
    }
}

/// A complete forward read can apply cut envelopes directly, even when the
/// recording is too large to materialize. Keep only the bounded event table.
#[derive(Clone, Debug)]
pub(crate) struct EventFades(pub(crate) Arc<[hex_project::AudioEvent]>);

impl EventFades {
    pub(crate) fn events(clip: &hex_project::Clip) -> Option<&[hex_project::AudioEvent]> {
        if clip.duration() <= hex_project::MAX_AUDIO_DOMAIN_FRAMES {
            return None;
        }
        let edit = clip.audio_edit()?;
        edit.direct_frame_event_gain(clip)?;
        let events = &edit.domain.events.as_ref()?.events;
        events.iter().any(|e| e.fade.is_some()).then_some(events)
    }

    pub(crate) fn allocation_bytes(count: usize) -> Option<usize> {
        let (payload, overhead) =
            crate::owned_shared::OwnedShared::<[hex_project::AudioEvent]>::declared_slice_parts(
                count,
            )?;
        payload.checked_add(overhead)
    }

    pub(crate) fn new(clip: &hex_project::Clip) -> Option<Self> {
        Self::events(clip).map(|events| Self(Arc::from(events)))
    }

    pub(crate) fn gain_at(&self, frame: u64) -> f32 {
        let index = self.0.partition_point(|event| event.end <= frame);
        self.0
            .get(index)
            .and_then(|event| event.fade)
            .map_or(1.0, |fade| {
                fade.shape().gain_at(frame - fade.source_start())
            })
    }
}

/// Control-owned uncommon playback state; neutral clips keep their compact stride.
#[derive(Debug, Clone)]
pub(crate) struct ClipMetadata {
    pub(crate) gain: f32,
    pub(crate) source_phase: u64,
    pub(crate) reversed: bool,
    pub(crate) fade: Option<hex_project::ClipFade>,
    pub(crate) event_fades: Option<EventFades>,
    pub(crate) streamed: Option<Arc<StreamedSourceMetadata>>,
    pub(crate) sparse: Option<Arc<SparseFrameMap>>,
    pub(crate) frame_view: Option<FrameView>,
    pub(crate) section_cycle: Option<SectionCycle>,
    pub(crate) musical_repeat: Option<crate::audio_transform::RepeatSchedule>,
}

impl Default for ClipMetadata {
    fn default() -> Self {
        Self {
            gain: 1.0,
            source_phase: 0,
            reversed: false,
            fade: None,
            event_fades: None,
            streamed: None,
            sparse: None,
            frame_view: None,
            section_cycle: None,
            musical_repeat: None,
        }
    }
}

impl ClipMetadata {
    fn is_neutral(&self) -> bool {
        self.source_phase == 0
            && !self.reversed
            && self.fade.is_none()
            && self.event_fades.is_none()
            && self.streamed.is_none()
            && self.sparse.is_none()
            && self.frame_view.is_none()
            && self.section_cycle.is_none()
            && self.musical_repeat.is_none()
            && self.gain == 1.0
    }
}
impl Clip {
    /// Move the prepared read without changing its captured processing clock.
    pub(crate) fn place_section(&mut self, start: u64) -> Result<(), Invalid> {
        let duration = self
            .end
            .checked_sub(self.start)
            .ok_or(Invalid("invalid audio section"))?;
        self.end = start
            .checked_add(duration)
            .ok_or(Invalid("audio section placement overflow"))?;
        if let Some(repeat) = self
            .metadata
            .as_mut()
            .and_then(|m| m.musical_repeat.as_mut())
        {
            repeat.relocate(self.start, start);
        }
        self.start = start;
        Ok(())
    }

    /// The frame range outside which this clip never renders.
    pub(crate) fn index_bounds(&self) -> (u64, u64) {
        (
            self.start,
            self.metadata
                .as_ref()
                .and_then(|m| m.section_cycle)
                .map_or(self.end, |cycle| cycle.end),
        )
    }

    /// The timeline interval is [start, start + duration). Loops repeat the entire source.
    pub fn new(audio: Audio, start: u64, duration: u64, looping: bool) -> Result<Self, Invalid> {
        if duration == 0 {
            return Err(Invalid("clip duration must be positive"));
        }
        let source_length = audio.frames().len();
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
        if source_end > audio.frames().len() as u64 {
            return Err(Invalid("clip region exceeds audio"));
        }
        fade.validate_segment(duration)
            .map_err(|error| Invalid(error.0))?;
        let metadata = if fade.is_neutral() {
            None
        } else {
            Some(Box::new(ClipMetadata {
                fade: Some(fade),
                ..Default::default()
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
            if metadata.is_neutral() {
                self.metadata = None;
            }
        } else if phase != 0 {
            self.metadata = Some(Box::new(ClipMetadata {
                source_phase: phase,
                ..Default::default()
            }));
        }
        Ok(self)
    }

    /// Attach a validated repeat schedule on control.
    pub(crate) fn with_musical_repeat(
        mut self,
        repeat: impl Into<crate::audio_transform::RepeatSchedule>,
    ) -> Result<Self, Invalid> {
        let root_len = self
            .audio
            .as_ref()
            .ok_or(Invalid("musical repeat requires resident audio"))?
            .frames()
            .len() as u64;
        let repeat = repeat.into();
        repeat.validate(self.start, root_len)?;
        self.looping = false;
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.source_phase = 0;
            metadata.musical_repeat = Some(repeat);
        } else {
            self.metadata = Some(Box::new(ClipMetadata {
                musical_repeat: Some(repeat),
                ..Default::default()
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
            if metadata.is_neutral() {
                self.metadata = None;
            }
        } else if fade.is_some() {
            self.metadata = Some(Box::new(ClipMetadata {
                fade,
                ..Default::default()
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
            if metadata.is_neutral() {
                self.metadata = None;
            }
        } else if linear != 1.0 {
            self.metadata = Some(Box::new(ClipMetadata {
                gain: linear,
                ..Default::default()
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
                sparse: Some(sparse),
                ..Default::default()
            })),
        })
    }

    pub(crate) fn at(&self, position: u64, source_phase: u64) -> Frame {
        self.read_at(position, source_phase, true)
    }
    pub(crate) fn read_at(
        &self,
        position: u64,
        source_phase: u64,
        apply_repeat_fade: bool,
    ) -> Frame {
        if !self.active || position < self.start || position >= self.end {
            return [0.0; 2];
        }
        if let Some(repeat) = self
            .metadata
            .as_deref()
            .and_then(|m| m.musical_repeat.as_ref())
        {
            return self.audio.as_ref().map_or([0.0; 2], |audio| {
                repeat.sample(self.start, position, audio.frames(), apply_repeat_fade)
            });
        }
        let offset = position - self.start;
        if let Some(view) = self.metadata.as_deref().and_then(|m| m.frame_view) {
            return view
                .span(offset)
                .and_then(|(frame, _)| {
                    self.audio
                        .as_ref()?
                        .frames()
                        .get(self.source_offset + frame as usize)
                })
                .copied()
                .unwrap_or([0.0; 2]);
        }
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
                    .map_or([0.0; 2], |i| audio.frames()[i]);
            }
            let sample = audio.frames()[index];
            if let Some(fades) = self.metadata.as_ref().and_then(|m| m.event_fades.as_ref()) {
                let gain = fades.gain_at(offset);
                return sample.map(|channel| channel * gain);
            }
            sample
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
                || metadata.event_fades.is_some()
                || metadata.sparse.is_some()
                || metadata.frame_view.is_some()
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
                || metadata.event_fades.is_some()
                || metadata.sparse.is_some()
                || metadata.frame_view.is_some()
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
        if self.metadata.as_deref().is_some_and(|m| {
            m.event_fades.is_some() || m.frame_view.is_some() || m.musical_repeat.is_some()
        }) {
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
                fade: (!fade.is_neutral()).then_some(fade),
                streamed: Some(source),
                ..Default::default()
            })),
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

    #[test]
    fn reversed_metadata_survives_neutral_phase_and_unity_gain_updates() {
        let audio = Audio::new(48_000, vec![[0.25, -0.25]; 8]).unwrap();
        let mut clip = Clip::region(audio, 0, 8, 0, 8, true).unwrap();
        clip.metadata = Some(Box::new(ClipMetadata {
            reversed: true,
            ..Default::default()
        }));
        let clip = clip
            .with_source_phase(0)
            .unwrap()
            .with_gain(hex_project::ClipGain::UNITY);
        assert!(
            clip.metadata.as_ref().is_some_and(|m| m.reversed),
            "reversed flag must survive neutral phase and unity gain"
        );
    }
}
