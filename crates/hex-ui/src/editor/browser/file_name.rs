//! A preset draft belongs to the destination listing. No file exists until
//! Enter dispatches the captured device owner through the session worker.
use super::*;
use hex_session::service::preset::Owner;
use std::path::Path;

pub(super) struct Draft {
    pub(super) input: gpui::Entity<TextInput>,
    directory: PathBuf,
    owner: Owner,
}

fn preset_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    let stem = name.strip_suffix(".hexpreset").unwrap_or(name).trim();
    (!stem.is_empty()
        && !stem.starts_with('.')
        && !stem.contains(['/', ':', '\\'])
        && !stem.chars().any(char::is_control)
        && stem.len() + ".hexpreset".len() <= 255)
        .then(|| format!("{stem}.hexpreset"))
}

impl EditorView {
    pub(in crate::editor) fn begin_preset_name(
        &mut self,
        owner: Owner,
        directory: &Path,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.checkpoint_browser_history(cx);
        self.browser.open = true;
        let Some(root) = self
            .browser
            .places
            .iter()
            .filter(|place| directory.starts_with(place))
            .max_by_key(|place| place.components().count())
            .cloned()
        else {
            self.error = Some("choose a folder in places before saving a preset".into());
            cx.notify();
            return;
        };
        self.browser.observed_query.clear();
        self.browser
            .search
            .update(cx, |input, cx| input.set_text("", cx));
        self.browser.samples.clear_active_tags();
        self.apply_browser_source(BrowserSection::Place(root), cx);
        if self.browser.directory != directory {
            self.request_browser_scan(directory.to_owned(), cx);
        }
        self.record_browser_location(cx);
        let input = cx.new(|cx| browser_input::file_name_input(name, cx));
        input.read(cx).focus_handle().focus(window);
        self.browser.file_name = Some(Draft {
            input,
            directory: directory.to_owned(),
            owner,
        });
        self.browser.tree.status = None;
        cx.notify();
    }

    pub(super) fn preset_name_row(&self, cx: &Context<Self>) -> Option<Div> {
        let draft = self.browser.file_name.as_ref()?;
        let input = draft.input.clone();
        let editing = input.entity_id();
        Some(
            result_row(theme::ActiveTheme::get(cx), false)
                .debug_selector(|| "browser-preset-draft".into())
                .child(
                    gpui::svg()
                        .path("icons/browser-place/preset.svg")
                        .size(px(14.))
                        .text_color(rgb(theme::color_in(cx, theme::PaletteRole::Muted))),
                )
                .child(div().flex_1().min_w_0().child(input))
                .child(theme::text(".hexpreset"))
                .on_key_down(
                    cx.listener(move |view, event: &gpui::KeyDownEvent, window, cx| {
                        let key = event.keystroke.key.as_str();
                        if event.keystroke.modifiers.modified()
                            || !matches!(key, "enter" | "escape")
                        {
                            return;
                        }
                        cx.stop_propagation();
                        let Some(draft) = &view.browser.file_name else {
                            return;
                        };
                        if draft.input.entity_id() != editing {
                            return;
                        }
                        if key == "enter" {
                            let Some(name) = preset_name(draft.input.read(cx).text()) else {
                                view.browser.tree.status =
                                    Some("enter a valid file name without path separators".into());
                                cx.notify();
                                return;
                            };
                            let path = draft.directory.join(name);
                            if view.browser.listing.as_ref().is_some_and(|listing| {
                                listing.entries.iter().any(|entry| entry.path == path)
                            }) {
                                view.browser.tree.status =
                                    Some("a file with that name already exists".into());
                                cx.notify();
                                return;
                            }
                            view.choose_device_preset(draft.owner, path, true, cx);
                        }
                        view.browser.tree.status = None;
                        view.browser.file_name = None;
                        view.browser.results_focus.focus(window);
                        cx.notify();
                    }),
                ),
        )
    }
}

#[test]
fn preset_names_stay_in_the_chosen_folder() {
    for name in [
        "",
        "  ",
        "../lead",
        ".hidden",
        "kit:lead",
        "kit\\lead",
        &"x".repeat(246),
    ] {
        assert_eq!(preset_name(name), None);
    }
    for name in ["Warm.pad", " Warm.pad.hexpreset "] {
        assert_eq!(preset_name(name).as_deref(), Some("Warm.pad.hexpreset"));
    }
}
