//! Menus that choose the mixer and effect values a console scene sets when it
//! starts.
use super::super::EditorView;
use super::{EditorContextAction, MenuItem};
use gpui::{Context, Pixels, Point, SharedString, Window};
use hex_project::{
    ClipCommand, Command, DeviceAutomationTarget, Project, Scene, SceneId, SceneRecallTarget,
    SceneRecallValue, TrackId,
};
use hex_session::service::Request;

#[derive(Clone)]
enum Choice {
    /// List the values of the scene.
    OpenScene(Point<Pixels>),
    /// List the scenes that can set a control.
    OpenTarget(Point<Pixels>, SceneRecallTarget),
    /// List the scenes, then the mixer controls of a track.
    OpenTrack(Point<Pixels>, TrackId),
    OpenTrackControls(Point<Pixels>, TrackId),
    /// Store the current value, or drop the stored one.
    Toggle(SceneRecallTarget),
    /// Store the current value of every listed control.
    Refresh,
    /// Take this many bars to reach the values.
    Morph(u16),
}

#[derive(Clone)]
pub(in super::super) struct SceneRecallMenuAction {
    generation: u64,
    revision: u64,
    /// None while the scene is still to be chosen.
    scene: Option<SceneId>,
    choice: Choice,
    label: Option<SharedString>,
}

impl SceneRecallMenuAction {
    pub(super) fn label(&self) -> Option<SharedString> {
        self.label.clone()
    }
}

/// The usual phrase lengths a scene can take to reach its values.
const MORPHS: [(&str, u16); 8] = [
    ("reach the values at once", 0),
    ("reach the values in 1 bar", 1),
    ("reach the values in 2 bars", 2),
    ("reach the values in 4 bars", 4),
    ("reach the values in 8 bars", 8),
    ("reach the values in 16 bars", 16),
    ("reach the values in 32 bars", 32),
    ("reach the values in 64 bars", 64),
];

fn held(scene: &Scene, target: SceneRecallTarget) -> Option<f32> {
    let mut values = scene.recall().iter();
    values
        .find(|value| value.target == target)
        .map(|value| value.value)
}

fn percent(value: f32) -> String {
    format!("{:.0}%", value * 100.0)
}

fn decibels(gain: f32) -> String {
    if gain > 0.0 {
        format!("{:.1} db", 20.0 * gain.log10())
    } else {
        "off".into()
    }
}

/// The control and `value`, such as "bass gain · -6.0 db".
fn value_label(project: &Project, target: SceneRecallTarget, value: f32) -> String {
    let track = |id| {
        project
            .track(id)
            .map_or("removed track", |track| track.name())
    };
    let on = if value >= 0.5 { "on" } else { "off" };
    let (name, value) = match target {
        SceneRecallTarget::Gain(id) => (format!("{} gain", track(id)), decibels(value)),
        SceneRecallTarget::Balance(id) => (format!("{} balance", track(id)), percent(value)),
        SceneRecallTarget::Mute(id) => (format!("{} mute", track(id)), on.into()),
        SceneRecallTarget::Send(id, to) => {
            let mut returns = project.return_tracks().iter();
            let to = returns
                .find(|bus| bus.id() == to)
                .map_or("removed return", |bus| bus.name());
            (format!("{} send to {to}", track(id)), decibels(value))
        }
        SceneRecallTarget::Device(id, target) => {
            let view = project
                .device(id)
                .and_then(|device| hex_engine::native_device_view(device.state()).ok());
            let device = view
                .as_ref()
                .map_or("removed device", |view| view.name.as_str());
            let (control, value) = match target {
                DeviceAutomationTarget::HostBypass => ("bypass".to_owned(), on.into()),
                DeviceAutomationTarget::HostInputGain => ("input gain".into(), percent(value)),
                DeviceAutomationTarget::HostOutputGain => ("output gain".into(), percent(value)),
                DeviceAutomationTarget::Parameter(id) => {
                    let mut parameters = view.iter().flat_map(|view| view.parameters.iter());
                    let found = parameters.find(|parameter| parameter.descriptor.id == id);
                    let label = found.map(|found| found.descriptor.label.as_str().to_owned());
                    (label.unwrap_or_else(|| "parameter".into()), percent(value))
                }
                DeviceAutomationTarget::Vst3 { .. } => ("parameter".into(), percent(value)),
            };
            (format!("{device} {control}"), value)
        }
    };
    format!("{name} · {value}")
}

