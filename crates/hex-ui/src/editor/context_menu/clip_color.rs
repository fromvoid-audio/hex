//! A clip color is painted from the open picker until dismissal. One edit
//! commits the last choice to the same clips that showed the preview.
use super::*;
use gpui::{AppContext, Entity, div, prelude::*, px, rgb};
use hex_widgets::{ColorPicker, ColorPickerConfig, ColorPickerEvent, RgbColor};
use std::collections::BTreeSet;
use std::rc::Rc;

#[derive(Clone)]
pub(in crate::editor) enum ClipColorChoice {
    Open,
    UseTrack(ClipColorDraft),
}

#[derive(Clone)]
pub(in crate::editor) struct ClipColorDraft {
    pub(super) picker: Entity<ColorPicker>,
    pub(super) revision: u64,
    generation: u64,
    targets: Rc<BTreeSet<ClipId>>,
    common: Option<ClipFlavor>,
    chosen: Option<ClipFlavor>,
}

pub(super) fn draft(menu: &PopupMenu<EditorContextAction>) -> Option<&ClipColorDraft> {
    match &menu.items.first()?.action {
        EditorContextAction::ClipColor {
            choice: ClipColorChoice::UseTrack(draft),
            ..
        } => Some(draft),
        _ => None,
    }
}

impl EditorView {
    fn clip_color_targets(&self, clip: ClipId) -> BTreeSet<ClipId> {
        if self.mode == crate::editor::EditorMode::Arrangement {
            if let Some(range) = self.content_time_selection()
                && let Some((_, _, members)) = self.clips_overlapping_time_range(&range)
                && members.contains(&clip)
            {
                return members;
            }
            if self.clip_is_selected(clip) {
                return self.selected_clip_ids().into_iter().collect();
            }
        }
        BTreeSet::from([clip])
    }

    pub(in crate::editor) fn displayed_clip_flavor(
        &self,
        clip: ClipId,
        original: ClipFlavor,
    ) -> ClipFlavor {
        self.interaction
            .context_menu
            .as_ref()
            .and_then(draft)
            .and_then(|draft| draft.chosen.filter(|_| draft.targets.contains(&clip)))
            .unwrap_or(original)
    }

    pub(super) fn open_clip_color_picker(
        &mut self,
        track: TrackId,
        clip: ClipId,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(flavor) = state.project.clip_flavor(clip) else {
            return;
        };
        let targets = self.clip_color_targets(clip);
        // A per-ID project lookup scans every lane. Resolve mixed selections
        // in one pass so opening the picker stays responsive on large ranges.
        let uniform = targets.len() == 1
            || state.project.tracks().iter().all(|track| {
                track
                    .clips()
                    .iter()
                    .all(|c| c.flavor() == flavor || !targets.contains(&c.id()))
                    && track
                        .midi_clips()
                        .iter()
                        .all(|c| c.flavor() == flavor || !targets.contains(&c.id()))
            });
        self.show_clip_color_picker(track, clip, flavor, targets, uniform, cx);
    }

