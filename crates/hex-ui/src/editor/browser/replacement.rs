//! An explicit browser mode keeps ordinary insertion and clip replacement exclusive.
use super::*;
use hex_session::service::ArrangementSampleAudition;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    context: hex_engine::AudioSourceContext,
    clip: hex_project::ClipId,
    expected_asset: hex_project::AssetId,
}

impl EditorView {
    pub(super) fn replacement_target(&self) -> Option<Target> {
        if self.browser.section != BrowserSection::ProjectSamples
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

    fn replacement_choice(&self) -> Option<ArrangementSampleAudition> {
        let target = self.browser.replacement?;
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

    pub(super) fn toggle_replacement(&mut self, _cx: &mut Context<Self>) {
        if !self.cancel_replacement()
            && let Some(target) = self.replacement_target()
        {
            self.cancel_browser_sample_playback();
            self.browser.replacement = Some(target);
            self.preview_replacement();
        }
    }

    pub(super) fn preview_replacement(&mut self) {
        self.service
            .audition_arrangement_sample(self.replacement_choice());
    }

    pub(super) fn cancel_replacement(&mut self) -> bool {
        if self.browser.replacement.take().is_none() {
            return false;
        }
        self.service.audition_arrangement_sample(None);
        true
    }

    pub(in crate::editor) fn reconcile_replacement(&mut self, window: &Window) {
        if self.browser.replacement.is_some()
            && (!self.browser.open
                || !self.browser.results_focus.is_focused(window)
                || self.browser.replacement != self.replacement_target())
        {
            self.cancel_replacement();
        }
    }

    pub(super) fn commit_replacement(&mut self, cx: &mut Context<Self>) {
        let Some(choice) = self.replacement_choice() else {
            self.error = Some("select a different available project sample".into());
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
        self.service.finish_arrangement_sample_audition();
        if !self.enqueue(Request::Edit(choice.command())) {
            self.service.audition_arrangement_sample(None);
        }
    }
}
