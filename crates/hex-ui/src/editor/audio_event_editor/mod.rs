//! Clip-local waveform editing. Only selection, viewport and previews live here.
//! A shared Window lease owns held event/selection/fade input; pending receipts
//! retain frozen release geometry independently until the canonical terminal.
mod arranger;
mod clipboard;
mod editing;
mod fades;
mod fit;
#[cfg(all(test, feature = "ui-test-support"))]
mod free_placement_tests;
mod gestures;
mod markers;
mod menu;
pub(super) use menu::EventAction;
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
mod random_gain;
#[cfg(all(test, feature = "ui-test-support"))]
mod sample_drop_tests;
mod selection;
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
use hex_project::{AudioClipEdit, AudioEvent, AudioEventEdit, AudioEventTransform, ClipId};
#[cfg(all(test, feature = "ui-test-support"))]
use hex_session::service::Request;
pub(super) use placement::MusicalEventWaveform;
pub(in crate::editor) use play_start::Camera as PlayStartCamera;
pub(super) use view::view;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InspectorScope {
    Clip,
    Event,
    Events(usize),
    Time { start: u64, end: u64 },
}

fn is_event_amplitude_edit(operation: &AudioEventEdit) -> bool {
    matches!(
        operation,
        AudioEventEdit::SetFade { .. }
            | AudioEventEdit::DefaultFades { .. }
            | AudioEventEdit::SetGain { .. }
            | AudioEventEdit::SetGains { .. }
    )
}

/// Select the prepared waveform aligned to the clip's unshifted forward event
/// root. Placed (play-start phased or repeated) and directed (reversed) clips
/// transform `prepared.waveform` into outer Arrangement coordinates, so event
/// rendering and clipboard previews must read `preview_root` for every timing
/// mode (frame, musical, and frozen) and never fall back to the shifted outer
/// Arrangement waveform.
pub(in crate::editor) fn prepared_event_root_waveform<'a>(
    clip: &hex_project::Clip,
    prepared: &'a hex_session::service::AudioClipWaveform,
) -> Option<&'a std::sync::Arc<hex_session::CachedWaveform>> {
    let needs_preview_root = clip
        .audio_edit()
        .is_some_and(|edit| edit.placement.is_some() || edit.content_view.is_some());
    if needs_preview_root {
        prepared.preview_root.as_ref().map(|root| &root.waveform)
    } else {
        Some(
            prepared
                .preview_root
                .as_ref()
                .map_or(&prepared.waveform, |root| &root.waveform),
        )
    }
}

/// Opening a repeat fits one interval in the original root clock. Manual
/// navigation retains the whole root so the brace can still be extended.
pub(in crate::editor) fn loop_fit_bounds(root: &AudioClipEdit) -> Option<(u64, u64)> {
    if !root.is_view_looping(root.domain.looping) {
        return None;
    }
    let (start, mut end) = root.loop_bounds();
    if root.placement.is_none() && root.loop_range.is_none() && root.domain.events.is_none() {
        let period = if root.domain.warp_enabled {
            root.domain.warp.as_ref()?.markers.last()?.beat.raw()
        } else if matches!(root.domain.clock, hex_project::AudioDomainClock::Frames(_)) {
            root.domain.source_length
        } else {
            return Some((start, end));
        };
        end = end.min(start.saturating_add(period));
    }
    (start < end).then_some((start, end))
}

/// A raw source can repeat inside an unfolded root. Placed repeats already
/// project to source coordinates, and authored event sequences stay distinct.
pub(in crate::editor) fn raw_repeat_range(
    clip: &hex_project::Clip,
    start: u64,
    end: u64,
) -> Option<(u64, u64)> {
    if !clip.looping() {
        return Some((start, end));
    }
    let (first, last) = if let Some(root) = clip.audio_edit() {
        let Some(bounds) = loop_fit_bounds(root) else {
            return Some((start, end));
        };
        if root.placement.is_some() || root.loop_range.is_some() || bounds.1 >= root.view_end {
            return Some((start, end));
        }
        bounds
    } else {
        (0, clip.source_length())
    };
    let period = last.checked_sub(first).filter(|length| *length > 0)?;
    let length = end.checked_sub(start)?;
    if length >= period {
        return Some((first, last));
    }
    let folded = first + start.checked_sub(first)? % period;
    let end = folded.checked_add(length)?;
    (end <= last).then_some((folded, end))
}

