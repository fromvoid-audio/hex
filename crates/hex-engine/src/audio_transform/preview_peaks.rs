//! Bounded, control-owned display summaries of prepared audio.
use super::budget::{Budget, Reservation};
use crate::{Frame, Invalid, PreparedAudioPeak};
use hex_project::{AudioClipEdit, AudioViewOccurrence, BeatTime, TempoMap, audio_projection_frame};
use std::sync::{Arc, OnceLock};
mod directed;
pub use directed::{PreparedDirectedEventRead, PreparedDirectedEventSpan};

/// Maximum bins retained per prepared preview peak summary, matching file-backed waveforms.
pub const MAX_PREPARED_PEAK_BINS: usize = 65_536;
const EVENT_SOURCE_BINS: usize = MAX_PREPARED_PEAK_BINS;
const EVENT_SOURCE_MIN_FALLBACK_BINS: usize = 1_024;
const EVENT_SOURCE_PEAK_BYTES: usize = 64 * 1024 * 1024;

pub(super) fn event_source_budget() -> &'static Arc<Budget> {
    static BUDGET: OnceLock<Arc<Budget>> = OnceLock::new();
    BUDGET.get_or_init(|| Arc::new(Budget::new(EVENT_SOURCE_PEAK_BYTES)))
}

/// Peak summaries in the independently prepared event source clocks.
/// Group children retain their own processing. Marker forks share the
/// original musical clock and have a distinct pre-event waveform.
#[derive(Debug)]
pub struct PreparedEventSources {
    pub(super) sections: Vec<crate::Clip>,
    sources: Vec<(u64, Arc<PreparedEventSourcePeaks>)>,
    _reservation: Reservation,
}

impl PreparedEventSources {
    pub(super) fn admit(count: usize, budget: &Arc<Budget>) -> Option<Self> {
        Self::admit_with_storage(count, budget, 0)
    }

    pub(super) fn admit_with_storage(
        count: usize,
        budget: &Arc<Budget>,
        extra: usize,
    ) -> Option<Self> {
        let storage = count
            .checked_mul(std::mem::size_of::<(u64, Arc<PreparedEventSourcePeaks>)>())?
            .checked_add(extra)?
            .checked_add(std::mem::size_of::<Self>() + 2 * std::mem::size_of::<usize>())?;
        let reservation = budget.reserve(storage).ok()?;
        let mut sources = Vec::new();
        sources.try_reserve_exact(count).ok()?;
        Some(Self {
            sections: Vec::new(),
            sources,
            _reservation: reservation,
        })
    }

    pub(super) fn push(&mut self, id: u64, peaks: Arc<PreparedEventSourcePeaks>) {
        self.sources.push((id, peaks));
    }

    pub(super) fn finish(mut self) -> Arc<Self> {
        self.sources.sort_unstable_by_key(|(id, _)| *id);
        Arc::new(self)
    }

    /// Entries are ordered by retained source ID.
    pub fn sources(&self) -> &[(u64, Arc<PreparedEventSourcePeaks>)] {
        &self.sources
    }

    pub fn index_of(&self, id: u64) -> Option<usize> {
        self.sources.binary_search_by_key(&id, |(id, _)| *id).ok()
    }
}

/// The neutral source of one materialized forward musical occurrence.
#[derive(Debug)]
pub struct PreparedEventOccurrence {
    /// The shared PCM can have an earlier processing origin than this read.
    pub(crate) processing_origin: i128,
    pub placement: AudioViewOccurrence,
    pub source: Arc<PreparedEventSourcePeaks>,
}

/// Complete, budgeted source reads for a finite musical placement. The
/// entries are in forward root order, using virtual base frames for directed
/// content. They own summaries and clocks, without
/// retaining the source or composed PCM for each occurrence.
#[derive(Debug)]
pub struct PreparedEventOccurrences {
    reads: Vec<PreparedEventOccurrence>,
    pub(super) directed: Option<PreparedDirectedEventRead>,
    _reservation: Reservation,
}

