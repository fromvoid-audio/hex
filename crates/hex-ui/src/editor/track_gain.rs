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

mod controls;
pub(super) use controls::apply_track_fader;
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
    fn recording_blocked(self, view: &EditorView) -> bool {
        match self {
            Self::Balance(_) => view.recording_blocks_track_mix(),
            Self::MainGain | Self::ReturnGain(_) => view.recording_blocks_device_controls(),
        }
    }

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

/// Shared tooltip text for Arrangement and Console track solo buttons.
pub(super) const SOLO_BUTTON_TOOLTIP: &str = shortcut!(
    "solo track · s isolate · shift+s toggle · alt+s clear · left strip / ",
    opt,
    "+click / shift+alt+s lock · ",
    cmd,
    "+click additive"
);

/// Locked-solo palette: distinct violet fill with WCAG-checked foreground so
/// locked group/track solos stand apart from both regular solo and activation.
pub(super) fn solo_lock_colors(theme: impl theme::ThemeSource) -> (u32, u32) {
    let theme = theme.active_theme();
    let background = theme::element_colors(theme, hex_project::ElementColor::Violet).accent;
    let preferred = theme::color_in(theme, theme::PaletteRole::Surface);
    (background, theme::readable_text(background, preferred))
}

/// Keep the lock target inside the Solo button without moving its label.
pub(super) fn solo_lock_strip(
    track: TrackId,
    locked: bool,
    theme: theme::ActiveTheme,
    cx: &mut Context<EditorView>,
) -> gpui::Stateful<Div> {
    let (violet, on_violet) = solo_lock_colors(theme);
    div()
        .id(("solo-lock-strip", track.value()))
        .debug_selector(move || format!("solo-lock-strip-{}", track.value()))
        .absolute()
        .left_0()
        .top_0()
        .bottom_0()
        .w(px(3.0))
        .bg(gpui::rgb(if locked { on_violet } else { violet }))
        .opacity(if locked { 1.0 } else { 0.65 })
        .hover(|style| style.opacity(1.0))
        .cursor_pointer()
        .tooltip(move |_, cx| {
            cx.new(|_| super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: if locked { "unlock solo" } else { "lock solo" }.into(),
            })
            .into()
        })
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            view.toggle_solo_lock(track);
            cx.notify();
        }))
}

/// Resolve `(background, foreground, border)` for a track solo button across
/// inactive, regular solo, locked solo, and combined regular+locked states.
pub(super) fn solo_button_colors(
    theme: impl theme::ThemeSource,
    soloed: bool,
    solo_locked: bool,
    regular_role: theme::PaletteRole,
) -> (u32, u32, u32) {
    let theme = theme.active_theme();
    let default_border = theme::control_style(theme).border;
    let (lock_bg, lock_fg) = solo_lock_colors(theme);
    if soloed {
        let bg = theme::color_in(theme, regular_role);
        let fg = theme::readable_text(bg, theme::color_in(theme, theme::PaletteRole::Surface));
        let border = if solo_locked { lock_bg } else { default_border };
        (bg, fg, border)
    } else if solo_locked {
        (lock_bg, lock_fg, default_border)
    } else {
        let (bg, fg) = activator_colors(theme, false);
        (bg, fg, default_border)
    }
}

/// Resolve `(background, foreground, border)` for a track or Main processing
/// bypass (`fx`) toggle button.
///
/// When `bypassed` is true, highlights with a distinct amber fill so bypassed
/// chains stand out immediately; when active (`bypassed == false`), stays
/// neutral and subtly differentiates tracks that have processing devices.
pub(super) fn processing_bypass_button_colors(
    theme: impl theme::ThemeSource,
    bypassed: bool,
    has_processing: bool,
) -> (u32, u32, u32) {
    let theme = theme.active_theme();
    let default_border = theme::control_style(theme).border;
    if bypassed {
        let bg = theme::element_colors(theme, hex_project::ElementColor::Amber).accent;
        let fg = theme::readable_text(bg, theme::color_in(theme, theme::PaletteRole::Surface));
        (bg, fg, bg)
    } else {
        let bg = theme::color_in(theme, theme::PaletteRole::Raised);
        let fg = theme::color_in(
            theme,
            if has_processing {
                theme::PaletteRole::Text
            } else {
                theme::PaletteRole::Muted
            },
        );
        (bg, fg, default_border)
    }
}

pub(super) fn automated(track: &Track) -> bool {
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

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn has_pending_mixer_recovery(&self) -> bool {
        self.tracks.gain_controls.pending_recovery.is_some()
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn install_submitted_mixer_edit_for_test(&mut self, track: TrackId) {
        let mut receipt = Receipt::new(self.project_generation);
        receipt.submitted(1);
        self.tracks.gain_controls.pending_recovery = Some(PendingRecovery {
            receipt: Some(receipt),
            context: AudioSourceContext {
                project_generation: self.project_generation,
                editor_revision: self.state.as_ref().map_or(0, |s| s.revision),
            },
            target: RecoveryTarget::TrackBalance(track),
            value: 0.25,
        });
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
