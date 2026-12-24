//! Destination-only fade finalization after the source program's last read.
//! Clock-aligned repeats use one scalar envelope. Retimed repeats use the
//! prepared schedule. Other musical fades use bounded PCM on control.
use super::cache_store::{Entry, EntryKey};
use super::preview_peaks::{
    PeakBins, PeakSummary, PreparedEventOccurrences, PreparedEventSourcePeaks,
};
use super::{AudioClipEdit, AudioTransformPreparation, Clip, Invalid};
use crate::{PreparedAudioPeak, PreparedAudioRepeat};
use hex_project::{
    Asset, AudioClipFadeClock, AudioDomainClock, ClipFade, MAX_AUDIO_DOMAIN_FRAMES,
    ProjectedOuterAudioFade, TempoMap,
};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(super) struct MusicalOuterFadeCache<'a> {
    pub(super) tempo_map: &'a TempoMap,
    pub(super) edit: &'a AudioClipEdit,
    pub(super) asset: &'a Asset,
}

#[derive(Clone, Copy)]
pub(super) enum OuterPlaybackFade<'a> {
    Frame(ClipFade),
    Scheduled,
    Musical {
        projected: &'a ProjectedOuterAudioFade<'a>,
        cache: Option<MusicalOuterFadeCache<'a>>,
    },
}

impl<'a> OuterPlaybackFade<'a> {
    #[cfg(test)]
    pub(super) fn musical_uncached(projected: &'a ProjectedOuterAudioFade<'a>) -> Self {
        Self::Musical {
            projected,
            cache: None,
        }
    }

    pub(super) fn projected_cached(
        outer: Option<&'a ProjectedOuterAudioFade<'a>>,
        target: super::view::ViewCompileTarget<'a>,
    ) -> Result<Option<Self>, Invalid> {
        let Some(fade) = outer else {
            return Ok(None);
        };
        if matches!(target.edit.domain.clock, AudioDomainClock::Frames(_)) {
            return Ok(Some(Self::Frame(fade.frame_playback_envelope()?)));
        }
        if let Some(envelope) = fade.repeat_playback_envelope() {
            return Ok(Some(Self::Frame(envelope)));
        }
        if fade.has_repeat_clock() && !fade.is_neutral() {
            return Ok(Some(Self::Scheduled));
        }
        Ok(Some(Self::Musical {
            projected: fade,
            cache: Some(MusicalOuterFadeCache {
                tempo_map: target.tempo_map,
                edit: target.edit,
                asset: target.asset,
            }),
        }))
    }

    pub(super) fn admit(self, duration: u64, resident: bool) -> Result<(), Invalid> {
        if let Self::Musical {
            projected: fade, ..
        } = self
            && !fade.is_neutral()
        {
            if !resident {
                return Err(Invalid("musical outer fade requires resident audio"));
            }
            if duration == 0 || duration > MAX_AUDIO_DOMAIN_FRAMES {
                return Err(Invalid(
                    "musical outer fade exceeds bounded preparation frames",
                ));
            }
        }
        Ok(())
    }
}

/// A materialized output consumes one additional finite frame pass and buffer.
pub(crate) fn materializes_musical_outer_fade(
    clip: &hex_project::Clip,
    tempo: &TempoMap,
) -> Result<bool, Invalid> {
    let Some(edit) = clip.audio_edit() else {
        return Ok(false);
    };
    Ok(edit.domain.fade_clock == AudioClipFadeClock::Outer
        && matches!(edit.domain.clock, AudioDomainClock::Beats(_))
        && !edit.domain.fade.is_neutral()
        && clip
            .projected_outer_fade(tempo)?
            .is_some_and(|fade| !fade.has_repeat_clock()))
}

/// The collecting Arrangement compile owns this slot for one destination clip.
#[derive(Default)]
pub(crate) struct MusicalPeakCapture {
    limit: usize,
    pub(crate) destination: Vec<PreparedAudioPeak>,
    pub(crate) destination_mean_squares: Vec<crate::Frame>,
    pub(crate) destination_identical_channels: bool,
    pub(crate) event_source: Option<Arc<PreparedEventSourcePeaks>>,
    pub(crate) event_source_repeat: Option<PreparedAudioRepeat>,
    pub(crate) event_source_occurrences: Option<Arc<PreparedEventOccurrences>>,
}

