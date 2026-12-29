//! Frame-source amplitude for eligible clips and events.
//! Geometry and the overrange worker share the engine's source clock and
//! multiplication order. Wide columns use midpoint-weighted cached peaks.
use super::waveform_source::aggregate_peaks;
use hex_engine::{
    Invalid,
    audio_transform::{
        FrameFadeCoverage, FrameFadeEvent, FrameFadeOverrides, FrameFadePreview, FrameFadeRange,
        FrameFadeSample,
    },
};
use hex_project::{
    Asset, AudioClipEdit, AudioClipFadeClock, AudioEvent, AudioEvents, Clip, ClipFade, ClipGain,
    Project, Tempo, TempoMap,
};
use hex_session::{
    CachedOverrange, CachedPeak, CachedWaveform,
    service::{AudioClipWaveform, AudioEventSourceWaveforms},
};
use std::{borrow::Cow, ops::Range, sync::Arc};

pub(super) const RANGE_BUDGET: usize = 16_384;
const ZERO: [CachedPeak; 2] = [CachedPeak { min: 0.0, max: 0.0 }; 2];

/// Effective waveform law, independent of the preview or receipt that owns it.
/// The geometry store separately retains the exact original waveform Arc.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Key {
    pub(super) start: u64,
    duration: u64,
    root: AudioClipEdit,
    prepared_frames: Option<u64>,
    grouped: Option<GroupSources>,
    source_window_start: u64,
    gain: ClipGain,
}

impl Key {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn prepared_origin(&self) -> Option<(u64, u64)> {
        (self.prepared_frames.is_some() || self.grouped.is_some())
            .then_some((self.start, self.root.view_start))
    }
}

struct GroupSources(Arc<AudioEventSourceWaveforms>);

impl std::fmt::Debug for GroupSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("GroupSources")
            .field(&Arc::as_ptr(&self.0))
            .finish()
    }
}

impl PartialEq for GroupSources {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for GroupSources {}

pub(super) struct Projection {
    clip: Clip,
    asset: Asset,
    tempo: TempoMap,
    fade: Option<ClipFade>,
    legacy_root_fade: bool,
    events: Option<Arc<AudioEvents>>,
    prepared_frames: Option<u64>,
    source_window_start: u64,
    exact_pcm: bool,
    gain: Option<ClipGain>,
    pub(super) key: Arc<Key>,
}

struct FrameOverrides {
    fade: Option<ClipFade>,
    events: Option<AudioEvents>,
    gain: Option<ClipGain>,
}

enum FrameSource {
    Grouped(GroupSources),
    Prepared(u64),
    Direct { exact_pcm: bool },
    DirectWindow { window_start: u64 },
}

/// Waveform sources supplied to [`Projection::for_display_with_detail`].
#[derive(Clone, Copy)]
pub(super) struct DisplaySources<'a> {
    pub(super) original: Option<&'a Arc<CachedWaveform>>,
    pub(super) detail: Option<(u64, &'a Arc<CachedWaveform>)>,
    pub(super) prepared: Option<&'a AudioClipWaveform>,
}

/// Optional uncommitted display overrides for [`Projection::for_display_with_detail`].
pub(super) struct DisplayOverrides<'a> {
    pub(super) fade: Option<ClipFade>,
    pub(super) events: Option<Cow<'a, AudioEvents>>,
    pub(super) gain: Option<ClipGain>,
}

impl Projection {
    #[cfg(test)]
    pub(super) fn for_display(
        project: &Project,
        clip: &Clip,
        original: Option<&Arc<CachedWaveform>>,
        prepared: Option<&AudioClipWaveform>,
        fade: Option<ClipFade>,
        events: Option<Cow<'_, AudioEvents>>,
        gain: Option<ClipGain>,
    ) -> Option<(Arc<CachedWaveform>, Arc<Self>)> {
        Self::for_display_with_detail(
            project,
            clip,
            DisplaySources {
                original,
                detail: None,
                prepared,
            },
            DisplayOverrides { fade, events, gain },
        )
    }