impl PreparedEventOccurrences {
    pub(super) fn admit(count: u64, budget: &Arc<Budget>) -> Option<Self> {
        let count = usize::try_from(count).ok()?;
        let storage = count
            .checked_mul(std::mem::size_of::<PreparedEventOccurrence>())?
            .checked_add(std::mem::size_of::<Self>() + 2 * std::mem::size_of::<usize>())?;
        let reservation = budget.reserve(storage).ok()?;
        let mut reads = Vec::new();
        reads.try_reserve_exact(count).ok()?;
        Some(Self {
            reads,
            directed: None,
            _reservation: reservation,
        })
    }

    pub(super) fn push(
        &mut self,
        placement: AudioViewOccurrence,
        source: Arc<PreparedEventSourcePeaks>,
    ) {
        self.push_at(placement, source, placement.root_origin);
    }
    pub(super) fn push_at(
        &mut self,
        placement: AudioViewOccurrence,
        source: Arc<PreparedEventSourcePeaks>,
        processing_origin: i128,
    ) {
        self.reads.push(PreparedEventOccurrence {
            placement,
            source,
            processing_origin,
        });
    }

    pub fn reads(&self) -> &[PreparedEventOccurrence] {
        &self.reads
    }

    pub fn directed(&self) -> Option<&PreparedDirectedEventRead> {
        self.directed.as_ref()
    }
}

/// Stereo extrema and per-bin mean-square energy of the transformed source before
/// event composition, event gain, and any container envelope. Frames are in the
/// processing root clock.
#[derive(Debug)]
pub struct PreparedEventSourcePeaks {
    /// Start within the composite, for exact display reads over retained clips.
    pub section_offset: Option<usize>,
    frames: usize,
    bins: Vec<PreparedAudioPeak>,
    mean_squares: Vec<Frame>,
    identical_channels: bool,
    musical_clock: Option<PreparedMusicalEventSourceClock>,
    _reservation: Reservation,
}

/// Clock used by the warped PCM before event composition. The source may
/// retain a different origin from the destination after a signed event move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedMusicalEventSourceClock {
    tempo: Arc<TempoMap>,
    origin: i128,
    first_frame: i128,
    length: BeatTime,
}

impl PreparedMusicalEventSourceClock {
    pub(super) fn shared_tempo(&self) -> Arc<TempoMap> {
        Arc::clone(&self.tempo)
    }

    /// Affine composition can use a sample-for-sample read at the retained
    /// zero. Exact constant-tempo translations may share the cached clock.
    pub(super) fn aligned_destination_zero(
        &self,
        destination: &AudioClipEdit,
        tempo: &TempoMap,
        zero: u64,
    ) -> Result<Option<u64>, Invalid> {
        let destination_tempo = destination.processing_tempo(tempo);
        if self.tempo.as_ref() != destination_tempo {
            return Ok(None);
        }
        let origin = destination.processing_origin()?;
        let cached_destination = self
            .origin
            .checked_sub(i128::from(zero))
            .ok_or(Invalid("audio event source origin overflow"))?;
        let aligned = origin == cached_destination
            || (super::translation_free_origin(destination_tempo, origin)?
                && super::translation_free_origin(destination_tempo, cached_destination)?);
        Ok(aligned
            .then(|| destination.root_frame_at(zero, tempo))
            .transpose()?)
    }

    pub(super) fn new(
        tempo: Arc<TempoMap>,
        origin: i128,
        first_frame: i128,
        length: BeatTime,
    ) -> Self {
        Self {
            tempo,
            origin,
            first_frame,
            length,
        }
    }

    /// Resolve a source beat boundary to a peak-relative PCM frame, including
    /// the exclusive end. Uses the same signed projection as event playback.
    pub fn frame_at(&self, position: BeatTime) -> Result<u64, Invalid> {
        if position > self.length {
            return Err(Invalid(
                "audio event source position exceeds prepared clock",
            ));
        }
        let absolute = self
            .origin
            .checked_add(i128::from(position.raw()))
            .ok_or(Invalid("audio event source beat overflow"))?;
        let frame =
            audio_projection_frame(&self.tempo, absolute).map_err(|error| Invalid(error.0))?;
        u64::try_from(frame - self.first_frame)
            .map_err(|_| Invalid("audio event source frame overflow"))
    }
}

