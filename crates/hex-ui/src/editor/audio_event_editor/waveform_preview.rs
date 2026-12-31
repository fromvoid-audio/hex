//! Clipboard snapshots contain only bounded peaks. Source slides instead hold
//! the accepted media and project its visible reads through the candidate edit.
use super::*;
use crate::editor::waveform::{aggregate_peaks, aggregate_ranges, timeline_source_ranges_at};
use crate::editor::waveform_detail_cache::WaveformDetailCache;
use crate::editor::waveform_frame;
use hex_project::TempoMap;
use hex_session::{CachedWaveform, service::ViewState};
use std::ops::Range;
use std::sync::Arc;

const MAX_BINS: usize = 4_096;

/// Match the peak cache, which puts the remainder in the first bins.
fn bin_boundaries(frames: u64, count: usize) -> impl Fn(usize) -> u64 {
    let width = frames / count as u64;
    let extra = frames % count as u64;
    move |i| width * i as u64 + extra.min(i as u64)
}

pub(super) struct Source {
    waveform: Arc<CachedWaveform>,
    root: AudioClipEdit,
    project_tempo: Arc<TempoMap>,
    first: u64,
    frame_origin: u64,
}
#[derive(Clone)]
pub(super) struct Preview {
    pub(super) waveform: Arc<CachedWaveform>,
    pub(super) frame_start: u64,
    pub(super) start: u64,
    pub(super) end: u64,
}

// A slide keeps the accepted source alive until its receipt. Resolve just the
// visible part at paint time, so panning or a newly loaded detail window can
// refine the preview without reinterpreting a newer project's media.
pub(super) struct Transformed {
    pub(super) start: u64,
    pub(super) end: u64,
    source: TransformSource,
}

enum TransformSource {
    Fixed(Arc<CachedWaveform>),
    Direct(Box<FrameRead>),
    Processed {
        waveform: Arc<CachedWaveform>,
        period: Option<usize>,
        ticks: i64,
    },
}

struct FrameRead {
    waveform: Arc<CachedWaveform>,
    projection: waveform_frame::Projection,
    start: u64,
    file: Option<hex_session::WaveformDetailIdentity>,
}

impl FrameRead {
    fn new(state: &ViewState, child: &hex_project::Clip, event: AudioEvent) -> Option<Self> {
        let waveform = state.waveforms.get(&child.asset())?;
        let projection = waveform_frame::Projection::new(
            &state.project,
            child,
            waveform,
            None,
            None,
            Some(event.gain),
        )?;
        let file = match state
            .canonical_audio_source
            .as_ref()
            .and_then(|sources| sources.sources().get(&child.asset()))
        {
            Some(hex_session::AudioSourceBinding::VerifiedFile(file))
                if !projection.has_exact_pcm() =>
            {
                Some(file.waveform_detail_identity())
            }
            _ => None,
        };
        Some(Self {
            waveform: Arc::clone(waveform),
            projection,
            start: child.start(),
            file,
        })
    }

    fn span(&self, event: AudioEvent, visible: Range<u64>) -> Option<(u64, u64)> {
        let range = waveform_frame::event_source_window(event, visible)?;
        let query = self.projection.query()?;
        waveform_frame::read_source_span(
            &waveform_frame::Read::Arrangement(&query),
            self.start.checked_add(range.start)?..self.start.checked_add(range.end)?,
        )
    }

    fn render(
        &self,
        event: AudioEvent,
        count: usize,
        budget: &mut usize,
        cache: Option<&WaveformDetailCache>,
    ) -> Option<CachedWaveform> {
        let query = self.projection.query()?;
        let read = waveform_frame::Read::Arrangement(&query);
        let base = self.start.checked_add(event.source_start)?;
        let detail = self.file.zip(cache).and_then(|(file, cache)| {
            let (a, b) =
                waveform_frame::read_source_span(&read, base..base.checked_add(event.length())?)?;
            cache.lookup_covering(file, a, b)
        });
        let (window_start, waveform) = detail
            .as_ref()
            .map_or((0, &self.waveform), |(start, w)| (*start, w));
        let boundary = bin_boundaries(event.length(), count);
        let mut bins = Vec::with_capacity(count);
        for i in 0..count {
            let range = base.checked_add(boundary(i))?..base.checked_add(boundary(i + 1))?;
            let mut peaks =
                waveform_frame::coarse(&read, waveform, window_start, None, range, 32, budget)?;
            if let Some(fade) = event.fade {
                let position = event
                    .source_start
                    .checked_add(boundary(i).midpoint(boundary(i + 1)))?;
                let gain = fade
                    .shape()
                    .gain_at(position.checked_sub(fade.source_start())?);
                for peak in &mut peaks {
                    peak.min *= gain;
                    peak.max *= gain;
                }
            }
            bins.push(peaks);
        }
        event_peaks(waveform, event, bins)
    }
}

