//! Clip-local waveform editing. Only selection, viewport and previews live here.
//! A shared Window lease owns held event/selection/fade input; pending receipts
//! retain frozen release geometry independently until the canonical terminal.
mod fades;
#[cfg(all(test, feature = "ui-test-support"))]
mod free_placement_tests;
mod markers;
mod navigation;
mod paint;
mod pending;
pub(in crate::editor) use pending::PlacementSelection;
mod placement;
mod play_start;
mod playhead;
#[cfg(all(test, feature = "ui-test-support"))]
mod playhead_tests;
mod pointer;
mod projection;
#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
mod transients;
mod view;
mod waveform_preview;
#[cfg(all(test, feature = "ui-test-support"))]
mod workflow_tests;
use super::{
    EditorView, musical_time::SnapGrid, signed_frame_viewport::SignedFrameViewport,
    viewport::Viewport,
};
use gpui::{Bounds, Pixels};
use hex_project::{AudioClipEdit, AudioEvent, AudioEventEdit, ClipId};
use hex_session::service::Request;
pub(super) use placement::MusicalEventWaveform;
pub(in crate::editor) use play_start::Camera as PlayStartCamera;
pub(super) use view::view;

fn is_event_amplitude_edit(operation: &AudioEventEdit) -> bool {
    matches!(
        operation,
        AudioEventEdit::SetFade { .. } | AudioEventEdit::SetGain { .. }
    )
}

/// Placed cycles expose the complete retained root while loop markers move.
/// Frame containers also expose material after the Arrangement window ends;
/// their camera origin stays at the Arrangement window start. These
/// display bounds never extend the Arrangement window or alter playback.
/// Units remain the root's declared AudioDomainClock.
pub(in crate::editor) fn editor_bounds(root: &AudioClipEdit) -> (u64, u64) {
    if root.placement.is_some() {
        (0, root.domain.clock.length())
    } else if root
        .domain
        .events
        .as_ref()
        .is_some_and(|e| !e.sources.is_empty())
    {
        (root.view_start, root.domain.clock.length())
    } else {
        (root.view_start, root.view_end)
    }
}
/// The event grid anchors project time to the clip's saved play start whenever
/// that view exposes a forward or editable start cursor, so `clip.start()`
/// aligns with where playback begins.
pub(in crate::editor) fn event_grid_origin(
    clip: &hex_project::Clip,
    root: &AudioClipEdit,
    tempo: &hex_project::TempoMap,
) -> u64 {
    if let Some(position) = hex_project::AudioViewProjection::new(clip, tempo)
        .ok()
        .and_then(|projection| projection.play_start_position().ok().flatten())
        .filter(|&position| {
            root.content_view.is_none()
                || hex_project::preview_view_resize(
                    clip,
                    tempo,
                    hex_project::AudioViewResizeOperation::PlayStart { position },
                )
                .is_ok()
        })
    {
        return position;
    }
    if root.content_view.is_none() || matches!(root.timing, hex_project::AudioClipTiming::Frames) {
        root.view_start
    } else {
        editor_bounds(root).0
    }
}

/// Grouped events and processed frame roots expose their retained material
/// independently of the Arrangement window.
fn content_bounds(root: &AudioClipEdit) -> (u64, u64) {
    if root.domain.musical_event_source.is_some() {
        return (0, root.domain.clock.length());
    }
    if root.domain.events.as_ref().is_some_and(|events| {
        !events.sources.is_empty()
            || (matches!(root.timing, hex_project::AudioClipTiming::Frames)
                && (root.domain.looping
                    || root.domain.pitch_cents != 0
                    || !root.domain.source_gain.is_empty()
                    || root.content_view.is_some()))
    }) {
        (0, root.domain.clock.length())
    } else {
        editor_bounds(root)
    }
}
#[derive(Default)]
pub(super) struct State {
    owner: Option<(ClipId, u64)>,
    revision: u64,
    pub(super) source_view: bool,
    viewport: Option<Viewport>,
    negative_pan: u64,
    fit_back_negative: u64,
    frame_clip: Option<hex_project::Clip>,
    frame_bounds: Option<(u64, u64)>,
    // Last canonical (root position, projected frame), plus the latest admitted
    // grip (root position, visible frame offset, viewport length). Display only.
    canonical_start: Option<(u64, u64)>,
    start_grip: Option<(u64, u64, u64)>,
    frame_domain: Option<std::sync::Arc<hex_project::AudioClipDomain>>,
    source_viewport: Option<SignedFrameViewport>,
    source_fit_back: Option<Option<SignedFrameViewport>>,
    wheel: f32,
    source_wheel: f32,
    pub(super) source_bounds: Option<Bounds<Pixels>>,
    // Outer option is a retained fit; inner None preserves automatic full-view mode.
    fit_back: Option<Option<Viewport>>,
    cursor: u64,
    selected: Option<u64>,
    retained_selection: Option<(Vec<u64>, u64)>,
    retained_ancestors: Vec<u64>,
    range: Option<(u64, u64)>,
    grid: SnapGrid,
    pub(super) fade_key_held: bool,
    fade_hover: Option<u64>,
    fade_handle_hover: Option<(u64, super::fade_handles::Handle)>,
    pub(in crate::editor) bounds: Option<Bounds<Pixels>>,
    pub(super) gesture: Option<Gesture>,
    pan: Option<navigation::Pan>,
    clipboard: Option<Clipboard>,
    pending: Option<pending::Pending>,
    transients: Option<transients::Analysis>,
}
impl State {
    pub(in crate::editor) fn cursor(&self) -> u64 {
        self.cursor
    }

    fn set_fade_hover(
        &mut self,
        owner: (ClipId, u64),
        revision: u64,
        event: u64,
        hovered: bool,
    ) -> bool {
        if self.owner != Some(owner) || self.revision != revision {
            return false;
        }
        let next = if hovered {
            Some(event)
        } else {
            self.fade_hover.filter(|id| *id != event)
        };
        if self.fade_hover == next {
            return false;
        }
        self.fade_hover = next;
        true
    }