    pub(super) fn for_display_with_detail(
        project: &Project,
        clip: &Clip,
        sources: DisplaySources<'_>,
        overrides: DisplayOverrides<'_>,
    ) -> Option<(Arc<CachedWaveform>, Arc<Self>)> {
        let DisplaySources {
            original,
            detail,
            prepared,
        } = sources;
        let DisplayOverrides { fade, events, gain } = overrides;
        // A complete editor view already belongs to this clip. Cropped fragments
        // and uncommitted edits supply their own sequence to the projection.
        let canonical = clip
            .audio_edit()
            .and_then(|edit| edit.domain.events.as_deref());
        let events = events
            .filter(|shown| canonical.is_none_or(|old| !std::ptr::eq(old, shown.as_ref())))
            .map(Cow::into_owned);
        if clip.has_retained_audio_roots()
            && let Some(view) = prepared
            && let Some(grouped) = &view.event_sources
        {
            if project.clip(clip.id())? != clip {
                return None;
            }
            let projection = Self::with_source(
                project,
                clip,
                FrameOverrides { fade, events, gain },
                FrameSource::Grouped(GroupSources(Arc::clone(grouped))),
            )?;
            return Some((Arc::clone(&view.waveform), Arc::new(projection)));
        }
        let transformed = prepared.and_then(|view| view.event_source.as_ref()?.frame_waveform());
        let (waveform, projection) = if let Some(waveform) = transformed {
            // The prepared sidecar belongs to the accepted clip, not an
            // unacknowledged structural preview with different source geometry.
            if project.clip(clip.id())? != clip {
                return None;
            }
            let frames = u64::try_from(waveform.source_frames()).ok()?;
            (
                waveform,
                Self::with_source(
                    project,
                    clip,
                    FrameOverrides { fade, events, gain },
                    FrameSource::Prepared(frames),
                )?,
            )
        } else {
            let waveform = original?;
            let original_exact = waveform.bounded_samples(0..1, 1).is_some();
            // When `original` is a coarse peak-only file summary and an exact
            // derived PCM `prepared` waveform already exists with no live
            // preview overrides, defer to `prepared` so zoomed views and
            // deleted event edges keep sample-accurate geometry.
            if !original_exact
                && fade.is_none()
                && events.is_none()
                && prepared.is_some_and(|view| {
                    view.waveform
                        .bounded_exact_peaks_for_frames(0, 1, 1)
                        .is_some()
                })
            {
                return None;
            }
            if !original_exact
                && (clip.audio_edit().is_some() || events.is_some())
                && let Some((window_start, detail_waveform)) = detail
                && detail_waveform.bounded_samples(0..1, 1).is_some()
                && let Some(asset) = project.asset(clip.asset())
                && u64::try_from(waveform.source_frames()).ok() == Some(asset.playback_frames())
                && u64::try_from(detail_waveform.source_frames())
                    .ok()
                    .and_then(|len| window_start.checked_add(len))
                    .is_some_and(|end| end <= asset.playback_frames())
            {
                (
                    detail_waveform,
                    Self::with_source(
                        project,
                        clip,
                        FrameOverrides { fade, events, gain },
                        FrameSource::DirectWindow { window_start },
                    )?,
                )
            } else {
                (
                    waveform,
                    Self::new(project, clip, waveform, fade, events, gain)?,
                )
            }
        };
        Some((Arc::clone(waveform), Arc::new(projection)))
    }

    pub(super) fn new(
        project: &Project,
        clip: &Clip,
        waveform: &CachedWaveform,
        fade: Option<ClipFade>,
        events: Option<AudioEvents>,
        gain: Option<ClipGain>,
    ) -> Option<Self> {
        let asset = project.asset(clip.asset())?;
        if u64::try_from(waveform.source_frames()).ok()? != asset.playback_frames() {
            return None;
        }
        let exact_pcm = waveform.bounded_samples(0..1, 1).is_some();
        // Plain untouched peak-only clips keep the Clip/ClipDetail path so
        // zoomed detail caches and shared coarse paths remain active, including
        // during live fade drags; peak-only clips with frame edits/events
        // project directly over cached peaks.
        if !exact_pcm && clip.audio_edit().is_none() && events.is_none() {
            return None;
        }
        Self::with_source(
            project,
            clip,
            FrameOverrides { fade, events, gain },
            FrameSource::Direct { exact_pcm },
        )
    }

    fn with_source(
        project: &Project,
        clip: &Clip,
        overrides: FrameOverrides,
        source: FrameSource,
    ) -> Option<Self> {
        let FrameOverrides { fade, events, gain } = overrides;
        let (prepared_frames, grouped, source_window_start, exact_pcm) = match source {
            FrameSource::Grouped(grouped) => (None, Some(grouped), 0, false),
            FrameSource::Prepared(frames) => (Some(frames), None, 0, false),
            FrameSource::Direct { exact_pcm } => (None, None, 0, exact_pcm),
            FrameSource::DirectWindow { window_start } => (None, None, window_start, true),
        };
        let asset = project.asset(clip.asset())?;
        // Only frame edits reach this projection. The project rate matters
        // for validation, but tempo points do not participate in its source law.
        let tempo = TempoMap::constant(project.sample_rate(), Tempo::DEFAULT).ok()?;
        let legacy_root_fade = fade.is_some() && !project.arrangement_fade_edit_uses_outer(clip);
        let events = events.map(Arc::new);
        let mut root = clip.audio_event_root();
        if let Some(fade) = fade {
            let start = root.view_start;
            let domain = Arc::make_mut(&mut root.domain);
            domain.fade = fade;
            domain.fade_projection = None;
            if legacy_root_fade {
                domain.fade_start = start;
            } else {
                domain.fade_clock = AudioClipFadeClock::Outer;
                domain.fade_start = 0;
            }
        }
        if let Some(events) = &events {
            Arc::make_mut(&mut root.domain).events = Some(Arc::clone(events));
        }
        let projection = Self {
            clip: clip.clone(),
            asset: asset.clone(),
            tempo,
            fade,
            legacy_root_fade,
            events,
            prepared_frames,
            source_window_start,
            exact_pcm,
            gain,
            key: Arc::new(Key {
                start: clip.start(),
                duration: clip.duration(),
                root,
                prepared_frames,
                grouped,
                source_window_start,
                gain: gain.unwrap_or_else(|| clip.gain()),
            }),
        };
        projection.query()?;
        Some(projection)
    }