impl AudioTransformPreparation {
    /// Optional control-side read for the first musical fade or a neutral
    /// reset. Uses the same bins and destination samples as the bake.
    pub(crate) fn capture_unbaked_musical_peaks(
        &self,
        clip: &Clip,
        limit: usize,
        remaining_frames: &mut u64,
    ) -> PeakSummary {
        let duration = clip.end - clip.start;
        if duration > *remaining_frames || clip.audio.is_none() {
            return PeakSummary::default();
        }
        // Read dry PCM before both scalar and retimed playback envelopes.
        let phase = match resident_phase(clip) {
            Some(phase) => phase,
            None => return PeakSummary::default(),
        };
        let Ok(length) = usize::try_from(duration) else {
            return PeakSummary::default();
        };
        if self.cancelled() {
            return PeakSummary::default();
        }
        if let Some(summary) = self
            .dry_peaks
            .borrow_mut()
            .get(clip, phase, length.min(limit))
        {
            *remaining_frames -= duration;
            return summary;
        }
        let Some(mut peaks) = PeakBins::new(length, limit) else {
            return PeakSummary::default();
        };
        *remaining_frames -= duration;
        for (index, frame) in (clip.start..clip.end).enumerate() {
            if index != 0 && index % 1024 == 0 && self.cancelled() {
                return PeakSummary::default();
            }
            peaks.observe(index, clip.read_at(frame, phase, false));
        }
        let summary = peaks.into_summary();
        self.dry_peaks
            .borrow_mut()
            .insert(clip, phase, &summary, self.entry_limit);
        summary
    }

    /// Collect an optional display sidecar from the existing bake pass. A failed
    /// or non-materializing compile produces no peaks and keeps no scratch.
    pub(crate) fn capture_musical_peaks<T>(
        &self,
        limit: usize,
        prepare: impl FnOnce() -> Result<T, Invalid>,
    ) -> Result<(T, MusicalPeakCapture), Invalid> {
        let capture = MusicalPeakCapture {
            limit,
            ..MusicalPeakCapture::default()
        };
        let previous = self.musical_peak_capture.replace(Some(capture));
        let prepared = prepare();
        let capture = self.musical_peak_capture.replace(previous);
        prepared.map(|prepared| (prepared, capture.unwrap_or_default()))
    }

    pub(super) fn finish_outer_fade(
        &self,
        clip: Clip,
        fade: Option<OuterPlaybackFade<'_>>,
    ) -> Result<Clip, Invalid> {
        match fade {
            Some(OuterPlaybackFade::Frame(fade)) => clip.with_fade(fade),
            Some(OuterPlaybackFade::Musical { projected, cache }) if !projected.is_neutral() => {
                self.materialize_musical_outer_fade(clip, projected, cache)
            }
            Some(OuterPlaybackFade::Scheduled)
                if clip
                    .metadata
                    .as_ref()
                    .is_none_or(|m| m.musical_repeat.is_none()) =>
            {
                Err(Invalid("missing repeat fade schedule"))
            }
            _ => Ok(clip),
        }
    }

