//! One active local draft and read-only prepared curves; the actor owns every
//! committed edit. Detail and inline plots share pointer/command semantics.
//! Inline automation owns its target independently of background clip selection;
//! the detail lane follows the selected track only outside automation view.
//! Released markers retain their source-stamped ordered receipt until the exact
//! terminal and canonical state arrive in one receive; cancellation of held input
//! never revokes already-admitted display custody.
mod controls;
mod paint;
mod paint_plot;
mod pending;
use pending::PendingGain;
mod pointer;
#[cfg(test)]
pub(super) mod tests;
use super::{EditorView, ViewState, viewport::Viewport};
use gpui::{Context, Entity, Subscription, Window};
use hex_project::{BeatTime, GainPoint, TrackId};
use hex_session::service::{GainLaneEdit, Request};
use hex_widgets::NumericControl;
pub(super) use paint::{inline, row, view};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GainSnapTarget {
    pub(super) beat: BeatTime,
    pub(super) gain: f32,
    pub(super) position: [f32; 2],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GainSnapState {
    pub(super) locked_beat: BeatTime,
    pub(super) cursor: [f32; 2],
    pub(super) target: Option<GainSnapTarget>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Draft {
    generation: u64,
    revision: u64,
    track: TrackId,
    from: Option<BeatTime>,
    pub(super) point: GainPoint,
    pointer: Option<([f32; 2], Viewport, [f32; 4])>,
    pub(super) snap: Option<GainSnapState>,
    snap_release_pos: Option<[f32; 2]>,
}
#[derive(Clone, Debug)]
pub(super) struct MarqueeDraft {
    pub(super) generation: u64,
    pub(super) revision: u64,
    pub(super) track: TrackId,
    pub(super) viewport: Viewport,
    pub(super) rect: [f32; 4],
    pub(super) marquee: hex_widgets::Marquee,
    pub(super) mode: hex_widgets::MarqueeMode,
    pub(super) base_selection: Vec<BeatTime>,
    pub(super) base_primary: Option<BeatTime>,
    pub(super) inline: bool,
    pub(super) base_span: Option<super::device_automation::group::Span>,
    pub(super) explicit: bool,
}
#[derive(Clone, Debug)]
pub(super) struct GroupDraft {
    pub(super) generation: u64,
    pub(super) revision: u64,
    pub(super) track: TrackId,
    pub(super) grabbed: GainPoint,
    pub(super) group: Vec<GainPoint>,
    pub(super) rest: Vec<GainPoint>,
    pub(super) preview: Vec<GainPoint>,
    pub(super) selected_after: Vec<BeatTime>,
    pub(super) primary_after: BeatTime,
    pub(super) origin: [f32; 2],
    pub(super) viewport: Viewport,
    pub(super) rect: [f32; 4],
    pub(super) snap: Option<GainSnapState>,
    snap_release_pos: Option<[f32; 2]>,
}
struct NumericBinding {
    entity: Entity<NumericControl>,
    edit_state: hex_widgets::NumericEditState,
    _subscription: Subscription,
    key: (TrackId, BeatTime, u64, u64),
}
#[derive(Default)]
pub(super) struct GainLane {
    pub(super) track: Option<TrackId>,
    plot_width: f32,
    pub(super) selected: Option<BeatTime>,
    pub(super) selected_points: Vec<BeatTime>,
    pub(super) draft: Option<Draft>,
    pub(super) group_draft: Option<GroupDraft>,
    pub(super) marquee: Option<MarqueeDraft>,
    pub(super) pending: Option<PendingGain>,
    gain: Option<NumericBinding>,
    pub(super) error: Option<String>,
}
impl GainLane {
    pub(super) fn effective_selected(&self) -> Vec<BeatTime> {
        let mut beats = self.selected_points.clone();
        if let Some(primary) = self.selected
            && !beats.contains(&primary)
        {
            beats.push(primary);
        }
        beats.sort_unstable();
        beats.dedup();
        beats
    }

    pub(super) fn is_selected(&self, beat: BeatTime) -> bool {
        self.selected == Some(beat) || self.selected_points.binary_search(&beat).is_ok()
    }

    pub(super) fn set_single_selection(&mut self, beat: Option<BeatTime>) {
        self.selected = beat;
        self.selected_points = beat.into_iter().collect();
    }

    pub(super) fn set_selection(&mut self, mut beats: Vec<BeatTime>, primary: Option<BeatTime>) {
        beats.sort_unstable();
        beats.dedup();
        self.selected = primary
            .filter(|beat| beats.binary_search(beat).is_ok())
            .or_else(|| beats.first().copied());
        self.selected_points = beats;
    }

    pub(super) fn clear_selection(&mut self) {
        self.selected = None;
        self.selected_points.clear();
    }

    pub(super) fn numeric_draft_active(&self) -> bool {
        self.gain
            .as_ref()
            .is_some_and(|binding| binding.edit_state.is_editing())
    }

    pub(super) fn point_draft_active(&self) -> bool {
        self.draft.is_some() || self.group_draft.is_some()
    }

    pub(super) fn pointer_is_active(&self) -> bool {
        self.draft.is_some_and(|draft| draft.pointer.is_some())
            || self.group_draft.is_some()
            || self.marquee.is_some()
    }

    /// Current grabbed gain amplitude and snap state while actively dragging one
    /// or more track gain automation nodes with the pointer.
    pub(in crate::editor) fn active_drag_value(&self) -> Option<(f32, Option<GainSnapState>)> {
        if let Some(group_draft) = self.group_draft.as_ref() {
            let gain = group_draft
                .preview
                .iter()
                .find(|point| point.beat == group_draft.primary_after)
                .map_or(group_draft.grabbed.gain, |point| point.gain);
            return Some((gain, group_draft.snap));
        }
        if let Some(draft) = self.draft
            && draft.pointer.is_some()
        {
            return Some((draft.point.gain, draft.snap));
        }
        None
    }

    pub(super) fn change_owner(&mut self, track: TrackId, project: &hex_project::Project) {
        if self.track.is_none() || self.track == Some(track) {
            return;
        }
        self.track = Some(track);
        self.set_single_selection(
            project
                .track(track)
                .and_then(|track| track.gain_envelope().first())
                .map(|point| point.beat),
        );
        self.draft = None;
        self.group_draft = None;
        self.marquee = None;
        self.gain = None;
        self.error = Some("draft canceled · selected track changed".into());
    }

    pub(super) fn reconcile(
        &mut self,
        generation: u64,
        revision: u64,
        project: &hex_project::Project,
        replaced: bool,
    ) {
        let draft_stale = self.draft.is_some_and(|draft| {
            replaced
                || draft.generation != generation
                || draft.revision != revision
                || project.track(draft.track).is_none()
        });
        let group_stale = self.group_draft.as_ref().is_some_and(|draft| {
            replaced
                || draft.generation != generation
                || draft.revision != revision
                || project.track(draft.track).is_none()
        });
        let marquee_stale = self.marquee.as_ref().is_some_and(|marquee| {
            replaced
                || marquee.generation != generation
                || marquee.revision != revision
                || project.track(marquee.track).is_none()
        });
        if draft_stale || group_stale || marquee_stale {
            self.draft = None;
            self.group_draft = None;
            self.marquee = None;
            self.gain = None;
            if draft_stale || group_stale {
                self.error = Some("draft canceled · project changed".into());
            }
        }
        if replaced
            || self
                .track
                .is_some_and(|track| project.track(track).is_none())
        {
            self.track = None;
            self.clear_selection();
            self.gain = None;
        }
        if let Some(track) = self.track.and_then(|track| project.track(track)) {
            self.selected_points.retain(|beat| {
                track
                    .gain_envelope()
                    .iter()
                    .any(|point| point.beat == *beat)
            });
            if self
                .selected
                .is_some_and(|beat| !track.gain_envelope().iter().any(|point| point.beat == beat))
            {
                self.selected = self
                    .selected_points
                    .first()
                    .copied()
                    .or_else(|| track.gain_envelope().first().map(|point| point.beat));
            }
        }
    }
}
fn replacement(
    points: &[GainPoint],
    from: Option<BeatTime>,
    point: GainPoint,
) -> Result<Vec<GainPoint>, &'static str> {
    if from != Some(point.beat) && points.iter().any(|old| old.beat == point.beat) && from.is_some()
    {
        return Err("point move refused · beat is occupied");
    }
    let mut candidate = points.to_vec();
    if let Some(from) = from {
        let Some(index) = candidate.iter().position(|old| old.beat == from) else {
            return Err("gain point no longer exists");
        };
        candidate.remove(index);
    }
    match candidate.binary_search_by_key(&point.beat, |point| point.beat) {
        Ok(index) => candidate[index] = point,
        Err(index) => candidate.insert(index, point),
    }
    hex_project::validate_gain_envelope(&candidate).map_err(|reason| reason.0)?;
    Ok(candidate)
}
fn preview_gain(state: &ViewState, track: TrackId, frame: u64) -> Option<f32> {
    let source = state.project.track(track)?;
    if source.gain_envelope().is_empty() && source.gain_lane().spans().is_empty() {
        Some(source.gain())
    } else {
        state.gain_preview.as_ref().ok()?.value_at(track, frame)
    }
}
fn presentation(
    error: Option<&str>,
    draft: bool,
    pending: bool,
    revision: u64,
    applied: Option<u64>,
) -> String {
    if let Some(error) = error {
        error.to_owned()
    } else if draft {
        "draft · not applied".into()
    } else if pending {
        "gain edit pending · canonical revision unchanged".into()
    } else if applied == Some(revision) {
        format!("revision {revision} applied · curve is a prepared preview")
    } else {
        format!("revision {revision} · audio application pending")
    }
}
impl EditorView {
    pub(super) fn gain_numeric_editing(&self, cx: &gpui::App) -> bool {
        self.recording.gain.numeric_editing(cx)
            || self
                .tracks
                .gain_lane
                .gain
                .as_ref()
                .is_some_and(|binding| binding.entity.read(cx).is_editing())
    }

    fn gain_action_admitted(&mut self, cx: &Context<Self>) -> bool {
        let busy = [&self.tracks.gain_lane.gain]
            .into_iter()
            .flatten()
            .any(|binding| {
                binding.entity.read(cx).is_interacting() || binding.entity.read(cx).is_editing()
            });
        if busy
            || self.tracks.gain_lane.point_draft_active()
            || self.tracks.gain_lane.marquee.is_some()
            || self.tracks.gain_lane.pending.is_some()
        {
            self.tracks.gain_lane.error = Some("finish or cancel the local draft first".into());
            return false;
        }
        true
    }

    pub(super) fn select_touched_track_gain_lane(&mut self, track: TrackId) {
        if !self.tracks.automation_view.enabled {
            return;
        }
        self.tracks
            .automation_view
            .devices
            .clear_main(super::device_panel::DevicePanelOwner::Track(track));
        let changed = self.tracks.gain_lane.track != Some(track);
        self.tracks.gain_lane.track = Some(track);
        if changed {
            let first = self
                .state
                .as_ref()
                .and_then(|state| state.project.track(track))
                .and_then(|source| source.gain_envelope().first())
                .map(|point| point.beat);
            self.tracks.gain_lane.set_single_selection(first);
            self.tracks.gain_lane.draft = None;
            self.tracks.gain_lane.group_draft = None;
            self.tracks.gain_lane.marquee = None;
            self.tracks.gain_lane.gain = None;
            self.tracks.gain_lane.error = None;
        }
    }

    /// Live track gain value for unautomated lanes: in-flight gesture or pending
    /// recovery preview first, then canonical track gain. Keeps the released
    /// gesture value across repaints until the exact terminal installs state.
    pub(super) fn live_track_gain_display(&self, track: TrackId, canonical: f32) -> f32 {
        self.tracks
            .gain_controls
            .displayed_track_gain(self.project_generation, track)
            .or_else(|| {
                self.device_panel
                    .gesture
                    .preview_track_gain(self.project_generation, track)
            })
            .filter(|value| value.is_finite())
            .unwrap_or(canonical)
    }

    pub(super) fn show_gain_lane(
        &mut self,
        track: TrackId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !super::device_panel::finalize_controls(self, cx) {
            return;
        }
        self.cancel_gain_draft(cx);
        // This compact editor replaces the open detail body, leaving real track rows at minimum size.
        self.audio_detail.clip_view_open = false;
        self.select_track(track, window);
        self.tracks
            .automation_view
            .devices
            .clear_main(super::device_panel::DevicePanelOwner::Track(track));
        self.tracks.gain_lane.track = Some(track);
        self.tracks.gain_lane.selected = self
            .state
            .as_ref()
            .and_then(|state| state.project.track(track))
            .and_then(|track| track.gain_envelope().first())
            .map(|point| point.beat);
        self.tracks.gain_lane.gain = None;
        self.tracks.gain_lane.error = None;
        cx.notify();
    }
    pub(super) fn cancel_gain_draft(&mut self, cx: &mut Context<Self>) -> bool {
        if self.cancel_device_automation_draft(cx) {
            return true;
        }
        if self.recording.gain.blocks_edits() {
            self.cancel_gain_recording();
            cx.notify();
            return true;
        }
        let interacting = [&self.tracks.gain_lane.gain]
            .into_iter()
            .flatten()
            .any(|binding| {
                binding.entity.read(cx).is_interacting() || binding.entity.read(cx).is_editing()
            });
        let marquee_cancelled = if let Some(marquee) = self.tracks.gain_lane.marquee.take() {
            self.tracks.automation_view.devices.group.span = marquee.base_span;
            self.tracks
                .gain_lane
                .set_selection(marquee.base_selection, marquee.base_primary);
            true
        } else {
            false
        };
        let group_cancelled = self.tracks.gain_lane.group_draft.take().is_some();
        let changed = self.tracks.gain_lane.draft.take().is_some()
            || group_cancelled
            || marquee_cancelled
            || interacting;
        if changed {
            // Dropping the local bindings cancels their text/gesture drafts without a commit event.
            self.tracks.gain_lane.gain = None;
            self.tracks.gain_lane.error = None;
            cx.notify();
        }
        changed
    }
    fn gain_point(&self) -> Option<GainPoint> {
        let lane = &self.tracks.gain_lane;
        self.state
            .as_ref()?
            .project
            .track(lane.track?)?
            .gain_envelope()
            .iter()
            .find(|point| Some(point.beat) == lane.selected)
            .copied()
    }
    fn begin_gain_draft(&mut self, from: Option<BeatTime>, point: GainPoint) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(track) = self.tracks.gain_lane.track else {
            return false;
        };
        if state
            .project
            .track(track)
            .is_some_and(|source| !source.gain_lane().spans().is_empty())
        {
            self.tracks.gain_lane.error = Some(
                "recorded touch spans are read-only · clear lane before editing the base curve"
                    .into(),
            );
            return false;
        }
        if self.edit_pending()
            || self.tracks.gain_lane.pending.is_some()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.device_panel.gesture.snapshot().is_some()
        {
            return false;
        }
        self.tracks.gain_lane.draft = Some(Draft {
            generation: self.project_generation,
            revision: state.revision,
            track,
            from,
            point,
            pointer: None,
            snap: None,
            snap_release_pos: None,
        });
        self.tracks.gain_lane.error = None;
        true
    }
    fn finish_gain_draft(&mut self) {
        let Some(draft) = self.tracks.gain_lane.draft.take() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        if draft.generation != self.project_generation
            || draft.revision != state.revision
            || self.tracks.gain_lane.track != Some(draft.track)
        {
            self.tracks.gain_lane.error = Some("gain draft refused · project changed".into());
            return;
        }
        let Some(track) = state.project.track(draft.track) else {
            return;
        };
        if draft
            .from
            .and_then(|beat| track.gain_envelope().iter().find(|p| p.beat == beat))
            == Some(&draft.point)
        {
            self.tracks.gain_lane.selected = Some(draft.point.beat);
            self.tracks.gain_lane.gain = None;
            return;
        }
        let points = match replacement(track.gain_envelope(), draft.from, draft.point) {
            Ok(points) => points,
            Err(reason) => {
                self.tracks.gain_lane.error = Some(reason.into());
                self.tracks.gain_lane.draft = Some(draft);
                return;
            }
        };
        let edit = if draft.from.is_none() || draft.from == Some(draft.point.beat) {
            GainLaneEdit::Upsert(draft.point)
        } else if self
            .gain_point()
            .is_some_and(|old| old.gain == draft.point.gain && old.outgoing == draft.point.outgoing)
        {
            GainLaneEdit::Move {
                from: draft.from.unwrap_or(draft.point.beat),
                to: draft.point.beat,
            }
        } else {
            GainLaneEdit::Replace(points)
        };
        self.tracks
            .gain_lane
            .set_single_selection(Some(draft.point.beat));
        self.tracks.gain_lane.gain = None;
        self.tracks.gain_lane.pending = Some(PendingGain::new(draft, edit.clone()));
        if !self.enqueue(Request::GainLane {
            project_generation: draft.generation,
            revision: draft.revision,
            track: draft.track,
            edit,
        }) {
            self.retire_pending_gain();
        }
    }
    pub(super) fn gain_edit(&mut self, edit: GainLaneEdit, cx: &Context<Self>) {
        if !self.gain_action_admitted(cx) || self.edit_pending() {
            self.tracks.gain_lane.error = Some("finish or cancel the local draft first".into());
            return;
        }
        let Some(track) = self.tracks.gain_lane.track else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        self.enqueue(Request::GainLane {
            project_generation: self.project_generation,
            revision: state.revision,
            track,
            edit,
        });
    }
    fn cycle_gain_point(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.gain_action_admitted(cx) {
            return;
        }
        let Some(track) = self.state.as_ref().and_then(|state| {
            self.tracks
                .gain_lane
                .track
                .and_then(|id| state.project.track(id))
        }) else {
            return;
        };
        let points = track.gain_envelope();
        if points.is_empty() {
            return;
        }
        let index = points
            .iter()
            .position(|point| Some(point.beat) == self.tracks.gain_lane.selected)
            .unwrap_or(0);
        let index = if forward {
            (index + 1) % points.len()
        } else {
            (index + points.len() - 1) % points.len()
        };
        self.tracks
            .gain_lane
            .set_single_selection(Some(points[index].beat));
        self.tracks.gain_lane.gain = None;
    }

    pub(super) fn delete_selected_gain_points(&mut self, cx: &Context<Self>) -> bool {
        let selected = self.tracks.gain_lane.effective_selected();
        if selected.is_empty() {
            return false;
        }
        if !self.gain_action_admitted(cx) || self.edit_pending() {
            self.tracks.gain_lane.error = Some("finish or cancel the local draft first".into());
            return false;
        }
        let Some(track_id) = self.tracks.gain_lane.track else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(track) = state.project.track(track_id) else {
            return false;
        };
        if !track.gain_lane().spans().is_empty() {
            self.tracks.gain_lane.error = Some(
                "recorded touch spans are read-only · clear lane before editing the base curve"
                    .into(),
            );
            return false;
        }
        let edit = if selected.len() == 1 {
            GainLaneEdit::Remove(selected[0])
        } else {
            let remaining: Vec<GainPoint> = track
                .gain_envelope()
                .iter()
                .copied()
                .filter(|point| selected.binary_search(&point.beat).is_err())
                .collect();
            if remaining.len() == track.gain_envelope().len() {
                return false;
            }
            if remaining.is_empty() {
                GainLaneEdit::Clear
            } else {
                if let Err(reason) = hex_project::validate_gain_envelope(&remaining) {
                    self.tracks.gain_lane.error = Some(reason.0.into());
                    return false;
                }
                GainLaneEdit::Replace(remaining)
            }
        };
        self.tracks.gain_lane.clear_selection();
        self.tracks.gain_lane.gain = None;
        self.tracks.gain_lane.error = None;
        self.gain_edit(edit, cx);
        true
    }
}
fn find_gain_snap_target<'a>(
    project: &hex_project::Project,
    candidates: impl IntoIterator<Item = &'a GainPoint>,
    viewport: Viewport,
    rect: [f32; 4],
    cursor: [f32; 2],
) -> Option<GainSnapTarget> {
    let radius_sq =
        super::device_automation::SNAP_HOVER_RADIUS * super::device_automation::SNAP_HOVER_RADIUS;
    candidates
        .into_iter()
        .filter_map(|point| {
            let frame = project.tempo_map().beat_to_frame(point.beat).ok()?;
            let x = rect[0] + viewport.fraction(frame)? * rect[2];
            let y = rect[1] + rect[3] * (1.0 - gain_display_position(point.gain));
            let dx = x - cursor[0];
            let dy = y - cursor[1];
            let dist_sq = dx * dx + dy * dy;
            (dist_sq <= radius_sq).then_some((point, [x, y], dist_sq))
        })
        .min_by(|a, b| a.2.total_cmp(&b.2))
        .map(|(point, position, _)| GainSnapTarget {
            beat: point.beat,
            gain: point.gain,
            position,
        })
}