    pub(super) fn source_window_start(&self) -> u64 {
        self.source_window_start
    }

    pub(super) fn has_exact_pcm(&self) -> bool {
        self.exact_pcm && self.prepared_frames.is_none() && self.key.grouped.is_none()
    }

    pub(super) fn uses_canonical_fallback(&self, clock: Clock) -> bool {
        if self.fade.is_some() || self.events.is_some() {
            return false;
        }
        match clock {
            Clock::Arrangement => true,
            Clock::Event(_) => self.clip.retained_fade().is_neutral(),
        }
    }

    pub(super) fn exceeds_summary_resolution(
        &self,
        clock: Clock,
        waveform: &CachedWaveform,
        exceeds: impl Fn(&CachedWaveform) -> bool,
    ) -> bool {
        if exceeds(waveform) {
            return true;
        }
        let Some(grouped) = self.grouped_sources() else {
            return false;
        };
        let Some(events) = self.key.root.domain.events.as_deref() else {
            return false;
        };
        match clock {
            Clock::Event(id) => events
                .events
                .iter()
                .find(|event| event.id == id)
                .and_then(|event| grouped.waveform(event.source))
                .is_some_and(|source| exceeds(source)),
            Clock::Arrangement => events.events.iter().any(|event| {
                grouped
                    .waveform(event.source)
                    .is_some_and(|source| exceeds(source))
            }),
        }
    }

    pub(super) fn grouped_sources(&self) -> Option<&AudioEventSourceWaveforms> {
        self.key.grouped.as_ref().map(|grouped| grouped.0.as_ref())
    }

    pub(super) fn query(&self) -> Option<FrameFadePreview<'_>> {
        let overrides = FrameFadeOverrides {
            fade: self.fade,
            legacy_root_fade: self.legacy_root_fade,
            events: self.events.as_deref(),
            gain: self.gain,
        };
        if self.key.grouped.is_some() {
            FrameFadePreview::with_grouped_sources(&self.clip, &self.tempo, &self.asset, overrides)
        } else if let Some(frames) = self.prepared_frames {
            FrameFadePreview::with_prepared_source(
                &self.clip,
                &self.tempo,
                &self.asset,
                overrides,
                frames,
            )
        } else {
            FrameFadePreview::with_preview(&self.clip, &self.tempo, &self.asset, overrides)
        }
        .ok()?
    }
}

/// Coordinates supplied by the containing waveform. Event windows use the
/// retained source-root clock, including the event's source start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Clock {
    Arrangement,
    Event(u64),
}

impl Clock {
    pub(super) fn resolve<'q, 'source>(
        self,
        query: &'q FrameFadePreview<'source>,
    ) -> Option<Read<'q, 'source>> {
        match self {
            Self::Arrangement => Some(Read::Arrangement(query)),
            Self::Event(id) => Some(Read::Event(query.event(id)?)),
        }
    }
}

pub(super) enum Read<'q, 'source> {
    Arrangement(&'q FrameFadePreview<'source>),
    Event(FrameFadeEvent<'q, 'source>),
}

impl Read<'_, '_> {
    pub(super) fn sample(&self, frame: u64) -> Result<Option<FrameFadeSample>, Invalid> {
        match self {
            Self::Arrangement(query) => query.timeline_sample(frame),
            Self::Event(event) => event.sample(frame),
        }
    }

    fn visit_ranges(
        &self,
        range: Range<u64>,
        remaining: &mut usize,
        visit: impl FnMut(FrameFadeRange),
    ) -> Result<Option<FrameFadeCoverage>, Invalid> {
        match self {
            Self::Arrangement(query) => query.visit_timeline_ranges(range, remaining, visit),
            Self::Event(event) => event.visit_ranges(range, remaining, visit),
        }
    }
}