    pub(in crate::editor) fn release_fade_key(&mut self) -> bool {
        if !self.fade_key_held {
            return false;
        }
        self.fade_key_held = false;
        if self.fade_hover.is_none() {
            self.fade_handle_hover = None;
        }
        true
    }

    pub(super) fn clear_fit_back(&mut self) {
        self.fit_back = None;
        self.fit_back_negative = 0;
        self.source_fit_back = None;
    }
}
struct Clipboard {
    owner: (ClipId, u64),
    root: AudioClipEdit,
    length: u64,
    events: Vec<AudioEvent>,
    waveform: Option<waveform_preview::Source>,
}

fn retained_events(clip: &hex_project::Clip, path: &[u64]) -> Option<hex_project::AudioEvents> {
    let mut clip = clip.clone();
    for source in path {
        let events = clip.editable_audio_events_view().ok()?;
        clip = events.retained_source(*source)?.clip.clone();
    }
    clip.editable_audio_events().ok()
}
#[derive(Clone)]
pub(super) struct Gesture {
    anchor: u64,
    pointer_x: f32,
    origin_x: f32,
    moved: bool,
    kind: Kind,
    operation: Option<AudioEventEdit>,
    placement: Option<std::sync::Arc<placement::Preview>>,
}
const TOP_EDGE_OPTION_DRAG_THRESHOLD: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TopEdgeOptionAxis {
    Pending,
    Gain,
    Move,
}

