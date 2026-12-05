//! Track-header bindings for the shared numeric widget; canonical gain stays on the actor.
use super::{
    EditorView, device_panel,
    pending_edit::{Disposition, Receipt},
};
use crate::theme;
use gpui::{Context, Div, Entity, Subscription, div, prelude::*, px};
use hex_engine::AudioSourceContext;
use hex_lattice_contract::ParameterValue;
use hex_project::{
    Command, RelativeTrackGains, ReturnId, ReturnTrack, Track, TrackCommand, TrackId,
};
use hex_session::{
    device_gesture::GestureTarget,
    service::{Event, Request},
};
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlEvent, NumericControlKind,
    NumericControlPresentation, NumericEventPhase, NumericScale, NumericSpec,
};
use std::{cell::Cell, collections::BTreeMap, rc::Rc, sync::atomic::Ordering::Acquire};

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) mod tests;

#[derive(Default)]
pub(super) struct Controls {
    generation: u64,
    revision: Option<u64>,
    bindings: BTreeMap<TrackId, Binding>,
    mixer: BTreeMap<MixerKey, Binding>,
    pending_recovery: Option<PendingRecovery>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlAnchor {
    TrackVolume(TrackId),
    Mixer(MixerKey),
}

#[derive(Clone, PartialEq)]
enum RecoveryTarget {
    TrackGain(TrackId),
    TrackGains(Box<RelativeTrackGains>),
    MainGain,
    ReturnGain(ReturnId),
    TrackBalance(TrackId),
}

impl RecoveryTarget {
    fn anchor(&self) -> ControlAnchor {
        match self {
            Self::TrackGain(track) => ControlAnchor::TrackVolume(*track),
            Self::TrackGains(group) => ControlAnchor::TrackVolume(group.anchor()),
            Self::MainGain => ControlAnchor::Mixer(MixerKey::MainGain),
            Self::ReturnGain(id) => ControlAnchor::Mixer(MixerKey::ReturnGain(*id)),
            Self::TrackBalance(track) => ControlAnchor::Mixer(MixerKey::Balance(*track)),
        }
    }

    fn is_pan(&self) -> bool {
        matches!(self, Self::TrackBalance(_))
    }

    fn references_track(&self, track: TrackId) -> bool {
        match self {
            Self::TrackGain(id) | Self::TrackBalance(id) => *id == track,
            Self::TrackGains(group) => group.starting_gain(track).is_some(),
            Self::MainGain | Self::ReturnGain(_) => false,
        }
    }

    fn displayed_track_gain(&self, track: TrackId, value: f32) -> Option<f32> {
        match self {
            Self::TrackGain(id) if *id == track => Some(value),
            Self::TrackGains(group) => group.gain_for(track, value).ok().flatten(),
            _ => None,
        }
    }

    fn displayed_mixer_value(&self, key: MixerKey, value: f32) -> Option<f32> {
        match (self, key) {
            (Self::MainGain, MixerKey::MainGain) => Some(value),
            (Self::ReturnGain(id), MixerKey::ReturnGain(other)) if *id == other => Some(value),
            (Self::TrackBalance(id), MixerKey::Balance(other)) if *id == other => Some(value),
            _ => None,
        }
    }

    fn command(&self, project: &hex_project::Project, value: f32) -> Result<Command, &'static str> {
        match self {
            Self::TrackGain(track) => {
                if project.track(*track).is_none_or(automated) {
                    return Err("automation owns gain · edit or clear the gain lane");
                }
                Ok(Command::from(hex_project::TrackCommand::Gain {
                    track: *track,
                    gain: value,
                }))
            }
            Self::TrackGains(group) => group.command(project, value).map_err(|error| error.0),
            Self::MainGain => Ok(Command::from(hex_project::TrackCommand::MasterGain {
                gain: value,
            })),
            Self::ReturnGain(return_track) => {
                if !project
                    .return_tracks()
                    .iter()
                    .any(|track| track.id() == *return_track)
                {
                    return Err("return track no longer exists");
                }
                Ok(Command::from(hex_project::TrackCommand::ReturnGain {
                    return_track: *return_track,
                    gain: value,
                }))
            }
            Self::TrackBalance(track) => {
                if project.track(*track).is_none() {
                    return Err("track no longer exists");
                }
                Ok(Command::from(hex_project::TrackCommand::Balance {
                    track: *track,
                    balance: value,
                }))
            }
        }
    }

    fn matches_request(&self, request: &Request) -> bool {
        let Request::Edit(Command::Track(cmd)) = request else {
            return false;
        };
        match (self, cmd.as_ref()) {
            (Self::TrackGain(id), TrackCommand::Gain { track, .. }) => id == track,
            (Self::TrackGains(_), TrackCommand::SetTrackGains { .. }) => true,
            (Self::MainGain, TrackCommand::MasterGain { .. }) => true,
            (Self::ReturnGain(id), TrackCommand::ReturnGain { return_track, .. }) => {
                id == return_track
            }
            (Self::TrackBalance(id), TrackCommand::Balance { track, .. }) => id == track,
            _ => false,
        }
    }
}

struct PendingRecovery {
    receipt: Option<Receipt>,
    context: AudioSourceContext,
    target: RecoveryTarget,
    value: f32,
}

impl Controls {
    pub(super) fn displayed_track_gain(&self, generation: u64, track: TrackId) -> Option<f32> {
        let pending = self.pending_recovery.as_ref()?;
        if pending.context.project_generation != generation {
            return None;
        }
        pending.target.displayed_track_gain(track, pending.value)
    }