/// Translate a clipped event's destination window into its retained read clock.
pub(super) fn event_source_window(event: AudioEvent, visible: Range<u64>) -> Option<Range<u64>> {
    if visible.start >= visible.end || visible.end > event.end {
        return None;
    }
    let first = event
        .source_start
        .checked_add(visible.start.checked_sub(event.start)?)?;
    let last = first.checked_add(visible.end - visible.start)?;
    Some(first..last)
}

/// Bounding original-asset source span `[start, end)` needed to evaluate a
/// frame-clock preview window. Returns `None` when the clip is unsupported,
/// silent over `visible`, or exceeds the detail-window budget.
pub(super) fn visible_source_span(
    project: &Project,
    clip: &Clip,
    events: Option<&AudioEvents>,
    visible: Range<u64>,
    clock: Clock,
) -> Option<(u64, u64)> {
    if visible.start >= visible.end || clip.has_retained_audio_roots() {
        return None;
    }
    let asset = project.asset(clip.asset())?;
    let tempo = TempoMap::constant(project.sample_rate(), Tempo::DEFAULT).ok()?;
    let preview = FrameFadePreview::with_preview(
        clip,
        &tempo,
        asset,
        FrameFadeOverrides {
            events,
            ..FrameFadeOverrides::default()
        },
    )
    .ok()??;
    let read = clock.resolve(&preview)?;
    read_source_span(&read, visible)
}

pub(super) fn read_source_span(read: &Read<'_, '_>, visible: Range<u64>) -> Option<(u64, u64)> {
    let mut remaining = 1_024;
    let mut bounds: Option<(u64, u64)> = None;
    read.visit_ranges(visible, &mut remaining, |part| {
        for range in part.source.into_iter().flatten() {
            if range.start < range.end {
                bounds = Some(match bounds {
                    Some((min_start, max_end)) => {
                        (min_start.min(range.start), max_end.max(range.end))
                    }
                    None => (range.start, range.end),
                });
            }
        }
    })
    .ok()??;
    let (start, end) = bounds?;
    let span = end.checked_sub(start)?;
    (span > 0 && span <= hex_session::MAX_WAVEFORM_DETAIL_WINDOW_FRAMES as u64)
        .then_some((start, end))
}

pub(super) fn detail(
    query: &Read<'_, '_>,
    waveform: &CachedWaveform,
    window_start: u64,
    range: Range<u64>,
    limit: usize,
) -> Option<[CachedPeak; 2]> {
    let frames = usize::try_from(range.end.checked_sub(range.start)?).ok()?;
    if frames == 0 || frames > limit {
        return None;
    }
    let mut peaks = None;
    for frame in range {
        let sample = match query.sample(frame).ok()? {
            Some(sample) => {
                let source =
                    usize::try_from(sample.source_frame().checked_sub(window_start)?).ok()?;
                let pcm = waveform.bounded_samples(source..source.checked_add(1)?, 1)?;
                sample.apply_to(*pcm.first()?)
            }
            None => [0.0; 2],
        };
        merge(
            &mut peaks,
            sample.map(|value| CachedPeak {
                min: value,
                max: value,
            }),
        );
    }
    peaks
}

/// A capped approximation for wide columns. Silence contributes real zero;
/// unavailable data or budget exhaustion defers to the caller's fallback.
pub(super) fn coarse(
    query: &Read<'_, '_>,
    waveform: &CachedWaveform,
    window_start: u64,
    grouped: Option<&AudioEventSourceWaveforms>,
    range: Range<u64>,
    detail_budget: usize,
    remaining: &mut usize,
) -> Option<[CachedPeak; 2]> {
    coarse_peaks_from(
        |source_id| {
            if let Some(grouped) = grouped {
                grouped.waveform(source_id).map(Arc::as_ref)
            } else {
                Some(waveform)
            }
        },
        if grouped.is_some() { 0 } else { window_start },
        detail_budget,
        |visit| query.visit_ranges(range, remaining, visit),
    )
}

pub(super) fn coarse_peaks_from<'a>(
    source: impl Fn(u64) -> Option<&'a CachedWaveform>,
    window_start: u64,
    detail_budget: usize,
    visit_ranges: impl FnOnce(
        &mut dyn FnMut(FrameFadeRange),
    ) -> Result<Option<FrameFadeCoverage>, Invalid>,
) -> Option<[CachedPeak; 2]> {
    let mut peaks = None;
    let mut available = true;
    let coverage = visit_ranges(&mut |part| {
        let Some(waveform) = source(part.sample.source_id()) else {
            available = false;
            return;
        };
        let range_count = part.source.iter().flatten().count().max(1);
        let per_range_budget = detail_budget / range_count;
        for range in part.source.into_iter().flatten() {
            let (Some(start), Some(end)) = (
                range
                    .start
                    .checked_sub(window_start)
                    .and_then(|v| usize::try_from(v).ok()),
                range
                    .end
                    .checked_sub(window_start)
                    .and_then(|v| usize::try_from(v).ok()),
            ) else {
                available = false;
                continue;
            };
            if end > waveform.source_frames() {
                available = false;
                continue;
            }
            let Some(mut pair) = (per_range_budget > 0 && end.saturating_sub(start) > 64)
                .then(|| waveform.bounded_exact_peaks_for_frames(start, end, per_range_budget))
                .flatten()
                .or_else(|| aggregate_peaks(waveform, start, end))
            else {
                available = false;
                continue;
            };
            for gain in part.sample.gains() {
                if gain != 1.0 {
                    for peak in &mut pair {
                        peak.min *= gain;
                        peak.max *= gain;
                    }
                }
            }
            merge(&mut peaks, pair);
        }
    })
    .ok()??;
    if !available {
        return None;
    }
    if coverage.has_silence {
        merge(&mut peaks, ZERO);
    }
    peaks
}