/// Disambiguates an Option-drag started on an audio event's top edge once
/// pointer travel reaches the drag threshold: horizontal motion promotes to an
/// event duplicate/move drag, while vertical motion commits to event gain.
fn resolve_top_edge_option_axis(dx: f32, dy: f32, can_move: bool) -> TopEdgeOptionAxis {
    if !dx.is_finite() || !dy.is_finite() {
        return TopEdgeOptionAxis::Pending;
    }
    let abs_x = dx.abs();
    let abs_y = dy.abs();
    if can_move && abs_x >= TOP_EDGE_OPTION_DRAG_THRESHOLD && abs_x > abs_y {
        TopEdgeOptionAxis::Move
    } else if abs_y >= TOP_EDGE_OPTION_DRAG_THRESHOLD && (!can_move || abs_y >= abs_x) {
        TopEdgeOptionAxis::Gain
    } else {
        TopEdgeOptionAxis::Pending
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Select,
    PlayStart {
        position: u64,
        recovery_attempted: bool,
    },
    RangeMove {
        start: u64,
        end: u64,
    },
    FreeRangeMove {
        start: u64,
        end: u64,
        limits: (i64, i64),
    },
    Move {
        event: AudioEvent,
        limits: Option<(i64, i64)>,
        duplicate: bool,
    },
    WarpMarker {
        source_frame: u64,
        beat: hex_project::BeatTime,
        event: Option<u64>,
    },
    Leading(AudioEvent),
    Trailing(AudioEvent),
    Fade(fades::FadeGesture),
    Gain {
        event: AudioEvent,
        move_event: Option<AudioEvent>,
        move_limits: Option<(i64, i64)>,
        origin_y: f32,
        last_y: f32,
        value: f64,
    },
}

impl EditorView {
    fn event_context(&self) -> Option<(ClipId, AudioClipEdit, u64)> {
        let state = self.state.as_ref()?;
        let clip = self.detail_clip_id()?;
        let source = state.project.clip(clip)?;
        Some((clip, source.audio_event_root(), state.revision))
    }
    pub(super) fn held_audio_play_start_audition(
        &self,
    ) -> Option<hex_session::service::ArrangementPlayStartAudition> {
        use hex_session::service::{ArrangementPlayStartAudition, PlayStartEdit};
        let gesture = self.audio_detail.event.gesture.as_ref()?;
        let Kind::PlayStart { position, .. } = gesture.kind else {
            return None;
        };
        if position == gesture.anchor {
            return None;
        }
        let clip = self.detail_clip_id()?;
        let editor_revision = self.state.as_ref()?.revision;
        if self.audio_detail.event.owner != Some((clip, self.project_generation))
            || self.audio_detail.event.revision != editor_revision
        {
            return None;
        }
        Some(ArrangementPlayStartAudition {
            context: hex_engine::AudioSourceContext {
                project_generation: self.project_generation,
                editor_revision,
            },
            edit: PlayStartEdit::Audio { clip, position },
        })
    }

    pub(super) fn claim_audio_play_start_recovery(&mut self) -> bool {
        let Some(Gesture {
            kind: Kind::PlayStart {
                recovery_attempted, ..
            },
            ..
        }) = self.audio_detail.event.gesture.as_mut()
        else {
            return false;
        };
        !std::mem::replace(recovery_attempted, true)
    }

    fn event_context_current(&self) -> bool {
        self.event_context().is_some_and(|(clip, _, revision)| {
            self.audio_detail.event.owner == Some((clip, self.project_generation))
                && self.audio_detail.event.revision == revision
        })
    }
    /// Keep the affected track's cached scene responsive until the exact
    /// receipt installs or refuses the authored amplitude edit.
    pub(super) fn displayed_arrangement_event_clip(&self) -> Option<ClipId> {
        self.audio_detail
            .event
            .pending
            .as_ref()
            .filter(|pending| {
                pending.owner.1 == self.project_generation
                    && is_event_amplitude_edit(&pending.operation)
            })
            .map(|pending| pending.owner.0)
            .or_else(|| {
                self.held_arrangement_event_amplitude()
                    .map(|(clip, _)| clip)
            })
    }

    fn held_arrangement_event_amplitude(&self) -> Option<(ClipId, &AudioEventEdit)> {
        let editor = &self.audio_detail.event;
        let operation = editor.gesture.as_ref()?.operation.as_ref()?;
        if !is_event_amplitude_edit(operation)
            || !editor.retained_ancestors.is_empty()
            || !self.event_context_current()
        {
            return None;
        }
        Some((editor.owner?.0, operation))
    }

    /// An admitted amplitude preview belongs to its receipt across inspector changes.
    pub(super) fn arrangement_event_amplitude(
        &self,
        clip: &hex_project::Clip,
    ) -> Option<hex_project::AudioEvents> {
        if let Some(pending) = &self.audio_detail.event.pending
            && pending.owner == (clip.id(), self.project_generation)
            && is_event_amplitude_edit(&pending.operation)
        {
            return Some(pending.preview.clone());
        }
        let (held_clip, operation) = self.held_arrangement_event_amplitude()?;
        if held_clip != clip.id() {
            return None;
        }
        let clock = clip
            .audio_edit()
            .map_or(clip.duration(), |edit| edit.domain.clock.length());
        clip.editable_audio_events()
            .ok()?
            .edited(operation.clone(), clock)
            .ok()
    }

    pub(in crate::editor) fn audio_loop_current(&self) -> bool {
        self.event_context_current()
    }
    pub(in crate::editor) fn audio_loop_grid(&self) -> SnapGrid {
        self.audio_detail.event.grid
    }
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn set_audio_loop_grid(&mut self, grid: SnapGrid) {
        self.audio_detail.event.grid = grid;
    }
    pub(in crate::editor) fn audio_loop_time_selection(&self) -> Option<(u64, u64)> {
        self.event_context_current()
            .then_some(self.audio_detail.event.range)
            .flatten()
    }
    fn event_range(&self) -> Option<(u64, u64)> {
        if let Some(range) = self.audio_detail.event.range.filter(|(a, b)| a < b) {
            return Some(range);
        }
        let state = self.state.as_ref()?;
        let clip = state.project.clip(self.detail_clip_id()?)?;
        let selected = self.audio_detail.event.selected?;
        clip.editable_audio_events_view()
            .ok()?
            .events
            .iter()
            .find(|e| e.id == selected)
            .map(|e| (e.start, e.end))
    }
    /// Toggle the active time selection or explicitly selected event; retained
    /// geometry and source stay intact.
    pub(in crate::editor) fn event_toggle_active(&mut self) -> bool {
        if self.audio_detail.event.source_view || !self.event_context_current() {
            return false;
        }
        let range = self.audio_detail.event.range.filter(|(a, b)| a < b);
        let selected = self.audio_detail.event.selected;
        if range.is_none() && selected.is_none() {
            return false;
        }
        if self.activation_gesture_blocked()
            || self.audio_detail.event.pending.is_some()
            || self.audio_detail.event.gesture.is_some()
        {
            self.error = Some("finish the current edit before changing activation".into());
            return true;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(clip) = self.detail_clip_id().and_then(|id| state.project.clip(id)) else {
            return false;
        };
        let Ok(events) = clip.editable_audio_events_view() else {
            return false;
        };
        if let Some((start, end)) = range {
            let Some(any_active) = events.range_has_active_events(start, end) else {
                return false;
            };
            self.event_commit(AudioEventEdit::SetRangeActive {
                start,
                end,
                active: !any_active,
            });
            return true;
        }
        let Some(selected) = selected else {
            return false;
        };
        let Some(event) = events.events.iter().find(|event| event.id == selected) else {
            return false;
        };
        if let Some((path, event_id)) = self.audio_detail.event.retained_selection.clone() {
            if path.first() != Some(&event.source) {
                self.error = Some("retained audio selection changed".into());
                return true;
            }
            let Some(inner) = retained_events(clip, &path) else {
                return false;
            };
            let Some(event) = inner.events.iter().find(|event| event.id == event_id) else {
                self.error = Some("retained audio selection changed".into());
                return true;
            };
            let active = !event.active;
            self.event_commit(AudioEventEdit::SetRetainedPathActive {
                sources: path,
                events: vec![event_id],
                active,
            });
            return true;
        }
        let active = !event.active;
        self.event_commit(AudioEventEdit::SetActive {
            events: vec![selected],
            active,
        });
        true
    }
    fn event_retained_step(&mut self, forward: bool) {
        if self.activation_gesture_blocked()
            || self.audio_detail.event.pending.is_some()
            || self.audio_detail.event.gesture.is_some()
        {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(clip) = self.detail_clip_id().and_then(|id| state.project.clip(id)) else {
            return;
        };
        let Ok(events) = clip.editable_audio_events_view() else {
            return;
        };
        let Some(outer) = events
            .events
            .iter()
            .find(|event| Some(event.id) == self.audio_detail.event.selected)
        else {
            return;
        };
        let continuing = self
            .audio_detail
            .event
            .retained_selection
            .as_ref()
            .is_some_and(|(path, _)| path.first() == Some(&outer.source));
        if !continuing {
            self.audio_detail.event.retained_ancestors.clear();
        }
        let path = self
            .audio_detail
            .event
            .retained_selection
            .as_ref()
            .filter(|(path, _)| path.first() == Some(&outer.source))
            .map_or_else(|| vec![outer.source], |(path, _)| path.clone());
        let Some(inner) = retained_events(clip, &path) else {
            return;
        };
        if inner.events.is_empty() {
            return;
        }
        let current = self
            .audio_detail
            .event
            .retained_selection
            .as_ref()
            .filter(|(selected_path, _)| *selected_path == path)
            .and_then(|(_, id)| inner.events.iter().position(|event| event.id == *id));
        let index = match current {
            Some(index) if forward => (index + 1) % inner.events.len(),
            Some(index) => (index + inner.events.len() - 1) % inner.events.len(),
            None => 0,
        };
        self.audio_detail.event.retained_selection = Some((path, inner.events[index].id));
    }

    fn event_retained_depth(&mut self, deeper: bool) {
        if self.activation_gesture_blocked()
            || self.audio_detail.event.pending.is_some()
            || self.audio_detail.event.gesture.is_some()
            || !self.event_context_current()
        {
            return;
        }
        let Some((mut path, selected)) = self.audio_detail.event.retained_selection.clone() else {
            return;
        };
        let Some(clip) = self
            .state
            .as_ref()
            .and_then(|state| self.detail_clip_id().and_then(|id| state.project.clip(id)))
        else {
            return;
        };
        let Some(current) = retained_events(clip, &path) else {
            return;
        };
        if deeper {
            let Some(event) = current.events.iter().find(|event| event.id == selected) else {
                return;
            };
            if event.source == 0 || path.len() >= hex_project::MAX_RETAINED_AUDIO_DEPTH {
                return;
            }
            path.push(event.source);
            let Some(next) = retained_events(clip, &path) else {
                return;
            };
            let Some(event) = next.events.first() else {
                return;
            };
            self.audio_detail.event.retained_ancestors.push(selected);
            self.audio_detail.event.retained_selection = Some((path, event.id));
        } else if path.len() > 1 {
            let Some(source) = path.pop() else {
                return;
            };
            let Some(parent) = retained_events(clip, &path) else {
                return;
            };
            let Some(parent_id) = self.audio_detail.event.retained_ancestors.last().copied() else {
                return;
            };
            let Some(event) = parent
                .events
                .iter()
                .find(|event| event.id == parent_id && event.source == source)
            else {
                return;
            };
            self.audio_detail.event.retained_ancestors.pop();
            self.audio_detail.event.retained_selection = Some((path, event.id));
        }
    }
    pub(super) fn event_group_selected(&mut self) {
        if self.audio_detail.event.source_view
            || !self.event_context_current()
            || self.edit_pending()
            || self.audio_detail.event.pending.is_some()
        {
            return;
        }
        let Some((clip, _, revision)) = self.event_context() else {
            return;
        };
        let Some((start, end)) = self.event_range().filter(|(start, end)| start < end) else {
            return;
        };
        self.enqueue(Request::GroupAudioEvents {
            project_generation: self.project_generation,
            revision,
            clip,
            start,
            end,
        });
    }
    fn event_copy(&mut self, cut: bool) {
        if self.edit_pending()
            || self.audio_detail.event.pending.is_some()
            || !self.event_context_current()
        {
            return;
        }
        let Some((clip, root, _)) = self.event_context() else {
            return;
        };
        let Some((start, end)) = self.event_range() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(source) = state.project.clip(clip) else {
            return;
        };
        let clipboard = Clipboard {
            owner: (clip, self.project_generation),
            waveform: waveform_preview::Source::capture(clip, &root, state, start, end),
            root,
            length: end - start,
            events: match source.editable_audio_events_view() {
                Ok(events) => events.copy_range(start, end),
                Err(error) => {
                    self.error = Some(error.0.into());
                    return;
                }
            },
        };
        if cut {
            self.event_commit(AudioEventEdit::Delete { start, end });
            if let Some(pending) = self.audio_detail.event.pending.as_mut() {
                pending.clipboard = Some(clipboard);
            }
        } else {
            self.audio_detail.event.clipboard = Some(clipboard);
            self.audio_detail.event.cursor = start;
        }
    }
    fn event_paste(&mut self, insert: bool) {
        if self.edit_pending()
            || self.audio_detail.event.pending.is_some()
            || !self.event_context_current()
        {
            return;
        }
        let Some((clip, root, _)) = self.event_context() else {
            return;
        };
        let Some(clipboard) = self.audio_detail.event.clipboard.as_ref() else {
            return;
        };
        let last_event_end = root
            .domain
            .events
            .as_ref()
            .map_or(root.domain.clock.length(), |events| {
                events.events.last().map_or(0, |event| event.end)
            });
        let current_sources = root.domain.events.as_deref();
        let copied_sources = clipboard.root.domain.events.as_deref();
        let source_changed = |id| {
            current_sources.and_then(|events| events.warp_source(id))
                != copied_sources.and_then(|events| events.warp_source(id))
                || current_sources.and_then(|events| events.retained_source(id))
                    != copied_sources.and_then(|events| events.retained_source(id))
        };
        if clipboard.owner != (clip, self.project_generation)
            || !paste_domains_match(&root.domain, &clipboard.root.domain)
            || (!std::sync::Arc::ptr_eq(&root.domain, &clipboard.root.domain)
                && clipboard
                    .events
                    .iter()
                    .map(|event| event.source)
                    .filter(|id| *id != 0)
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .any(source_changed))
        {
            self.error = Some(
                "audio event clipboard belongs to a different or changed clip; copy the events again".into(),
            );
            return;
        }
        if !event_paste_fits_view(&root, self.audio_detail.event.cursor, clipboard.length) {
            self.error = Some("audio event paste exceeds the visible clip".into());
            return;
        }
        if insert
            && last_event_end
                .checked_add(clipboard.length)
                .is_none_or(|end| end > editor_bounds(&root).1)
        {
            self.error = Some("audio event insert needs free time inside the visible clip".into());
            return;
        }
        let operation = if insert {
            AudioEventEdit::Insert {
                at: self.audio_detail.event.cursor,
                length: clipboard.length,
                events: clipboard.events.clone(),
            }
        } else {
            AudioEventEdit::Paste {
                at: self.audio_detail.event.cursor,
                length: clipboard.length,
                events: clipboard.events.clone(),
            }
        };
        let waveform = self.state.as_ref().and_then(|state| {
            clipboard.waveform.as_ref().and_then(|source| {
                source.preview(
                    &root,
                    state.project.tempo_map(),
                    self.audio_detail.event.cursor,
                    clipboard.length,
                )
            })
        });
        self.event_commit(operation);
        if let Some(pending) = &mut self.audio_detail.event.pending {
            pending.waveform = waveform;
        }
    }
    fn event_delete(&mut self) {
        if let Some((start, end)) = self.event_range() {
            self.event_commit(AudioEventEdit::Delete { start, end });
        }
    }
    fn event_split(&mut self) {
        let Some((_, root, _)) = self.event_context() else {
            return;
        };
        if let Some((start, end)) = self.audio_detail.event.range.filter(|(a, b)| a < b) {
            self.event_commit(AudioEventEdit::SplitRange { start, end });
            return;
        }
        let at = self.audio_detail.event.cursor;
        if at > editor_bounds(&root).0 && at < editor_bounds(&root).1 {
            self.event_commit(AudioEventEdit::Split { at });
        }
    }
    // Releasing outside the waveform ends the same edit as releasing
    // inside it. Only explicit cancellation discards held input.
    fn event_release_pointer(&mut self, x: f32, modifiers: gpui::Modifiers) {
        self.event_update_pointer(x, modifiers);
        if let Some(gesture) = self.audio_detail.event.gesture.take() {
            if let Kind::PlayStart { position, .. } = gesture.kind {
                if position != gesture.anchor
                    && let Some((clip, _, _)) = self.event_context()
                {
                    self.finish_held_play_start_audition();
                    self.commit_audio_clip_loop(
                        clip,
                        hex_project::AudioViewResizeOperation::PlayStart { position },
                    );
                    self.settle_released_play_start_audition(clip);
                } else {
                    self.sync_held_play_start_audition();
                }
            } else if let Kind::WarpMarker {
                source_frame,
                beat,
                event,
            } = gesture.kind
            {
                if gesture.moved {
                    if let Some(event) = event {
                        self.commit_event_marker(event, source_frame, Some(beat));
                    } else {
                        self.finish_event_warp_drag(source_frame, beat);
                    }
                }
            } else if let Some(operation) = gesture.operation {
                self.event_commit(operation);
            }
        }
    }
    fn maybe_promote_gain_to_move(&mut self, x: f32, y: f32, modifiers: gpui::Modifiers) -> bool {
        if !x.is_finite() || !y.is_finite() || !self.event_context_current() || self.edit_pending()
        {
            return false;
        }
        let Some(gesture) = self.audio_detail.event.gesture.as_mut() else {
            return false;
        };
        if gesture.moved {
            return false;
        }
        let Kind::Gain {
            move_event: Some(event),
            move_limits,
            origin_y,
            ..
        } = gesture.kind
        else {
            return false;
        };
        if resolve_top_edge_option_axis(x - gesture.origin_x, y - origin_y, true)
            != TopEdgeOptionAxis::Move
        {
            return false;
        }
        gesture.kind = Kind::Move {
            event,
            limits: move_limits,
            duplicate: modifiers.alt,
        };
        gesture.operation = None;
        gesture.placement = None;
        self.audio_detail.event.retained_selection = None;
        self.set_held_gain_audition(None);
        self.event_update_pointer(x, modifiers);
        true
    }
    fn event_update_gain(&mut self, x: f32, y: f32, fine: bool) {
        if !x.is_finite() || !y.is_finite() || !self.event_context_current() || self.edit_pending()
        {
            self.audio_detail.event.gesture = None;
            self.set_held_gain_audition(None);
            return;
        }
        let Some(gesture) = self.audio_detail.event.gesture.as_mut() else {
            return;
        };
        let Kind::Gain {
            event,
            move_event,
            origin_y,
            last_y,
            value,
            ..
        } = &mut gesture.kind
        else {
            return;
        };
        *value = (*value + (f64::from(*last_y) - f64::from(y)) * if fine { 10.0 } else { 100.0 })
            .clamp(
                f64::from(hex_project::ClipGain::MIN_MILLIDB),
                f64::from(hex_project::ClipGain::MAX_MILLIDB),
            );
        *last_y = y;
        if !gesture.moved
            && resolve_top_edge_option_axis(
                x - gesture.origin_x,
                y - *origin_y,
                move_event.is_some(),
            ) == TopEdgeOptionAxis::Gain
        {
            gesture.moved = true;
        }
        let millidb = if gesture.moved {
            value.round() as i32
        } else {
            event.gain.millidb()
        };
        let operation = hex_project::ClipGain::new(millidb)
            .ok()
            .filter(|gain| *gain != event.gain)
            .map(|gain| match &self.audio_detail.event.retained_selection {
                Some((sources, id)) if *id == event.id => AudioEventEdit::SetRetainedGain {
                    sources: sources.clone(),
                    event: event.id,
                    gain,
                },
                _ => AudioEventEdit::SetGain {
                    event: event.id,
                    gain,
                },
            });
        if gesture.operation != operation {
            gesture.operation = operation;
            let edit = self.audio_detail.event.owner.and_then(|(clip, _)| {
                use hex_session::service::GainEdit;
                match self
                    .audio_detail
                    .event
                    .gesture
                    .as_ref()?
                    .operation
                    .as_ref()?
                {
                    AudioEventEdit::SetGain { event, gain } => Some(GainEdit::Event {
                        clip,
                        sources: Default::default(),
                        event: *event,
                        gain: *gain,
                    }),
                    AudioEventEdit::SetRetainedGain {
                        sources,
                        event,
                        gain,
                    } => Some(GainEdit::Event {
                        clip,
                        sources: sources.as_slice().into(),
                        event: *event,
                        gain: *gain,
                    }),
                    _ => None,
                }
            });
            self.set_held_gain_audition(edit);
        }
    }
    pub(super) fn event_gain_held(&self) -> bool {
        self.mode == super::EditorMode::Arrangement
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.revision == self.audio_detail.event.revision)
            && self.detail_clip_id().is_some_and(|clip| {
                self.audio_detail.event.owner == Some((clip, self.project_generation))
            })
            && self
                .audio_detail
                .event
                .gesture
                .as_ref()
                .is_some_and(|gesture| matches!(gesture.kind, Kind::Gain { .. }))
    }
    fn event_update_pointer(&mut self, x: f32, modifiers: gpui::Modifiers) {
        let platform = modifiers.platform;
        if let Some(Kind::Fade(fade)) = self.audio_detail.event.gesture.as_ref().map(|g| g.kind) {
            self.event_update_fade_pointer(
                x,
                fade.last_y,
                platform,
                modifiers.shift,
                modifiers.alt,
            );
            return;
        }
        let recovering_play_start = self
            .audio_detail
            .event
            .gesture
            .as_ref()
            .is_some_and(|g| matches!(g.kind, Kind::PlayStart { .. }))
            && self
                .detail_clip_id()
                .is_some_and(|clip| self.recovering_clip_play_start(clip));
        if !self.event_context_current() || (self.edit_pending() && !recovering_play_start) {
            self.audio_detail.event.gesture = None;
            self.sync_held_play_start_audition();
            return;
        }
        let Some(held) = self.audio_detail.event.gesture.as_mut() else {
            return;
        };
        if let Kind::Move { duplicate, .. } = &mut held.kind
            && *duplicate != modifiers.alt
        {
            *duplicate = modifiers.alt;
            // A refused destination must never commit a preview from the previous mode.
            held.operation = None;
            held.placement = None;
        }
        let mut gesture = held.clone();
        gesture.pointer_x = x;
        if !matches!(gesture.kind, Kind::Select) && !gesture.moved {
            if (x - gesture.origin_x).abs() < 3.0 {
                self.audio_detail.event.gesture = Some(gesture);
                return;
            }
            gesture.moved = true;
        }

        let Some((_, root, _)) = self.event_context() else {
            return;
        };
        let Some(raw) =
            self.event_pointer_position(x, self.audio_detail.event.grid != SnapGrid::Off)
        else {
            return;
        };
        let position = self.event_pointer_position(x, platform).unwrap_or(raw);
        match gesture.kind {
            Kind::PlayStart {
                recovery_attempted, ..
            } => {
                let Some(position) = self.audio_play_start_at_pointer(&root, &gesture, x, platform)
                else {
                    return;
                };
                gesture.kind = Kind::PlayStart {
                    position,
                    recovery_attempted,
                };
            }
            Kind::WarpMarker {
                source_frame,
                event,
                ..
            } => {
                let beat = if let Some(event) = event {
                    self.drag_scoped_marker(event, source_frame, gesture.anchor, position)
                } else {
                    markers::drag_beat(&root, source_frame, gesture.anchor, position)
                };
                let Some(beat) = beat else {
                    return;
                };
                gesture.kind = Kind::WarpMarker {
                    source_frame,
                    beat,
                    event,
                };
            }
            Kind::Select => {
                self.audio_detail.event.range =
                    Some((gesture.anchor.min(position), gesture.anchor.max(position)));
                self.audio_detail.event.cursor = position;
            }
            Kind::RangeMove { start, end } => {
                let candidate = (i128::from(start) + i128::from(raw) - i128::from(gesture.anchor))
                    .clamp(
                        i128::from(content_bounds(&root).0),
                        i128::from(
                            content_bounds(&root)
                                .1
                                .saturating_sub(end - start)
                                .max(content_bounds(&root).0),
                        ),
                    ) as u64;
                let destination = self
                    .event_snap_position(candidate, platform)
                    .unwrap_or(candidate)
                    .clamp(
                        content_bounds(&root).0,
                        content_bounds(&root)
                            .1
                            .saturating_sub(end - start)
                            .max(content_bounds(&root).0),
                    );
                gesture.operation = Some(AudioEventEdit::MoveRange {
                    start,
                    end,
                    destination,
                });
            }
            Kind::FreeRangeMove { .. }
            | Kind::Move {
                limits: Some(_), ..
            } => self.update_free_event_placement(&mut gesture, x, platform),
            Kind::Move {
                event,
                limits: None,
                duplicate,
            } => {
                let candidate =
                    (i128::from(event.start) + i128::from(raw) - i128::from(gesture.anchor)).clamp(
                        i128::from(content_bounds(&root).0),
                        i128::from(
                            content_bounds(&root)
                                .1
                                .saturating_sub(event.length())
                                .max(content_bounds(&root).0),
                        ),
                    ) as u64;
                let start = self
                    .event_snap_position(candidate, platform)
                    .unwrap_or(candidate)
                    .clamp(
                        content_bounds(&root).0,
                        content_bounds(&root)
                            .1
                            .saturating_sub(event.length())
                            .max(content_bounds(&root).0),
                    );
                gesture.operation = if duplicate {
                    i64::try_from(start)
                        .ok()
                        .map(|start| AudioEventEdit::Duplicate {
                            event: event.id,
                            start,
                        })
                } else {
                    Some(AudioEventEdit::Move {
                        event: event.id,
                        start,
                    })
                };
            }
            Kind::Leading(event) => {
                let start =
                    position.clamp(content_bounds(&root).0.min(event.end - 1), event.end - 1);
                gesture.operation = Some(AudioEventEdit::Trim {
                    event: event.id,
                    start,
                    end: event.end,
                });
            }
            Kind::Fade(_) | Kind::Gain { .. } => return,
            Kind::Trailing(event) => {
                let end = position.clamp(
                    event.start + 1,
                    content_bounds(&root).1.max(event.start + 1),
                );
                gesture.operation = Some(AudioEventEdit::Trim {
                    event: event.id,
                    start: event.start,
                    end,
                });
            }
        }
        if gesture.placement.is_some() && self.audio_detail.event.viewport.is_none() {
            self.store_event_camera(self.event_frame_window(&root));
        }
        let play_start = matches!(gesture.kind, Kind::PlayStart { .. });
        self.audio_detail.event.gesture = Some(gesture);
        if play_start {
            self.sync_held_play_start_audition();
        }
    }
    fn event_nudge(&mut self, right: bool, trim: bool, platform: bool) {
        let Some((clip_id, root, _)) = self.event_context() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(clip) = state.project.clip(clip_id) else {
            return;
        };
        let Ok(events) = clip.editable_audio_events_view() else {
            return;
        };
        let Some(event) = events
            .events
            .iter()
            .find(|e| Some(e.id) == self.audio_detail.event.selected)
            .copied()
        else {
            return;
        };
        let position = if trim { event.end } else { event.start };
        let tempo = state.project.tempo_map();
        let Ok(origin) = root.root_frame_at(event_grid_origin(clip, &root, tempo), tempo) else {
            return;
        };
        let Ok(frame) = root.root_frame_at(position, tempo) else {
            return;
        };
        let frame = i128::from(clip.start()) + i128::from(frame) - i128::from(origin);
        let Some(window) = self.event_project_window(&root) else {
            return;
        };
        let width = self
            .audio_detail
            .event
            .bounds
            .map_or(640.0, |b| f32::from(b.size.width));
        let Some(next) = self
            .audio_detail
            .event
            .grid
            .with_platform_modifier(platform)
            .adjacent_signed_frame(&state.project, frame, window, width, right)
        else {
            return;
        };
        if !trim
            && let Ok((first, last)) =
                state
                    .project
                    .audio_event_drag_bounds(clip_id, event.start, event.end)
        {
            let frame = next - i128::from(clip.start()) + i128::from(origin);
            let Ok(raw) = root.signed_root_position_at(frame, state.project.tempo_map()) else {
                return;
            };
            let start = raw.clamp(i128::from(first), i128::from(last)) as i64;
            self.event_commit(AudioEventEdit::Place {
                event: event.id,
                start,
            });
            return;
        }
        let Some(next) = self.event_position_from_signed_project_frame(&root, next) else {
            return;
        };
        if trim {
            if next > event.start {
                self.event_commit(AudioEventEdit::Trim {
                    event: event.id,
                    start: event.start,
                    end: next,
                });
            }
        } else {
            let bounds = content_bounds(&root);
            let start = next.clamp(
                bounds.0,
                bounds.1.saturating_sub(event.length()).max(bounds.0),
            );
            self.event_commit(AudioEventEdit::Move {
                event: event.id,
                start,
            });
        }
    }
    fn event_select_all(&mut self) {
        if let Some((_, root, _)) = self.event_context() {
            self.advance_selection_intent();
            self.audio_detail.event.range = Some((editor_bounds(&root).0, editor_bounds(&root).1));
            self.audio_detail.event.cursor = editor_bounds(&root).0;
        }
    }
    fn duplicate_selected_event(&mut self) {
        let Some(selected) = self.audio_detail.event.selected else {
            return;
        };
        let Some((clip, _, _)) = self.event_context() else {
            return;
        };
        let Some(source) = self
            .state
            .as_ref()
            .and_then(|state| state.project.clip(clip))
        else {
            return;
        };
        let Some(event) = source.editable_audio_events_view().ok().and_then(|events| {
            events
                .events
                .iter()
                .find(|event| event.id == selected)
                .copied()
        }) else {
            return;
        };
        let Ok(start) = i64::try_from(event.end) else {
            self.error = Some("audio event duplicate exceeds its timeline".into());
            return;
        };
        self.event_commit(AudioEventEdit::Duplicate {
            event: event.id,
            start,
        });
    }
    fn event_duplicate(&mut self) {
        let Some((start, end)) = self.event_range() else {
            return;
        };
        let Some((clip, root, _)) = self.event_context() else {
            return;
        };
        if !event_paste_fits_view(&root, end, end - start) {
            self.error = Some("audio event duplicate exceeds the visible clip".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(clip) = state.project.clip(clip) else {
            return;
        };
        let events = match clip.editable_audio_events_view() {
            Ok(events) => events.copy_range(start, end),
            Err(error) => {
                self.error = Some(error.0.into());
                return;
            }
        };
        self.event_commit(AudioEventEdit::Paste {
            at: end,
            length: end - start,
            events,
        });
    }
    pub(super) fn refresh_audio_event_modifiers(&mut self, modifiers: gpui::Modifiers) -> bool {
        let Some((pointer, kind)) = self
            .audio_detail
            .event
            .gesture
            .as_ref()
            .map(|g| (g.pointer_x, g.kind))
        else {
            return false;
        };
        if matches!(kind, Kind::Gain { .. }) {
            return false;
        }
        if let Kind::Fade(fade) = kind {
            return self.event_update_fade_pointer(
                pointer,
                fade.last_y,
                modifiers.platform,
                modifiers.shift,
                modifiers.alt,
            );
        }
        self.event_update_pointer(pointer, modifiers);
        true
    }
    fn remember_audio_fit(&mut self) {
        if self.event_context_current() {
            self.audio_detail.event.fit_back = Some(self.audio_detail.event.viewport);
            self.audio_detail.event.fit_back_negative = self.audio_detail.event.negative_pan;
        }
    }
    /// Manual fit calculation in the source root's output clock.
    pub(super) fn fit_audio_interval(&mut self, range: (u64, u64), remember: bool) -> bool {
        if !self.event_context_current() {
            return false;
        }
        let Some((_, root, _)) = self.event_context() else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let tempo = state.project.tempo_map();
        let bounds = content_bounds(&root);
        let Ok(first) = root.root_frame_at(editor_bounds(&root).0, tempo) else {
            return false;
        };
        let (Ok(a), Ok(b)) = (
            root.root_frame_at(range.0.clamp(bounds.0, bounds.1), tempo),
            root.root_frame_at(range.1.clamp(bounds.0, bounds.1), tempo),
        ) else {
            return false;
        };
        if a >= b {
            return false;
        }
        let window = SignedFrameViewport {
            start: i128::from(a) - i128::from(first),
            length: b - a,
        };
        if window == self.event_frame_window(&root) {
            return false;
        }
        if remember {
            self.remember_audio_fit();
        }
        self.audio_detail.event.gesture = None;
        self.store_event_camera(window)
    }
    pub(super) fn event_zoom_back_available(&self) -> bool {
        self.event_context_current()
            && if self.audio_detail.event.source_view {
                self.audio_detail.event.source_fit_back.is_some()
            } else {
                self.audio_detail.event.fit_back.is_some()
            }
    }
    pub(super) fn event_fit_selection(&mut self, back: bool) -> bool {
        if !self.audio_navigation_idle() {
            return false;
        }
        if self.audio_detail.event.source_view {
            return self.source_fit(back);
        }
        if !self.event_context_current() {
            return false;
        }
        let Some((_, root, _)) = self.event_context() else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Ok(first) = root.root_frame_at(editor_bounds(&root).0, state.project.tempo_map())
        else {
            return false;
        };
        let Ok(end) = root.root_frame_at(editor_bounds(&root).1, state.project.tempo_map()) else {
            return false;
        };
        let horizon = end.saturating_sub(first);
        if horizon == 0 {
            return false;
        }
        let next = if back {
            let Some(prior) = self.audio_detail.event.fit_back.take() else {
                return false;
            };
            prior
        } else {
            let range = self.audio_detail.event.range.and_then(|(a, b)| {
                let first = a
                    .min(b)
                    .clamp(content_bounds(&root).0, content_bounds(&root).1);
                let last = a
                    .max(b)
                    .clamp(content_bounds(&root).0, content_bounds(&root).1);
                (first < last).then_some((first, last))
            });
            return self.fit_audio_interval(
                range.unwrap_or((content_bounds(&root).0, content_bounds(&root).1)),
                true,
            );
        };
        self.audio_detail.event.gesture = None;
        self.audio_detail.event.viewport = next;
        self.audio_detail.event.negative_pan = if next.is_some() {
            self.audio_detail.event.fit_back_negative
        } else {
            0
        };
        true
    }
}

/// Event edits may change the event list between copy and paste. Compare the
/// remaining processing without stripping retained group sources from the live view.
fn paste_domains_match(
    current: &hex_project::AudioClipDomain,
    copied: &hex_project::AudioClipDomain,
) -> bool {
    if std::ptr::eq(current, copied) {
        return true;
    }
    if current.events.is_none() && copied.events.is_none() {
        return current == copied;
    }
    let without_events = |domain: &hex_project::AudioClipDomain| {
        let mut copy = domain.clone();
        copy.events = None;
        copy
    };
    without_events(current) == without_events(copied)
}

fn event_paste_fits_view(root: &AudioClipEdit, at: u64, length: u64) -> bool {
    length > 0
        && at >= editor_bounds(root).0
        && at
            .checked_add(length)
            .is_some_and(|end| end <= editor_bounds(root).1)
}

#[cfg(test)]
mod top_edge_option_unit_tests {
    use super::*;

    #[test]
    fn gain_strip_geometry_matches_visual_strip_and_excludes_margins() {
        // Event sits at EVENT_TOP (25.0) with a 1 px border and 4 px inner gain
        // strip (26.0..30.0), inset 8 px from each outer edge, min width 20 px.
        assert!(view::gain_strip_contains(25.0, 50.0, 0.0, 100.0));
        assert!(view::gain_strip_contains(26.0, 50.0, 0.0, 100.0));
        assert!(view::gain_strip_contains(29.5, 50.0, 0.0, 100.0));
        assert!(!view::gain_strip_contains(24.5, 50.0, 0.0, 100.0));
        assert!(!view::gain_strip_contains(30.0, 50.0, 0.0, 100.0));
        // Horizontal insets match the rendered left/right 7 px inside the 1 px border.
        assert!(!view::gain_strip_contains(28.0, 7.5, 0.0, 100.0));
        assert!(view::gain_strip_contains(28.0, 8.0, 0.0, 100.0));
        assert!(view::gain_strip_contains(28.0, 92.0, 0.0, 100.0));
        assert!(!view::gain_strip_contains(28.0, 92.5, 0.0, 100.0));
        // Narrow events omit the gain strip so Option-drag duplicates cleanly.
        assert!(!view::gain_strip_contains(28.0, 10.0, 0.0, 19.0));
        assert!(view::gain_strip_contains(28.0, 10.0, 0.0, 20.0));
        // Non-finite coordinates are rejected.
        assert!(!view::gain_strip_contains(f32::NAN, 50.0, 0.0, 100.0));
        assert!(!view::gain_strip_contains(28.0, f32::INFINITY, 0.0, 100.0));
    }

    #[test]
    fn top_edge_option_axis_disambiguates_horizontal_duplicate_from_vertical_gain() {
        // Sub-threshold jitter stays pending so neither gesture locks prematurely.
        assert_eq!(
            resolve_top_edge_option_axis(2.0, 1.0, true),
            TopEdgeOptionAxis::Pending
        );
        assert_eq!(
            resolve_top_edge_option_axis(1.0, 2.0, true),
            TopEdgeOptionAxis::Pending
        );
        // Dominant horizontal travel promotes to duplicate/move even with small vertical wobble.
        assert_eq!(
            resolve_top_edge_option_axis(3.0, 0.0, true),
            TopEdgeOptionAxis::Move
        );
        assert_eq!(
            resolve_top_edge_option_axis(-5.0, 1.5, true),
            TopEdgeOptionAxis::Move
        );
        // Dominant vertical (or 45-degree diagonal) travel locks into gain.
        assert_eq!(
            resolve_top_edge_option_axis(0.0, 3.0, true),
            TopEdgeOptionAxis::Gain
        );
        assert_eq!(
            resolve_top_edge_option_axis(1.5, -4.0, true),
            TopEdgeOptionAxis::Gain
        );
        assert_eq!(
            resolve_top_edge_option_axis(3.0, 3.0, true),
            TopEdgeOptionAxis::Gain
        );
        // When move is unavailable, horizontal travel never promotes to move.
        assert_eq!(
            resolve_top_edge_option_axis(10.0, 0.0, false),
            TopEdgeOptionAxis::Pending
        );
        assert_eq!(
            resolve_top_edge_option_axis(10.0, 4.0, false),
            TopEdgeOptionAxis::Gain
        );
        // Non-finite deltas stay pending.
        assert_eq!(
            resolve_top_edge_option_axis(f32::NAN, 10.0, true),
            TopEdgeOptionAxis::Pending
        );
        assert_eq!(
            resolve_top_edge_option_axis(10.0, f32::NEG_INFINITY, true),
            TopEdgeOptionAxis::Pending
        );
    }
}