    fn displayed_mixer_value(&self, generation: u64, key: MixerKey) -> Option<f32> {
        let pending = self.pending_recovery.as_ref()?;
        if pending.context.project_generation != generation {
            return None;
        }
        pending.target.displayed_mixer_value(key, pending.value)
    }

    pub(super) fn has_queued_recovery(&self) -> bool {
        self.pending_recovery
            .as_ref()
            .is_some_and(|pending| pending.receipt.as_ref().is_some_and(Receipt::is_queued))
    }

    pub(super) fn has_committed_recovery(&self) -> bool {
        self.pending_recovery
            .as_ref()
            .is_some_and(|pending| pending.receipt.is_some())
    }

    pub(super) fn retire_deferred_recovery(&mut self) -> bool {
        if self.has_queued_recovery() {
            self.pending_recovery = None;
            true
        } else {
            false
        }
    }
    /// Keep an unfinished numeric draft attached to its original track when
    /// the Console selection changes before the draft can be completed.
    pub(super) fn pending_track_gain(&self, generation: u64, cx: &gpui::App) -> Option<TrackId> {
        if self.generation != generation {
            return None;
        }
        self.bindings
            .iter()
            .find_map(|(id, binding)| binding.entity.read(cx).is_interacting().then_some(*id))
    }
    pub(super) fn pending_return_gain(&self, generation: u64, cx: &gpui::App) -> Option<ReturnId> {
        if self.generation != generation {
            return None;
        }
        self.mixer.iter().find_map(|(key, binding)| match key {
            MixerKey::ReturnGain(id)
                if binding.entity.read(cx).is_interacting()
                    || binding.entity.read(cx).is_editing() =>
            {
                Some(*id)
            }
            _ => None,
        })
    }
    /// Read-only admission check; drafts remain with their numeric owners.
    /// Unlike finalization, it does not collect bindings or commit values.
    pub(super) fn has_pending_draft(&self, cx: &gpui::App) -> bool {
        self.bindings
            .values()
            .chain(self.mixer.values())
            .any(|binding| {
                let control = binding.entity.read(cx);
                control.is_interacting() || control.is_editing()
            })
    }

    pub(super) fn has_pending_text_edit(&self, cx: &gpui::App) -> bool {
        self.bindings
            .values()
            .chain(self.mixer.values())
            .any(|binding| binding.entity.read(cx).is_editing())
    }