fn pointer_beat(
    project: &hex_project::Project,
    grid: super::musical_time::SnapGrid,
    viewport: Viewport,
    rect: [f32; 4],
    x: f32,
) -> Option<BeatTime> {
    let frame = super::seek::pointer_to_frame(x, rect[0], rect[2], viewport)?;
    let beat = project.tempo_map().frame_to_beat(frame).ok()?;
    grid.snap_beat(project, beat, viewport, rect[2])
}
fn track_gain_display_spec() -> Option<hex_widgets::NumericSpec> {
    hex_widgets::NumericSpec::new(
        0.0,
        2.0,
        1.0,
        hex_widgets::NumericScale::LinearAmplitudeDecibels,
        1,
        None::<&str>,
    )
    .ok()
}

/// Normalized vertical lane position (`0.0` bottom .. `1.0` top) matching
/// `track_gain.rs`'s `NumericScale::LinearAmplitudeDecibels` fader scale.
pub(super) fn gain_display_position(gain: f32) -> f32 {
    if !gain.is_finite() {
        return 0.0;
    }
    let clamped = f64::from(gain.clamp(0.0, 2.0));
    track_gain_display_spec()
        .and_then(|spec| spec.to_normalized(clamped).ok())
        .map(|position| position.clamp(0.0, 1.0) as f32)
        .unwrap_or((clamped / 2.0) as f32)
}

