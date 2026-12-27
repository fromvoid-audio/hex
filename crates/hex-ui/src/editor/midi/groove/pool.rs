//! Revision-bound editing of a shared groove or the selected placements.
use super::{Action, Operation};
use crate::{
    editor::{EditorMode, EditorView, browser_input},
    theme::{self, PaletteRole},
};
use gpui::{Context, Entity, FocusHandle, Window, div, prelude::*, px, rgb};
use hex_project::{ClipId, Groove, GrooveEdit, GrooveSettings, TrackCommand};
use hex_session::service::Request;
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlPresentation, NumericScale, NumericSpec,
    TextInput,
};

pub(in crate::editor) struct Panel {
    target: Action,
    focus: FocusHandle,
    clips: Vec<ClipId>,
    fields: Option<Fields>,
    message: Option<&'static str>,
}

struct Fields {
    original: Groove,
    name: Entity<TextInput>,
    base: u8,
    controls: [(&'static str, Entity<NumericControl>); 4],
}

impl Fields {
    fn new(
        g: &Groove,
        s: GrooveSettings,
        cx: &mut Context<EditorView>,
    ) -> Result<Self, &'static str> {
        let style = theme::control_style(theme::ActiveTheme::get(cx));
        let mut controls = Vec::new();
        for (label, value, default) in [
            ("quantize", s.quantize, 0),
            ("timing", s.timing, 100),
            ("accent", s.accent, 100),
            ("random", s.random, 0),
        ] {
            let config = NumericSpec::new(
                0.,
                100.,
                f64::from(default),
                NumericScale::Linear,
                0,
                Some("%"),
            )
            .and_then(|spec| {
                NumericControlConfig::new(
                    format!("groove-{label}"),
                    label,
                    NumericControlPresentation::FilledSlider,
                    spec,
                    f64::from(value),
                    style,
                )
            })
            .map_err(|_| "could not open groove controls")?;
            controls.push((
                label,
                cx.new(|cx| {
                    NumericControl::from_config(
                        cx,
                        config
                            .with_double_click_reset()
                            .with_strict_numeric_text()
                            .with_revert_invalid_on_blur(),
                    )
                }),
            ));
        }
        Ok(Self {
            original: g.clone(),
            name: cx.new(|cx| browser_input::groove_name_input(&g.name, cx)),
            base: s.base,
            controls: controls
                .try_into()
                .map_err(|_| "could not open groove controls")?,
        })
    }

    fn settings(&self, cx: &gpui::App) -> GrooveSettings {
        let value = |i: usize| self.controls[i].1.read(cx).value().round().clamp(0., 100.) as u8;
        GrooveSettings {
            base: self.base,
            quantize: value(0),
            timing: value(1),
            accent: value(2),
            random: value(3),
        }
    }

    fn dirty(&self, cx: &gpui::App) -> bool {
        self.settings(cx) != self.original.settings
            || self.name.read(cx).text().trim() != self.original.name.as_ref()
    }
}

#[derive(Clone, Copy)]
enum Op {
    Choose(usize),
    Base(u8),
    Reset,
    Revert,
    Save,
    Link,
    Unlink,
    Commit,
    Remove,
    Extract,
    Close,
}

impl EditorView {
    pub(in crate::editor) fn clip_groove_button(
        &self,
        id: ClipId,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let state = self.state.as_ref()?;
        if self.mode != EditorMode::Arrangement
            || (state.project.clip(id).is_none() && state.project.midi_clip(id).is_none())
        {
            return None;
        }
        let action = Action {
            operation: Operation::Pool,
            clip: id,
            generation: self.project_generation,
            revision: state.revision,
        };
        let groove = state.project.groove_for_clip(id);
        let hint = groove.map_or_else(
            || "groove pool".to_string(),
            |g| format!("linked groove · {}", g.name),
        );
        let theme = theme::ActiveTheme::get(cx);
        Some(
            hex_widgets::action(
                theme::text(if groove.is_some() { "linked" } else { "groove" }),
                theme::action_style(theme),
            )
            .id("clip-groove")
            .debug_selector(|| "clip-groove".into())
            .h(px(19.))
            .px_1()
            .flex_shrink_0()
            .when(groove.is_some(), |b| {
                b.border_1()
                    .border_color(rgb(theme.color(PaletteRole::Primary)))
            })
            .tooltip(move |_, cx| {
                cx.new(|_| crate::editor::waveform::ClipTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    name: hint.clone(),
                })
                .into()
            })
            .on_click(cx.listener(move |v, _, window, cx| {
                cx.stop_propagation();
                v.open_groove_pool(action, window, cx)
            })),
        )
    }