    /// Scoped per-track draft check for `TrackHeaderCache`: true only when
    /// `track_id`'s own gain or balance control has an active drag/edit draft.
    pub(super) fn has_pending_draft_for(&self, track_id: TrackId, cx: &gpui::App) -> bool {
        let gain_active = self.bindings.get(&track_id).is_some_and(|binding| {
            let control = binding.entity.read(cx);
            control.is_interacting() || control.is_editing()
        });
        let balance_active = self
            .mixer
            .get(&MixerKey::Balance(track_id))
            .is_some_and(|binding| {
                let control = binding.entity.read(cx);
                control.is_interacting() || control.is_editing()
            });
        gain_active || balance_active
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MixerKey {
    MainGain,
    Balance(TrackId),
    ReturnGain(ReturnId),
}
impl MixerKey {
    fn target(self) -> GestureTarget {
        match self {
            Self::MainGain => GestureTarget::MainGain,
            Self::Balance(track) => GestureTarget::TrackBalance { track },
            Self::ReturnGain(return_track) => GestureTarget::ReturnGain { return_track },
        }
    }
    fn canonical_value(self, view: &EditorView) -> Option<f32> {
        let project = &view.state.as_ref()?.project;
        match self {
            Self::MainGain => Some(project.master_gain()),
            Self::Balance(id) => project.track(id).map(Track::balance),
            Self::ReturnGain(id) => project
                .return_tracks()
                .iter()
                .find(|track| track.id() == id)
                .map(ReturnTrack::gain),
        }
    }
    fn current(self, view: &EditorView) -> bool {
        self.canonical_value(view).is_some()
    }
    fn supports_atomic_gain(self) -> bool {
        matches!(self, Self::MainGain | Self::ReturnGain(_))
    }
    fn atomic_gain_command(self, gain: f32) -> Option<hex_project::Command> {
        match self {
            Self::MainGain => Some(hex_project::Command::from(
                hex_project::TrackCommand::MasterGain { gain },
            )),
            Self::ReturnGain(return_track) => Some(hex_project::Command::from(
                hex_project::TrackCommand::ReturnGain { return_track, gain },
            )),
            Self::Balance(_) => None,
        }
    }
}

struct Binding {
    entity: Entity<NumericControl>,
    lease: device_panel::NumericGestureLease,
    _subscription: Subscription,
    _observation: Subscription,
}

/// Mixer activators share palette resolution without adding project state.
pub(super) fn activator_colors(theme: impl theme::ThemeSource, active: bool) -> (u32, u32) {
    let theme = theme.active_theme();
    let background = theme::color_in(
        theme,
        if active {
            theme::PaletteRole::Primary
        } else {
            theme::PaletteRole::Raised
        },
    );
    let preferred = theme::color_in(
        theme,
        if active {
            theme::PaletteRole::Surface
        } else {
            theme::PaletteRole::Muted
        },
    );
    (background, theme::readable_text(background, preferred))
}

fn automated(track: &Track) -> bool {
    !track.gain_envelope().is_empty() || !track.gain_lane().spans().is_empty()
}

pub(super) fn retire_stale(view: &mut EditorView, cx: &mut Context<EditorView>) {
    let Some(state) = view.state.as_ref() else {
        return;
    };
    if view.tracks.gain_controls.generation == view.project_generation
        && view.tracks.gain_controls.revision == Some(state.revision)
    {
        return;
    }
    if view.tracks.gain_controls.generation != view.project_generation
        && view
            .tracks
            .gain_controls
            .pending_recovery
            .as_ref()
            .is_some_and(|pending| pending.context.project_generation != view.project_generation)
    {
        view.tracks.gain_controls.pending_recovery = None;
    }
    let stale = view
        .tracks
        .gain_controls
        .bindings
        .keys()
        .copied()
        .filter(|id| {
            view.tracks.gain_controls.generation != view.project_generation
                || state.project.track(*id).is_none_or(automated)
        })
        .collect::<Vec<_>>();
    for track in stale {
        if view
            .tracks
            .gain_controls
            .pending_recovery
            .as_ref()
            .is_some_and(|pending| {
                pending.receipt.is_none() && pending.target.references_track(track)
            })
        {
            view.tracks.gain_controls.pending_recovery = None;
        }
        if let Some(binding) = view.tracks.gain_controls.bindings.remove(&track) {
            if device_panel::owns_numeric_gesture(
                view,
                binding_target(view, track, &binding.lease),
                &binding.lease,
            ) {
                let _ = view.cancel_device_gesture();
            }
            binding.lease.set(None);
            binding.entity.update(cx, |control, cx| control.cancel(cx));
        }
    }
    let stale = view
        .tracks
        .gain_controls
        .mixer
        .keys()
        .copied()
        .filter(|key| {
            view.tracks.gain_controls.generation != view.project_generation || !key.current(view)
        })
        .collect::<Vec<_>>();
    for key in stale {
        if view
            .tracks
            .gain_controls
            .pending_recovery
            .as_ref()
            .is_some_and(|pending| {
                pending.receipt.is_none() && pending.target.anchor() == ControlAnchor::Mixer(key)
            })
        {
            view.tracks.gain_controls.pending_recovery = None;
        }
        if let Some(binding) = view.tracks.gain_controls.mixer.remove(&key) {
            if device_panel::owns_numeric_gesture(view, key.target(), &binding.lease) {
                let _ = view.cancel_device_gesture();
            }
            binding.lease.set(None);
            binding.entity.update(cx, |control, cx| control.cancel(cx));
        }
    }
    view.tracks.gain_controls.generation = view.project_generation;
    view.tracks.gain_controls.revision = view.state.as_ref().map(|state| state.revision);
}

pub(super) fn controls_for_finalize(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) -> Vec<(GestureTarget, Entity<NumericControl>)> {
    retire_stale(view, cx);
    view.tracks
        .gain_controls
        .bindings
        .iter()
        .map(|(track, binding)| {
            (
                binding_target(view, *track, &binding.lease),
                binding.entity.clone(),
            )
        })
        .chain(
            view.tracks
                .gain_controls
                .mixer
                .iter()
                .map(|(key, binding)| (key.target(), binding.entity.clone())),
        )
        .collect()
}

fn binding_target(
    view: &EditorView,
    track: TrackId,
    lease: &device_panel::NumericGestureLease,
) -> GestureTarget {
    view.device_panel
        .gesture
        .snapshot()
        .filter(|active| {
            Some(device_panel::NumericGestureKey::Canonical(active.key)) == lease.get()
                && active.key.generation == view.project_generation
                && active.target.track_gain_anchor() == Some(track)
        })
        .map_or(GestureTarget::TrackGain { track }, |active| active.target)
}

fn dispatch_track_gain(
    view: &mut EditorView,
    track: TrackId,
    lease: &device_panel::NumericGestureLease,
    phase: NumericEventPhase,
    value: ParameterValue,
) -> Result<(), &'static str> {
    if phase == NumericEventPhase::Begin
        && let Some(state) = view.state.as_ref()
        && view.tracks.selection.contains(track)
        && state
            .project
            .track(track)
            .is_some_and(|track| track.gain() > 0.0)
    {
        let selected = view.tracks.selection.ordered(&state.project);
        if selected.len() > 1 {
            let group = hex_project::RelativeTrackGains::capture(&state.project, track, &selected)
                .map_err(|error| error.0)?;
            if group.len() > 1 {
                view.begin_track_gains_gesture(group)?;
                lease.set(
                    view.device_panel
                        .gesture
                        .snapshot()
                        .map(|active| device_panel::NumericGestureKey::Canonical(active.key)),
                );
                return Ok(());
            }
        }
    }
    let target = binding_target(view, track, lease);
    device_panel::dispatch_bound_numeric_gesture(view, target, lease, phase, value)
}

fn gain_recovery_blocker(view: &mut EditorView) -> Option<&'static str> {
    if view.device_panel.gesture.is_recovery_pending()
        && view
            .device_panel
            .gesture
            .snapshot()
            .is_some_and(|active| active.target.is_mixer_gain())
    {
        if !view.device_panel.gesture.has_pending_terminal() {
            let _ = view.cancel_device_gesture();
            view.wake_poll();
        }
        return Some("previous volume edit is canceling · drag again when it finishes");
    }
    if view.audio_pub.recovery.generation().is_some() {
        return Some("audio recovery pending · wait before editing");
    }
    None
}