impl PreparedEventSourcePeaks {
    pub(super) fn capture(
        frames: &[Frame],
        musical_clock: Option<PreparedMusicalEventSourceClock>,
        budget: &Arc<Budget>,
        cancelled: impl FnMut() -> bool,
    ) -> Option<Arc<Self>> {
        Self::capture_with(
            frames.len(),
            musical_clock,
            budget,
            |index| frames.get(index).copied(),
            cancelled,
        )
    }

    /// Summarize the existing read law directly, without retaining another PCM buffer.
    pub(super) fn capture_with(
        frames: usize,
        musical_clock: Option<PreparedMusicalEventSourceClock>,
        budget: &Arc<Budget>,
        sample: impl FnMut(usize) -> Option<Frame>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Option<Arc<Self>> {
        if frames == 0 || frames as u64 > hex_project::MAX_AUDIO_DOMAIN_FRAMES || cancelled() {
            return None;
        }
        Self::capture_bins(
            frames,
            EVENT_SOURCE_BINS,
            None,
            musical_clock,
            budget,
            sample,
            cancelled,
        )
    }

    pub(super) fn capture_bins(
        frames: usize,
        limit: usize,
        section_offset: Option<usize>,
        musical_clock: Option<PreparedMusicalEventSourceClock>,
        budget: &Arc<Budget>,
        sample: impl FnMut(usize) -> Option<Frame>,
        cancelled: impl FnMut() -> bool,
    ) -> Option<Arc<Self>> {
        let mut count = limit.min(frames);
        let reservation = loop {
            if let Ok(reservation) = budget.reserve(Self::storage_bytes(count)) {
                break reservation;
            }
            if count <= EVENT_SOURCE_MIN_FALLBACK_BINS {
                return None;
            }
            count = (count / 2).max(EVENT_SOURCE_MIN_FALLBACK_BINS);
        };
        let summary =
            PeakBins::summarize(frames, count, section_offset.is_some(), sample, cancelled)?;
        Some(Arc::new(Self {
            section_offset,
            frames,
            bins: summary.peaks,
            mean_squares: summary.mean_squares,
            identical_channels: summary.identical_channels,
            musical_clock,
            _reservation: reservation,
        }))
    }

    fn storage_bytes(count: usize) -> usize {
        count * (std::mem::size_of::<PreparedAudioPeak>() + std::mem::size_of::<Frame>())
            + std::mem::size_of::<Self>()
            + 2 * std::mem::size_of::<usize>()
    }

    pub fn source_frames(&self) -> usize {
        self.frames
    }

    /// Frame-clock sources have no beat projection.
    pub fn musical_clock(&self) -> Option<&PreparedMusicalEventSourceClock> {
        self.musical_clock.as_ref()
    }

    /// Exact extrema per bin. The first `source_frames() % bins().len()` bins
    /// each cover one more frame than the others.
    pub fn bins(&self) -> &[PreparedAudioPeak] {
        &self.bins
    }

    /// Per-bin stereo mean-square energy paired with [`Self::bins`].
    pub fn mean_squares(&self) -> &[Frame] {
        &self.mean_squares
    }

    /// True when every observed source frame had bitwise-identical left and right samples.
    pub fn identical_channels(&self) -> bool {
        self.identical_channels
    }
}

#[derive(Debug, Clone, Default)]
pub struct PeakSummary {
    pub peaks: Vec<PreparedAudioPeak>,
    pub mean_squares: Vec<Frame>,
    pub identical_channels: bool,
}

pub(super) struct PeakBins {
    peaks: Vec<PreparedAudioPeak>,
    mean_squares: Vec<Frame>,
    identical_channels: bool,
    end: usize,
    width: usize,
    extra: usize,
    bin_sum_sq: [f64; 2],
    bin_frames: usize,
}

impl PeakBins {
    /// Full resolution for short reads. For a virtual timeline bound the
    /// overview by its bin count. Read adjacent frames as well as distributed
    /// positions so a regular sampling stride cannot lock onto a loop seam.
    /// Zoomed columns read the actual playback program independently.
    pub(super) fn summarize(
        frames: usize,
        count: usize,
        virtual_read: bool,
        mut sample: impl FnMut(usize) -> Option<Frame>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Option<PeakSummary> {
        let mut bins = Self::new(frames, count)?;
        if !virtual_read {
            for i in 0..frames {
                if i % 4096 == 0 && cancelled() {
                    return None;
                }
                bins.observe(i, sample(i)?);
            }
            return Some(bins.into_summary());
        }
        let mut start = 0;
        for bin in 0..count {
            if cancelled() {
                return None;
            }
            let width = bins.width + usize::from(bin < bins.extra);
            for i in 0..width.min(64) {
                let offset = if width <= 64 || i < 16 {
                    i
                } else {
                    // Vary the phase between bins even for power-of-two periods.
                    let phase = (bin * 37 + i * 19) % 97;
                    16 + (((i - 16) * 97 + phase) as u128 * (width - 16) as u128 / (48 * 97))
                        as usize
                };
                bins.observe(start + offset, sample(start + offset)?);
            }
            start += width;
        }
        let mut summary = bins.into_summary();
        if frames > count.saturating_mul(64) {
            summary.identical_channels = false;
        }
        Some(summary)
    }

    pub(super) fn into_summary(mut self) -> PeakSummary {
        if self.bin_frames > 0 {
            let len = self.bin_frames as f64;
            self.mean_squares.push([
                (self.bin_sum_sq[0] / len) as f32,
                (self.bin_sum_sq[1] / len) as f32,
            ]);
            self.bin_frames = 0;
        }
        PeakSummary {
            peaks: self.peaks,
            mean_squares: self.mean_squares,
            identical_channels: self.identical_channels,
        }
    }

    pub(super) fn new(frames: usize, limit: usize) -> Option<Self> {
        let count = limit.min(frames);
        if count == 0 {
            return None;
        }
        let mut peaks = Vec::new();
        peaks.try_reserve_exact(count).ok()?;
        let mut mean_squares = Vec::new();
        mean_squares.try_reserve_exact(count).ok()?;
        Some(Self {
            peaks,
            mean_squares,
            identical_channels: true,
            end: 0,
            width: frames / count,
            extra: frames % count,
            bin_sum_sq: [0.0; 2],
            bin_frames: 0,
        })
    }

    pub(super) fn observe(&mut self, index: usize, sample: Frame) {
        self.identical_channels &= sample[0].to_bits() == sample[1].to_bits();
        let sq = [
            f64::from(sample[0]) * f64::from(sample[0]),
            f64::from(sample[1]) * f64::from(sample[1]),
        ];
        if index == self.end {
            if self.bin_frames > 0 {
                let len = self.bin_frames as f64;
                self.mean_squares.push([
                    (self.bin_sum_sq[0] / len) as f32,
                    (self.bin_sum_sq[1] / len) as f32,
                ]);
            }
            self.peaks.push(PreparedAudioPeak {
                min: sample,
                max: sample,
            });
            self.bin_sum_sq = sq;
            self.bin_frames = 1;
            self.end += self.width + usize::from(self.peaks.len() <= self.extra);
        } else if let Some(peak) = self.peaks.last_mut() {
            for (channel, value) in sample.into_iter().enumerate() {
                peak.min[channel] = peak.min[channel].min(value);
                peak.max[channel] = peak.max[channel].max(value);
            }
            self.bin_sum_sq[0] += sq[0];
            self.bin_sum_sq[1] += sq[1];
            self.bin_frames += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_musical_occurrences_keep_neutral_source_clocks_and_cache_identity() {
        use crate::audio_transform::{
            MusicalEventFadePreview,
            tests::{fixture, isolated, prepare},
        };
        use hex_project::{
            AudioEventEdit, AudioEventFade, AudioViewProjection, AudioViewResizeOperation,
            ClipFade, Command, Tempo, WarpMode, default_audio_warp,
        };

        let (mut editor, clip, media) = fixture(false);
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
        let project = editor.project();
        let settings = default_audio_warp(
            project.clip(clip).unwrap(),
            project.tempo_map(),
            WarpMode::RePitch,
        )
        .unwrap();
        for command in [
            Command::from(hex_project::ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(settings),
            }),
            Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: BeatTime::ONE,
                tempo: Tempo::new(240_000_000).unwrap(),
            }),
            Command::from(hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 20_000,
                },
            }),
            Command::from(hex_project::ClipCommand::SetClipFadeEnvelope {
                clip,
                fade: ClipFade::neutral(20_000).unwrap(),
            }),
        ] {
            editor.execute(command).unwrap();
        }
        let context = isolated(64 * 1024 * 1024, 64 * 1024 * 1024, 64 * 1024 * 1024);
        let original = prepare(&editor, &media, &context);
        let view = &original.arrangement().audio_clip_views()[0];
        assert!(view.repeat.is_none());
        let table = view
            .event_source_occurrences
            .clone()
            .expect("neutral sources for the distinct prepared roots");
        let project = editor.project();
        let projection =
            AudioViewProjection::new(project.clip(clip).unwrap(), project.tempo_map()).unwrap();
        let reads = table.reads();
        assert_eq!(reads.len() as u64, projection.occurrence_count());
        for (index, read) in reads.iter().enumerate() {
            let occurrence = projection.occurrence(index as u64).unwrap();
            assert_eq!(read.placement, occurrence);
            assert_eq!(
                read.source.source_frames() as u64,
                occurrence.root_frame_length
            );
            let clock = read.source.musical_clock().unwrap();
            assert_eq!(
                clock.frame_at(BeatTime::ONE).unwrap(),
                occurrence.root_frame_length
            );
        }
        assert_eq!(reads[0].source.source_frames(), 8_000);
        assert_eq!(reads[1].source.source_frames(), 4_000);
        let reused = prepare(&editor, &media, &context);
        assert!(Arc::ptr_eq(
            &table,
            reused.arrangement().audio_clip_views()[0]
                .event_source_occurrences
                .as_ref()
                .unwrap()
        ));

