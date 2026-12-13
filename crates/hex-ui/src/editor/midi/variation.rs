//! A revision-bound clip proposal. Only Apply submits an edit.
mod generate;
use crate::{
    editor::{EditorMode, EditorView},
    theme::{self, PaletteRole},
};
use gpui::{Context, Div, FocusHandle, Window, div, prelude::*, px, rgb};
use hex_engine::AudioSourceContext;
use hex_project::ClipId;
use hex_session::service::{ArrangementVariationAudition, ClipVariation, Request};

pub(in crate::editor) struct Panel {
    context: AudioSourceContext,
    clip: ClipId,
    midi: bool,
    focus: FocusHandle,
    locks: [bool; 4],
    amount: u8,
    chance: u8,
    seed: u64,
    original: bool,
    proposal: Option<ArrangementVariationAudition>,
    error: Option<&'static str>,
}

#[derive(Clone, Copy)]
enum Action {
    Lock(usize),
    Amount,
    Chance,
    Roll,
    Compare,
    Play,
    Apply,
    Cancel,
}

impl EditorView {
    pub(in crate::editor) fn open_variation(
        &mut self,
        generation: u64,
        revision: u64,
        clip: ClipId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        if generation != self.project_generation
            || revision != state.revision
            || self.mode != EditorMode::Arrangement
            || self.edit_pending()
            || self.any_recording_blocks_edits()
        {
            return;
        }
        if self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident {
            self.error = Some("variations require resident playback".into());
            cx.notify();
            return;
        }
        let midi = state.project.midi_clip(clip).is_some();
        if !midi && state.project.clip(clip).is_none() {
            return;
        }
        self.cancel_replacement();
        let focus = cx.focus_handle();
        focus.focus(window);
        self.variation = Some(Panel {
            context: AudioSourceContext {
                project_generation: generation,
                editor_revision: revision,
            },
            clip,
            midi,
            focus,
            locks: [false; 4],
            amount: 2,
            chance: 100,
            seed: 0,
            original: false,
            proposal: None,
            error: None,
        });
        self.vary(Action::Roll, window, cx);
    }

    fn variation_current(&self, p: &Panel) -> bool {
        self.mode == EditorMode::Arrangement
            && self.project_generation == p.context.project_generation
            && self
                .state
                .as_ref()
                .is_some_and(|s| s.revision == p.context.editor_revision)
            && !self.edit_pending()
            && !self.any_recording_blocks_edits()
    }