fn begin_degraded_recovery(
    view: &mut EditorView,
    target: RecoveryTarget,
    value: f32,
) -> Result<(), &'static str> {
    let Some(state) = view.state.as_ref() else {
        return Err("project is still loading");
    };
    let context = AudioSourceContext {
        project_generation: view.project_generation,
        editor_revision: state.revision,
    };
    let playing = view
        .audio_status()
        .is_some_and(|status| status.playing.load(Acquire));
    view.recover_audio();
    if view.audio_pub.recovery.generation().is_none() {
        return Err("audio recovery could not start");
    }
    if playing {
        view.defer_play_until_audio_recovers();
    }
    view.audio_pub.recovery.bind_mixer_edit(context);
    let touched_track = match &target {
        RecoveryTarget::TrackGain(track) => Some(*track),
        RecoveryTarget::TrackGains(group) => Some(group.anchor()),
        _ => None,
    };
    let is_pan = target.is_pan();
    view.tracks.gain_controls.pending_recovery = Some(PendingRecovery {
        receipt: None,
        context,
        target,
        value,
    });
    if let Some(track) = touched_track {
        view.select_touched_track_gain_lane(track);
    }
    view.status = if is_pan {
        "restarting audio · pan will update when ready"
    } else {
        "restarting audio · volume will update when ready"
    }
    .into();
    view.error = None;
    Ok(())
}

fn dispatch_degraded_recovery(
    view: &mut EditorView,
    anchor: ControlAnchor,
    phase: NumericEventPhase,
    value: f32,
) -> Option<Result<(), &'static str>> {
    let owns = view
        .tracks
        .gain_controls
        .pending_recovery
        .as_ref()
        .is_some_and(|pending| {
            pending.receipt.is_none()
                && pending.context.project_generation == view.project_generation
                && pending.target.anchor() == anchor
        });
    if !owns {
        return None;
    }
    match phase {
        NumericEventPhase::Begin => Some(Ok(())),
        NumericEventPhase::Change => {
            if let Some(pending) = view.tracks.gain_controls.pending_recovery.as_mut() {
                pending.value = value;
            }
            Some(Ok(()))
        }
        NumericEventPhase::Cancel => {
            view.tracks.gain_controls.pending_recovery = None;
            Some(Ok(()))
        }
        NumericEventPhase::Commit => {
            let Some(pending) = view.tracks.gain_controls.pending_recovery.as_mut() else {
                return Some(Ok(()));
            };
            pending.value = value;
            let context = pending.context;
            let Some(state) = view.state.as_ref() else {
                view.tracks.gain_controls.pending_recovery = None;
                return Some(Err("project is still loading"));
            };
            if state.revision != context.editor_revision {
                view.tracks.gain_controls.pending_recovery = None;
                return Some(Err("edit canceled · project changed"));
            }
            let command = match pending.target.command(&state.project, value) {
                Ok(command) => command,
                Err(reason) => {
                    view.tracks.gain_controls.pending_recovery = None;
                    return Some(Err(reason));
                }
            };
            pending.receipt = Some(Receipt::new(view.project_generation));
            if !view.enqueue_request(Request::Edit(command), false) {
                view.tracks.gain_controls.retire_deferred_recovery();
            }
            Some(Ok(()))
        }
    }
}

impl EditorView {
    pub(super) fn pending_mixer_edit_matches(&self, request: &Request) -> bool {
        self.tracks
            .gain_controls
            .pending_recovery
            .as_ref()
            .is_some_and(|pending| {
                pending.context.project_generation == self.project_generation
                    && pending.receipt.as_ref().is_some_and(Receipt::is_queued)
                    && pending.target.matches_request(request)
            })
    }

    pub(super) fn mixer_edit_submitted(&mut self) {
        if let Some(pending) = self.tracks.gain_controls.pending_recovery.as_mut()
            && let Some(receipt) = pending.receipt.as_mut()
            && receipt.is_queued()
        {
            receipt.submitted(self.worker_requests_pending);
        }
    }

    pub(super) fn mixer_edit_request_complete(&mut self, event: &Event) {
        let retire = self
            .tracks
            .gain_controls
            .pending_recovery
            .as_mut()
            .and_then(|pending| pending.receipt.as_mut())
            .is_some_and(|receipt| {
                receipt.observe(
                    self.project_generation,
                    event.project_replaced,
                    event.request_complete,
                ) != Disposition::Waiting
            });
        if retire {
            self.tracks.gain_controls.pending_recovery = None;
        }
    }

    pub(super) fn retire_pending_mixer_edit(&mut self) -> bool {
        self.tracks.gain_controls.pending_recovery.take().is_some()
    }

    pub(super) fn retire_deferred_mixer_edit(&mut self) -> bool {
        self.tracks.gain_controls.retire_deferred_recovery()
    }

    pub(super) fn retire_abandoned_mixer_edit(&mut self) -> bool {
        let Some(target) = self
            .tracks
            .gain_controls
            .pending_recovery
            .as_ref()
            .filter(|pending| pending.receipt.as_ref().is_some_and(Receipt::is_queued))
            .map(|pending| &pending.target)
        else {
            return false;
        };
        let still_queued = self
            .pending_requests
            .iter()
            .chain(self.device_panel.gesture_barriers.iter())
            .chain(
                self.audio_pub
                    .recovery
                    .deferred_edit
                    .as_ref()
                    .map(|edit| edit.request.as_ref()),
            )
            .any(|request| target.matches_request(request));
        if still_queued {
            return false;
        }
        self.tracks.gain_controls.pending_recovery = None;
        true
    }
}

