//! Nonhosting desktop boundary on targets without the macOS arm64 VST3 host.
//!
//! No source, worker, endpoint, capture or restoration is admitted here. Built-in
//! graphs keep the ordinary compiler. Foreign-effect graphs and native operations
//! refuse explicitly; saving leaves canonical opaque state in its existing owner.
use super::*;
use hex_audio::prepared::{PublicationControl, PublicationPolicy};
use hex_engine::PreparedRevision;
use hex_session::service::{
    PluginEffectControl, PluginEffectPreparation, PluginEffectPreparationState, PluginStateCapture,
    PluginStateCaptureInput, RequestCancellation, ResidentEffectPreparation,
};

const UNAVAILABLE: &str = "vst3 hosting requires macos arm64";

pub(crate) type DegradedChange = (u64, u64, Vec<(u64, String)>);

#[derive(Default)]
pub(crate) struct Plugins {
    // No native pool can be acquired on this target.
    pub(super) pool_held: bool,
}
impl Plugins {
    pub fn set_diagnostics(&mut self, _: Option<hex_diagnostics::DiagnosticsHandle>) {}
    pub fn initialize(&mut self) {}
    pub fn wants_profile(&self) -> bool {
        false
    }
    pub fn control_held(&self) -> bool {
        false
    }
    pub fn refuse_profile(&mut self, _: String) {}
    pub fn fresh_output(&mut self) {}
    pub fn output_closed(&mut self) {}
    pub fn configure(
        &mut self,
        _: &mut PublicationControl,
        _: crate::audio_policy::PluginPolicy,
    ) -> Result<(), String> {
        Ok(())
    }
    pub fn idle(&self) -> bool {
        true
    }
    pub(super) fn can_retain_output_for_document(
        &self,
        _: &PublicationControl,
        _: u64,
        incoming: ResidentEffectPreparation<'_>,
    ) -> bool {
        !incoming.requires_plugin_profile()
    }
    pub(super) fn retire_document_sources(&mut self, _generation: u64) {}
    pub fn ready(&self) -> bool {
        true
    }
    pub fn take_degraded_change(&mut self) -> Option<DegradedChange> {
        None
    }
    pub(super) fn matches_capture_source(
        &self,
        _: AudioSourceContext,
        _: hex_session::service::automation_draft::Vst3CaptureTarget,
    ) -> bool {
        false
    }
    pub(super) fn matches_capture_binding<B>(&self, _: AudioSourceContext, _: u64, _: B) -> bool {
        false
    }
    pub fn prepare(
        &mut self,
        _: &mut WorkerPreparedOutput,
        _: PluginEffectPreparation<'_>,
        _: Option<&CanonicalAudioSourceSnapshot>,
    ) -> Result<PluginEffectPreparationState, String> {
        Err(UNAVAILABLE.into())
    }
    pub fn finish(&mut self, _: &Arc<PluginEffectControl>, _: bool) {}
    pub fn poll(&mut self, _: &mut WorkerPreparedOutput, _: Option<&CanonicalAudioSourceSnapshot>) {
    }
    pub fn poll_parameter_edits(
        &mut self,
        _: &mut WorkerPreparedOutput,
        _: AudioSourceContext,
        _: bool,
    ) -> Option<hex_audio::prepared::AppliedAudioSource> {
        None
    }
    pub fn take_parameter_touch(&mut self) -> Option<EditorAudioEvent> {
        None
    }
    pub fn preparing_edit(&self, _: AudioSourceContext) -> bool {
        false
    }
    pub fn finish_edit(&mut self, _: AudioSourceContext, _: bool) {}
    pub fn prepare_restore(
        &mut self,
        _: &mut WorkerPreparedOutput,
        _: AudioSourceContext,
    ) -> Result<Option<bool>, String> {
        Ok(None)
    }
    pub fn restore_ready(&self) -> bool {
        false
    }
    pub fn cancel_restore(&mut self, _: Option<&mut PublicationControl>) {}
    pub fn cancel_restore_for_document_replacement(&mut self, _: Option<&mut PublicationControl>) {}
    pub fn restore_policy(
        &self,
        _: AudioSourceContext,
    ) -> Result<Option<PublicationPolicy>, String> {
        Ok(None)
    }
    pub fn restore_submitted(&mut self, _: u64) {}
    pub fn poll_restore(&mut self, _: &mut PublicationControl, _: Option<AudioSourceContext>) {}
    pub fn request_reopen(&mut self, _: &CanonicalAudioSourceSnapshot) {}
    pub fn reopen_ready(&self) -> Option<AudioSourceContext> {
        None
    }
    pub fn hold_reopen(&self, _: AudioSourceContext) -> bool {
        false
    }
    pub fn check_reopen_publication(
        &self,
        _: AudioSourceContext,
        restoring: bool,
    ) -> Result<(), String> {
        if restoring {
            Err(UNAVAILABLE.into())
        } else {
            Ok(())
        }
    }
    pub fn finish_reopen(&mut self, _: AudioSourceContext, _: bool) -> bool {
        false
    }
    pub fn poll_reopen(
        &mut self,
        _: &mut WorkerPreparedOutput,
        _: Option<&CanonicalAudioSourceSnapshot>,
    ) {
    }
    pub fn can_reuse_for_incremental(
        &mut self,
        _: Option<&mut WorkerPreparedOutput>,
        _: ResidentEffectPreparation<'_>,
        _: Option<&CanonicalAudioSourceSnapshot>,
        _: Option<hex_audio::prepared::NativeProcessorIdentity>,
        _: &PreparedRevision,
    ) -> Result<bool, String> {
        Ok(false)
    }

    pub fn compile(
        &mut self,
        _: Option<&mut WorkerPreparedOutput>,
        input: ResidentEffectPreparation<'_>,
        _: Option<&CanonicalAudioSourceSnapshot>,
        _: Option<&RequestCancellation>,
        _: Option<hex_audio::prepared::NativeProcessorIdentity>,
        _: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        ) -> Result<PreparedRevision, hex_engine::Invalid>,
    ) -> Result<Option<PreparedRevision>, String> {
        // No native work is admitted here. Document replacement advances
        // intent when queued, so its prior-intent token must not be reused to
        // cancel ordinary compilation. Session owns those admission checks.
        input.visit_plugin_devices(|_, _, _| Err(UNAVAILABLE.into()))?;
        Ok(None)
    }
}

impl NativeAudioSink {
    pub(in crate::native_audio) fn capture_current_plugin_states(
        &mut self,
        _: PluginStateCaptureInput<'_>,
    ) -> Result<Vec<PluginStateCapture>, String> {
        // No hosted source exists. Session's empty-capture contract retains the
        // complete canonical opaque payload; this never claims a fresh capture.
        Ok(Vec::new())
    }
    pub(in crate::native_audio) fn finish_current_plugin_state_save(
        &mut self,
        _: AudioSourceContext,
        _: bool,
    ) {
    }
}
