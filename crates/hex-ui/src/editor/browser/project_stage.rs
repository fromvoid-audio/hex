//! Project stages belong to the browser. No project is opened or rewritten.
use super::super::context_menu::EditorContextAction;
use super::*;
use crate::context_menu::{MenuItem, PopupMenu};
use gpui::{Pixels, Point};
use hex_preferences::ProjectStage;
use std::path::Path;

const STAGES: [(ProjectStage, &str, u32); 6] = [
    (ProjectStage::Idea, "idea", 0xf3cb67),
    (ProjectStage::Production, "production", 0x70b6ff),
    (ProjectStage::Mixing, "mixing", 0xbb9afa),
    (ProjectStage::Mastering, "mastering", 0xff9982),
    (ProjectStage::Complete, "complete", 0x72d7a3),
    (ProjectStage::Archived, "archived", 0xa2a8b2),
];

impl EditorView {
    pub(super) fn project_stage_badge(
        &self,
        path: &Path,
        index: usize,
        active_theme: theme::ActiveTheme,
    ) -> Option<Div> {
        let stage = self.browser.source_preferences.project_stage(path)?;
        let &(_, label, color) = STAGES.iter().find(|item| item.0 == stage)?;
        Some(
            div()
                .debug_selector(move || format!("browser-project-stage-{index}"))
                .flex_shrink_0()
                .px(px(4.0))
                .rounded(px(2.0))
                .text_size(px(10.0))
                .line_height(px(15.0))
                .bg(rgb(color))
                .text_color(rgb(theme::readable_text(
                    color,
                    active_theme.color(theme::PaletteRole::Background),
                )))
                .child(theme::text(label)),
        )
    }

    pub(in crate::editor) fn project_stages_available(&self) -> bool {
        self.browser.section == BrowserSection::Projects
            && !self.browser.preferences_loading
            && self.browser.preferences_writable
            && !self.browser.file_transfer_pending
            && !self.browser.loading
            && self.browser.error.is_none()
    }

    fn selected_project_folders<'a>(
        &'a self,
        files: &'a [LibraryEntry],
    ) -> impl Iterator<Item = &'a PathBuf> {
        // Projects has file rows only. Include the keyboard focus even when
        // there is no explicit range or command-click selection.
        let current = self.browser.selected_index;
        std::iter::once(current)
            .chain(
                self.browser
                    .selected_indices
                    .iter()
                    .copied()
                    .filter(move |&i| i != current),
            )
            .filter_map(|index| files.get(index))
            .filter(|entry| entry.kind == EntryKind::Directory)
            .map(|entry| &entry.path)
    }

    pub(super) fn open_project_stage_menu(
        &mut self,
        path: PathBuf,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let files = self.browser_visible_entries(cx);
        let paths: Arc<[PathBuf]> = self.selected_project_folders(&files).cloned().collect();
        let mut stages = paths
            .iter()
            .map(|path| self.browser.source_preferences.project_stage(path));
        let Some(first) = stages.next() else {
            return;
        };
        let common = stages.all(|stage| stage == first).then_some(first);
        let items: Vec<_> = STAGES
            .into_iter()
            .map(|(stage, label, color)| (Some(stage), label, Some(color)))
            .chain([(None, "clear stage", None)])
            .map(|(stage, label, swatch)| MenuItem {
                label,
                swatch,
                checked: common == Some(stage),
                action: EditorContextAction::ProjectStage(Arc::clone(&paths), stage),
            })
            .chain([crate::editor::context_menu::reveal_path_item(path)])
            .collect();
        let previous_focus = self
            .interaction
            .context_menu
            .take()
            .and_then(|menu| menu.previous_focus)
            .or_else(|| window.focused(cx));
        let focus = cx.focus_handle();
        focus.focus(window);
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            position,
            icon_grid: None,
            selected: items
                .iter()
                .position(|item| item.checked)
                .unwrap_or_default(),
            focus,
            previous_focus,
            items,
        });
        cx.notify();
    }

    pub(in crate::editor) fn assign_project_stage(
        &mut self,
        paths: &[PathBuf],
        stage: Option<ProjectStage>,
        cx: &mut Context<Self>,
    ) {
        if !self.project_stages_available()
            || !self
                .selected_project_folders(&self.browser_visible_entries(cx))
                .eq(paths)
        {
            self.status = "project unavailable · reopen the stage menu".into();
        } else {
            let mut places = self.browser.source_preferences.clone();
            for path in paths {
                if let Err(error) = places.set_project_stage(path, stage) {
                    self.error = Some(places_error("could not set project stage", &error).into());
                    cx.notify();
                    return;
                }
            }
            self.browser.source_preferences = places;
            self.queue_browser_places_save(cx);
        }
        cx.notify();
    }

    pub(super) fn relocate_project_stage(
        &mut self,
        source: &Path,
        destination: &Path,
        cx: &mut Context<Self>,
    ) {
        let places = &mut self.browser.source_preferences;
        let stage = places.project_stage(source);
        if stage.is_none() && places.project_stage(destination).is_none() {
            return;
        }
        let result = places
            .set_project_stage(destination, stage)
            .and_then(|()| places.set_project_stage(source, None));
        if let Err(error) = result {
            self.error = Some(places_error("could not move project stage", &error).into());
        } else {
            self.queue_browser_places_save(cx);
        }
    }
}