impl EditorView {
    pub(super) fn track_volume(&mut self, track: &Track, cx: &mut Context<Self>) -> Div {
        self.track_volume_with_presentation(
            track,
            NumericControlPresentation::FilledSlider,
            None,
            cx,
        )
    }

    pub(super) fn track_volume_fader(&mut self, track: &Track, cx: &mut Context<Self>) -> Div {
        self.track_volume_with_presentation(
            track,
            NumericControlPresentation::MixerFader,
            Some(hex_widgets::MIXER_FADER_WIDTH),
            cx,
        )
    }

    fn track_volume_with_presentation(
        &mut self,
        track: &Track,
        presentation: NumericControlPresentation,
        fader_width: Option<f32>,
        cx: &mut Context<Self>,
    ) -> Div {
        retire_stale(self, cx);
        let id = track.id();
        if automated(track) {
            return if presentation == NumericControlPresentation::MixerFader {
                div()
                    .w(px(fader_width.unwrap_or(hex_widgets::MIXER_FADER_WIDTH)))
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .rounded(px(2.0))
                    .border_1()
                    .border_color(gpui::rgb(theme::control_style(&*cx).border))
                    .bg(gpui::rgb(theme::color_in(
                        &*cx,
                        theme::PaletteRole::Background,
                    )))
                    .text_size(px(9.0))
                    .text_color(gpui::rgb(theme::color_in(&*cx, theme::PaletteRole::Muted)))
                    .debug_selector(move || format!("track-volume-auto-{}", id.value()))
                    .child(theme::text("auto"))
            } else {
                div()
                    .flex_1()
                    .min_w(px(60.0))
                    .h(px(18.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .debug_selector(move || format!("track-volume-auto-{}", id.value()))
                    .child(theme::text("auto"))
            };
        }
        let generation = self.project_generation;
        let default_gain = f64::from(self.settings.track_defaults.committed_gain());
        if let std::collections::btree_map::Entry::Vacant(entry) =
            self.tracks.gain_controls.bindings.entry(id)
        {
            let config = NumericSpec::new(
                0.0,
                2.0,
                default_gain,
                NumericScale::LinearAmplitudeDecibels,
                1,
                Some("db"),
            )
            .and_then(|spec| {
                NumericControlConfig::new(
                    format!("track-volume-{}", id.value()),
                    theme::text("track volume · db"),
                    NumericControlKind::HorizontalSlider,
                    spec,
                    f64::from(track.gain()),
                    theme::control_style(&*cx),
                )
            });
            let Ok(config) = config else { return div() };
            let entity = cx.new(|cx| {
                NumericControl::from_config(
                    cx,
                    config
                        .with_presentation(NumericControlPresentation::FilledSlider)
                        .with_double_click_reset()
                        .with_strict_numeric_text()
                        .with_revert_invalid_on_blur(),
                )
            });
            let lease: device_panel::NumericGestureLease = Rc::new(Cell::new(None));
            let captured = lease.clone();
            let subscription = cx.subscribe(
                &entity,
                move |view, control, event: &NumericControlEvent, cx| {
                    if generation != view.project_generation {
                        return;
                    }
                    if event.phase != NumericEventPhase::Begin
                        && let Some(result) = dispatch_degraded_recovery(
                            view,
                            ControlAnchor::TrackVolume(id),
                            event.phase,
                            event.value as f32,
                        )
                    {
                        if let Err(reason) = result {
                            view.error = Some(reason.into());
                            control.update(cx, |control, cx| control.cancel(cx));
                        }
                        cx.notify();
                        return;
                    }
                    if event.phase == NumericEventPhase::Begin {
                        let live_auto = view.can_record_unarmed_mixer_control(
                            id,
                            GestureTarget::TrackGain { track: id },
                        );
                        // Gesture pumping bypasses ordinary edit admission while recording.
                        let reason = if live_auto {
                            None
                        } else if view.recording.gain.blocks_edits()
                            || view.midi_editor.recorder.blocks_edits()
                        {
                            Some("finish gain recording before changing track volume")
                        } else if view
                            .state
                            .as_ref()
                            .and_then(|s| s.project.track(id))
                            .is_none_or(automated)
                        {
                            Some("automation owns gain · edit or clear the gain lane")
                        } else if let Some(reason) = gain_recovery_blocker(view) {
                            Some(reason)
                        } else if view.track_gain_edit_blocked()
                            || view.audio_pub.pending_restart_request.is_some()
                            || view.tracks.gain_controls.pending_recovery.is_some()
                        {
                            Some("wait for the current project edit before changing volume")
                        } else {
                            None
                        };
                        if let Some(reason) = reason {
                            view.error = Some(reason.into());
                            control.update(cx, |control, cx| control.cancel(cx));
                            cx.notify();
                            return;
                        }
                        if view.has_output_fault_requiring_recovery() {
                            let target = match view.state.as_ref() {
                                Some(state)
                                    if view.tracks.selection.contains(id)
                                        && state
                                            .project
                                            .track(id)
                                            .is_some_and(|track| track.gain() > 0.0) =>
                                {
                                    let selected = view.tracks.selection.ordered(&state.project);
                                    if selected.len() > 1 {
                                        match RelativeTrackGains::capture(
                                            &state.project,
                                            id,
                                            &selected,
                                        ) {
                                            Ok(group) if group.len() > 1 => {
                                                RecoveryTarget::TrackGains(Box::new(group))
                                            }
                                            Ok(_) => RecoveryTarget::TrackGain(id),
                                            Err(error) => {
                                                view.error = Some(error.0.into());
                                                control
                                                    .update(cx, |control, cx| control.cancel(cx));
                                                cx.notify();
                                                return;
                                            }
                                        }
                                    } else {
                                        RecoveryTarget::TrackGain(id)
                                    }
                                }
                                _ => RecoveryTarget::TrackGain(id),
                            };
                            if let Err(reason) =
                                begin_degraded_recovery(view, target, event.value as f32)
                            {
                                if view.error.is_none() {
                                    view.error = Some(reason.into());
                                }
                                control.update(cx, |control, cx| control.cancel(cx));
                            }
                            cx.notify();
                            return;
                        }
                    }
                    if let Err(reason) = dispatch_track_gain(
                        view,
                        id,
                        &captured,
                        event.phase,
                        ParameterValue::Float(event.value as f32),
                    ) {
                        view.error = Some(reason.into());
                        control.update(cx, |control, cx| control.cancel(cx));
                    }
                    cx.notify();
                },
            );
            let observation = cx.observe(&entity, |_, _, cx| cx.notify());
            entry.insert(Binding {
                entity,
                lease,
                _subscription: subscription,
                _observation: observation,
            });
        }
        let active = self
            .tracks
            .gain_controls
            .displayed_track_gain(self.project_generation, id)
            .or_else(|| {
                self.device_panel
                    .gesture
                    .preview_track_gain(self.project_generation, id)
            });
        let live_auto =
            self.can_record_unarmed_mixer_control(id, GestureTarget::TrackGain { track: id });
        let enabled = (live_auto
            || (!automated(track)
                && !self.recording.gain.blocks_edits()
                && !self.midi_editor.recorder.blocks_edits()))
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open;
        let binding = &self.tracks.gain_controls.bindings[&id];
        binding.entity.update(cx, |control, cx| {
            control.set_presentation(presentation, cx);
            if let Some(width) = fader_width {
                let _ = control.set_inline_value_width(width, cx);
            }
            let _ = control.set_default(default_gain, cx);
            control.set_enabled(enabled, cx);
            let _ = control.set_external_style(theme::control_style(&*cx), cx);
            let _ = control.set_external_value(f64::from(active.unwrap_or(track.gain())), cx);
        });
        if presentation == NumericControlPresentation::MixerFader {
            div()
                .flex()
                .w(px(fader_width.unwrap_or(hex_widgets::MIXER_FADER_WIDTH)))
                .h_full()
                .flex_shrink_0()
                .child(binding.entity.clone())
        } else {
            div()
                .flex()
                .flex_1()
                .min_w(px(60.0))
                .h(px(18.0))
                .child(binding.entity.clone())
        }
    }
}

struct MixerControlSpec<'a> {
    key: MixerKey,
    id: String,
    label: &'a str,
    spec: NumericSpec,
    canonical: f32,
    presentation: NumericControlPresentation,
    dial_layout: Option<hex_widgets::DialLayout>,
    fader_width: Option<f32>,
}

impl EditorView {
    pub(super) fn track_pan(&mut self, track: &Track, cx: &mut Context<Self>) -> Div {
        let Ok(spec) = NumericSpec::new(-1.0, 1.0, 0.0, NumericScale::Bipolar, 2, None::<&str>)
        else {
            return div();
        };
        self.mixer_control_with_presentation(
            MixerControlSpec {
                key: MixerKey::Balance(track.id()),
                id: format!("track-pan-{}", track.id().value()),
                label: "track pan · original stereo balance",
                spec: device_panel::balance_spec(spec),
                canonical: track.balance(),
                presentation: NumericControlPresentation::FilledSlider,
                dial_layout: None,
                fader_width: None,
            },
            cx,
        )
    }