    fn materialize_musical_outer_fade(
        &self,
        mut clip: Clip,
        fade: &ProjectedOuterAudioFade<'_>,
        cache: Option<MusicalOuterFadeCache<'_>>,
    ) -> Result<Clip, Invalid> {
        if self.cancelled() {
            return Err(Invalid("audio preparation cancelled"));
        }
        let source = clip
            .audio
            .as_ref()
            .ok_or(Invalid("musical outer fade requires resident audio"))?
            .clone();
        let peak_limit = self
            .musical_peak_capture
            .try_borrow()
            .map_err(|_| Invalid("musical peak capture is already borrowed"))?
            .as_ref()
            .map(|capture| capture.limit);
        let (event_source, event_source_occurrences) = if peak_limit.is_some() {
            (
                self.event_source_peaks(&source),
                self.event_source_occurrences(&source),
            )
        } else {
            (None, None)
        };
        let event_source_repeat = event_source
            .as_ref()
            .filter(|source| source.musical_clock().is_some())
            .and_then(|_| PreparedAudioRepeat::from_clip(&clip));
        let duration = clip
            .end
            .checked_sub(clip.start)
            .ok_or(Invalid("musical outer fade placement is reversed"))?;
        OuterPlaybackFade::Musical {
            projected: fade,
            cache: None,
        }
        .admit(duration, true)?;
        let phase = resident_phase(&clip)
            .filter(|_| clip.metadata.as_ref().is_none_or(|m| m.fade.is_none()))
            .ok_or(Invalid(
                "musical outer fade requires unfaded resident placement",
            ))?;
        let length = usize::try_from(duration)
            .map_err(|_| Invalid("musical outer fade span exceeds addressable frames"))?;
        let bytes = length
            .checked_mul(std::mem::size_of::<crate::Frame>())
            .ok_or(Invalid("musical outer fade byte count overflow"))?;
        let musical_repeat = clip
            .metadata
            .as_deref()
            .and_then(|m| m.musical_repeat.clone());
        let start = clip.start;
        let end = clip.end;
        let source_offset = clip.source_offset;
        let source_length = clip.source_length;
        let looping = clip.looping;
        let active = clip.active;
        if let Some(cache) = cache
            && let Some((cached_audio, cached_peaks)) =
                self.lookup_musical_outer_fade(&source, cache.asset, peak_limit, |key| {
                    matches!(
                        key,
                        EntryKey::MusicalOuterFade {
                            edit,
                            tempo,
                            start: cached_start,
                            end: cached_end,
                            source_offset: cached_offset,
                            source_length: cached_length,
                            looping: cached_looping,
                            phase: cached_phase,
                            active: cached_active,
                            musical_repeat: cached_repeat,
                        } if edit == cache.edit
                            && tempo.as_ref() == cache.tempo_map
                            && *cached_start == start
                            && *cached_end == end
                            && *cached_offset == source_offset
                            && *cached_length == source_length
                            && *cached_looping == looping
                            && *cached_phase == phase
                            && *cached_active == active
                            && *cached_repeat == musical_repeat
                    )
                })?
        {
            clip.audio = Some(cached_audio);
            clip.source_offset = 0;
            clip.source_length = length;
            clip.looping = false;
            if let Some(metadata) = clip.metadata.as_mut() {
                metadata.source_phase = 0;
                metadata.musical_repeat = None;
            }
            if let Some(capture) = self
                .musical_peak_capture
                .try_borrow_mut()
                .map_err(|_| Invalid("musical peak capture is already borrowed"))?
                .as_mut()
            {
                let summary = cached_peaks.as_deref().cloned().unwrap_or_default();
                capture.destination = summary.peaks;
                capture.destination_mean_squares = summary.mean_squares;
                capture.destination_identical_channels = summary.identical_channels;
                capture.event_source = event_source;
                capture.event_source_repeat = event_source_repeat;
                capture.event_source_occurrences = event_source_occurrences;
            }
            return Ok(clip);
        }
        let reservation = self.reserve_with_eviction(bytes)?;
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(length)
            .map_err(|_| Invalid("musical outer fade allocation failed"))?;
        let mut peaks = peak_limit.and_then(|limit| PeakBins::new(length, limit));
        for (index, frame) in (clip.start..clip.end).enumerate() {
            if index % 1024 == 0 && self.cancelled() {
                return Err(Invalid("audio preparation cancelled"));
            }
            let gain = fade.gain_at(frame)?;
            let sample = clip.at(frame, phase);
            if let Some(peaks) = &mut peaks {
                peaks.observe(index, sample);
            }
            frames.push(sample.map(|sample| sample * gain));
        }
        if self.cancelled() {
            return Err(Invalid("audio preparation cancelled"));
        }
        let audio = crate::audio_from_derived(source.sample_rate(), frames, reservation)?;
        let summary = peak_limit.map(|limit| {
            let summary = peaks.map_or_else(PeakSummary::default, PeakBins::into_summary);
            (limit, Arc::new(summary))
        });
        if let Some(cache) = cache {
            let tempo = self.shared_tempo(cache.tempo_map)?;
            self.retain(Entry {
                source,
                key: EntryKey::MusicalOuterFade {
                    edit: cache.edit.clone(),
                    tempo,
                    start,
                    end,
                    source_offset,
                    source_length,
                    looping,
                    phase,
                    active,
                    musical_repeat,
                },
                algorithm_version: hex_warp::ALGORITHM_VERSION,
                conversion: cache.asset.conversion_version(),
                source_rate: cache.asset.source_sample_rate(),
                prepared: audio.clone(),
                event_source_peaks: None,
                event_source_occurrences: None,
                event_sources: None,
                musical_outer_peaks: summary
                    .as_ref()
                    .map(|(limit, summary)| (*limit, Arc::clone(summary))),
                bytes,
            })?;
        }
        clip.audio = Some(audio);
        clip.source_offset = 0;
        clip.source_length = length;
        clip.looping = false;
        if let Some(metadata) = clip.metadata.as_mut() {
            metadata.source_phase = 0;
            metadata.musical_repeat = None;
        }
        if let Some(capture) = self
            .musical_peak_capture
            .try_borrow_mut()
            .map_err(|_| Invalid("musical peak capture is already borrowed"))?
            .as_mut()
        {
            let summary = summary
                .map(|(_, summary)| Arc::unwrap_or_clone(summary))
                .unwrap_or_default();
            capture.destination = summary.peaks;
            capture.destination_mean_squares = summary.mean_squares;
            capture.destination_identical_channels = summary.identical_channels;
            capture.event_source = event_source;
            capture.event_source_repeat = event_source_repeat;
            capture.event_source_occurrences = event_source_occurrences;
        }
        Ok(clip)
    }
}

fn resident_phase(clip: &Clip) -> Option<u64> {
    let Some(metadata) = &clip.metadata else {
        return Some(0);
    };
    (metadata.sparse.is_none() && metadata.streamed.is_none() && !metadata.reversed)
        .then_some(metadata.source_phase)
}
