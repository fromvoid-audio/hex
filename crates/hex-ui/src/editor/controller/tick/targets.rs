//! Spectrum target visibility and processor audition target lifecycle.

use super::*;

fn owner_has_matching_device(
    state: &ViewState,
    focused_owner: Option<crate::editor::device_panel::DevicePanelOwner>,
    identity: hex_engine::PostNodeIdentity,
) -> bool {
    match (focused_owner, identity.owner) {
        (
            Some(crate::editor::device_panel::DevicePanelOwner::Main),
            hex_engine::ProcessorChainOwner::Main,
        ) => state.project.main_devices().iter().any(|device| {
            device.id().value() == identity.device_id
                && device.state().type_id() == identity.device_type
        }),
        (
            Some(crate::editor::device_panel::DevicePanelOwner::Track(track_id)),
            hex_engine::ProcessorChainOwner::Track(owner_id),
        ) if track_id.value() == owner_id => state.project.track(track_id).is_some_and(|track| {
            track.devices().iter().any(|device| {
                device.id().value() == identity.device_id
                    && device.state().type_id() == identity.device_type
            })
        }),
        (
            Some(crate::editor::device_panel::DevicePanelOwner::Return(return_id)),
            hex_engine::ProcessorChainOwner::Return(owner_id),
        ) if return_id.value() == owner_id => state
            .project
            .return_tracks()
            .iter()
            .find(|track| track.id() == return_id)
            .is_some_and(|track| {
                track.devices().iter().any(|device| {
                    device.id().value() == identity.device_id
                        && device.state().type_id() == identity.device_type
                })
            }),
        _ => false,
    }
}

impl EditorView {
    pub(in crate::editor) fn spectrum_target_is_visible_and_current(
        &self,
        target: hex_audio::spectrum_target::SpectrumTarget,
    ) -> bool {
        self.spectrum_identity_is_visible_and_current(target.identity, target.project_generation)
    }

    pub(in crate::editor) fn spectrum_identity_is_visible_and_current(
        &self,
        identity: hex_engine::PostNodeIdentity,
        generation: u64,
    ) -> bool {
        if !self.audio_detail.clip_view_open
            || !self.device_panel.active
            || self.project_generation != generation
            || !hex_audio::spectrum_target::supports_spectrum(identity.device_type)
        {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let focused_owner = crate::editor::device_panel::displayed_owner(self)
            .or_else(|| crate::editor::device_panel::selected_owner(self, state));
        owner_has_matching_device(state, focused_owner, identity)
            || crate::editor::device_panel::visible_pad_filter(self, identity)
    }

    pub(in crate::editor::controller) fn retire_stale_spectrum_target(&mut self) -> bool {
        crate::editor::device_panel::reconcile_eq_spectrum(self)
    }

    pub(in crate::editor::controller) fn processor_audition_target_is_visible_and_current(
        &self,
        target: hex_audio::processor_audition::ProcessorAuditionTarget,
    ) -> bool {
        if !self.audio_detail.clip_view_open
            || !self.device_panel.active
            || self.project_generation != target.project_generation
            || !matches!(
                target.identity.device_type.as_str(),
                Ok("hex.eq8" | "hex.eq")
            )
        {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let focused_owner = crate::editor::device_panel::selected_owner(self, state);
        owner_has_matching_device(state, focused_owner, target.identity)
    }

    pub(in crate::editor::controller) fn retire_stale_processor_audition_target(&mut self) -> bool {
        let target = self
            .audio
            .as_ref()
            .and_then(|audio| audio.control.audition_desired());
        if target
            .is_some_and(|target| !self.processor_audition_target_is_visible_and_current(target))
        {
            if let Some(audio) = self.audio.as_mut() {
                let _ = audio.control.audition_cancel();
            }
            crate::editor::device_panel::clear_eq8_audition_gesture_flags(self);
            return true;
        }
        false
    }
}