pub(super) fn overrange(peaks: [CachedPeak; 2]) -> CachedOverrange {
    CachedOverrange {
        positive: peaks.map(|peak| peak.max > 1.0),
        negative: peaks.map(|peak| peak.min < -1.0),
    }
}

pub(super) fn merge(current: &mut Option<[CachedPeak; 2]>, next: [CachedPeak; 2]) {
    let Some(peaks) = current.as_mut() else {
        *current = Some(next);
        return;
    };
    for (peak, next) in peaks.iter_mut().zip(next) {
        peak.min = peak.min.min(next.min);
        peak.max = peak.max.max(next.max);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{AudioEventEdit, AudioEventFade, Command, Created, Editor};

    #[test]
    fn panned_event_uses_its_slipped_source_and_ordered_fade_gain() {
        let mut model = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Imported { clip, .. } = model
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "slipped".into(),
                path: "slipped.wav".into(),
                sample_rate: 48_000,
                frames: 24,
            }))
            .unwrap()
        else {
            panic!("import a frame clip");
        };
        let audio = hex_engine::Audio::new(
            48_000,
            (0..24)
                .map(|frame| [frame as f32, -(frame as f32)])
                .collect(),
        )
        .unwrap();
        let waveform = hex_media::waveform::summarize(&audio, 24).unwrap();
        let project = model.project();
        let clip = project.clip(clip).unwrap();
        let mut events = clip.editable_audio_events().unwrap();
        let fade = AudioEventFade::new(4, ClipFade::new(8, 0, 4, 0).unwrap()).unwrap();
        let gain = ClipGain::new(-6_000).unwrap();
        let event = AudioEvent {
            start: 9,
            end: 17,
            source_start: 4,
            fade: Some(fade),
            gain,
            ..events.events[0]
        };
        assert!(event_source_window(event, 8..12).is_none());
        assert!(event_source_window(event, 11..18).is_none());
        let visible = event_source_window(event, 11..15).unwrap();
        assert_eq!(visible, 6..10);
        events.events[0] = event;
        let projection =
            Projection::new(project, clip, &waveform, None, Some(events), None).unwrap();
        let query = projection.query().unwrap();
        let event_read = Clock::Event(event.id).resolve(&query).unwrap();
        let arrangement = Clock::Arrangement.resolve(&query).unwrap();
        let exact = detail(&event_read, &waveform, 0, 6..7, 1).unwrap();
        assert_eq!(
            exact,
            detail(&arrangement, &waveform, 0, 11..12, 1).unwrap()
        );
        assert_eq!(
            exact[0].max,
            (6.0 * fade.shape().gain_at(2)) * gain.linear()
        );
        assert_eq!(exact[1].min, -exact[0].max);
        let mut remaining = RANGE_BUDGET;
        let coarse = coarse(&event_read, &waveform, 0, None, visible, 0, &mut remaining).unwrap();
        assert_eq!(coarse[0].max, 9.0 * gain.linear());
        assert!(remaining < RANGE_BUDGET);
        assert!(Clock::Event(event.id + 1).resolve(&query).is_none());
    }

    #[test]
    fn frame_fades_reveal_original_samples_and_keep_effective_identity_at_commit() {
        let mut model = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Imported { clip, .. } = model
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "original".into(),
                path: "original.wav".into(),
                sample_rate: 48_000,
                frames: 24,
            }))
            .unwrap()
        else {
            panic!("import a frame clip");
        };
        let audio = hex_engine::Audio::new(48_000, vec![[2.0, -2.0]; 24]).unwrap();
        let waveform = hex_media::waveform::summarize(&audio, 1).unwrap();
        let projection = |model: &Editor, fade, events| {
            let project = model.project();
            Projection::new(
                project,
                project.clip(clip).unwrap(),
                &waveform,
                fade,
                events,
                None,
            )
            .unwrap()
        };
        let peaks = |projection: &Projection, range| {
            detail(
                &Read::Arrangement(&projection.query().unwrap()),
                &waveform,
                0,
                range,
                8,
            )
            .unwrap()
        };
        let fade = ClipFade::new(24, 0, 16, 0).unwrap();
        let plain = projection(&model, None, None);
        let held = projection(&model, Some(fade), None);
        assert_eq!(peaks(&held, 0..1), ZERO);
        assert_eq!(peaks(&plain, 0..1)[0].max, 2.0);
        model
            .execute(Command::from(
                hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade },
            ))
            .unwrap();
        assert_eq!(projection(&model, None, None).key, held.key);

        let current = model.project().clip(clip).unwrap();
        let op = AudioEventEdit::SetFade {
            event: 1,
            fade: Some(AudioEventFade::new(0, ClipFade::new(24, 0, 8, 0).unwrap()).unwrap()),
        };
        let events = current
            .editable_audio_events()
            .unwrap()
            .edited(op.clone(), 24)
            .unwrap();
        let held_event = projection(&model, None, Some(events));
        assert!(peaks(&held_event, 2..3)[0].max < peaks(&held, 2..3)[0].max);
        model
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: op,
            }))
            .unwrap();
        assert_eq!(held_event.key, projection(&model, None, None).key);

        let shortened = ClipFade::new(24, 0, 2, 0).unwrap();
        let held_outer = projection(&model, Some(shortened), None);
        let revealed = peaks(&held_outer, 8..9);
        assert_eq!(overrange(revealed).positive, [true, false]);
        assert_eq!(overrange(revealed).negative, [false, true]);
        assert!(peaks(&held_event, 8..9)[0].max < revealed[0].max);
        model
            .execute(Command::from(
                hex_project::ClipCommand::SetClipFadeEnvelope {
                    clip,
                    fade: shortened,
                },
            ))
            .unwrap();
        let installed = projection(&model, None, None);
        assert_eq!(installed.key, held_outer.key);
        assert_eq!(peaks(&installed, 8..9), revealed);
        let mut remaining = RANGE_BUDGET;
        assert_eq!(
            coarse(
                &Read::Arrangement(&installed.query().unwrap()),
                &waveform,
                0,
                None,
                12..24,
                0,
                &mut remaining
            )
            .unwrap()[0]
                .max,
            2.0
        );
        assert!(
            coarse(
                &Read::Arrangement(&installed.query().unwrap()),
                &waveform,
                0,
                None,
                0..24,
                0,
                &mut 0
            )
            .is_none()
        );
    }

    #[test]
    fn peak_only_streamed_waveform_projects_uniform_event_gain_and_mute_without_prepared_pcm() {
        let mut model = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Imported { clip, .. } = model
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "streamed".into(),
                path: "streamed.wav".into(),
                sample_rate: 48_000,
                frames: 64,
            }))
            .unwrap()
        else {
            panic!("import a frame clip");
        };
        let peak_only = Arc::new(
            CachedWaveform::from_peaks(
                64,
                vec![
                    [CachedPeak {
                        min: -0.5,
                        max: 0.5
                    }; 2];
                    64
                ],
            )
            .unwrap(),
        );
        assert!(peak_only.bounded_samples(0..1, 1).is_none());

        // Plain untouched streamed clip defers to the Clip/ClipDetail path.
        let project = model.project();
        let plain_clip = project.clip(clip).unwrap();
        assert!(
            Projection::for_display(
                project,
                plain_clip,
                Some(&peak_only),
                None,
                None,
                None,
                None,
            )
            .is_none()
        );

        // Uniform audio-event gain compiles without resident PCM, so `prepared`
        // is None; projection must resolve over the peak-only waveform and
        // scale peaks accurately without claiming exact PCM.
        let gain = ClipGain::new(6_021).unwrap();
        model
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::SetGain { event: 1, gain },
            }))
            .unwrap();
        let project = model.project();
        let gained_clip = project.clip(clip).unwrap();
        assert!(gained_clip.audio_edit().is_some());
        let (waveform, projection) = Projection::for_display(
            project,
            gained_clip,
            Some(&peak_only),
            None,
            None,
            None,
            None,
        )
        .expect("uniform event gain on peak-only streamed clip must resolve");
        assert!(Arc::ptr_eq(&waveform, &peak_only));
        assert!(!projection.has_exact_pcm());
        let mut remaining = RANGE_BUDGET;
        let peaks = coarse(
            &Read::Arrangement(&projection.query().unwrap()),
            &waveform,
            0,
            None,
            0..64,
            0,
            &mut remaining,
        )
        .unwrap();
        assert!((peaks[0].max - 0.5 * gain.linear()).abs() < 1e-5);
        assert!((peaks[0].min + 0.5 * gain.linear()).abs() < 1e-5);

        // Uniform audio-event mute resolves to zero amplitude without failing.
        model
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::SetActive {
                    events: vec![1],
                    active: false,
                },
            }))
            .unwrap();
        let project = model.project();
        let muted_clip = project.clip(clip).unwrap();
        let (waveform, projection) = Projection::for_display(
            project,
            muted_clip,
            Some(&peak_only),
            None,
            None,
            None,
            None,
        )
        .expect("uniform event mute on peak-only streamed clip must resolve");
        let mut remaining = RANGE_BUDGET;
        let peaks = coarse(
            &Read::Arrangement(&projection.query().unwrap()),
            &waveform,
            0,
            None,
            0..64,
            0,
            &mut remaining,
        )
        .unwrap();
        assert_eq!(peaks, ZERO);

        // Once an audio-event deletion materializes exact derived PCM in
        // `prepared`, canonical display defers to `prepared` instead of
        // downgrading to coarse peak-only `original`, while live overrides
        // (such as pending deletion before `prepared` exists) still project.
        model
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::SetActive {
                    events: vec![1],
                    active: true,
                },
            }))
            .unwrap();
        let pending_delete = model
            .project()
            .clip(clip)
            .unwrap()
            .preview_audio_event_edit(
                AudioEventEdit::Delete { start: 16, end: 48 },
                model.project().tempo_map(),
            )
            .unwrap();
        let (waveform, projection) = Projection::for_display(
            model.project(),
            model.project().clip(clip).unwrap(),
            Some(&peak_only),
            None,
            None,
            Some(Cow::Borrowed(&pending_delete)),
            None,
        )
        .expect("pending delete over uniform-gain peak-only clip must project surviving events");
        assert!(Arc::ptr_eq(&waveform, &peak_only));
        let query = projection.query().unwrap();
        let left_event = Clock::Event(pending_delete.events[0].id)
            .resolve(&query)
            .expect("surviving left event resolves");
        let mut remaining = RANGE_BUDGET;
        let left_peaks = coarse(&left_event, &waveform, 0, None, 0..16, 0, &mut remaining).unwrap();
        assert!((left_peaks[0].max - 0.5 * gain.linear()).abs() < 1e-5);

        model
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Delete { start: 16, end: 48 },
            }))
            .unwrap();
        let deleted_clip = model.project().clip(clip).unwrap();
        let prepared_audio = hex_engine::Audio::new(48_000, vec![[0.25, -0.25]; 64]).unwrap();
        let prepared_waveform =
            Arc::new(hex_media::waveform::summarize(&prepared_audio, 64).unwrap());
        let prepared = AudioClipWaveform {
            waveform: prepared_waveform,
            offset: 0,
            length: 64,
            preview_root: None,
            neutral_musical: None,
            event_source: None,
            event_sources: None,
        };
        assert!(
            Projection::for_display(
                model.project(),
                deleted_clip,
                Some(&peak_only),
                Some(&prepared),
                None,
                None,
                None,
            )
            .is_none(),
            "canonical display with exact derived PCM must not downgrade to peak-only original"
        );
    }

    #[test]
    fn coarse_frame_query_refines_wide_columns_with_detail_budget_and_fade_preview_preserves_clip_detail()
     {
        let mut model = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Imported { clip, .. } = model
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "wide-frame".into(),
                path: "wide-frame.wav".into(),
                sample_rate: 48_000,
                frames: 4_096,
            }))
            .unwrap()
        else {
            panic!("import");
        };
        let mut samples = vec![[0.0, 0.0]; 4_096];
        samples[900] = [1.0, -1.0];
        let audio = hex_engine::Audio::new(48_000, samples).unwrap();
        let resident = hex_media::waveform::summarize(&audio, 4).unwrap();
        let project = model.project();
        let clip_ref = project.clip(clip).unwrap();
        let projection = Projection::new(project, clip_ref, &resident, None, None, None).unwrap();
        let query = projection.query().unwrap();
        let mut remaining = RANGE_BUDGET;
        // Without a detail budget, conservative bin lookup bleeds the spike at frame 900.
        let unrefined = coarse(
            &Read::Arrangement(&query),
            &resident,
            0,
            None,
            100..300,
            0,
            &mut remaining,
        )
        .unwrap();
        assert_eq!(unrefined[0].max, 1.0);
        // With a detail budget, bounded_exact_peaks_for_frames eliminates bin bleed for > 64-frame columns.
        let refined = coarse(
            &Read::Arrangement(&query),
            &resident,
            0,
            None,
            100..300,
            1_024,
            &mut remaining,
        )
        .unwrap();
        assert_eq!(refined, ZERO);

        // Plain peak-only clip during a live fade drag must still defer to ClipDetail.
        let peak_only =
            Arc::new(CachedWaveform::from_peaks(4_096, resident.bins().to_vec()).unwrap());
        let held_fade = ClipFade::new(4_096, 0, 256, 0).unwrap();
        assert!(
            Projection::for_display(
                project,
                clip_ref,
                Some(&peak_only),
                None,
                Some(held_fade),
                None,
                None,
            )
            .is_none(),
            "plain peak-only clip must stay on ClipDetail during fade drags"
        );
    }

    #[test]
    fn detail_window_projection_refines_streamed_event_gain_and_live_fade_at_nonzero_offset() {
        let mut model = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Imported { clip, .. } = model
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "streamed-detail".into(),
                path: "streamed-detail.wav".into(),
                sample_rate: 48_000,
                frames: 8_192,
            }))
            .unwrap()
        else {
            panic!("import");
        };
        // Coarse 4-bin overview (2,048 frames/bin): bin 2 covers 4,096..6,144 and
        // contains a full-scale spike at frame 5,500 while 4,100..4,400 is silent.
        let mut samples = vec![[0.0, 0.0]; 8_192];
        samples[5_500] = [1.0, -1.0];
        let full_audio = hex_engine::Audio::new(48_000, samples.clone()).unwrap();
        let full_summary = hex_media::waveform::summarize(&full_audio, 4).unwrap();
        let peak_only =
            Arc::new(CachedWaveform::from_peaks(8_192, full_summary.bins().to_vec()).unwrap());

        // Exact PCM detail window covering 4,096..5,120 (silent slice of the file).
        let window_start = 4_096_u64;
        let detail_audio = hex_engine::Audio::new(48_000, samples[4_096..5_120].to_vec()).unwrap();
        let detail_waveform = Arc::new(hex_media::waveform::summarize(&detail_audio, 64).unwrap());

        // Live event fade preview on a plain peak-only clip resolves to the exact detail window.
        let plain_clip = model.project().clip(clip).unwrap();
        let mut faded_events = plain_clip.editable_audio_events().unwrap();
        faded_events.events[0].fade =
            Some(AudioEventFade::new(0, ClipFade::new(8_192, 0, 1_024, 0).unwrap()).unwrap());
        let span = visible_source_span(
            model.project(),
            plain_clip,
            Some(&faded_events),
            4_100..4_400,
            Clock::Event(faded_events.events[0].id),
        )
        .expect("visible event source span");
        assert_eq!(span, (4_100, 4_400));
        let (wf, projection) = Projection::for_display_with_detail(
            model.project(),
            plain_clip,
            DisplaySources {
                original: Some(&peak_only),
                detail: Some((window_start, &detail_waveform)),
                prepared: None,
            },
            DisplayOverrides {
                fade: None,
                events: Some(Cow::Borrowed(&faded_events)),
                gain: None,
            },
        )
        .expect("live event fade must bind exact detail window");
        assert!(Arc::ptr_eq(&wf, &detail_waveform));
        assert!(projection.has_exact_pcm());
        assert_eq!(projection.source_window_start(), window_start);
        let query = projection.query().unwrap();
        let event_read = Clock::Event(faded_events.events[0].id)
            .resolve(&query)
            .unwrap();
        assert_eq!(
            detail(&event_read, &wf, window_start, 4_100..4_120, 64),
            Some(ZERO)
        );
        let mut remaining = RANGE_BUDGET;
        assert_eq!(
            coarse(
                &event_read,
                &wf,
                window_start,
                None,
                4_100..4_400,
                1_024,
                &mut remaining
            ),
            Some(ZERO)
        );
        // Querying outside the detail window refuses cleanly so the caller falls back.
        assert!(detail(&event_read, &wf, window_start, 3_000..3_010, 64).is_none());
        assert!(
            coarse(
                &event_read,
                &wf,
                window_start,
                None,
                5_200..5_400,
                1_024,
                &mut remaining
            )
            .is_none()
        );

        // Streamed uniform event gain (`audio_edit().is_some()`, `prepared = None`)
        // also binds the detail window and keeps exact silent PCM in 4,100..4,400.
        model
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::SetGain {
                    event: 1,
                    gain: ClipGain::new(6_000).unwrap(),
                },
            }))
            .unwrap();
        let gained_clip = model.project().clip(clip).unwrap();
        let (wf, projection) = Projection::for_display_with_detail(
            model.project(),
            gained_clip,
            DisplaySources {
                original: Some(&peak_only),
                detail: Some((window_start, &detail_waveform)),
                prepared: None,
            },
            DisplayOverrides {
                fade: None,
                events: None,
                gain: None,
            },
        )
        .expect("streamed uniform event gain must bind exact detail window");
        assert!(Arc::ptr_eq(&wf, &detail_waveform));
        assert!(projection.has_exact_pcm());
        let query = projection.query().unwrap();
        let arr = Clock::Arrangement.resolve(&query).unwrap();
        assert_eq!(
            detail(&arr, &wf, window_start, 4_100..4_120, 64),
            Some(ZERO)
        );
    }
}