    pub(in crate::editor) fn open_groove_pool(
        &mut self,
        target: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !target.current(self)
            || self.mode != EditorMode::Arrangement
            || self.edit_pending()
            || self.any_recording_blocks_edits()
        {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let p = &state.project;
        if p.midi_clip(target.clip).is_none() && p.clip(target.clip).is_none() {
            return;
        }
        let mut clips = self.selected_clip_ids();
        if !clips.contains(&target.clip) {
            clips = vec![target.clip];
        }
        let entry = p
            .groove_for_clip(target.clip)
            .or_else(|| p.grooves().first());
        let fields = match entry.map(|g| Fields::new(g, g.settings, cx)).transpose() {
            Ok(fields) => fields,
            Err(e) => {
                self.error = Some(e.into());
                cx.notify();
                return;
            }
        };
        let focus = cx.focus_handle();
        focus.focus(window);
        self.midi_editor.groove.panel = Some(Panel {
            target,
            focus,
            clips,
            fields,
            message: None,
        });
        cx.notify();
    }

    fn pool_action(&mut self, op: Op, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut panel) = self.midi_editor.groove.panel.take() else {
            return;
        };
        let action = panel.target;
        cx.notify();
        self.focus.focus(window);
        if matches!(op, Op::Close)
            || !action.current(self)
            || self.edit_pending()
            || self.any_recording_blocks_edits()
        {
            return;
        }
        if matches!(op, Op::Extract) && panel.fields.as_ref().is_some_and(|f| f.dirty(cx)) {
            panel.message = Some("save or revert your changes first");
            panel.focus.focus(window);
            self.midi_editor.groove.panel = Some(panel);
            return;
        }
        if matches!(op, Op::Extract) {
            self.groove_action(
                Action {
                    operation: Operation::Extract,
                    ..action
                },
                cx,
            );
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let project = &state.project;
        let Some(f) = panel.fields.as_mut() else {
            return;
        };
        let result = (|| -> Result<Option<GrooveEdit>, &'static str> {
            if f.dirty(cx) && !matches!(op, Op::Save | Op::Base(_) | Op::Reset | Op::Revert) {
                return Err("save or revert your changes first");
            }
            match op {
                Op::Base(n) => f.base = n,
                Op::Choose(i) => {
                    let g = project.grooves().get(i).ok_or("groove no longer exists")?;
                    *f = Fields::new(g, g.settings, cx)?;
                }
                Op::Reset => *f = Fields::new(&f.original, Default::default(), cx)?,
                Op::Revert => *f = Fields::new(&f.original, f.original.settings, cx)?,
                Op::Save => {
                    let name = f.name.read(cx).text().trim().to_owned();
                    if name.is_empty() || name.chars().any(char::is_control) {
                        return Err("enter a groove name");
                    }
                    if project
                        .grooves()
                        .iter()
                        .any(|g| g != &f.original && g.name.as_ref() == name)
                    {
                        return Err("choose a unique groove name");
                    }
                    if !f.dirty(cx) {
                        return Err("no changes to save");
                    }
                    return Ok(Some(GrooveEdit::Update {
                        original: f.original.clone(),
                        name,
                        settings: f.settings(cx),
                    }));
                }
                Op::Link | Op::Unlink => {
                    return Ok(Some(GrooveEdit::Assign {
                        groove: matches!(op, Op::Link).then(|| f.original.clone()),
                        clips: panel.clips.clone(),
                    }));
                }
                Op::Commit => return Ok(Some(GrooveEdit::Commit(panel.clips.clone()))),
                Op::Remove => return Ok(Some(GrooveEdit::Remove(f.original.clone()))),
                Op::Close | Op::Extract => return Ok(None),
            }
            Ok(None)
        })();
        match result {
            Ok(Some(edit)) => {
                if self.enqueue(Request::Edit(TrackCommand::EditGroove(edit).into())) {
                    return;
                }
                panel.message = Some("could not queue groove edit");
            }
            Ok(None) => panel.message = None,
            Err(e) => panel.message = Some(e),
        }
        panel.focus.focus(window);
        self.midi_editor.groove.panel = Some(panel);
    }
}