    fn vary(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut p) = self.variation.take() else {
            return;
        };
        cx.notify();
        if matches!(action, Action::Cancel) || !self.variation_current(&p) {
            self.service.audition_variation(None);
            self.focus.focus(window);
            return;
        }
        match action {
            Action::Apply => {
                if let Some(candidate) = &p.proposal
                    && !p.original
                    && p.error.is_none()
                    && self.service.holds_variation(candidate)
                {
                    self.service.finish_variation_audition();
                    if !self.enqueue(Request::Edit(candidate.command())) {
                        self.service.audition_variation(None);
                    }
                    self.focus.focus(window);
                    return;
                }
            }
            Action::Lock(i) => p.locks[i] = !p.locks[i],
            Action::Amount => p.amount = p.amount % 4 + 1,
            Action::Chance => p.chance = p.chance % 100 + 25,
            Action::Play => self.toggle_play(),
            Action::Roll => {
                if let Some(s) = &self.state {
                    p.seed = p.seed.wrapping_add(1);
                    match p.generate(&s.project, p.seed) {
                        Ok(edit) => {
                            let candidate = ArrangementVariationAudition {
                                context: p.context,
                                clip: p.clip,
                                edit,
                            };
                            self.service.audition_variation(Some(candidate.clone()));
                            p.proposal = Some(candidate);
                            p.original = false;
                            p.error = None;
                        }
                        Err(error) => p.error = Some(error.0),
                    }
                }
            }
            Action::Compare => {
                if let Some(candidate) = &p.proposal {
                    p.original = !p.original;
                    self.service
                        .audition_variation((!p.original).then(|| candidate.clone()));
                }
            }
            Action::Cancel => return,
        }
        self.variation = Some(p);
    }

    pub(in crate::editor) fn variation_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let p = self.variation.as_ref()?;
        if !self.variation_current(p) {
            self.variation = None;
            self.service.audition_variation(None);
            self.focus.focus(window);
            return None;
        }
        let active = theme::ActiveTheme::get(cx);
        let held = p
            .proposal
            .as_ref()
            .is_some_and(|candidate| self.service.holds_variation(candidate));
        let button = |id: &'static str, label: String, action: Action| {
            hex_widgets::action(theme::text(label), theme::action_style(active))
                .id(id)
                .debug_selector(move || id.into())
                .h(px(24.))
                .px_2()
                .border_1()
                .border_color(rgb(active.color(PaletteRole::Border)))
                .on_click(cx.listener(move |v, _, w, cx| v.vary(action, w, cx)))
        };
        let row = || div().flex().flex_wrap().gap_1().items_center();
        let mut locks = row();
        for (i, (id, name)) in [
            ("var-pitch", "pitch"),
            ("var-level", if p.midi { "velocity" } else { "gain" }),
            ("var-time", "timing"),
            ("var-length", "length"),
        ]
        .into_iter()
        .take(if p.midi { 4 } else { 2 })
        .enumerate()
        {
            locks = locks.child(button(
                id,
                format!("{} {name}", if p.locks[i] { "unlock" } else { "lock" }),
                Action::Lock(i),
            ));
        }
        let mut options = row().child(button(
            "var-amount",
            format!("amount {}/4", p.amount),
            Action::Amount,
        ));
        if p.midi {
            options = options.child(button(
                "var-chance",
                format!("note chance {}%", p.chance),
                Action::Chance,
            ));
        }
        let detail = match p.proposal.as_ref().map(|p| &p.edit) {
            Some(ClipVariation::Midi(notes)) => {
                format!("{} active notes · project tuning", notes.len())
            }
            Some(ClipVariation::Audio { cents, millidb }) => {
                format!("{cents:+} cents · {:+.2} db", f64::from(*millidb) / 1000.)
            }
            None => "no variation yet".into(),
        };
        let mut actions = row()
            .child(button("var-play", "play / pause".into(), Action::Play))
            .child(button("var-roll", "roll".into(), Action::Roll));
        if p.proposal.is_some() {
            actions = actions.child(button(
                "var-compare",
                if p.original {
                    "hear variation"
                } else {
                    "hear original"
                }
                .into(),
                Action::Compare,
            ));
        }
        actions = actions.child(button("var-cancel", "cancel".into(), Action::Cancel));
        if held && !p.original && p.error.is_none() {
            actions = actions.child(button("var-apply", "apply".into(), Action::Apply));
        }
        let status = if p.original {
            "original"
        } else if p.error.is_some() && held {
            "previous variation retained"
        } else if p.proposal.is_some() && !held {
            "preview unavailable · roll again"
        } else {
            "space plays the arrangement · roll uses the settings above"
        };
        let mut card = div()
            .id("variation-card")
            .w(px(480.))
            .max_w_full()
            .p(px(14.))
            .flex()
            .flex_col()
            .gap_2()
            .bg(rgb(active.color(PaletteRole::Raised)))
            .border_1()
            .border_color(rgb(active.color(PaletteRole::Border)))
            .text_xs()
            .child(div().text_sm().child(theme::text("clip variations")))
            .child(theme::text(detail))
            .child(locks)
            .child(options)
            .child(theme::text(status));
        if let Some(message) = p.error {
            card = card.child(theme::text(message));
        }
        if !p.focus.is_focused(window) {
            p.focus.focus(window);
        }
        Some(
            div()
                .modal_mouse()
                .id("variations")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .bg(theme::modal_backdrop(active))
                .track_focus(&p.focus)
                .key_context("hex_variations")
                .on_key_down(cx.listener(move |v, e: &gpui::KeyDownEvent, w, cx| {
                    cx.stop_propagation();
                    if e.keystroke.modifiers.modified() || e.is_held {
                        return;
                    }
                    match e.keystroke.key.as_str() {
                        "escape" => v.vary(Action::Cancel, w, cx),
                        "enter" => v.vary(Action::Apply, w, cx),
                        "space" => v.vary(Action::Play, w, cx),
                        "r" => v.vary(Action::Roll, w, cx),
                        _ => {}
                    }
                }))
                .child(card.child(actions)),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
