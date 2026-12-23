//! An explicit browser mode keeps ordinary insertion and sample replacement exclusive.
use super::*;
use crate::editor::device_panel;
use hex_session::service::{
    ArrangementFileAudition, ArrangementSampleAudition, SamplerFileAudition, SamplerParameterOwner,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    Clip(ClipTarget),
    Sampler {
        context: hex_engine::AudioSourceContext,
        owner: SamplerParameterOwner,
        device: hex_project::DeviceId,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ClipTarget {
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
        match self.browser.replacement {
            Some(Target::Sampler { owner, device, .. }) => self.sampler_swap_target(owner, device),
            Some(Target::Clip(clip)) => self.sample_target(clip.event),
            None => self.sample_target(None),
        }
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
        Some(Target::Clip(ClipTarget {
            context: hex_engine::AudioSourceContext {
                project_generation: self.project_generation,
                editor_revision: state.revision,
            },
            clip: clip.id(),
            event,
            expected_asset: clip.asset(),
        }))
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
        self.toggle_target(target, window, cx);
    }

    fn sampler_swap_target(
        &self,
        owner: SamplerParameterOwner,
        device: hex_project::DeviceId,
    ) -> Option<Target> {
        let state = self.state.as_ref()?;
        let current = match owner {
            SamplerParameterOwner::Track(track)
                if self.selected_track == Some(track)
                    && self.device_panel.owner
                        == Some(device_panel::DevicePanelOwner::Track(track)) =>
            {
                state.project.track(track)?.instrument()?
            }
            SamplerParameterOwner::Source(source)
                if device_panel::source_owner_current(self, source) =>
            {
                state.project.native_source(source)?.instrument()
            }
            _ => return None,
        };
        (self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && current.id() == device
            && !current.bypassed()
            && hex_devices::device_previews::is_sampler(current.state().type_id())
            && self.sampler_source_target_current(current))
        .then_some(Target::Sampler {
            context: hex_engine::AudioSourceContext {
                project_generation: self.project_generation,
                editor_revision: state.revision,
            },
            owner,
            device,
        })
    }

    pub(in crate::editor) fn sampler_replace_button(
        &self,
        owner: SamplerParameterOwner,
        device: hex_project::DeviceId,
    ) -> Option<bool> {
        Some(self.browser.replacement == Some(self.sampler_swap_target(owner, device)?))
    }

    pub(in crate::editor) fn toggle_sampler_replacement(
        &mut self,
        owner: SamplerParameterOwner,
        device: hex_project::DeviceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(target) = self.sampler_swap_target(owner, device) {
            self.toggle_target(target, window, cx);
        }
    }

    fn toggle_target(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.browser.replacement == Some(target);
        self.cancel_replacement();
        if active {
            match target {
                Target::Clip(_) => self.audio_detail.focus.focus(window),
                Target::Sampler { .. } => self.focus.focus(window),
            }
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
        let Target::Clip(target) = self.browser.replacement? else {
            return None;
        };
        if self.browser.section == BrowserSection::ProjectSamples
            || Some(Target::Clip(target)) != self.replacement_target()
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
        let Target::Clip(target) = self.browser.replacement? else {
            return None;
        };
        if self.browser.section != BrowserSection::ProjectSamples {
            return None;
        }
        let key = self.browser.project_sample_selection.as_ref()?;
        let BrowserItemKey::ProjectSample(_, _, asset) = key else {
            return None;
        };
        if Some(Target::Clip(target)) != self.replacement_target()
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

    fn sampler_choice(&self, cx: &App) -> Option<SamplerFileAudition> {
        let target @ Target::Sampler {
            context,
            owner,
            device,
        } = self.browser.replacement?
        else {
            return None;
        };
        if self.replacement_target() != Some(target) {
            return None;
        }
        let path = if self.browser.section == BrowserSection::ProjectSamples {
            let key = self.browser.project_sample_selection.as_ref()?;
            let BrowserItemKey::ProjectSample(_, _, asset) = key else {
                return None;
            };
            if !self.project_sample_current(key) {
                return None;
            }
            self.state
                .as_ref()?
                .project
                .asset(*asset)?
                .path()
                .to_owned()
        } else {
            self.browser_selected_sample(cx)?
        };
        let owner = match owner {
            SamplerParameterOwner::Track(id) => hex_project::InstrumentAssetOwner::Track(id),
            SamplerParameterOwner::Source(id) => hex_project::InstrumentAssetOwner::Source(id),
        };
        Some(SamplerFileAudition {
            context,
            owner,
            device,
            path,
        })
    }

    pub(super) fn preview_replacement(&mut self, cx: &App) {
        self.browser.replacement_file = None;
        if let Some(file) = self.sampler_choice(cx) {
            self.browser.replacement_file = Some(file.path.clone());
            self.service.audition_sampler_file(file);
            return;
        }
        if let Some(file) = self.file_choice(cx) {
            self.browser.replacement_file = Some(file.path.clone());
            self.service.audition_arrangement_file(file);
            return;
        }
        self.service
            .audition_arrangement_sample(self.replacement_choice());
    }

    pub(super) fn replacing_sampler(&self) -> bool {
        matches!(self.browser.replacement, Some(Target::Sampler { .. }))
    }

    pub(super) fn replacing_from_panel(&self) -> bool {
        matches!(
            self.browser.replacement,
            Some(Target::Sampler { .. } | Target::Clip(ClipTarget { event: Some(_), .. }))
        )
    }

    pub(super) fn reset_replacement_choice(&mut self) {
        if self.replacing_from_panel() {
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
        let searching = self.replacing_from_panel()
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
        } else if self.browser.replacement_file.as_ref().is_some_and(|path| {
            if self.replacing_sampler() {
                self.sampler_choice(cx).as_ref().map(|file| &file.path) != Some(path)
            } else {
                self.browser_selected_sample(cx).as_ref() != Some(path)
            }
        }) {
            self.reset_replacement_choice();
        }
    }

    pub(super) fn commit_replacement(&mut self, cx: &mut Context<Self>) {
        if let Some(file) = self.sampler_choice(cx)
            && self.browser.replacement_file.as_ref() == Some(&file.path)
        {
            let target = match self.first_sampler_target(file.path) {
                Ok(target)
                    if target.owner == file.owner && self.first_sampler_target_current(&target) =>
                {
                    target
                }
                _ => {
                    self.error = Some("sampler target changed or is busy".into());
                    return;
                }
            };
            self.browser.replacement = None;
            self.browser.replacement_file = None;
            self.service.finish_arrangement_sample_audition();
            self.submit_sampler_replacement(target);
            if self.sampler_replacement_pending_id().is_none() {
                self.service.audition_arrangement_sample(None);
            }
            return;
        }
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