/// The mixer controls of a track that a scene can set.
fn track_targets(project: &Project, track: TrackId) -> Vec<SceneRecallTarget> {
    let sends = project.return_tracks().iter();
    [
        SceneRecallTarget::Gain(track),
        SceneRecallTarget::Balance(track),
        SceneRecallTarget::Mute(track),
    ]
    .into_iter()
    .chain(sends.map(|bus| SceneRecallTarget::Send(track, bus.id())))
    .collect()
}

/// The set of `scene` after `choice`.
fn changed(
    project: &Project,
    scene: &Scene,
    choice: &Choice,
) -> Result<Vec<SceneRecallValue>, hex_engine::Invalid> {
    let mut values = scene.recall().to_vec();
    match *choice {
        Choice::Toggle(target) if held(scene, target).is_some() => {
            values.retain(|value| value.target != target);
        }
        Choice::Toggle(target) => {
            let value = hex_engine::scene_recall_current_value(project, target)?;
            values.push(SceneRecallValue { target, value });
            values.sort_by_key(|value| value.target);
        }
        Choice::Morph(_) => {}
        _ => {
            for value in &mut values {
                // A removed control keeps the value it had.
                if let Ok(current) = hex_engine::scene_recall_current_value(project, value.target) {
                    value.value = current;
                }
            }
        }
    }
    Ok(values)
}

impl EditorView {
    fn scene_recall_item(
        &self,
        label: &'static str,
        checked: bool,
        scene: Option<SceneId>,
        choice: Choice,
    ) -> Option<MenuItem<EditorContextAction>> {
        Some(MenuItem {
            label,
            swatch: None,
            checked,
            action: EditorContextAction::SceneRecall(SceneRecallMenuAction {
                generation: self.project_generation,
                revision: self.state.as_ref()?.revision,
                scene,
                choice,
                label: None,
            }),
        })
    }

    /// In a scene's menu: the values it sets.
    pub(super) fn scene_recall_values_item(
        &self,
        scene: &Scene,
        position: Point<Pixels>,
    ) -> Option<MenuItem<EditorContextAction>> {
        if scene.recall().is_empty() {
            return None;
        }
        let choice = Choice::OpenScene(position);
        self.scene_recall_item("recalled values…", true, Some(scene.id()), choice)
    }

    /// In a track's menu: choose a scene, then the mixer controls it sets.
    pub(super) fn track_recall_item(
        &self,
        track: TrackId,
        position: Point<Pixels>,
    ) -> Option<MenuItem<EditorContextAction>> {
        if self.mode != super::super::EditorMode::Session {
            return None;
        }
        let choice = Choice::OpenTrack(position, track);
        self.scene_recall_item("recall mix with scene…", false, None, choice)
    }

    /// In a control's menu: choose the scenes that set it. None when scenes
    /// cannot set this control.
    pub(in super::super) fn control_recall_item(
        &self,
        target: SceneRecallTarget,
        position: Point<Pixels>,
    ) -> Option<MenuItem<EditorContextAction>> {
        let project = &self.state.as_ref()?.project;
        if project.scenes().is_empty()
            || hex_engine::scene_recall_unavailable(project, target).is_some()
        {
            return None;
        }
        let mut scenes = project.scenes().iter();
        let checked = scenes.any(|scene| held(scene, target).is_some());
        let choice = Choice::OpenTarget(position, target);
        self.scene_recall_item("recall with scene…", checked, None, choice)
    }