    pub(super) fn track_pan_dial(&mut self, track: &Track, cx: &mut Context<Self>) -> Div {
        let Ok(spec) = NumericSpec::new(-1.0, 1.0, 0.0, NumericScale::Bipolar, 2, None::<&str>)
        else {
            return div();
        };
        self.mixer_control_with_presentation(
            MixerControlSpec {
                key: MixerKey::Balance(track.id()),
                id: format!("track-pan-{}", track.id().value()),
                label: "track pan · original stereo balance",
                spec: device_panel::balance_spec(spec),
                canonical: track.balance(),
                presentation: NumericControlPresentation::MixerDial,
                dial_layout: Some(hex_widgets::DialLayout::Pan),
                fader_width: None,
            },
            cx,
        )
    }

    pub(super) fn main_volume(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(gain) = self.state.as_ref().map(|state| state.project.master_gain()) else {
            return div();
        };
        let Ok(spec) = NumericSpec::new(
            0.0,
            2.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            1,
            Some("db"),
        ) else {
            return div();
        };
        self.mixer_control_with_presentation(
            MixerControlSpec {
                key: MixerKey::MainGain,
                id: "main-volume".into(),
                label: "main volume · db",
                spec,
                canonical: gain,
                presentation: NumericControlPresentation::FilledSlider,
                dial_layout: None,
                fader_width: None,
            },
            cx,
        )
    }