pub(super) fn gain_from_display_position(display: f32) -> f32 {
    if !display.is_finite() {
        return 0.0;
    }
    let clamped = f64::from(display.clamp(0.0, 1.0));
    track_gain_display_spec()
        .and_then(|spec| spec.from_normalized(clamped).ok())
        .map(|gain| (gain as f32).clamp(0.0, 2.0))
        .unwrap_or((clamped * 2.0) as f32)
}

fn pointer_gain(rect: [f32; 4], y: f32) -> f32 {
    let display = (1.0 - (y - rect[1]) / rect[3]).clamp(0.0, 1.0);
    gain_from_display_position(display)
}

/// Formats a linear track gain amplitude (`0.0..=2.0`) in decibels matching the
/// track volume fader and gain lane scale (`-inf db`, `0.0 db`, `+/-x.x db`).
pub(in crate::editor) fn format_gain_db(gain: f32) -> String {
    if !gain.is_finite() || gain <= 0.0 {
        return "-inf db".to_owned();
    }
    let decibels = 20.0 * f64::from(gain.clamp(0.0, 2.0)).log10();
    if decibels.abs() < 0.05 {
        return "0.0 db".to_owned();
    }
    if decibels > 0.0 {
        format!("+{decibels:.1} db")
    } else {
        format!("{decibels:.1} db")
    }
}