        editor
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::SetFade {
                    event: 1,
                    fade: Some(
                        AudioEventFade::new(
                            0,
                            ClipFade::new(BeatTime::ONE.raw(), 0, BeatTime::ONE.raw() / 4, 0)
                                .unwrap(),
                        )
                        .unwrap(),
                    ),
                },
            }))
            .unwrap();
        let faded = prepare(&editor, &media, &context);
        let faded_view = &faded.arrangement().audio_clip_views()[0];
        let event_table = faded_view.event_source_occurrences.clone().unwrap();
        for (before, after) in table.reads().iter().zip(event_table.reads()) {
            assert_eq!(before.placement, after.placement);
            assert_eq!(before.source.bins(), after.source.bins());
            assert_eq!(before.source.musical_clock(), after.source.musical_clock());
        }
        assert_ne!(faded_view.audio.frames(), view.audio.frames());

        editor
            .execute(Command::from(
                hex_project::ClipCommand::SetClipFadeEnvelope {
                    clip,
                    fade: ClipFade::new(20_000, 0, 1_241, 2_681).unwrap(),
                },
            ))
            .unwrap();
        let baked = prepare(&editor, &media, &context);
        let baked_view = &baked.arrangement().audio_clip_views()[0];
        assert!(Arc::ptr_eq(
            &event_table,
            baked_view.event_source_occurrences.as_ref().unwrap()
        ));
        assert!(baked_view.audio.shares_pcm_with(&faded_view.audio));
        let dry = crate::audio_transform::tests::render(&original, 0, 20_000, 127);
        let wet = crate::audio_transform::tests::render(&baked, 0, 20_000, 97);
        assert_ne!(dry, wet);
        let project = editor.project();
        let row = project.clip(clip).unwrap();
        let events = row.audio_events();
        for occurrence in event_table.reads() {
            let preview = MusicalEventFadePreview::for_occurrence(
                row,
                project.tempo_map(),
                occurrence,
                &events.events,
                row.gain(),
            )
            .unwrap()
            .unwrap();
            let read = occurrence.placement;
            for frame in read.destination_start..read.destination_end {
                let mut sample = None;
                let coverage = preview
                    .visit_arrangement(frame..frame + 1, &mut 1, |part| {
                        assert!(sample.is_none());
                        assert_eq!(
                            part.sample.source_frame(),
                            read.root_start + frame - read.destination_start
                        );
                        sample = Some(part.sample);
                    })
                    .unwrap()
                    .unwrap();
                assert!(!coverage.has_silence);
                let index = frame as usize;
                assert_eq!(
                    sample.unwrap().apply_to(dry[index]),
                    wet[index],
                    "destination frame {frame} in occurrence {:?}",
                    read.root_origin
                );
            }
        }

        let uncached_context = isolated(1_000_000, 0, 0);
        let uncached = prepare(&editor, &media, &uncached_context);
        let uncached_view = &uncached.arrangement().audio_clip_views()[0];
        assert!(uncached_view.event_source_occurrences.is_none());
        assert_eq!(uncached_view.audio.frames(), baked_view.audio.frames());

        let pcm_budget = Arc::clone(&context.budget);
        drop((original, reused, faded, baked, context));
        assert_eq!(pcm_budget.used(), 0);
        assert_eq!(event_table.reads()[0].source.source_frames(), 8_000);
    }

    #[test]
    fn event_source_summary_releases_its_independent_budget_on_cancel_and_drop() {
        let frames = [[0.125, -0.5]; 128];
        let bytes = PreparedEventSourcePeaks::storage_bytes(frames.len());
        let budget = Arc::new(Budget::new(bytes));
        let mut polls = 0;
        assert!(
            PreparedEventSourcePeaks::capture(&frames, None, &budget, || {
                polls += 1;
                polls == 2
            })
            .is_none()
        );
        assert_eq!(budget.used(), 0);
        let summary = PreparedEventSourcePeaks::capture(&frames, None, &budget, || false).unwrap();
        assert_eq!(budget.used(), bytes);
        assert!(PreparedEventSourcePeaks::capture(&frames, None, &budget, || false).is_none());
        let retained = Arc::clone(&summary);
        drop(summary);
        assert_eq!(budget.used(), bytes);
        drop(retained);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn event_source_peaks_scale_to_65536_bins_with_rms_channel_identity_and_budget_step_down() {
        let frames = 80_000_usize;
        let full_budget = Arc::new(Budget::new(PreparedEventSourcePeaks::storage_bytes(
            MAX_PREPARED_PEAK_BINS,
        )));
        let mono = PreparedEventSourcePeaks::capture_with(
            frames,
            None,
            &full_budget,
            |index| {
                let sample = if index % 2 == 0 { 0.5 } else { -0.5 };
                Some([sample, sample])
            },
            || false,
        )
        .expect("full 65536-bin capture");
        assert_eq!(mono.bins().len(), MAX_PREPARED_PEAK_BINS);
        assert_eq!(mono.mean_squares().len(), MAX_PREPARED_PEAK_BINS);
        assert!(mono.identical_channels());
        assert!((mono.mean_squares()[0][0] - 0.25).abs() < 1e-6);
        assert!((mono.mean_squares()[0][1] - 0.25).abs() < 1e-6);
        drop(mono);
        assert_eq!(full_budget.used(), 0);

        let tight_budget = Arc::new(Budget::new(PreparedEventSourcePeaks::storage_bytes(4_096)));
        let stereo = PreparedEventSourcePeaks::capture_with(
            frames,
            None,
            &tight_budget,
            |index| {
                let left = if index % 2 == 0 { 0.5 } else { -0.5 };
                Some([left, 0.25])
            },
            || false,
        )
        .expect("budget-constrained step-down capture");
        assert_eq!(stereo.bins().len(), 4_096);
        assert_eq!(stereo.mean_squares().len(), 4_096);
        assert!(!stereo.identical_channels());
        assert!((stereo.mean_squares()[0][0] - 0.25).abs() < 1e-6);
        assert!((stereo.mean_squares()[0][1] - 0.0625).abs() < 1e-6);
        drop(stereo);

        let too_small = Arc::new(Budget::new(
            PreparedEventSourcePeaks::storage_bytes(EVENT_SOURCE_MIN_FALLBACK_BINS) - 1,
        ));
        assert!(
            PreparedEventSourcePeaks::capture_with(
                frames,
                None,
                &too_small,
                |_| Some([0.1, 0.1]),
                || false,
            )
            .is_none()
        );
    }
}