impl EditorView {
    pub(in crate::editor) fn groove_pool_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let p = self.midi_editor.groove.panel.as_ref()?;
        if !p.target.current(self)
            || self.mode != EditorMode::Arrangement
            || self.any_recording_blocks_edits()
        {
            self.midi_editor.groove.panel = None;
            self.focus.focus(window);
            return None;
        }
        let project = &self.state.as_ref()?.project;
        let active = theme::ActiveTheme::get(cx);
        let accent = rgb(active.color(PaletteRole::Primary));
        let border = rgb(active.color(PaletteRole::Border));
        let style = theme::action_style(active);
        let row = || div().flex().items_center().gap_1();
        let button = |id: &'static str, label: &'static str, op: Op| {
            hex_widgets::action(theme::text(label), style)
                .id(id)
                .debug_selector(move || id.into())
                .h(px(23.))
                .px_2()
                .border_1()
                .border_color(border)
                .on_click(cx.listener(move |v, _, w, cx| v.pool_action(op, w, cx)))
        };
        let target = if p.clips.len() > 1 {
            format!("{} clips", p.clips.len())
        } else {
            project
                .clip_name(p.target.clip)
                .unwrap_or("clip")
                .to_string()
        };
        let mut card = div()
            .id("groove-card")
            .w(px(560.))
            .max_w_full()
            .max_h_full()
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .bg(rgb(active.color(PaletteRole::Raised)))
            .text_color(rgb(active.color(PaletteRole::Text)))
            .border_1()
            .border_color(border)
            .text_xs()
            .child(
                row()
                    .child(div().text_sm().child(theme::text("groove pool")))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(theme::text(format!("· {target}"))),
                    )
                    .child(button("groove-extract", "add from clip", Op::Extract))
                    .child(button("groove-close", "close", Op::Close)),
            );
        if let Some(fields) = p.fields.as_ref() {
            let mut list = div()
                .id("groove-list")
                .flex()
                .flex_col()
                .gap_1()
                .w(px(175.))
                .h(px(218.))
                .overflow_y_scroll()
                .flex_shrink_0();
            let mut linked = 0;
            let mut counts = vec![0usize; project.grooves().len()];
            for (_, i) in project.groove_links() {
                if let Some(n) = counts.get_mut(i) {
                    *n += 1;
                }
            }
            let current = project.groove_for_clip(p.target.clip);
            for (i, g) in project.grooves().iter().enumerate() {
                let chosen = g == &fields.original;
                if chosen {
                    linked = counts[i];
                }
                let name = g.name.to_string();
                let item = div()
                    .id(("groove-row", i))
                    .debug_selector(move || format!("groove-row-{i}"))
                    .flex()
                    .items_center()
                    .gap_1()
                    .h(px(26.))
                    .px_2()
                    .flex_shrink_0()
                    .border_1()
                    .bg(rgb(active.color(PaletteRole::Surface)))
                    .border_color(if chosen { accent } else { border })
                    .cursor_pointer()
                    .hover(move |s| s.border_color(accent))
                    .child(div().flex_1().min_w_0().truncate().child(theme::text(name)))
                    .when(current == Some(g), |b| {
                        b.child(div().text_color(accent).child(theme::text("linked")))
                    })
                    .on_click(cx.listener(move |v, _, w, cx| v.pool_action(Op::Choose(i), w, cx)));
                list = list.child(item);
            }
            let mut bases = row().child(div().w(px(66.)).child(theme::text("base")));
            for (n, id, label) in [
                (4, "groove-base-4", "1/4"),
                (8, "groove-base-8", "1/8"),
                (16, "groove-base-16", "1/16"),
                (32, "groove-base-32", "1/32"),
                (64, "groove-base-64", "1/64"),
            ] {
                bases = bases.child(
                    button(id, label, Op::Base(n))
                        .px_1()
                        .when(fields.base == n, |b| b.border_color(accent)),
                );
            }
            let mut settings = div()
                .flex()
                .flex_col()
                .gap_1()
                .flex_1()
                .min_w_0()
                .child(div().h(px(26.)).w_full().child(fields.name.clone()))
                .child(bases);
            for (label, control) in &fields.controls {
                settings = settings.child(
                    row()
                        .h(px(25.))
                        .child(div().w(px(66.)).child(theme::text(*label)))
                        .child(div().flex_1().min_w_0().child(control.clone())),
                );
            }
            settings = settings.child(
                row()
                    .child(button("groove-reset", "defaults", Op::Reset))
                    .child(button("groove-revert", "revert", Op::Revert))
                    .child(div().flex_1())
                    .child(button("groove-save", "save groove", Op::Save)),
            );
            card = card.child(
                div()
                    .flex()
                    .gap_3()
                    .flex_shrink_0()
                    .child(list)
                    .child(settings),
            );
            let mut actions = row()
                .flex_wrap()
                .child(button("groove-remove", "remove groove", Op::Remove))
                .child(div().flex_1());
            let all_linked = p
                .clips
                .iter()
                .all(|&id| project.groove_for_clip(id) == Some(&fields.original));
            if all_linked {
                actions = actions
                    .child(button("groove-unlink", "unlink", Op::Unlink))
                    .child(button("groove-commit", "commit", Op::Commit).border_color(accent));
            } else {
                actions =
                    actions.child(button("groove-link", "link", Op::Link).border_color(accent));
            }
            let detail = format!(
                "{} hits · {} linked · save updates all linked clips",
                fields.original.hits.len(),
                linked
            );
            card = card
                .child(div().h(px(1.)).bg(border))
                .child(theme::text(p.message.unwrap_or(&detail).to_owned()))
                .child(actions);
        } else {
            card = card.child(theme::text(
                "add a clip to capture its timing and accents. then link a destination clip.",
            ));
        }
        Some(
            div()
                .modal_mouse()
                .id("groove-pool")
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .bg(theme::modal_backdrop(active))
                .track_focus(&p.focus)
                .key_context("hex_groove_pool hex_text_editing")
                .on_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, w, cx| {
                    if e.keystroke.key == "escape" {
                        cx.stop_propagation();
                        v.pool_action(Op::Close, w, cx);
                    } else if v
                        .midi_editor
                        .groove
                        .panel
                        .as_ref()
                        .is_some_and(|panel| panel.focus.is_focused(w))
                    {
                        // Let focused name and percentage fields receive text input.
                        cx.stop_propagation();
                    }
                }))
                .child(card),
        )
    }
}