impl EditorView {
    pub(in crate::editor) fn selected_gain_value(
        &self,
    ) -> Option<(TrackId, Vec<BeatTime>, Option<f32>)> {
        let lane = &self.tracks.gain_lane;
        let track = self.state.as_ref()?.project.track(lane.track?)?;
        if !track.gain_lane().spans().is_empty() {
            return None;
        }
        let beats = lane.effective_selected();
        let points = lane
            .display_group_points(track.id())
            .unwrap_or_else(|| track.gain_envelope());
        let value = |beat: BeatTime| {
            if let Some(draft) = lane
                .display_draft(track.id())
                .filter(|d| d.point.beat == beat)
            {
                return Some(draft.point.gain);
            }
            points
                .binary_search_by_key(&beat, |p| p.beat)
                .ok()
                .map(|i| points[i].gain)
        };
        let first = value(*beats.first()?)?;
        let same = beats.iter().all(|beat| value(*beat) == Some(first));
        Some((track.id(), beats, same.then_some(first)))
    }

    pub(in crate::editor) fn set_selected_gain_value(
        &mut self,
        track: TrackId,
        beats: &[BeatTime],
        gain: f32,
        cx: &Context<Self>,
    ) -> bool {
        if !self.gain_action_admitted(cx) || !(0.0..=2.0).contains(&gain) {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(owner) = state.project.track(track) else {
            return false;
        };
        let mut points = owner.gain_envelope().to_vec();
        for beat in beats {
            let Ok(index) = points.binary_search_by_key(beat, |p| p.beat) else {
                return false;
            };
            points[index].gain = gain;
        }
        if points == owner.gain_envelope() {
            return true;
        }
        if hex_project::validate_gain_envelope(&points).is_err() {
            return false;
        }
        self.submit_gain_group(track, state.revision, points)
    }

    fn submit_gain_group(&mut self, track: TrackId, revision: u64, points: Vec<GainPoint>) -> bool {
        let generation = self.project_generation;
        let edit = GainLaneEdit::Replace(points.clone());
        self.tracks.gain_lane.gain = None;
        self.tracks.gain_lane.pending = Some(PendingGain::new_group(
            generation,
            revision,
            track,
            points,
            edit.clone(),
        ));
        if !self.enqueue(Request::GainLane {
            project_generation: generation,
            revision,
            track,
            edit,
        }) {
            self.retire_pending_gain();
            return false;
        }
        true
    }
}
