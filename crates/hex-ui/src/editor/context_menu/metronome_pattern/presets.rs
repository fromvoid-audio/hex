//! The selector keeps a working copy while the user browses named rhythms.
use super::{EditorView, MetronomePattern};
use crate::theme;
use gpui::{App, AppContext, Context, Entity, SharedString};
use hex_preferences::metronome_patterns::{self, Pattern};
use hex_widgets::{Selector, SelectorChanged, SelectorConfig, TextInput};

pub(super) struct Presets {
    working: MetronomePattern,
    pub(super) selector: Option<Entity<Selector>>,
    pub(super) name: Option<Entity<TextInput>>,
    pub(super) error: Option<SharedString>,
    pub(super) busy: bool,
}

impl Presets {
    pub(super) fn new(working: MetronomePattern) -> Self {
        Self {
            working,
            selector: None,
            name: None,
            error: None,
            busy: false,
        }
    }

    pub(super) fn named_draft(&mut self, draft: MetronomePattern, cx: &App) -> Option<Pattern> {
        let name = self.name.as_ref()?.read(cx).text().trim();
        if name.is_empty() || name.eq_ignore_ascii_case("working pattern") {
            self.error = Some("enter a new pattern name".into());
            return None;
        }
        Some(Pattern {
            name: name.into(),
            bars: draft.bars(),
            steps: draft.steps(),
            low: draft.low,
            high: draft.high,
        })
    }

    pub(super) fn edited(&mut self, draft: MetronomePattern, cx: &mut Context<EditorView>) {
        self.working = draft;
        if let Some(selector) = &self.selector
            && let Err(error) = selector.update(cx, |s, cx| s.set_selected(0, cx))
        {
            self.error = Some(error.into());
        }
    }

    fn install(
        &mut self,
        patterns: Vec<Pattern>,
        draft: MetronomePattern,
        just_saved: Option<&str>,
        cx: &mut Context<EditorView>,
    ) -> Result<(), &'static str> {
        let grid = |p: &Pattern| MetronomePattern::new(p.bars, p.steps, p.low, p.high);
        let selected = patterns
            .iter()
            .position(|p| grid(p) == draft && just_saved.is_none_or(|name| p.name == name))
            .map_or(0, |index| index + 1);
        let choices = std::iter::once(SharedString::from("working pattern"))
            .chain(patterns.iter().map(|p| SharedString::from(p.name.clone())));
        let config = SelectorConfig::new(
            "metro-presets",
            choices,
            selected,
            theme::control_style(&*cx),
        )?
        .with_accessibility_name("metronome pattern");
        let selector = cx.new(|cx| {
            let mut s = Selector::from_config(cx, config);
            s.set_confirm_on_enter(true, cx);
            s.set_enabled(!patterns.is_empty(), cx);
            s
        });
        cx.subscribe(
            &selector,
            move |editor, source, event: &SelectorChanged, cx| {
                let Some(panel) = &mut editor.interaction.metronome_pattern.panel else {
                    return;
                };
                if panel.presets.selector.as_ref() != Some(&source) {
                    return;
                }
                panel.draft = match event.index {
                    0 => panel.presets.working,
                    index => {
                        let Some(pattern) = patterns.get(index - 1) else {
                            return;
                        };
                        grid(pattern)
                    }
                };
                panel.apply_failed = false;
                cx.notify();
            },
        )
        .detach();
        self.selector = Some(selector);
        self.name = None;
        Ok(())
    }
}

impl EditorView {
    /// Each open reads a fresh snapshot. A late read or write must never replace
    /// the next panel's selector, input or draft.
    pub(super) fn update_metronome_presets(
        &mut self,
        save: Option<Pattern>,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &mut self.interaction.metronome_pattern.panel else {
            return;
        };
        let Some(path) = self
            .settings
            .playback
            .path
            .as_ref()
            .map(|p| p.with_file_name("metronome-patterns.json"))
        else {
            panel.presets.error = Some("pattern storage unavailable".into());
            return;
        };
        if panel.presets.busy {
            return;
        }
        panel.presets.busy = true;
        panel.presets.error = None;
        let focus = panel.focus.clone();
        let name = save.as_ref().map(|p| p.name.clone());
        #[cfg(test)]
        let environment = std::sync::Arc::clone(&self.test_environment);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _environment = environment;
                    match save {
                        Some(pattern) => metronome_patterns::save_as(&path, pattern),
                        None => metronome_patterns::load(&path),
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let Some(panel) = view
                    .interaction
                    .metronome_pattern
                    .panel
                    .as_mut()
                    .filter(|panel| panel.focus == focus)
                else {
                    if name.is_some()
                        && let Err(error) = result
                    {
                        view.error = Some(format!("could not save pattern · {error}").into());
                        cx.notify();
                    }
                    return;
                };
                panel.presets.busy = false;
                panel.presets.error = match result {
                    Ok(patterns) => panel
                        .presets
                        .install(patterns, panel.draft, name.as_deref(), cx)
                        .err()
                        .map(Into::into),
                    Err(hex_preferences::PreferencesError::InvalidDocument(message)) => {
                        Some(message.into())
                    }
                    Err(error) => Some(error.to_string().into()),
                };
                cx.notify();
            });
        })
        .detach();
    }
}