impl Transformed {
    pub(super) fn detail_span(
        &self,
        identity: hex_session::WaveformDetailIdentity,
        event: AudioEvent,
        visible: Range<u64>,
    ) -> Option<(u64, u64)> {
        match &self.source {
            TransformSource::Direct(read) if read.file == Some(identity) => {
                read.span(event, visible)
            }
            _ => None,
        }
    }

    pub(super) fn visible(
        &self,
        mut event: AudioEvent,
        visible: Range<u64>,
        target_count: usize,
        cache: Option<&WaveformDetailCache>,
    ) -> Option<Preview> {
        if let TransformSource::Fixed(waveform) = &self.source {
            return Some(Preview {
                waveform: Arc::clone(waveform),
                frame_start: self.start,
                start: self.start,
                end: self.end,
            });
        }
        let source = waveform_frame::event_source_window(event, visible.clone())?;
        event.source_start = source.start;
        event.start = visible.start;
        event.end = visible.end;
        let count = usize::try_from(event.length())
            .ok()?
            .min(MAX_BINS.checked_div(target_count)?);
        if count == 0 {
            return None;
        }
        let waveform = match &self.source {
            TransformSource::Direct(read) => {
                let mut budget = waveform_frame::RANGE_BUDGET / target_count;
                read.render(event, count, &mut budget, cache)?
            }
            TransformSource::Processed {
                waveform,
                period,
                ticks,
            } => processed_slide(waveform, *period, event, *ticks, count)?,
            TransformSource::Fixed(_) => return None,
        };
        Some(Preview {
            waveform: Arc::new(waveform),
            frame_start: event.start,
            start: event.start,
            end: event.end,
        })
    }
}

fn event_peaks(
    source: &CachedWaveform,
    event: AudioEvent,
    bins: Vec<[hex_session::CachedPeak; 2]>,
) -> Option<CachedWaveform> {
    let waveform = CachedWaveform::from_peaks(usize::try_from(event.length()).ok()?, bins).ok()?;
    // The read, gain, and fade use the same positions and factors on both channels.
    if source.has_identical_channels() {
        waveform.with_identical_channels().ok()
    } else {
        Some(waveform)
    }
}

/// The accepted child peaks cover its finite playback, which can end partway
/// through a cycle. Wrap only when the full period is available.
fn source_period(root: &hex_project::RetainedAudioRoot, frames: usize) -> Option<usize> {
    let cycles = root.clip.repeat_cycles(&root.tempo).ok()??;
    let (a, b) = cycles.cycles().full_bounds(0)?;
    let length = cycles
        .frame_at_elapsed(b)
        .ok()?
        .checked_sub(cycles.frame_at_elapsed(a).ok()?)?;
    usize::try_from(length)
        .ok()
        .filter(|n| (1..=frames).contains(n))
}