    pub(super) fn main_volume_fader(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(gain) = self.state.as_ref().map(|state| state.project.master_gain()) else {
            return div();
        };
        let Ok(spec) = NumericSpec::new(
            0.0,
            2.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            1,
            Some("db"),
        ) else {
            return div();
        };
        self.mixer_control_with_presentation(
            MixerControlSpec {
                key: MixerKey::MainGain,
                id: "main-volume".into(),
                label: "main volume · db",
                spec,
                canonical: gain,
                presentation: NumericControlPresentation::MixerFader,
                dial_layout: None,
                fader_width: Some(hex_widgets::MIXER_FADER_WIDTH),
            },
            cx,
        )
    }

    pub(super) fn return_volume(&mut self, track: &ReturnTrack, cx: &mut Context<Self>) -> Div {
        let Ok(spec) = NumericSpec::new(
            0.0,
            2.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            1,
            Some("db"),
        ) else {
            return div();
        };
        self.mixer_control_with_presentation(
            MixerControlSpec {
                key: MixerKey::ReturnGain(track.id()),
                id: format!("return-volume-{}", track.id().value()),
                label: "return volume · db",
                spec,
                canonical: track.gain(),
                presentation: NumericControlPresentation::FilledSlider,
                dial_layout: None,
                fader_width: None,
            },
            cx,
        )
    }

    pub(super) fn return_volume_fader(
        &mut self,
        track: &ReturnTrack,
        cx: &mut Context<Self>,
    ) -> Div {
        let Ok(spec) = NumericSpec::new(
            0.0,
            2.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            1,
            Some("db"),
        ) else {
            return div();
        };
        self.mixer_control_with_presentation(
            MixerControlSpec {
                key: MixerKey::ReturnGain(track.id()),
                id: format!("return-volume-{}", track.id().value()),
                label: "return volume · db",
                spec,
                canonical: track.gain(),
                presentation: NumericControlPresentation::MixerFader,
                dial_layout: None,
                fader_width: Some(42.0),
            },
            cx,
        )
    }

