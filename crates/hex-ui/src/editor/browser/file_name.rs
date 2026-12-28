//! Inline names belong to a specific destination or existing browser file.
//! Only Enter dispatches the captured operation to its worker.
use super::*;
use crate::editor::device_preset::PresetSave;
use std::path::Path;

pub(super) struct Draft {
    pub(super) input: gpui::Entity<TextInput>,
    target: Target,
    suffix: String,
}

enum Target {
    NewFolder {
        directory: PathBuf,
        generation: u64,
    },
    Preset {
        directory: PathBuf,
        source: PresetSave,
    },
    Rename {
        source: PathBuf,
        kind: EntryKind,
        generation: u64,
    },
}

fn file_name(raw: &str, suffix: &str) -> Option<String> {
    let name = raw.trim();
    let stem = name.strip_suffix(suffix).unwrap_or(name).trim();
    (!stem.is_empty()
        && !stem.starts_with('.')
        && !stem.contains(['/', ':', '\\'])
        && !stem.chars().any(char::is_control)
        && stem.len() + suffix.len() <= 255)
        .then(|| format!("{stem}{suffix}"))
}

impl EditorView {
    pub(in crate::editor) fn begin_preset_name(
        &mut self,
        source: PresetSave,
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
        self.browser.samples.clear_active_filters();
        self.apply_browser_source(BrowserSection::Place(root), cx);
        if self.browser.directory != directory {
            self.request_browser_scan(directory.to_owned(), cx);
        }
        self.record_browser_location(cx);
        self.start_file_name(
            name,
            if matches!(source, PresetSave::Chain { .. }) {
                ".hexchain"
            } else {
                ".hexpreset"
            },
            Target::Preset {
                directory: directory.to_owned(),
                source,
            },
            window,
            cx,
        );
    }

    pub(super) fn begin_new_folder(
        &mut self,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.folder_edit_busy() {
            return;
        }
        self.start_file_name(
            "new folder",
            "",
            Target::NewFolder {
                directory,
                generation: self.browser.scan_generation(),
            },
            window,
            cx,
        );
    }

    pub(super) fn begin_file_rename(
        &mut self,
        entry: &LibraryEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if (entry.kind == EntryKind::Directory && !self.can_edit_folder(&entry.path))
            || self.folder_edit_busy()
        {
            return;
        }
        let Some(name) = entry.path.file_name().and_then(|name| name.to_str()) else {
            self.browser.tree.status = Some("this file name cannot be edited as text".into());
            cx.notify();
            return;
        };
        let stem = if entry.kind == EntryKind::Directory {
            name
        } else if let Some(stem) = name
            .strip_suffix(".hex-device-preset.json")
            .or_else(|| name.rsplit_once('.').map(|(stem, _)| stem))
        {
            stem
        } else {
            return;
        };
        let suffix = &name[stem.len()..];
        self.start_file_name(
            stem,
            suffix,
            Target::Rename {
                source: entry.path.clone(),
                kind: entry.kind,
                generation: self.browser.scan_generation(),
            },
            window,
            cx,
        );
    }