/// A processed child cannot be read from raw asset peaks. Shift its accepted
/// samples under the fixed event, applying gain and fade at the destination.
fn processed_slide(
    source: &CachedWaveform,
    period: Option<usize>,
    event: AudioEvent,
    ticks: i64,
    count: usize,
) -> Option<CachedWaveform> {
    let first = i128::from(event.source_start) + i128::from(ticks);
    let boundary = bin_boundaries(event.length(), count);
    let position = |at| (first + i128::from(at)).clamp(0, source.source_frames() as i128) as usize;
    let mut bins = Vec::with_capacity(count);
    for i in 0..count {
        let offset = boundary(i);
        let mut peaks = if let Some(period) = period {
            let start = (first + i128::from(offset)).rem_euclid(period as i128) as usize;
            let length = usize::try_from(boundary(i + 1) - offset).ok()?.min(period);
            if length <= period - start {
                aggregate_peaks(source, start, start + length)?
            } else {
                aggregate_ranges(source, &[start..period, 0..length - (period - start)])?
            }
        } else {
            let start = position(offset);
            let end = position(boundary(i + 1));
            if start < end {
                aggregate_peaks(source, start, end)?
            } else {
                [hex_session::CachedPeak { min: 0., max: 0. }; 2]
            }
        };
        let mut gain = event.gain.linear();
        if let Some(fade) = event.fade {
            let midpoint = offset + (boundary(i + 1) - offset) / 2;
            let frame = event
                .source_start
                .checked_add(midpoint)?
                .checked_sub(fade.source_start())?;
            gain *= fade.shape().gain_at(frame);
        }
        for peak in &mut peaks {
            peak.min *= gain;
            peak.max *= gain;
        }
        bins.push(peaks);
    }
    event_peaks(source, event, bins)
}

/// Freeze the selected reads for the gesture and its receipt. Untouched
/// events still use the placement source map.
pub(super) fn transformed(
    clip: ClipId,
    root: &AudioClipEdit,
    state: &ViewState,
    operation: &AudioEventEdit,
    candidate: &hex_project::Clip,
) -> Vec<Transformed> {
    if let AudioEventEdit::Transform(transform) = operation {
        let events = candidate.audio_events();
        let targeted = |e: &&AudioEvent| transform.targets(**e);
        let limit = MAX_BINS / events.events.iter().filter(targeted).count().max(1);
        let mut budget = waveform_frame::RANGE_BUDGET;
        let original = state
            .project
            .editable_audio_clip(clip)
            .and_then(|clip| clip.editable_audio_events_view().ok());
        let original_event = |id| original.as_ref()?.events.iter().find(|e| e.id == id);
        return events
            .events
            .iter()
            .filter(targeted)
            .filter_map(|&event| {
                let frames = usize::try_from(event.length()).ok()?;
                let count = frames.min(limit);
                if count == 0 {
                    return None;
                }
                let source = if matches!(transform, AudioEventTransform::Stretch { .. }) {
                    // Time stretching preserves the read window. Scale its accepted
                    // peak geometry until the worker publishes the processed samples.
                    let item = original_event(event.id)?;
                    let held = Source::capture_bins(
                        clip,
                        root,
                        state,
                        item.start,
                        item.end,
                        count,
                        Capture::Forward,
                    )?;
                    TransformSource::Fixed(Arc::new(
                        CachedWaveform::from_preview_peaks(
                            held.waveform.source_frames(),
                            frames,
                            held.waveform.bins().to_vec(),
                        )
                        .ok()?,
                    ))
                } else {
                    let child = &events.retained_source(event.source)?.clip;
                    match (FrameRead::new(state, child, event), transform) {
                        (Some(read), AudioEventTransform::Slide { .. }) => {
                            TransformSource::Direct(Box::new(read))
                        }
                        (Some(read), _) => TransformSource::Fixed(Arc::new(read.render(
                            event,
                            count,
                            &mut budget,
                            None,
                        )?)),
                        (None, AudioEventTransform::Slide { ticks, .. }) => {
                            let prepared = state.audio_clip_waveforms.get(&clip)?;
                            // A slide can fork a shared source. Use the accepted ID
                            // before applying the candidate event's gate.
                            let (source, period) = if let Some(sources) = &prepared.event_sources {
                                let id = original_event(event.id)?.source;
                                let source = sources.waveform(id)?;
                                let period = original
                                    .as_ref()?
                                    .retained_source(id)
                                    .and_then(|root| source_period(root, source.source_frames()));
                                (source, period)
                            } else {
                                (&prepared.event_source.as_ref()?.waveform, None)
                            };
                            TransformSource::Processed {
                                waveform: Arc::clone(source),
                                period,
                                ticks: *ticks,
                            }
                        }
                        (None, _) => return None,
                    }
                };
                Some(Transformed {
                    source,
                    start: event.start,
                    end: event.end,
                })
            })
            .collect();
    }
    let ranges = match operation {
        AudioEventEdit::ReverseRange { start, end } => vec![(*start, *end)],
        AudioEventEdit::Reverse { events: ids } => {
            let Some(events) = state
                .project
                .editable_audio_clip(clip)
                .and_then(|clip| clip.editable_audio_events_view().ok())
            else {
                return Vec::new();
            };
            let selected = ids
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>();
            events
                .events
                .iter()
                .filter(|e| selected.contains(&e.id))
                .map(|e| (e.start, e.end))
                .collect()
        }
        _ => return Vec::new(),
    };
    let limit = MAX_BINS / ranges.len().max(1);
    ranges
        .into_iter()
        .filter_map(|(start, end)| {
            let source =
                Source::capture_bins(clip, root, state, start, end, limit, Capture::Reverse)?;
            let first = source.frame_origin;
            let last = first.checked_add(source.waveform.source_frames() as u64)?;
            Some(Transformed {
                source: TransformSource::Fixed(source.waveform),
                start: first,
                end: last,
            })
        })
        .collect()
}