/// Placed cycles expose the complete retained root while loop markers move.
/// Frame containers also expose material after the Arrangement window ends;
/// their camera origin stays at the Arrangement window start. These
/// display bounds never extend the Arrangement window or alter playback.
/// Units remain the root's declared AudioDomainClock.
pub(in crate::editor) fn editor_bounds(root: &AudioClipEdit) -> (u64, u64) {
    if root.placement.is_some() || root.loop_range.is_some() {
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
/// Only playback maps the saved start flag to the Arrangement clip start.
/// Display and snap positions use the retained source clock directly.
fn event_playback_origin(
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EventIntentEpoch(Option<u64>);

impl Default for EventIntentEpoch {
    fn default() -> Self {
        Self(Some(0))
    }
}

impl EventIntentEpoch {
    fn advance(&mut self) {
        self.0 = self.0.and_then(|epoch| epoch.checked_add(1));
    }

    fn current(self) -> Option<u64> {
        self.0
    }
}

#[derive(Default)]
pub(super) struct State {
    inline: Option<arranger::Inline>,
    owner: Option<(ClipId, u64)>,
    revision: u64,
    selection_intent: EventIntentEpoch,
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
    objects: selection::Selection,
    retained_selection: Option<(Vec<u64>, u64)>,
    retained_ancestors: Vec<u64>,
    range: Option<(u64, u64)>,
    arranger_range: bool,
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
    fn inline_drag(&self) -> Option<arranger::input::Mapping> {
        self.inline.as_ref()?.drag
    }

    pub(in crate::editor) fn cursor(&self) -> u64 {
        self.cursor
    }

    pub(in crate::editor) fn owner(&self) -> Option<(ClipId, u64)> {
        self.owner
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
    sparse: bool,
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
#[derive(Clone, Copy)]
enum Kind {
    Select,
    // Preserve the modifier click until movement distinguishes it from
    // painting time with Shift or bypassing snap with Command.
    Header {
        event: AudioEvent,
        modifiers: gpui::Modifiers,
        limits: Option<(i64, i64)>,
    },
    PlayStart {
        position: u64,
        recovery_attempted: bool,
    },
    ClipEnd {
        position: u64,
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
    Slide(AudioEvent),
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
    /// Advance clip-local audio-event selection intent without advancing the
    /// workspace `selection_intent_epoch`, which would retire a retained
    /// Arrangement `detail_context` and clear the clip editor.
    pub(super) fn advance_audio_event_selection_intent(&mut self) {
        self.interaction.escape_stop_armed = false;
        self.audio_detail.event.arranger_range = false;
        self.audio_detail.event.selection_intent.advance();
    }

    /// Combined `(workspace, clip-local)` selection intent epoch so either an
    /// Arrangement selection change or a newer clip-local selection supersedes
    /// pending audio-event ACK side effects.
    pub(super) fn audio_event_selection_intent(&self) -> Option<(u64, u64)> {
        Some((
            self.interaction.selection_intent_epoch?,
            self.audio_detail.event.selection_intent.current()?,
        ))
    }

    pub(super) fn selected_sample_event(&self) -> Option<u64> {
        let editor = &self.audio_detail.event;
        if !self.audio_detail.clip_view_open
            || editor.source_view
            || editor.owner != Some((self.selected_clip?, self.project_generation))
            || self.detail_clip_id() != self.selected_clip
            || editor.multiple()
            || editor.retained_selection.is_some()
            || !editor.retained_ancestors.is_empty()
            || editor.pending.is_some()
            || editor.gesture.is_some()
        {
            return None;
        }
        editor.selected
    }

    fn event_context(&self) -> Option<(ClipId, AudioClipEdit, u64)> {
        let state = self.state.as_ref()?;
        let clip = self.detail_clip_id()?;
        let source = state.project.editable_audio_clip(clip)?;
        Some((clip, source.audio_event_root(), state.revision))
    }
    pub(super) fn held_audio_edge_delta(&self) -> Option<i128> {
        let gesture = self.audio_detail.event.gesture.as_ref()?;
        let position = match gesture.kind {
            Kind::PlayStart { position, .. } | Kind::ClipEnd { position } => position,
            _ => return None,
        };
        if !gesture.moved {
            return None;
        }
        let project = &self.state.as_ref()?.project;
        let clip = project.editable_audio_clip(self.detail_clip_id()?)?;
        let frame = |pos: u64| match clip.audio_edit() {
            Some(edit) => edit
                .signed_root_frame_at(i128::from(pos), project.tempo_map())
                .ok(),
            None => Some(i128::from(pos)),
        };
        frame(position)?.checked_sub(frame(gesture.anchor)?)
    }

    pub(super) fn held_event_gain_delta(&self) -> Option<i32> {
        let gesture = self
            .audio_detail
            .event
            .gesture
            .as_ref()
            .filter(|g| g.moved)?;
        let Kind::Gain { event, .. } = &gesture.kind else {
            return None;
        };
        match &gesture.operation {
            Some(
                AudioEventEdit::SetGain { gain, .. } | AudioEventEdit::SetRetainedGain { gain, .. },
            ) => Some(gain.millidb() - event.gain.millidb()),
            Some(AudioEventEdit::SetGains { gains }) => gains
                .iter()
                .find(|(id, _)| *id == event.id)
                .map(|(_, gain)| gain.millidb() - event.gain.millidb()),
            None => Some(0),
            _ => None,
        }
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

    pub(super) fn audio_inspector_scope(&self, clip: ClipId) -> InspectorScope {
        let detail = &self.audio_detail.event;
        if detail.owner != Some((clip, self.project_generation))
            || detail.source_view
            || self.selected_clip_count() > 1
        {
            return InspectorScope::Clip;
        }
        if let Some((start, end)) = detail.range.filter(|(a, b)| a < b) {
            InspectorScope::Time { start, end }
        } else if detail.multiple() {
            InspectorScope::Events(detail.selected_ids().count())
        } else if detail.selected.is_some() {
            InspectorScope::Event
        } else {
            InspectorScope::Clip
        }
    }

    pub(super) fn processing_event(
        &self,
        clip: ClipId,
    ) -> Option<super::musical_audio_controls::EventTarget> {
        let detail = &self.audio_detail.event;
        if self.audio_inspector_scope(clip) != InspectorScope::Event {
            return None;
        }
        let mut id = detail.selected?;
        let clip = self.state.as_ref()?.project.editable_audio_clip(clip)?;
        let events = clip.editable_audio_events_view().ok()?;
        let event = events.events.iter().find(|item| item.id == id)?;
        let mut ancestors = [0; hex_project::MAX_RETAINED_AUDIO_DEPTH];
        let mut source = if let Some(root) = events.retained_source(event.source) {
            root.clip.clone()
        } else if events.events.len() > 1 {
            clip.clone()
        } else {
            return None;
        };
        if let Some((path, selected)) = &detail.retained_selection {
            if path.first() != Some(&event.source)
                || path.len() != detail.retained_ancestors.len() + 1
            {
                return None;
            }
            for (depth, &next) in detail
                .retained_ancestors
                .iter()
                .chain([selected])
                .enumerate()
            {
                *ancestors.get_mut(depth)? = id;
                id = next;
                let children = source.editable_audio_events_view().ok()?;
                let child = children.events.iter().find(|item| item.id == id)?;
                if path
                    .get(depth + 1)
                    .is_some_and(|expected| *expected != child.source)
                {
                    return None;
                }
                if let Some(root) = children.retained_source(child.source) {
                    source = root.clip.clone();
                }
            }
        }
        if source.has_retained_audio_roots() {
            return None;
        }
        let domain = source.audio_edit().map(|edit| &edit.domain);
        Some(super::musical_audio_controls::EventTarget {
            id,
            ancestors,
            cents: domain.map_or(0, |d| d.pitch_cents),
            enabled: domain.is_some_and(|d| d.warp_enabled),
            mode: domain.and_then(|d| d.warp.as_ref()).map(|w| w.mode),
        })
    }

    fn event_context_current(&self) -> bool {
        self.event_context().is_some_and(|(clip, _, revision)| {
            self.audio_detail.event.owner == Some((clip, self.project_generation))
                && self.audio_detail.event.revision == revision
        })
    }
    /// Keep the affected track's cached scene responsive until the exact
    /// receipt installs or refuses the event edit.
    pub(super) fn displayed_arrangement_event_clip(&self) -> Option<ClipId> {
        self.audio_detail
            .event
            .pending
            .as_ref()
            .filter(|pending| {
                pending.owner.1 == self.project_generation
                    && (self.audio_detail.event.inline.is_some()
                        || is_event_amplitude_edit(&pending.operation))
            })
            .map(|pending| pending.owner.0)
            .or_else(|| self.held_arrangement_event_edit().map(|(clip, _)| clip))
    }

    fn held_arrangement_event_edit(&self) -> Option<(ClipId, &AudioEventEdit)> {
        let editor = &self.audio_detail.event;
        let operation = editor.gesture.as_ref()?.operation.as_ref()?;
        if (editor.inline.is_none() && !is_event_amplitude_edit(operation))
            || !editor.retained_ancestors.is_empty()
            || !self.event_context_current()
        {
            return None;
        }
        Some((editor.owner?.0, operation))
    }

    pub(in crate::editor) fn shares_event_source(&self, owner: ClipId, other: ClipId) -> bool {
        owner == other
            || self.state.as_ref().is_some_and(|s| {
                s.project
                    .clip_alias(owner)
                    .is_some_and(|key| s.project.clip_alias(other) == Some(key))
            })
    }

    /// An admitted event preview belongs to its receipt across inspector changes.
    pub(super) fn arrangement_event_amplitude(
        &self,
        clip: &hex_project::Clip,
    ) -> Option<hex_project::AudioEvents> {
        if let Some(pending) = &self.audio_detail.event.pending
            && pending.owner.1 == self.project_generation
            && self.shares_event_source(pending.owner.0, clip.id())
            && (self.audio_detail.event.inline.is_some()
                || is_event_amplitude_edit(&pending.operation))
        {
            return Some(pending.preview.clone());
        }
        let (held_clip, operation) = self.held_arrangement_event_edit()?;
        if !self.shares_event_source(held_clip, clip.id()) {
            return None;
        }
        if let Some(placement) = self.audio_detail.event.gesture.as_ref()?.placement.as_ref() {
            return Some(placement.clip().audio_events());
        }
        clip.preview_audio_event_edit(operation.clone(), self.state.as_ref()?.project.tempo_map())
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

    /// A later local gesture takes ownership, so clearing the arranger range
    /// leaves an independently edited selection intact.
    pub(super) fn mirror_audio_range(&mut self, range: Option<(u64, u64)>) {
        if let Some((start, _)) = range {
            if !self.event_context_current() {
                self.sync_audio_navigation();
            }
            let event = &mut self.audio_detail.event;
            if event.gesture.is_some() || event.pending.is_some() {
                return;
            }
            event.cursor = start;
            event.select_only(None);
            event.range = range;
            event.arranger_range = true;
        } else if self.audio_detail.event.arranger_range {
            self.audio_detail.event.range = None;
            self.audio_detail.event.arranger_range = false;
        }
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
        let clip = state.project.editable_audio_clip(self.detail_clip_id()?)?;
        let selected = self.audio_detail.event.selected?;
        clip.editable_audio_events_view()
            .ok()?
            .events
            .iter()
            .find(|e| e.id == selected)
            .map(|e| (e.start, e.end))
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod intent_epoch_tests {
    use super::EventIntentEpoch;

    #[test]
    fn event_intent_epoch_advances_monotonically_and_exhausts_without_wrapping() {
        let mut epoch = EventIntentEpoch::default();
        assert_eq!(epoch.current(), Some(0));
        epoch.advance();
        assert_eq!(epoch.current(), Some(1));
        epoch = EventIntentEpoch(Some(u64::MAX));
        epoch.advance();
        assert_eq!(epoch.current(), None);
        epoch.advance();
        assert_eq!(epoch.current(), None);
    }
}
