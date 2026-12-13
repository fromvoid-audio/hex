//! An explicit browser mode keeps ordinary insertion and clip replacement exclusive.
use super::*;
use hex_session::service::{ArrangementFileAudition, ArrangementSampleAudition};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    context: hex_engine::AudioSourceContext,
    clip: hex_project::ClipId,
    expected_asset: hex_project::AssetId,
}

impl EditorView {
    pub(super) fn replacement_target(&self) -> Option<Target> {
        if !matches!(
            self.browser.section,
            BrowserSection::ProjectSamples
                | BrowserSection::All
                | BrowserSection::Samples
                | BrowserSection::Place(_)
                | BrowserSection::Collection(_)
        ) || self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
            || self.browser_place_unavailable()
            || self.mode != EditorMode::Arrangement
            || self.selected_clip_count() != 1
        {
            return None;
        }
        let state = self.state.as_ref()?;
        let clip = state.project.clip(self.selected_clip?)?;
        if clip.has_retained_audio_roots() || state.project.clip_alias(clip.id()).is_some() {
            return None;
        }
        Some(Target {
            context: hex_engine::AudioSourceContext {
                project_generation: self.project_generation,
                editor_revision: state.revision,
            },
            clip: clip.id(),
            expected_asset: clip.asset(),
        })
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
            || *asset == target.expected_asset
        {
            return None;
        }
        Some(ArrangementSampleAudition {
            context: target.context,
            clip: target.clip,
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

    pub(in crate::editor) fn cancel_replacement(&mut self) -> bool {
        if self.browser.replacement.take().is_none() {
            return false;
        }
        self.browser.replacement_file = None;
        self.service.audition_arrangement_sample(None);
        true
    }

    pub(in crate::editor) fn reconcile_replacement(&mut self, window: &Window, cx: &App) {
        if self.browser.replacement.is_some()
            && (!self.browser.open
                || !self.browser.results_focus.is_focused(window)
                || self.browser.replacement != self.replacement_target()
                || self
                    .browser
                    .replacement_file
                    .as_ref()
                    .is_some_and(|path| self.browser_selected_sample(cx).as_ref() != Some(path)))
        {
            self.cancel_replacement();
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