enum Capture {
    Clipboard,
    Forward,
    Reverse,
}

impl Source {
    pub(super) fn capture(
        clip: ClipId,
        root: &AudioClipEdit,
        state: &ViewState,
        first: u64,
        end: u64,
    ) -> Option<Self> {
        Self::capture_bins(clip, root, state, first, end, MAX_BINS, Capture::Clipboard)
    }
    fn capture_bins(
        clip: ClipId,
        root: &AudioClipEdit,
        state: &ViewState,
        first: u64,
        end: u64,
        limit: usize,
        capture: Capture,
    ) -> Option<Self> {
        let tempo = state.project.tempo_map();
        let frame_origin = root.root_frame_at(first, tempo).ok()?;
        let frames = root
            .root_frame_at(end, tempo)
            .ok()?
            .checked_sub(frame_origin)?;
        let frame_count = usize::try_from(frames).ok()?;
        let count = frame_count.min(limit);
        if count == 0 {
            return None;
        }
        let clip_data = state.project.editable_audio_clip(clip)?;
        let prepared = state.audio_clip_waveforms.get(&clip);
        let original = state.waveforms.get(&clip_data.asset());
        // An ordinary split often has only asset peaks. Resolve the event's
        // actual read window before transforming those peaks.
        let projection = if prepared.is_none() && clip_data.audio_edit().is_some() {
            if matches!(capture, Capture::Clipboard) {
                return None;
            }
            Some(waveform_frame::Projection::new(
                &state.project,
                clip_data,
                original?,
                None,
                None,
                Some(hex_project::ClipGain::UNITY),
            )?)
        } else {
            None
        };
        let query = projection
            .as_ref()
            .and_then(|projection| projection.query());
        let mut budget = waveform_frame::RANGE_BUDGET;
        // Clipboard coordinates are relative to the event root. A cropped,
        // phased, repeated, or directed Arrangement window can contain
        // different samples at the same offset.
        let prepared = match prepared {
            Some(view) => Some(prepared_event_root_waveform(clip_data, view)?),
            None => None,
        };
        let boundary = bin_boundaries(frames, count);
        let mut bins = Vec::with_capacity(count);
        for i in 0..count {
            let (start, end) = if matches!(capture, Capture::Reverse) {
                (frames - boundary(i + 1), frames - boundary(i))
            } else {
                (boundary(i), boundary(i + 1))
            };
            let a = frame_origin.checked_add(start)?;
            let b = frame_origin.checked_add(end)?;
            let peaks = if let Some(prepared) = prepared {
                aggregate_peaks(prepared, usize::try_from(a).ok()?, usize::try_from(b).ok()?)
            } else if let Some(projection) = &projection {
                let query = query.as_ref()?;
                let events = root.domain.events.as_deref()?;
                let index = events.events.partition_point(|event| event.end <= a);
                let (read, visible) = if let Some(event) = events.events.get(index)
                    && let Some(visible) = waveform_frame::event_source_window(*event, a..b)
                {
                    (
                        waveform_frame::Clock::Event(event.id).resolve(query)?,
                        visible,
                    )
                } else if root.placement.is_none() && root.content_view.is_none() {
                    let frame = |at: u64| {
                        clip_data
                            .start()
                            .checked_add(at.checked_sub(root.view_start)?)
                    };
                    (
                        waveform_frame::Read::Arrangement(query),
                        frame(a)?..frame(b)?,
                    )
                } else {
                    return None;
                };
                Some(waveform_frame::coarse(
                    &read,
                    original?,
                    projection.source_window_start(),
                    None,
                    visible,
                    32,
                    &mut budget,
                )?)
            } else {
                let original = original?;
                let a = clip_data.start().checked_add(a)?;
                let b = clip_data.start().checked_add(b)?;
                let ranges = timeline_source_ranges_at(
                    clip_data,
                    clip_data.start(),
                    a..b,
                    original.source_frames(),
                );
                aggregate_ranges(original, ranges.as_slice())
            };
            bins.push(peaks.unwrap_or([hex_session::CachedPeak { min: 0.0, max: 0.0 }; 2]));
        }
        Some(Self {
            waveform: Arc::new(CachedWaveform::from_peaks(frame_count, bins).ok()?),
            root: root.clone(),
            project_tempo: state.project.shared_tempo_map(),
            first,
            frame_origin,
        })
    }
    pub(super) fn preview(
        &self,
        root: &AudioClipEdit,
        tempo: &TempoMap,
        start: u64,
        length: u64,
    ) -> Option<Preview> {
        // Changed processing must wait for its own worker summary. Old peaks
        // cannot stand in for a newly warped or retimed processing root.
        if self.root.domain.clock != root.domain.clock {
            return None;
        }
        if matches!(root.domain.clock, hex_project::AudioDomainClock::Beats(_)) {
            let captured = self.root.processing_tempo(&self.project_tempo);
            let destination = root.processing_tempo(tempo);
            if (!std::ptr::eq(captured, destination) && captured != destination)
                || self.root.processing_origin().ok()? != root.processing_origin().ok()?
            {
                return None;
            }
        }
        let end = start.checked_add(length)?;
        let first = root.root_frame_at(start, tempo).ok()?;
        let last = root.root_frame_at(end, tempo).ok()?;
        let frames = last.checked_sub(first)?;
        let frame_count = usize::try_from(frames).ok()?;
        let count = frame_count.min(MAX_BINS);
        if count == 0 {
            return None;
        }
        // A frame-clock translation preserves every source-relative bin.
        if matches!(root.domain.clock, hex_project::AudioDomainClock::Frames(_))
            && frame_count == self.waveform.source_frames()
        {
            return Some(Preview {
                waveform: Arc::clone(&self.waveform),
                frame_start: first,
                start,
                end,
            });
        }
        let boundary = bin_boundaries(frames, count);
        let mut bins = Vec::with_capacity(count);
        for i in 0..count {
            let frame = |index: usize| first.checked_add(boundary(index));
            let source_frame = |frame| {
                let position = root.root_position_at(frame, tempo).ok()?;
                let source = self
                    .first
                    .checked_add(position.saturating_sub(start).min(length))?;
                usize::try_from(
                    self.root
                        .root_frame_at(source, &self.project_tempo)
                        .ok()?
                        .saturating_sub(self.frame_origin),
                )
                .ok()
            };
            let a = source_frame(frame(i)?)?;
            let b = source_frame(frame(i + 1)?)?
                .max(a.checked_add(1)?)
                .min(self.waveform.source_frames());
            bins.push(self.waveform.peaks_for_frames(a, b)?);
        }
        Some(Preview {
            waveform: Arc::new(CachedWaveform::from_peaks(frame_count, bins).ok()?),
            frame_start: first,
            start,
            end,
        })
    }
}

