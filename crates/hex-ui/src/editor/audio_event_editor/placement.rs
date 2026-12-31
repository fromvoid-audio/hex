//! Frame-fixed placement uses the model's whole-clip preview; the UI owns only
//! pointer geometry. Signed display space reaches either side of the clip;
//! the captured canonical bounds still limit actual retained-root growth.
use super::*;
use crate::editor::{
    waveform, waveform_frame,
    waveform_geometry::{WaveformMapping, WaveformViewCache},
};
use hex_project::{AudioDomainClock, AudioEventPlacementPreview, AudioEvents, Clip, TempoMap};
use hex_session::{CachedWaveform, service::ViewState};
use std::{rc::Rc, sync::Arc};

/// The accepted peak source is frozen with the model query. An unrelated actor
/// event can install new summaries while this edit still awaits its own receipt.
/// Never interpret those new summaries through the old candidate's source map.
pub(super) struct Preview {
    candidate: Clip,
    waveform_map: AudioEventPlacementPreview,
    source: Option<Source>,
    transformed: Vec<waveform_preview::Transformed>,
    origin_shift: i64,
    frame_shift: i128,
    grouped_start: Option<u64>,
    reversed_range: Option<(u64, u64)>,
    musical: Option<Arc<MusicalWaveformClock>>,
}
struct MusicalWaveformClock {
    tempo: TempoMap,
    original: AudioClipEdit,
    destination: AudioClipEdit,
}

/// A frozen source map for one event. Cache identity includes the exact held
/// preview and event ID, so an unrelated accepted revision cannot retarget it.
#[derive(Clone)]
pub(in crate::editor) struct MusicalEventWaveform {
    clock: Arc<MusicalWaveformClock>,
    event: u64,
    start: u64,
    end: u64,
    original_start: u64,
    gain: hex_project::ClipGain,
}

impl std::fmt::Debug for MusicalEventWaveform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("MusicalEventWaveform")
            .field(&self.event)
            .finish()
    }
}
impl PartialEq for MusicalEventWaveform {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.clock, &other.clock) && self.event == other.event
    }
}
impl Eq for MusicalEventWaveform {}

impl MusicalEventWaveform {
    pub(in crate::editor) fn gain(&self) -> hex_project::ClipGain {
        self.gain
    }

    pub(in crate::editor) fn ranges(
        &self,
        range: std::ops::Range<u64>,
        available: usize,
    ) -> waveform::SourceRanges {
        let mut ranges = waveform::SourceRanges::default();
        let tempo = &self.clock.tempo;
        let position = |frame| {
            let raw = self.clock.destination.root_position_at(frame, tempo).ok()?;
            let offset = raw.clamp(self.start, self.end) - self.start;
            self.clock
                .original
                .root_frame_at(self.original_start.checked_add(offset)?, tempo)
                .ok()
        };
        if let (Some(first), Some(last)) = (position(range.start), position(range.end)) {
            waveform::push_source_range(
                &mut ranges,
                first,
                last.max(first.saturating_add(1)),
                available,
            );
        }
        ranges
    }
}

enum Source {
    Processed(Arc<CachedWaveform>),
    Frame {
        waveform: Arc<CachedWaveform>,
        projection: Arc<waveform_frame::Projection>,
        clock: FrameClock,
    },
    Original {
        waveform: Arc<CachedWaveform>,
        clip: Clip,
        first: u64,
    },
}

enum FrameClock {
    Destination,
    Original(Option<Arc<AudioEvents>>),
}

// A streamed edit may only have asset peaks. A faded clip's processed
// peaks already include the old container fade. In both cases freeze the
// projection alongside its source until the placement receipt arrives.
fn range_source(
    state: &ViewState,
    original: &Clip,
    candidate: &Clip,
    before: &AudioClipEdit,
    after: &AudioClipEdit,
) -> Option<Source> {
    let (events, clock) = if before.domain.clock == after.domain.clock {
        // Re-evaluate the container fade at the destination.
        (
            Some(std::borrow::Cow::Owned(range_events(original, candidate)?)),
            FrameClock::Destination,
        )
    } else {
        // An expanded timeline cannot be validated against the old extent.
        // Use only intervals the placement model proves can be translated.
        (None, FrameClock::Original(before.domain.events.clone()))
    };
    let (waveform, projection) = waveform_frame::Projection::for_display_with_detail(
        &state.project,
        original,
        waveform_frame::DisplaySources {
            original: state.waveforms.get(&original.asset()),
            detail: None,
            prepared: state.audio_clip_waveforms.get(&original.id()),
        },
        waveform_frame::DisplayOverrides {
            fade: None,
            events,
            gain: None,
        },
    )?;
    Some(Source::Frame {
        waveform,
        projection,
        clock,
    })
}