    fn start_file_name(
        &mut self,
        name: &str,
        suffix: &str,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| browser_input::file_name_input(name, cx));
        input.read(cx).focus_handle().focus(window);
        self.browser.file_name = Some(Draft {
            input,
            target,
            suffix: suffix.to_owned(),
        });
        self.browser.tree.status = None;
        cx.notify();
    }

    pub(super) fn new_entry_row(&self, cx: &Context<Self>) -> Option<Div> {
        let draft = self.browser.file_name.as_ref()?;
        (!matches!(draft.target, Target::Rename { .. })).then(|| self.file_name_row(draft, cx))
    }

    pub(super) fn rename_row(&self, path: &Path, cx: &Context<Self>) -> Option<Div> {
        let draft = self.browser.file_name.as_ref()?;
        matches!(&draft.target, Target::Rename { source, .. } if source == path)
            .then(|| self.file_name_row(draft, cx))
    }

    fn file_name_row(&self, draft: &Draft, cx: &Context<Self>) -> Div {
        let preset = matches!(draft.target, Target::Preset { .. });
        let folder = matches!(draft.target, Target::NewFolder { .. });
        let input = draft.input.clone();
        let editing = input.entity_id();
        let theme = theme::ActiveTheme::get(cx);
        let icon = match &draft.target {
            Target::NewFolder { directory, .. } => file_icon(EntryKind::Directory, directory),
            Target::Preset {
                source: PresetSave::Chain { .. },
                ..
            } => "icons/browser-place/chain.svg",
            Target::Preset { .. } => "icons/browser-place/preset.svg",
            Target::Rename { source, kind, .. } => file_icon(*kind, source),
        };
        result_row(theme, false)
            .debug_selector(move || {
                if preset {
                    "browser-preset-draft".into()
                } else if folder {
                    "browser-folder-draft".into()
                } else {
                    "browser-file-rename".into()
                }
            })
            .child(result_icon(theme, false, icon))
            .child(div().flex_1().min_w_0().child(input))
            .child(theme::text(&draft.suffix))
            .on_key_down(
                cx.listener(move |view, event: &gpui::KeyDownEvent, window, cx| {
                    let key = event.keystroke.key.as_str();
                    if event.keystroke.modifiers.modified() || !matches!(key, "enter" | "escape") {
                        return;
                    }
                    cx.stop_propagation();
                    let Some(draft) = view
                        .browser
                        .file_name
                        .take_if(|draft| draft.input.entity_id() == editing)
                    else {
                        return;
                    };
                    view.browser.tree.status = None;
                    if key == "enter"
                        && let Err(reason) = view.submit_file_name(&draft, cx)
                    {
                        view.browser.tree.status = Some(reason.into());
                        view.browser.file_name = Some(draft);
                        cx.notify();
                        return;
                    }
                    view.browser.results_focus.focus(window);
                    cx.notify();
                }),
            )
    }

    fn submit_file_name(
        &mut self,
        draft: &Draft,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let raw = draft.input.read(cx).text();
        if let Target::Rename { source, .. } = &draft.target
            && source
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(&draft.suffix))
                == Some(raw)
        {
            return Ok(());
        }
        let name = file_name(raw, &draft.suffix)
            .ok_or("enter a valid file name without path separators")?;
        let path = match &draft.target {
            Target::Preset { directory, .. } | Target::NewFolder { directory, .. } => {
                directory.join(name)
            }
            Target::Rename { source, .. } => source.with_file_name(name),
        };
        if self
            .browser
            .listing
            .as_ref()
            .is_some_and(|listing| listing.entries.iter().any(|entry| entry.path == path))
        {
            return Err("a file with that name already exists");
        }
        match &draft.target {
            Target::NewFolder {
                directory,
                generation,
            } => {
                if !self.entry_target_current(directory, *generation, EntryAction::New, cx) {
                    return Err("folder changed · choose it again");
                }
                self.change_browser_entry(
                    directory.clone(),
                    folders::EntryChange::Create(path),
                    cx,
                );
            }
            Target::Preset {
                source: PresetSave::Unit(owner),
                ..
            } => self.choose_device_preset(*owner, path, true, cx),
            Target::Preset {
                source:
                    PresetSave::Chain {
                        owner,
                        track,
                        selected,
                    },
                ..
            } => {
                if owner.project_generation != self.project_generation
                    || self
                        .state
                        .as_ref()
                        .is_none_or(|s| s.revision != owner.revision)
                    || self
                        .device_panel
                        .chain_selection()
                        .as_ref()
                        .is_none_or(|(t, ids)| t != track || ids != selected)
                {
                    return Err("device selection changed · reopen the preset menu");
                }
                if !crate::editor::device_panel::finalize_controls(self, cx)
                    || !self.enqueue_device_barrier(
                        hex_session::service::Request::SaveChainPreset {
                            project_generation: owner.project_generation,
                            revision: owner.revision,
                            track: *track,
                            selected: selected.clone(),
                            path,
                        },
                    )
                {
                    return Err("could not save the selected devices");
                }
                self.device_panel.refresh_presets_after_save = true;
                self.status = "saving device chain".into();
                self.error = None;
            }

            Target::Rename {
                source,
                kind,
                generation,
            } => {
                if self.folder_edit_busy() {
                    return Err("wait for the current file operation to finish");
                }
                if (*kind == EntryKind::Directory && !self.can_edit_folder(source))
                    || *generation != self.browser.scan_generation()
                    || !self
                        .browser_visible_entries(cx)
                        .iter()
                        .any(|entry| &entry.path == source && entry.kind == *kind)
                {
                    self.browser.tree.status = Some("file list changed · reselect the file".into());
                    return Ok(());
                }
                self.transfer_browser_entry(source, path, *kind == EntryKind::Directory, cx);
            }
        }
        Ok(())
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
        assert_eq!(file_name(name, ".hexpreset"), None);
    }
    for name in ["Warm.pad", " Warm.pad.hexpreset "] {
        assert_eq!(
            file_name(name, ".hexpreset").as_deref(),
            Some("Warm.pad.hexpreset")
        );
    }
}