#[test]
fn clipboard_frame_translation_preserves_uneven_peak_bins() {
    use hex_project::{Command, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "clip".into(),
            path: "clip.wav".into(),
            sample_rate: 48_000,
            frames: 16_384,
        }))
        .unwrap()
    else {
        panic!("expected audio")
    };
    let root =
        AudioClipEdit::reconstruct_plain_pitch(editor.project().clip(clip).unwrap(), 100).unwrap();
    let tempo = editor.project().tempo_map();
    let frames = 6_144;
    let bounds = bin_boundaries(frames, MAX_BINS);
    let bins = (0..MAX_BINS)
        .map(|i| {
            let hit = (bounds(i)..bounds(i + 1)).contains(&3_072);
            [hex_session::CachedPeak {
                min: 0.,
                max: if hit { 1. } else { 0. },
            }; 2]
        })
        .collect();
    let source = Source {
        root: root.clone(),
        project_tempo: editor.project().shared_tempo_map(),
        first: 0,
        frame_origin: 0,
        waveform: Arc::new(CachedWaveform::from_peaks(frames as usize, bins).unwrap()),
    };
    let preview = source.preview(&root, tempo, 2000, frames).unwrap();
    assert!(Arc::ptr_eq(&source.waveform, &preview.waveform));
    assert_eq!(preview.frame_start, 2000);
    assert_eq!(
        preview.waveform.peaks_for_frames(3_072, 3_073).unwrap()[0].max,
        1.
    );
    assert_eq!(
        preview.waveform.peaks_for_frames(4_096, 4_097).unwrap()[0].max,
        0.
    );
}