    /// Whether the project changed since the menu opened.
    pub(super) fn scene_recall_is_stale(&self, action: &SceneRecallMenuAction) -> bool {
        action.generation != self.project_generation
            || self
                .state
                .as_ref()
                .is_none_or(|state| state.revision != action.revision)
    }

    pub(super) fn choose_scene_recall(
        &mut self,
        chosen: SceneRecallMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scene_recall_is_stale(&chosen) {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let project = &state.project;
        let mut scenes = project.scenes().iter();
        let scene = scenes.find(|scene| Some(scene.id()) == chosen.scene);
        let item = |label: &'static str, name: Option<String>, checked, scene, choice| MenuItem {
            label,
            swatch: None,
            checked,
            action: EditorContextAction::SceneRecall(SceneRecallMenuAction {
                scene,
                choice,
                label: name.map(Into::into),
                ..chosen.clone()
            }),
        };
        // A stored value shows what the scene sets, another one what it would.
        let value_item = |scene: &Scene, target| {
            let stored = held(scene, target);
            let value = stored
                .or_else(|| hex_engine::scene_recall_current_value(project, target).ok())
                .unwrap_or_default();
            let mut name = value_label(project, target, value);
            if stored.is_some() && hex_engine::scene_recall_unavailable(project, target).is_some() {
                name.push_str(" · cannot be set");
            }
            let choice = Choice::Toggle(target);
            item(
                "value",
                Some(name),
                stored.is_some(),
                Some(scene.id()),
                choice,
            )
        };
        let (position, items) = match (&chosen.choice, scene) {
            (&Choice::OpenTarget(position, target), _) => {
                let scenes = project.scenes().iter().map(|scene| {
                    let checked = held(scene, target).is_some();
                    let name = Some(scene.name().to_owned());
                    let choice = Choice::Toggle(target);
                    item("scene", name, checked, Some(scene.id()), choice)
                });
                (position, scenes.collect())
            }
            (&Choice::OpenTrack(position, track), _) => {
                let targets = track_targets(project, track);
                let scenes = project.scenes().iter().map(|scene| {
                    let checked = targets.iter().any(|target| held(scene, *target).is_some());
                    let name = Some(scene.name().to_owned());
                    let choice = Choice::OpenTrackControls(position, track);
                    item("scene", name, checked, Some(scene.id()), choice)
                });
                (position, scenes.collect())
            }
            (&Choice::OpenTrackControls(position, track), Some(scene)) => {
                let targets = track_targets(project, track).into_iter();
                (
                    position,
                    targets.map(|target| value_item(scene, target)).collect(),
                )
            }
            (&Choice::OpenScene(position), Some(scene)) => {
                let refresh = "store the current values";
                let mut items = vec![item(
                    refresh,
                    None,
                    false,
                    Some(scene.id()),
                    Choice::Refresh,
                )];
                let targets = scene.recall().iter().map(|value| value.target);
                items.extend(targets.map(|target| value_item(scene, target)));
                items.extend(MORPHS.map(|(label, bars)| {
                    let checked = scene.morph_bars() == bars;
                    let choice = Choice::Morph(bars);
                    item(label, None, checked, Some(scene.id()), choice)
                }));
                (position, items)
            }
            (Choice::Toggle(_) | Choice::Refresh | Choice::Morph(_), Some(scene)) => {
                let id = scene.id();
                match changed(project, scene, &chosen.choice) {
                    Ok(values) => {
                        let morph_bars = match chosen.choice {
                            Choice::Morph(bars) => bars,
                            _ => scene.morph_bars(),
                        };
                        let command = ClipCommand::SetSceneRecall {
                            scene: id,
                            values,
                            morph_bars,
                        };
                        self.enqueue(Request::Edit(Command::from(command)));
                    }
                    Err(error) => self.error = Some(error.to_string().into()),
                }
                cx.notify();
                return;
            }
            (_, None) => return,
        };
        self.replace_context_menu(position, items, window, cx);
        cx.notify();
    }
}
