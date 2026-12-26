//! The menu that chooses the clip a console scene plays right before it starts.
use super::super::EditorView;
use super::{EditorContextAction, MenuItem, PopupMenu};
use gpui::{Context, Pixels, Point, SharedString, Window, div, prelude::*, px, rgb};
use hex_project::{ClipCommand, ClipId, Command, Project, SceneId, SessionCellContent};
use hex_session::service::Request;

#[derive(Clone)]
pub(super) enum SceneLeadInChoice {
    /// Replace the scene's menu with the choices.
    Open(Point<Pixels>),
    Set(Option<(ClipId, SharedString)>),
}

#[derive(Clone)]
pub(in super::super) struct SceneLeadInMenuAction {
    generation: u64,
    revision: u64,
    scene: SceneId,
    choice: SceneLeadInChoice,
}

impl SceneLeadInMenuAction {
    pub(super) fn label(&self) -> Option<SharedString> {
        match &self.choice {
            SceneLeadInChoice::Set(Some((_, name))) => Some(name.clone()),
            SceneLeadInChoice::Set(None) | SceneLeadInChoice::Open(_) => None,
        }
    }
}

fn clip_name(content: &SessionCellContent) -> &str {
    match content {
        SessionCellContent::Midi(clip) => clip.name(),
        SessionCellContent::Audio(clip) => clip.name(),
        SessionCellContent::Stop => "",
    }
}

/// Off, then every clip that can lead into `scene`.
fn choices(project: &Project, scene: SceneId) -> Vec<(&'static str, bool, SceneLeadInChoice)> {
    let mut scenes = project.scenes().iter();
    let Some(current) = scenes.find(|item| item.id() == scene) else {
        return Vec::new();
    };
    let current = current.lead_in();
    let mut items = vec![(
        "no lead-in",
        current.is_none(),
        SceneLeadInChoice::Set(None),
    )];
    for (track, clip, content) in project.lead_in_choices(scene) {
        let track = project.track(track).map_or("", |track| track.name());
        let label = format!("{} · {track}", clip_name(content)).into();
        let choice = SceneLeadInChoice::Set(Some((clip, label)));
        items.push(("clip", current == Some(clip), choice));
    }
    items
}

impl EditorView {
    /// Names the lead-in of a scene, or says that it cannot play.
    pub(in super::super) fn scene_lead_in_badge(
        &self,
        scene: &hex_project::Scene,
        theme: crate::theme::ActiveTheme,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        scene.lead_in()?;
        let id = scene.id();
        let project = &self.state.as_ref()?.project;
        let (label, role) = match project.playable_lead_in(id) {
            Some((_, _, content)) => (
                format!("{} →", clip_name(content)),
                crate::theme::PaletteRole::Muted,
            ),
            None => (
                "lead-in cannot play".into(),
                crate::theme::PaletteRole::Error,
            ),
        };
        Some(
            div()
                .id(("console-scene-lead-in", id.value()))
                .debug_selector(move || format!("console-scene-lead-in-{}", id.value()))
                .flex_shrink_0()
                .max_w(px(72.0))
                .truncate()
                .text_xs()
                .text_color(rgb(crate::theme::color_in(theme, role)))
                .child(crate::theme::text(label)),
        )
    }

    pub(super) fn scene_lead_in_item(
        &self,
        scene: &hex_project::Scene,
        position: Point<Pixels>,
    ) -> Option<MenuItem<EditorContextAction>> {
        Some(MenuItem {
            label: "lead in with…",
            swatch: None,
            checked: scene.lead_in().is_some(),
            action: EditorContextAction::SceneLeadIn(SceneLeadInMenuAction {
                generation: self.project_generation,
                revision: self.state.as_ref()?.revision,
                scene: scene.id(),
                choice: SceneLeadInChoice::Open(position),
            }),
        })
    }

    /// Whether the scene changed or left since the menu opened.
    pub(super) fn scene_lead_in_is_stale(&self, action: &SceneLeadInMenuAction) -> bool {
        self.mode != super::super::EditorMode::Session
            || action.generation != self.project_generation
            || self.state.as_ref().is_none_or(|state| {
                let mut scenes = state.project.scenes().iter();
                state.revision != action.revision || !scenes.any(|item| item.id() == action.scene)
            })
    }

    pub(super) fn choose_scene_lead_in(
        &mut self,
        chosen: SceneLeadInMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scene_lead_in_is_stale(&chosen) {
            return;
        }
        let scene = chosen.scene;
        match &chosen.choice {
            SceneLeadInChoice::Open(position) => {
                let Some(state) = self.state.as_ref() else {
                    return;
                };
                let items = choices(&state.project, scene)
                    .into_iter()
                    .map(|(label, checked, choice)| MenuItem {
                        label,
                        swatch: None,
                        checked,
                        action: EditorContextAction::SceneLeadIn(SceneLeadInMenuAction {
                            choice,
                            ..chosen.clone()
                        }),
                    })
                    .collect();
                self.replace_context_menu(*position, items, window, cx);
            }
            SceneLeadInChoice::Set(clip) => {
                let clip = clip.as_ref().map(|(clip, _)| *clip);
                let command = ClipCommand::SetSceneLeadIn { scene, clip };
                self.enqueue(Request::Edit(Command::from(command)));
            }
        }
        cx.notify();
    }

    /// Show `items` in place of the open menu. Closing them returns the focus
    /// to where it was before the first menu.
    pub(super) fn replace_context_menu(
        &mut self,
        position: Point<Pixels>,
        items: Vec<MenuItem<EditorContextAction>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_focus = self
            .interaction
            .context_menu
            .take()
            .and_then(|menu| menu.previous_focus)
            .or_else(|| window.focused(cx));
        let focus = cx.focus_handle();
        window.focus(&focus);
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            icon_grid: None,
            position,
            selected: 0,
            focus,
            previous_focus,
            items,
        });
    }
}