fn range_events(original: &Clip, candidate: &Clip) -> Option<AudioEvents> {
    let mut events = candidate.audio_events();
    if !original.has_retained_audio_roots() && !events.sources.is_empty() {
        // PlaceRange promotes a direct root to one retained source without
        // changing its source coordinates. Bind that one source back to the
        // accepted asset for display only. Never flatten an existing group.
        let [root] = events.sources.as_slice() else {
            return None;
        };
        if root.clip.asset() != original.asset()
            || events.events.iter().any(|e| e.source != root.id)
        {
            return None;
        }
        for e in &mut events.events {
            e.source = 0;
        }
        events.sources.clear();
    }
    Some(events)
}

impl Preview {
    fn capture(
        state: &ViewState,
        clip: ClipId,
        operation: &AudioEventEdit,
        model: AudioEventPlacementPreview,
    ) -> Option<Self> {
        let original = state.project.editable_audio_clip(clip)?;
        let before = original.audio_event_root();
        let after = model.clip().audio_event_root();
        let transformed =
            waveform_preview::transformed(clip, &before, state, operation, model.clip());
        let prepared = state
            .audio_clip_waveforms
            .get(&clip)
            .and_then(|p| prepared_event_root_waveform(original, p));
        // A split frame clip may have asset peaks but no processed root.
        // Moving or copying a single event needs the same projection as a range.
        let needs_projection = !matches!(operation, AudioEventEdit::GroupRange { .. })
            && matches!(before.domain.clock, AudioDomainClock::Frames(_))
            && ((prepared.is_none() && original.audio_edit().is_some())
                || after.domain.events.as_ref().is_some_and(|events| {
                    events
                        .events
                        .iter()
                        .any(|e| model.waveform_destination(e.id).is_none())
                }));
        let source = needs_projection
            .then(|| range_source(state, original, model.clip(), &before, &after))
            .flatten()
            .or_else(|| prepared.map(|w| Source::Processed(Arc::clone(w))))
            .or_else(|| {
                if original.audio_edit().is_some() {
                    return None;
                }
                Some(Source::Original {
                    waveform: Arc::clone(state.waveforms.get(&original.asset())?),
                    clip: original.clone(),
                    first: before.view_start,
                })
            });
        let origin_shift = model
            .clip()
            .audio_event_coordinate_shift_from(original)
            .unwrap_or(0);
        let tempo = state.project.tempo_map();
        let frame_shift = i128::from(after.root_frame_at(after.view_start, tempo).ok()?)
            - i128::from(before.root_frame_at(before.view_start, tempo).ok()?);
        let reversed_range = match *operation {
            AudioEventEdit::ReverseRange { start, end } => Some((
                before.root_frame_at(start, tempo).ok()?,
                before.root_frame_at(end, tempo).ok()?,
            )),
            _ => None,
        };
        let grouped_start = match *operation {
            AudioEventEdit::GroupRange { start, .. }
            | AudioEventEdit::Transform(AudioEventTransform::LoopRange { start, .. }) => {
                if matches!(before.domain.clock, AudioDomainClock::Beats(_))
                    && matches!(after.domain.clock, AudioDomainClock::Frames(_))
                {
                    before.root_frame_at(start, tempo).ok()
                } else {
                    Some(start)
                }
            }
            _ => None,
        };
        let musical = (matches!(before.domain.clock, AudioDomainClock::Beats(_))
            && matches!(after.domain.clock, AudioDomainClock::Beats(_)))
        .then(|| {
            Arc::new(MusicalWaveformClock {
                tempo: tempo.clone(),
                original: before,
                destination: after,
            })
        });
        // Expanded and musical previews can only translate accepted peaks.
        // Query the identical cut before adding the ramps for that translation.
        // The displayed handles and the pending edit keep the faded candidate.
        let candidate = model.clip().clone();
        let waveform_map = if !matches!(
            source,
            Some(Source::Frame {
                clock: FrameClock::Destination,
                ..
            })
        ) && let AudioEventEdit::PlaceRange {
            start,
            end,
            destination,
            fade_ms: Some(_),
        } = *operation
        {
            state
                .project
                .preview_audio_event_edit(
                    clip,
                    &AudioEventEdit::PlaceRange {
                        start,
                        end,
                        destination,
                        fade_ms: None,
                    },
                )
                .ok()?
        } else {
            model
        };
        Some(Self {
            candidate,
            waveform_map,
            transformed,
            source,
            origin_shift,
            frame_shift,
            grouped_start,
            reversed_range,
            musical,
        })
    }
    fn transformed_event(&self, event: AudioEvent) -> Option<&waveform_preview::Transformed> {
        let index = self.transformed.partition_point(|p| p.end <= event.start);
        self.transformed
            .get(index)
            .filter(|p| p.start <= event.start && event.end <= p.end)
    }
    pub(super) fn visible_waveform(
        &self,
        event: AudioEvent,
        visible: std::ops::Range<u64>,
        cache: Option<&crate::editor::waveform_detail_cache::WaveformDetailCache>,
    ) -> Option<waveform_preview::Preview> {
        self.transformed_event(event)?
            .visible(event, visible, self.transformed.len(), cache)
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn transformed_waveform(
        &self,
        event: AudioEvent,
    ) -> Option<waveform_preview::Preview> {
        self.visible_waveform(event, event.start..event.end, None)
    }

    pub(super) fn slide_detail_span(
        &self,
        identity: hex_session::WaveformDetailIdentity,
        window: SignedFrameViewport,
    ) -> Option<(u64, u64)> {
        let window = window.shifted(self.frame_shift)?;
        let events = self.candidate.audio_edit()?.domain.events.as_deref()?;
        let mut spans = events.events.iter().filter_map(|&event| {
            let (a, b) = window.intersect(event.start, event.end)?;
            self.transformed_event(event)?
                .detail_span(identity, event, a..b)
        });
        let first = spans.next()?;
        Some(spans.fold(first, |(a, b), (c, d)| (a.min(c), b.max(d))))
    }
    pub(super) fn origin_shift(&self) -> i64 {
        self.origin_shift
    }
    pub(super) fn frame_shift(&self) -> i128 {
        self.frame_shift
    }
    pub(super) fn position(&self, position: u64) -> Option<u64> {
        u64::try_from(i128::from(position) + i128::from(self.origin_shift)).ok()
    }
    pub(super) fn grouped_start(&self) -> Option<u64> {
        self.grouped_start
    }
    pub(super) fn clip(&self) -> &Clip {
        &self.candidate
    }
    pub(super) fn replacement_spans(
        &self,
        events: &AudioEvents,
        operation: &AudioEventEdit,
    ) -> Vec<(u64, u64)> {
        let Some(operation) = self.rebased_operation(operation) else {
            return Vec::new();
        };
        let Ok(lead) = u64::try_from(self.origin_shift) else {
            return Vec::new();
        };
        if lead == 0 {
            return paint::replacement_spans(events, &operation);
        }
        let mut events = events.clone();
        for item in &mut events.events {
            let (Some(a), Some(b)) = (item.start.checked_add(lead), item.end.checked_add(lead))
            else {
                return Vec::new();
            };
            item.start = a;
            item.end = b;
        }
        paint::replacement_spans(&events, &operation)
    }
    fn rebased_operation(&self, operation: &AudioEventEdit) -> Option<AudioEventEdit> {
        let placed = |start| u64::try_from(i128::from(start) + i128::from(self.origin_shift)).ok();
        match *operation {
            AudioEventEdit::PlaceSelection { .. } => Some(operation.clone()),
            AudioEventEdit::Place { event, start } | AudioEventEdit::Duplicate { event, start } => {
                Some(AudioEventEdit::Move {
                    event,
                    start: placed(start)?,
                })
            }
            AudioEventEdit::PlaceRange {
                start,
                end,
                destination,
                ..
            } => Some(AudioEventEdit::MoveRange {
                start: self.position(start)?,
                end: self.position(end)?,
                destination: placed(destination)?,
                fade_ms: None,
            }),
            AudioEventEdit::DuplicateRange {
                start,
                end,
                destination,
            } => Some(AudioEventEdit::Paste {
                at: placed(destination)?,
                length: end.checked_sub(start)?,
                events: Vec::new(),
            }),
            _ => None,
        }
    }

    pub(super) fn range(&self, operation: &AudioEventEdit) -> Option<(u64, u64)> {
        if let Some(range) = self.reversed_range {
            return Some(range);
        }
        match self.rebased_operation(operation)? {
            AudioEventEdit::MoveRange {
                start,
                end,
                destination,
                ..
            } => Some((
                destination,
                destination.checked_add(end.checked_sub(start)?)?,
            )),
            AudioEventEdit::Paste { at, length, .. } => Some((at, at.checked_add(length)?)),
            _ => None,
        }
    }

    pub(super) fn waveform(
        &self,
        fragment: AudioEvent,
        first: u64,
        end: u64,
        cache: Rc<WaveformViewCache>,
        detail_cache: Option<(
            hex_session::WaveformDetailIdentity,
            &std::cell::RefCell<crate::editor::waveform_detail_cache::WaveformDetailCache>,
        )>,
        ink: u32,
    ) -> Option<gpui::Div> {
        use gpui::prelude::*;
        let event = fragment.id;
        if let Some(clock) = &self.musical {
            let (start, end_raw) = self.waveform_map.waveform_destination(event)?;
            let original_start = self.waveform_map.original_waveform_position(event, start)?;
            let Source::Processed(waveform) = self.source.as_ref()? else {
                return None;
            };
            let projection = MusicalEventWaveform {
                clock: Arc::clone(clock),
                event,
                start,
                end: end_raw,
                original_start,
                gain: self.clip().gain(),
            };
            return Some(
                waveform::waveform_canvas(
                    Arc::clone(waveform),
                    WaveformMapping::MusicalEvent(projection),
                    first,
                    end,
                    Some(cache),
                    None,
                    ink,
                )
                .debug_selector(move || format!("audio-event-waveform-{event}")),
            );
        }
        let original_window = || {
            Some(
                self.waveform_map.original_waveform_position(event, first)?
                    ..self.waveform_map.original_waveform_position(event, end)?,
            )
        };
        let element = match self.source.as_ref()? {
            Source::Processed(waveform) => waveform::waveform_source_segment_gain_view_cached(
                Arc::clone(waveform),
                0,
                original_window()?,
                self.clip().gain().linear(),
                true,
                cache,
                ink,
            ),
            Source::Frame {
                waveform,
                projection,
                clock,
            } => {
                let (id, visible) = match clock {
                    FrameClock::Destination => (
                        event,
                        waveform_frame::event_source_window(fragment, first..end)?,
                    ),
                    FrameClock::Original(None) => (1, original_window()?),
                    FrameClock::Original(Some(events)) => {
                        // New fragments can have different IDs from the original.
                        let window = original_window()?;
                        let index = events.events.partition_point(|e| e.end <= window.start);
                        let original = *events.events.get(index)?;
                        (
                            original.id,
                            waveform_frame::event_source_window(original, window)?,
                        )
                    }
                };
                waveform::waveform_canvas(
                    Arc::clone(waveform),
                    WaveformMapping::Frame {
                        projection: Arc::clone(projection),
                        clock: waveform_frame::Clock::Event(id),
                        fallback: None,
                    },
                    visible.start,
                    visible.end,
                    Some(cache),
                    None,
                    ink,
                )
            }
            Source::Original {
                waveform,
                clip,
                first,
            } => {
                let window = original_window()?;
                let a = clip
                    .start()
                    .checked_add(window.start.checked_sub(*first)?)?;
                let b = clip.start().checked_add(window.end.checked_sub(*first)?)?;
                if waveform.bounded_samples(0..1, 1).is_none()
                    && let Some((identity, detail_cache)) = detail_cache
                    && let Some((src_start, src_end)) =
                        crate::editor::waveform_source::visible_clip_source_span(
                            clip,
                            clip.start(),
                            a..b,
                            waveform.source_frames(),
                        )
                    && let Some((window_start, detail_waveform)) = detail_cache
                        .borrow()
                        .lookup_covering(identity, src_start, src_end)
                {
                    waveform::waveform_canvas(
                        detail_waveform,
                        WaveformMapping::ClipDetail {
                            clip: clip.clone(),
                            timeline_origin: clip.start(),
                            gain: None,
                            fade: None,
                            window_start,
                            total_source_frames: waveform.source_frames(),
                        },
                        a,
                        b,
                        Some(cache),
                        None,
                        ink,
                    )
                } else {
                    waveform::waveform_view_cached(waveform, clip, a..b, None, cache, ink)
                }
            }
        };
        Some(element.debug_selector(move || format!("audio-event-waveform-{event}")))
    }
}

impl EditorView {
    pub(super) fn update_free_event_placement(
        &self,
        gesture: &mut Gesture,
        x: f32,
        platform: bool,
    ) {
        // Only the current destination may be displayed or committed on release.
        gesture.operation = None;
        gesture.placement = None;
        let (origin, limits) = match gesture.kind {
            Kind::Move {
                event,
                limits: Some(limits),
                ..
            } => (event.start, limits),
            Kind::FreeRangeMove { start, limits, .. } => (start, limits),
            _ => return,
        };
        let Some((_, root, _)) = self.event_context() else {
            return;
        };
        let Some(bounds) = self.audio_detail.event.bounds else {
            return;
        };
        let width = f64::from(f32::from(bounds.size.width));
        if !x.is_finite() || !width.is_finite() || width <= 0.0 {
            return;
        }
        let (first, last) = limits;
        let viewport = self.event_frame_window(&root);
        let delta = ((f64::from(x) - f64::from(gesture.origin_x)) * viewport.length as f64 / width)
            .round() as i128;
        let Some(tempo) = self.state.as_ref().map(|state| state.project.tempo_map()) else {
            return;
        };
        let Ok(origin_frame) = root.signed_root_frame_at(i128::from(origin), tempo) else {
            return;
        };
        let (Ok(minimum), Ok(maximum)) = (
            root.signed_root_frame_at(i128::from(first), tempo),
            root.signed_root_frame_at(i128::from(last), tempo),
        ) else {
            return;
        };
        let raw_frame = origin_frame.saturating_add(delta).clamp(minimum, maximum);
        let frame = self
            .free_event_snap(&root, raw_frame, platform)
            .unwrap_or(raw_frame);
        let Ok(start) = root.signed_root_position_at(frame.clamp(minimum, maximum), tempo) else {
            return;
        };
        let start = start.clamp(i128::from(first), i128::from(last)) as i64;
        let operation = match gesture.kind {
            Kind::Move {
                event, duplicate, ..
            } if self.audio_detail.event.multiple() => {
                let Some(operation) =
                    self.audio_detail
                        .event
                        .group_placement(event, i128::from(start), duplicate)
                else {
                    return;
                };
                operation
            }
            Kind::Move {
                event,
                duplicate: true,
                ..
            } => AudioEventEdit::Duplicate {
                event: event.id,
                start,
            },
            Kind::Move {
                event,
                duplicate: false,
                ..
            } => AudioEventEdit::Place {
                event: event.id,
                start,
            },
            Kind::FreeRangeMove {
                start: from, end, ..
            } => AudioEventEdit::PlaceRange {
                start: from,
                end,
                destination: start,
                fade_ms: self.settings.track_defaults.auto_split_fade_ms(),
            },
            _ => return,
        };
        if let Some(preview) = self.placement_preview(&operation) {
            gesture.operation = Some(operation);
            gesture.placement = Some(preview);
        }
    }
    // The admitted frame clock continues beyond its old extent. Do not call
    // root_position_at here: its ordinary read contract clamps to that extent.
    pub(super) fn free_event_snap(
        &self,
        root: &AudioClipEdit,
        raw: i128,
        platform: bool,
    ) -> Option<i128> {
        let state = self.state.as_ref()?;
        let clip = state.project.editable_audio_clip(self.detail_clip_id()?)?;
        let frame = i128::from(clip.start()) + raw;
        let snapped = self
            .audio_detail
            .event
            .grid
            .with_platform_modifier(platform)
            .snap_signed_frame(
                &state.project,
                frame,
                self.event_project_window(root)?,
                f32::from(self.audio_detail.event.bounds?.size.width),
            )?;
        Some(snapped - i128::from(clip.start()))
    }
    pub(super) fn placement_preview(&self, operation: &AudioEventEdit) -> Option<Arc<Preview>> {
        self.placement_preview_result(operation).ok().flatten()
    }

    pub(super) fn placement_preview_result(
        &self,
        operation: &AudioEventEdit,
    ) -> Result<Option<Arc<Preview>>, hex_project::Invalid> {
        if !matches!(
            operation,
            AudioEventEdit::Place { .. }
                | AudioEventEdit::PlaceSelection { .. }
                | AudioEventEdit::Transform(_)
                | AudioEventEdit::Reverse { .. }
                | AudioEventEdit::ReverseRange { .. }
                | AudioEventEdit::PlaceRange { .. }
                | AudioEventEdit::Duplicate { .. }
                | AudioEventEdit::DuplicateRange { .. }
                | AudioEventEdit::GroupRange { .. }
        ) {
            return Ok(None);
        };
        let Some(state) = self.state.as_ref() else {
            return Ok(None);
        };
        let Some(clip) = self.detail_clip_id() else {
            return Ok(None);
        };
        let model = state.project.preview_audio_event_edit(clip, operation)?;
        Ok(Preview::capture(state, clip, operation, model).map(Arc::new))
    }
}
