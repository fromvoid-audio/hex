//! The menu that chooses which console clip plays after this one, and when.
use super::super::EditorView;
use super::{EditorContextAction, MenuItem, PopupMenu};
use gpui::{Context, Pixels, Point, SharedString, Window, div, prelude::*, rgb};
use hex_project::{ClipCommand, ClipFollowAction, ClipFollowTarget, ClipId, Command, Project};
use hex_session::service::Request;

const PASSES: [(u16, &str); 7] = [
    (1, "after 1 pass"),
    (2, "after 2 passes"),
    (4, "after 4 passes"),
    (8, "after 8 passes"),
    (16, "after 16 passes"),
    (32, "after 32 passes"),
    (64, "after 64 passes"),
];

#[derive(Clone)]
pub(in super::super) enum ClipFollowChoice {
    /// Replace the clip's menu with the choices.
    Open(Point<Pixels>),
    Set(Option<ClipFollowAction>),
    /// Start a clip shown under its own name.
    Named(ClipFollowAction, SharedString),
}

#[derive(Clone)]
pub(in super::super) struct ClipFollowMenuAction {
    pub(super) generation: u64,
    pub(super) revision: u64,
    pub(super) clip: ClipId,
    pub(super) choice: ClipFollowChoice,
}

impl ClipFollowMenuAction {
    pub(super) fn label(&self) -> Option<SharedString> {
        match &self.choice {
            ClipFollowChoice::Named(_, name) => Some(name.clone()),
            ClipFollowChoice::Open(_) | ClipFollowChoice::Set(_) => None,
        }
    }
}

/// The follow action of a console clip, or `None` when it is not in the console.
pub(super) fn current(project: &Project, clip: ClipId) -> Option<Option<ClipFollowAction>> {
    let mut cells = project.session_cells().iter();
    let cell = cells.find(|cell| cell.content().clip_id() == Some(clip))?;
    Some(cell.content().follow_action())
}

/// The choices for `clip`: off, next, random, the clips on its track, then the passes.
fn choices(project: &Project, clip: ClipId) -> Vec<(&'static str, bool, ClipFollowChoice)> {
    let cells = project.session_cells();
    let Some(cell) = cells
        .iter()
        .find(|cell| cell.content().clip_id() == Some(clip))
    else {
        return Vec::new();
    };
    let follow = cell.content().follow_action();
    let passes = follow.map_or(1, ClipFollowAction::passes);
    let target = follow.map(ClipFollowAction::target);
    let action = |passes, target| ClipFollowAction::new(passes, target).ok();
    let mut items = vec![(
        "do not follow",
        follow.is_none(),
        ClipFollowChoice::Set(None),
    )];
    let next = ClipFollowTarget::Next;
    items.push((
        "next clip on the track",
        target == Some(next),
        ClipFollowChoice::Set(action(passes, next)),
    ));
    for (label, repeat) in [
        ("random clip from the pool", true),
        ("another random clip from the pool", false),
    ] {
        let pool = ClipFollowTarget::Pool { repeat };
        let choice = ClipFollowChoice::Set(action(passes, pool));
        items.push((label, target == Some(pool), choice));
    }
    for scene in project.scenes() {
        let Some(content) = project.session_cell(cell.track(), scene.id()) else {
            continue;
        };
        let (id, name) = match content {
            hex_project::SessionCellContent::Midi(clip) => (clip.id(), clip.name()),
            hex_project::SessionCellContent::Audio(clip) => (clip.id(), clip.name()),
            hex_project::SessionCellContent::Stop => continue,
        };
        let chosen = ClipFollowTarget::Clip(id);
        if id != clip
            && let Some(action) = action(passes, chosen)
        {
            let label = format!("{name} · {}", scene.name()).into();
            let choice = ClipFollowChoice::Named(action, label);
            items.push(("clip", target == Some(chosen), choice));
        }
    }
    let loops = super::super::session_grid::console_clip_loops(project, clip) == Some(true);
    if loops && let Some(target) = target {
        items.extend(PASSES.map(|(count, label)| {
            let choice = ClipFollowChoice::Set(action(count, target));
            (label, count == passes, choice)
        }));
    }
    items
}

impl EditorView {
    /// Marks a console clip that starts another one, with the passes a loop plays first.
    pub(in super::super) fn clip_follow_badge(
        &self,
        clip: ClipId,
        theme: crate::theme::ActiveTheme,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let project = &self.state.as_ref()?.project;
        let follow = current(project, clip)??;
        let passes = follow.passes();
        let random = match follow.target() {
            ClipFollowTarget::Pool { .. } => "?",
            ClipFollowTarget::Next | ClipFollowTarget::Clip(_) => "",
        };
        let loops = super::super::session_grid::console_clip_loops(project, clip) == Some(true);
        let label = if loops {
            format!("↓{passes}{random}")
        } else {
            format!("↓{random}")
        };
        Some(
            div()
                .id(("console-clip-follow", clip.value()))
                .debug_selector(move || format!("console-clip-follow-{}", clip.value()))
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(crate::theme::color_in(
                    theme,
                    crate::theme::PaletteRole::Muted,
                )))
                .child(crate::theme::text(label)),
        )
    }

    pub(super) fn clip_follow_item(
        &self,
        clip: ClipId,
        position: Point<Pixels>,
    ) -> Option<MenuItem<EditorContextAction>> {
        let state = self.state.as_ref()?;
        let follow = current(&state.project, clip)?;
        Some(MenuItem {
            label: "follow with…",
            swatch: None,
            checked: follow.is_some(),
            action: EditorContextAction::ClipFollow(ClipFollowMenuAction {
                generation: self.project_generation,
                revision: state.revision,
                clip,
                choice: ClipFollowChoice::Open(position),
            }),
        })
    }

    /// Whether the clip changed or left since the menu opened.
    pub(super) fn clip_follow_is_stale(&self, action: &ClipFollowMenuAction) -> bool {
        self.mode != super::super::EditorMode::Session
            || action.generation != self.project_generation
            || self.state.as_ref().is_none_or(|state| {
                state.revision != action.revision || current(&state.project, action.clip).is_none()
            })
    }

    pub(super) fn choose_clip_follow(
        &mut self,
        chosen: ClipFollowMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.clip_follow_is_stale(&chosen) {
            return;
        }
        let ClipFollowMenuAction {
            generation,
            revision,
            clip,
            choice,
        } = chosen;
        let action = match choice {
            ClipFollowChoice::Open(position) => {
                let Some(state) = self.state.as_ref() else {
                    return;
                };
                let items = choices(&state.project, clip)
                    .into_iter()
                    .map(|(label, checked, choice)| MenuItem {
                        label,
                        swatch: None,
                        checked,
                        action: EditorContextAction::ClipFollow(ClipFollowMenuAction {
                            generation,
                            revision,
                            clip,
                            choice,
                        }),
                    })
                    .collect();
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
                cx.notify();
                return;
            }
            ClipFollowChoice::Set(action) => action,
            ClipFollowChoice::Named(action, _) => Some(action),
        };
        self.enqueue(Request::Edit(Command::from(
            ClipCommand::SetClipFollowAction { clip, action },
        )));
        cx.notify();
    }
}