#[test]
fn musical_clipboard_capture_uses_unshifted_preview_root_after_play_start() {
    use hex_project::{
        AudioViewResizeOperation, Command, Created, Editor, Project, WarpMode, default_audio_warp,
    };
    use hex_session::service::{AudioClipWaveform, AudioPreviewWaveform, ViewState};
    use std::collections::BTreeMap;

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "warped".into(),
            path: "warped.wav".into(),
            sample_rate: 48_000,
            frames: 4_096,
        }))
        .unwrap()
    else {
        panic!("expected audio")
    };
    let settings = default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    let root = editor.project().clip(clip).unwrap().audio_event_root();
    let half = root.view_start + (root.view_end - root.view_start) / 2;
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: AudioViewResizeOperation::PlayStart { position: half },
            },
        ))
        .unwrap();
    let root = editor.project().clip(clip).unwrap().audio_event_root();
    let root_frames = root
        .projected_domain(editor.project().tempo_map())
        .unwrap()
        .1 as usize;
    let outer = Arc::new(
        CachedWaveform::from_peaks(
            root_frames,
            vec![[hex_session::CachedPeak { min: 0.0, max: 0.0 }; 2]; root_frames],
        )
        .unwrap(),
    );
    let forward = Arc::new(
        CachedWaveform::from_peaks(
            root_frames,
            vec![
                [hex_session::CachedPeak {
                    min: -0.75,
                    max: 0.75
                }; 2];
                root_frames
            ],
        )
        .unwrap(),
    );
    let mut audio_clip_waveforms = BTreeMap::new();
    audio_clip_waveforms.insert(
        clip,
        AudioClipWaveform {
            waveform: outer,
            offset: 0,
            length: root_frames as u64,
            preview_root: Some(AudioPreviewWaveform {
                waveform: forward,
                origin: 0,
            }),
            neutral_musical: None,
            event_source: None,
            event_sources: None,
        },
    );
    let state = ViewState {
        project: Arc::new(editor.project().clone()),
        canonical_audio_source: None,
        comparison_audio: None,
        waveforms: Arc::new(BTreeMap::new()),
        source_overviews: Default::default(),
        audio_clip_waveforms: Arc::new(audio_clip_waveforms),
        midi_preview: Arc::new(hex_engine::MidiArrangementPreview::default()),
        gain_preview: Ok(Arc::new(hex_engine::GainAutomationPreview::default())),
        timeline_frames: root_frames as u64,
        can_undo: true,
        can_redo: false,
        revision: 1,
        unsaved: false,
        document_path: None,
    };
    let captured = Source::capture(clip, &root, &state, 0, half)
        .expect("clipboard captures forward preview root for musical clip");
    assert!(
        (captured.waveform.peaks_for_frames(0, 16).unwrap()[0].max - 0.75).abs() < 1e-6,
        "clipboard capture must read unshifted preview_root rather than shifted outer waveform"
    );
}