    pub(in crate::editor) fn open_group_clip_color_picker(
        &mut self,
        position: Point<Pixels>,
        (track, clip, flavor): (TrackId, ClipId, ClipFlavor),
        targets: BTreeSet<ClipId>,
        uniform: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode != crate::editor::EditorMode::Session
            || !device_panel::finalize_controls(self, cx)
        {
            return;
        }
        self.cancel_active_time_selection_gesture();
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
            items: Vec::new(),
        });

        self.show_clip_color_picker(track, clip, flavor, targets, uniform, cx);
    }

    fn show_clip_color_picker(
        &mut self,
        track: TrackId,
        clip: ClipId,
        flavor: ClipFlavor,
        targets: BTreeSet<ClipId>,
        uniform: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(owner) = state.project.track(track) else {
            return;
        };
        let theme = crate::theme::ActiveTheme::get(cx);
        let [_, r, g, b] =
            crate::theme::clip_fill(theme, owner.color(), flavor, false).to_be_bytes();
        let config = match ColorPickerConfig::new(
            "clip-color",
            RgbColor::new(r, g, b),
            0.0,
            crate::theme::control_style(&*cx),
        ) {
            Ok(config) => config,
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
                return;
            }
        };
        let picker = cx.new(|cx| ColorPicker::from_config(cx, config));
        cx.subscribe(&picker, |view, picker, event: &ColorPickerEvent, cx| {
            if let Some(menu) = view.interaction.context_menu.as_mut()
                && let Some(item) = menu.items.first_mut()
                && let EditorContextAction::ClipColor {
                    choice: ClipColorChoice::UseTrack(draft),
                    ..
                } = &mut item.action
                && draft.picker == picker
            {
                let rgb = event.color;
                draft.chosen = Some(ClipFlavor::Rgb([rgb.red, rgb.green, rgb.blue]));
                item.checked = false;
                menu.selected = menu.items.len();
                cx.notify();
            }
        })
        .detach();
        let common = uniform.then_some(flavor);
        let Some(menu) = self.interaction.context_menu.as_mut() else {
            return;
        };
        menu.scroll = gpui::ScrollHandle::new();
        menu.items = vec![MenuItem {
            label: "use track color",
            swatch: Some(crate::theme::clip_fill(
                theme,
                owner.color(),
                ClipFlavor::Muted,
                false,
            )),
            checked: common == Some(ClipFlavor::Muted),
            action: EditorContextAction::ClipColor {
                generation: self.project_generation,
                track,
                clip,
                choice: ClipColorChoice::UseTrack(ClipColorDraft {
                    picker,
                    revision: state.revision,
                    generation: self.project_generation,
                    targets: Rc::new(targets),
                    common,
                    chosen: None,
                }),
            },
        }];
        // Focus the picker header until navigation explicitly selects the reset row.
        menu.selected = menu.items.len();
        cx.notify();
    }

    pub(super) fn commit_clip_color(
        &mut self,
        draft: &ClipColorDraft,
        flavor: ClipFlavor,
        cx: &mut Context<Self>,
    ) {
        if self.project_generation != draft.generation
            || self.state().is_none_or(|s| s.revision != draft.revision)
            || draft.common == Some(flavor)
        {
            return;
        }
        let command = if draft.targets.len() == 1
            && let Some(&clip) = draft.targets.first()
        {
            hex_project::ClipCommand::SetClipFlavor { clip, flavor }
        } else {
            hex_project::ClipCommand::EditClips {
                clips: draft.targets.iter().copied().collect(),
                edit: hex_project::ClipEdit::Flavor { flavor },
            }
        };
        self.enqueue(Request::Edit(Command::from(command)));
        cx.notify();
    }

    pub(super) fn finish_clip_color_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choice = self
            .interaction
            .context_menu
            .as_ref()
            .and_then(draft)
            .cloned();
        self.dismiss_context_menu(window, cx);
        if let Some(draft) = choice
            && let Some(flavor) = draft.chosen
        {
            self.commit_clip_color(&draft, flavor, cx);
        }
    }

    pub(super) fn clip_color_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.is_held || event.keystroke.modifiers.modified() {
            return;
        }
        let Some(menu) = self.interaction.context_menu.as_ref() else {
            return;
        };
        match event.keystroke.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                if let Some(draft) = draft(menu) {
                    window.cancel_pointer_capture_for(draft.picker.entity_id(), cx);
                }
                self.dismiss_context_menu(window, cx);
            }
            "enter" if menu.selected == menu.items.len() => {
                cx.stop_propagation();
                self.finish_clip_color_picker(window, cx);
            }
            _ => {}
        }
    }
}

pub(super) fn header(menu: &PopupMenu<EditorContextAction>, cx: &gpui::App) -> Option<(Div, f32)> {
    let draft = draft(menu)?;
    let picker = &draft.picker;
    let color = picker.read(cx).color().packed();
    let height = 172.0;
    let header = div()
        .w_full()
        .h(px(height))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_center()
        .child(
            div()
                .w(px(180.0))
                .h(px(32.0))
                .flex()
                .items_center()
                .justify_between()
                .child(crate::theme::text(if draft.targets.len() > 1 {
                    "clip colors"
                } else {
                    "clip color"
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().size(px(14.0)).bg(rgb(color)))
                        .child(crate::theme::text(format!("#{color:06x}"))),
                ),
        )
        .child(picker.clone());
    Some((header, height))
}
