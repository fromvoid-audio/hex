//! An explicit browser mode keeps ordinary insertion and clip replacement exclusive.
use super::*;
use hex_session::service::{ArrangementFileAudition, ArrangementSampleAudition};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    context: hex_engine::AudioSourceContext,
    clip: hex_project::ClipId,
    event: Option<u64>,
    expected_asset: hex_project::AssetId,
}

impl EditorView {
    pub(super) fn replacement_target(&self) -> Option<Target> {
        if !self.sample_section_available() {
            return None;
        }
        self.sample_target(self.browser.replacement.and_then(|target| target.event))
    }

    fn sample_section_available(&self) -> bool {
        matches!(
            self.browser.section,
            BrowserSection::ProjectSamples
                | BrowserSection::All
                | BrowserSection::Samples
                | BrowserSection::Place(_)
                | BrowserSection::Collection(_)
        ) && !self.browser_place_unavailable()
    }

    fn sample_target(&self, event: Option<u64>) -> Option<Target> {
        if self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
            || self.mode != EditorMode::Arrangement
            || self.selected_clip_count() != 1
        {
            return None;
        }
        let state = self.state.as_ref()?;
        let clip = state.project.clip(self.selected_clip?)?;
        if state.project.clip_alias(clip.id()).is_some()
            || match event {
                Some(id) => {
                    self.selected_sample_event() != Some(id)
                        || !clip.supports_event_sample_replacement()
                }
                None => clip.has_retained_audio_roots(),
            }
        {
            return None;
        }
        Some(Target {
            context: hex_engine::AudioSourceContext {
                project_generation: self.project_generation,
                editor_revision: state.revision,
            },
            clip: clip.id(),
            event,
            expected_asset: clip.asset(),
        })
    }

    pub(in crate::editor) fn event_replace_button(&self) -> Option<bool> {
        let target = self.sample_target(Some(self.selected_sample_event()?))?;
        Some(self.browser.replacement == Some(target))
    }

    pub(in crate::editor) fn toggle_event_replacement(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self
            .selected_sample_event()
            .and_then(|id| self.sample_target(Some(id)))
        else {
            return;
        };
        let active = self.browser.replacement == Some(target);
        self.cancel_replacement();
        if active {
            self.audio_detail.focus.focus(window);
        } else {
            self.cancel_browser_sample_playback();
            self.browser.open = true;
            if !self.sample_section_available() {
                self.select_browser_source(BrowserSection::Samples, cx);
            }
            self.browser.layout.reveal_all();
            self.browser.results_focus.focus(window);
            self.browser.replacement = Some(target);
        }
        cx.notify();
    }

    fn file_choice(&self, cx: &App) -> Option<ArrangementFileAudition> {
        let target = self.browser.replacement?;
        if self.browser.section == BrowserSection::ProjectSamples
            || Some(target) != self.replacement_target()
        {
            return None;
        }
        let path = self.browser_selected_sample(cx)?;
        Some(ArrangementFileAudition {
            context: target.context,
            clip: target.clip,
            event: target.event,
            expected_asset: target.expected_asset,
            path,
        })
    }

    fn replacement_choice(&self) -> Option<ArrangementSampleAudition> {
        let target = self.browser.replacement?;
        if self.browser.section != BrowserSection::ProjectSamples {
            return None;
        }
        let key = self.browser.project_sample_selection.as_ref()?;
        let BrowserItemKey::ProjectSample(_, _, asset) = key else {
            return None;
        };
        if Some(target) != self.replacement_target()
            || !self.project_sample_current(key)
            || (target.event.is_none() && *asset == target.expected_asset)
        {
            return None;
        }
        Some(ArrangementSampleAudition {
            context: target.context,
            clip: target.clip,
            event: target.event,
            expected_asset: target.expected_asset,
            asset: *asset,
        })
    }

    pub(super) fn toggle_replacement(&mut self, cx: &mut Context<Self>) {
        if !self.cancel_replacement()
            && let Some(target) = self.replacement_target()
        {
            self.cancel_browser_sample_playback();
            self.browser.replacement = Some(target);
            self.preview_replacement(cx);
        }
    }

    pub(super) fn preview_replacement(&mut self, cx: &App) {
        self.browser.replacement_file = None;
        if let Some(file) = self.file_choice(cx) {
            self.browser.replacement_file = Some(file.path.clone());
            self.service.audition_arrangement_file(file);
            return;
        }
        self.service
            .audition_arrangement_sample(self.replacement_choice());
    }

    pub(super) fn replacing_event(&self) -> bool {
        self.browser
            .replacement
            .is_some_and(|target| target.event.is_some())
    }

    pub(super) fn reset_replacement_choice(&mut self) {
        if self.replacing_event() {
            self.browser.replacement_file = None;
            self.service.audition_arrangement_sample(None);
        } else {
            self.cancel_replacement();
        }
    }

    pub(in crate::editor) fn cancel_replacement(&mut self) -> bool {
        if self.browser.replacement.take().is_none() {
            return false;
        }
        self.browser.replacement_file = None;
        self.service.audition_arrangement_sample(None);
        true
    }

    pub(in crate::editor) fn reconcile_replacement(&mut self, window: &Window, cx: &App) {
        let Some(target) = self.browser.replacement else {
            return;
        };
        let searching = target.event.is_some()
            && self
                .browser
                .search
                .read(cx)
                .focus_handle()
                .is_focused(window);
        if !self.browser.open
            || (!self.browser.results_focus.is_focused(window) && !searching)
            || Some(target) != self.replacement_target()
        {
            self.cancel_replacement();
        } else if self
            .browser
            .replacement_file
            .as_ref()
            .is_some_and(|path| self.browser_selected_sample(cx).as_ref() != Some(path))
        {
            self.reset_replacement_choice();
        }
    }

    pub(super) fn commit_replacement(&mut self, cx: &mut Context<Self>) {
        let request = if let Some(choice) = self.replacement_choice() {
            Request::Edit(choice.command())
        } else if let Some(file) = self.file_choice(cx)
            && Some(&file.path) == self.browser.replacement_file.as_ref()
        {
            file.request()
        } else {
            self.error = Some("select a different available sample".into());
            return;
        };
        if self.browser_insertion_hard_busy(cx)
            || self.worker_requests_pending != 0
            || self.persistence.audio_batch.is_some()
            || !self.browser.pending_insertions.is_empty()
        {
            self.error = Some("sample replacement refused · arrangement is busy".into());
            return;
        }
        self.browser.replacement = None;
        self.browser.replacement_file = None;
        self.service.finish_arrangement_sample_audition();
        if !self.enqueue(request) {
            self.service.audition_arrangement_sample(None);
        }
    }
}