    fn mixer_control_with_presentation(
        &mut self,
        control: MixerControlSpec<'_>,
        cx: &mut Context<Self>,
    ) -> Div {
        let MixerControlSpec {
            key,
            id,
            label,
            spec,
            canonical,
            presentation,
            dial_layout,
            fader_width,
        } = control;
        retire_stale(self, cx);
        let target = key.target();
        let generation = self.project_generation;
        if let std::collections::btree_map::Entry::Vacant(entry) =
            self.tracks.gain_controls.mixer.entry(key)
        {
            let Ok(config) = NumericControlConfig::new(
                id,
                theme::text(label),
                NumericControlKind::HorizontalSlider,
                spec,
                f64::from(canonical),
                theme::control_style(&*cx),
            ) else {
                return div();
            };
            let config = config
                .with_presentation(NumericControlPresentation::FilledSlider)
                .with_slider_center_mark(!matches!(key, MixerKey::Balance(_)))
                .with_double_click_reset()
                .with_strict_numeric_text()
                .with_revert_invalid_on_blur();
            let entity = cx.new(|cx| NumericControl::from_config(cx, config));
            let lease: device_panel::NumericGestureLease = Rc::new(Cell::new(None));
            let captured = lease.clone();
            let atomic_admitted = Cell::new(false);
            let subscription = cx.subscribe(
                &entity,
                move |view, control, event: &NumericControlEvent, cx| {
                    if generation != view.project_generation || !key.current(view) {
                        return;
                    }
                    if event.phase != NumericEventPhase::Begin
                        && let Some(result) = dispatch_degraded_recovery(
                            view,
                            ControlAnchor::Mixer(key),
                            event.phase,
                            event.value as f32,
                        )
                    {
                        if let Err(reason) = result {
                            view.error = Some(reason.into());
                            control.update(cx, |control, cx| control.cancel(cx));
                        }
                        cx.notify();
                        return;
                    }
                    if event.phase == NumericEventPhase::Begin {
                        atomic_admitted.set(false);
                    }
                    let explicit_gain = key.supports_atomic_gain() && event.gesture.is_none();
                    let live_auto = matches!(
                        key,
                        MixerKey::Balance(track)
                            if view.can_record_unarmed_mixer_control(track, target)
                    );
                    if event.phase == NumericEventPhase::Begin
                        && !live_auto
                        && view.audio_pub.document_audio_mode
                            == hex_session::DocumentAudioMode::Resident
                        && !view.recording.gain.blocks_edits()
                        && !view.midi_editor.recorder.blocks_edits()
                        && let Some(reason) = gain_recovery_blocker(view)
                    {
                        view.error = Some(reason.into());
                        control.update(cx, |control, cx| control.cancel(cx));
                        cx.notify();
                        return;
                    }
                    if event.phase == NumericEventPhase::Begin
                        && !live_auto
                        && ((view.audio_pub.document_audio_mode
                            != hex_session::DocumentAudioMode::Resident
                            && !explicit_gain)
                            || view.recording.gain.blocks_edits()
                            || view.midi_editor.recorder.blocks_edits()
                            || view.mixer_edit_blocked()
                            || view.audio_pub.pending_restart_request.is_some()
                            || view.tracks.gain_controls.pending_recovery.is_some())
                    {
                        view.error = Some(if explicit_gain {
                            "finish the current edit before changing output volume"
                        } else {
                            "finish the current edit · held mixer controls require resident audio"
                        }.into());
                        let rejected_gain = (key.supports_atomic_gain()
                            && view.audio_pub.document_audio_mode
                                != hex_session::DocumentAudioMode::Resident)
                            .then(|| key.canonical_value(view).unwrap_or(canonical));
                        control.update(cx, |control, cx| {
                            control.cancel(cx);
                            if let Some(gain) = rejected_gain {
                                let _ = control.set_external_value(f64::from(gain), cx);
                            }
                        });
                        cx.notify();
                        return;
                    }
                    if event.phase == NumericEventPhase::Begin
                        && view.audio_pub.document_audio_mode
                            == hex_session::DocumentAudioMode::Resident
                        && view.has_output_fault_requiring_recovery()
                    {
                        let recovery_target = match key {
                            MixerKey::MainGain => RecoveryTarget::MainGain,
                            MixerKey::ReturnGain(id) => RecoveryTarget::ReturnGain(id),
                            MixerKey::Balance(track) => RecoveryTarget::TrackBalance(track),
                        };
                        if let Err(reason) =
                            begin_degraded_recovery(view, recovery_target, event.value as f32)
                        {
                            if view.error.is_none() {
                                view.error = Some(reason.into());
                            }
                            control.update(cx, |control, cx| control.cancel(cx));
                        }
                        cx.notify();
                        return;
                    }
                    // Verified sources retain explicit atomic output-gain edits. Held
                    // preview stays resident-only; the actor owns the sole edit.
                    if key.supports_atomic_gain()
                        && view.audio_pub.document_audio_mode
                            != hex_session::DocumentAudioMode::Resident
                    {
                        match event.phase {
                            NumericEventPhase::Begin => atomic_admitted.set(true),
                            NumericEventPhase::Commit if atomic_admitted.replace(false) => {
                                let Some(command) = key.atomic_gain_command(event.value as f32)
                                else {
                                    return;
                                };
                                if view.edit_pending()
                                    || view.recording.gain.blocks_edits()
                                    || view.midi_editor.recorder.blocks_edits()
                                    || !view.enqueue_device_barrier(
                                        hex_session::service::Request::Edit(command),
                                    )
                                {
                                    view.error = Some(
                                        "finish the current edit before changing output volume"
                                            .into(),
                                    );
                                    let canonical = key.canonical_value(view).unwrap_or(canonical);
                                    control.update(cx, |control, cx| {
                                        control.cancel(cx);
                                        let _ =
                                            control.set_external_value(f64::from(canonical), cx);
                                    });
                                }
                            }
                            NumericEventPhase::Cancel => atomic_admitted.set(false),
                            _ => {}
                        }
                        cx.notify();
                        return;
                    }
                    if let Err(reason) = device_panel::dispatch_bound_numeric_gesture(
                        view,
                        target,
                        &captured,
                        event.phase,
                        ParameterValue::Float(event.value as f32),
                    ) {
                        view.error = Some(reason.into());
                        control.update(cx, |control, cx| control.cancel(cx));
                    }
                    cx.notify();
                },
            );
            let observation = cx.observe(&entity, |_, _, cx| cx.notify());
            entry.insert(Binding {
                entity,
                lease,
                _subscription: subscription,
                _observation: observation,
            });
        }
        let active = self
            .tracks
            .gain_controls
            .displayed_mixer_value(self.project_generation, key)
            .or_else(|| {
                self.device_panel
                    .gesture
                    .snapshot()
                    .filter(|active| active.target == target)
                    .and_then(|active| match active.value {
                        ParameterValue::Float(value) => Some(value),
                        _ => None,
                    })
            });
        let live_auto = matches!(
            key,
            MixerKey::Balance(track) if self.can_record_unarmed_mixer_control(track, target)
        );
        let enabled = (live_auto
            || ((self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
                || key.supports_atomic_gain())
                && !self.recording.gain.blocks_edits()
                && !self.midi_editor.recorder.blocks_edits()))
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open;
        let binding = &self.tracks.gain_controls.mixer[&key];
        binding.entity.update(cx, |control, cx| {
            control.set_presentation(presentation, cx);
            if let Some(layout) = dial_layout {
                control.set_dial_layout(layout, cx);
            }
            if let Some(width) = fader_width {
                let _ = control.set_inline_value_width(width, cx);
            }
            control.set_enabled(enabled, cx);
            let _ = control.set_external_style(theme::control_style(&*cx), cx);
            // The existing worker queue retains an explicit output-gain edit until its
            // acknowledgement; do not flash the old value during that handoff.
            if !(key.supports_atomic_gain()
                && self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
                && self.edit_pending())
            {
                let _ = control.set_external_value(f64::from(active.unwrap_or(canonical)), cx);
            }
        });
        match presentation {
            NumericControlPresentation::MixerFader => div()
                .flex()
                .w(px(fader_width.unwrap_or(hex_widgets::MIXER_FADER_WIDTH)))
                .h_full()
                .flex_shrink_0()
                .child(binding.entity.clone()),
            NumericControlPresentation::MixerDial => {
                div().flex().flex_shrink_0().child(binding.entity.clone())
            }
            _ => div()
                .flex()
                .flex_1()
                .min_w(px(60.0))
                .h(px(18.0))
                .child(binding.entity.clone()),
        }
    }
}
