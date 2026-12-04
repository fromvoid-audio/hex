//! Borrowed compiler context (`AudioCandidateEffects`) for semantic, registered,
//! and closed-custody audio candidate preparation and storage quoting.

use super::super::*;
use super::{AudioCandidateEffects, AudioCandidatePreparation};
use hex_project::{AssetId, Project};
use std::{collections::BTreeMap, sync::Arc};

impl<'a, 'definitions> AudioCandidateEffects<'a, 'definitions> {
    pub fn new(registry: &'a hex_lattice::NativeDeviceRegistry<'definitions>) -> Self {
        Self { registry }
    }

    /// Compile the editor's semantic revision with the same original effect facts.
    /// The result owns no native processor or verified page endpoint.
    pub fn prepare_semantic_revision(
        &self,
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        table: Arc<crate::SineTable>,
        previous: Option<&crate::PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
    ) -> Result<crate::PreparedRevision, crate::Invalid> {
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| crate::Invalid("invalid built-in native instrument registry"))?;
        crate::PreparedRevision::prepare_with_registries_and_transforms(
            project,
            media,
            table,
            previous,
            self.registry,
            &instruments,
            transforms,
        )
    }

    /// Compile the same editor revision using verified original/pitch metadata.
    #[allow(clippy::too_many_arguments)] // Existing semantic source compiler inputs.
    pub fn prepare_semantic_streamed_revision(
        &self,
        project: &Project,
        sources: &BTreeMap<AssetId, crate::compile::PreparedAudioSource>,
        pitched: &BTreeMap<crate::StreamSourceKey, Arc<crate::StreamedSourceMetadata>>,
        generation: u64,
        table: Arc<crate::SineTable>,
        previous: Option<&crate::PreparedSessionInventory>,
    ) -> Result<crate::PreparedRevision, crate::Invalid> {
        crate::PreparedRevision::prepare_with_prepared_pitch_sources_and_effects(
            project,
            sources,
            pitched,
            generation,
            table,
            previous,
            None,
            self.registry,
        )
    }

    /// Compile the same editor revision using verified original/pitch metadata
    /// and a caller-owned transform cache/window scope.
    #[allow(clippy::too_many_arguments)] // Existing semantic source compiler inputs.
    pub fn prepare_semantic_streamed_revision_with_audio_transforms(
        &self,
        project: &Project,
        sources: &BTreeMap<AssetId, crate::compile::PreparedAudioSource>,
        pitched: &BTreeMap<crate::StreamSourceKey, Arc<crate::StreamedSourceMetadata>>,
        generation: u64,
        table: Arc<crate::SineTable>,
        previous: Option<&crate::PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
    ) -> Result<crate::PreparedRevision, crate::Invalid> {
        crate::PreparedRevision::prepare_with_prepared_pitch_sources_and_effects(
            project,
            sources,
            pitched,
            generation,
            table,
            previous,
            Some(transforms),
            self.registry,
        )
    }

    /// Compose host definitions with the builtins for one synchronous control
    /// borrow. Neither the registry nor a native owner escapes this callback.
    pub fn with_host_definitions<T>(
        additional: &[&dyn hex_lattice::NativeDeviceDefinition],
        prepare: impl FnOnce(&AudioCandidateEffects<'_, '_>) -> Result<T, crate::Invalid>,
    ) -> Result<T, crate::Invalid> {
        let builtins = hex_devices::native_registry()
            .map_err(|_| crate::Invalid("invalid built-in native device registry"))?;
        let count = builtins
            .definitions()
            .len()
            .checked_add(additional.len())
            .filter(|count| *count <= hex_lattice_contract::MAX_NATIVE_DEVICE_TYPES)
            .ok_or(crate::Invalid("host effect registry capacity exceeded"))?;
        let mut definitions = Vec::new();
        definitions
            .try_reserve_exact(count)
            .map_err(|_| crate::Invalid("effect registry allocation refused"))?;
        definitions.extend_from_slice(builtins.definitions());
        definitions.extend_from_slice(additional);
        let registry = hex_lattice::NativeDeviceRegistry::new(&definitions)
            .map_err(|_| crate::Invalid("invalid host effect registry"))?;
        prepare(&AudioCandidateEffects::new(&registry))
    }

    /// Compile resident clips with the original registered instrument resource
    /// set. This borrows facts only; native custody remains in the audio owner.
    #[allow(clippy::too_many_arguments)] // Existing complete registered preparation inputs.
    pub fn prepare_registered_revision(
        &self,
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        table: Arc<crate::SineTable>,
        previous: Option<&crate::PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        native_input: Option<crate::NativeParameterInputTarget>,
    ) -> Result<crate::PreparedRevision, crate::Invalid> {
        self.prepare_registered_revision_with_external_inputs(
            project,
            media,
            table,
            previous,
            transforms,
            resources,
            scan_frames,
            cancel,
            native_input,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_registered_revision_with_external_inputs(
        &self,
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        table: Arc<crate::SineTable>,
        previous: Option<&crate::PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        native_input: Option<crate::NativeParameterInputTarget>,
        external_inputs: &[crate::NativeParameterInputTarget],
    ) -> Result<crate::PreparedRevision, crate::Invalid> {
        crate::PreparedRevision::prepare_with_device_resources_and_effect_registry_and_inputs(
            project,
            media,
            table,
            previous,
            transforms,
            resources,
            scan_frames,
            cancel,
            self.registry,
            native_input,
            external_inputs,
        )
    }

    /// Same ordinary resource preparation with verified file-source metadata.
    /// The host still supplies actual pages and native endpoints at publication.
    #[allow(clippy::too_many_arguments)] // Existing mixed-file/resource inputs.
    pub fn prepare_registered_source_revision(
        &self,
        project: &Project,
        sources: &BTreeMap<AssetId, crate::compile::PreparedAudioSource>,
        generation: u64,
        table: Arc<crate::SineTable>,
        previous: Option<&crate::PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        native_input: Option<crate::NativeParameterInputTarget>,
    ) -> Result<crate::PreparedRevision, crate::Invalid> {
        self.prepare_registered_source_revision_with_external_inputs(
            project,
            sources,
            generation,
            table,
            previous,
            transforms,
            resources,
            scan_frames,
            cancel,
            native_input,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_registered_source_revision_with_external_inputs(
        &self,
        project: &Project,
        sources: &BTreeMap<AssetId, crate::compile::PreparedAudioSource>,
        generation: u64,
        table: Arc<crate::SineTable>,
        previous: Option<&crate::PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        native_input: Option<crate::NativeParameterInputTarget>,
        external_inputs: &[crate::NativeParameterInputTarget],
    ) -> Result<crate::PreparedRevision, crate::Invalid> {
        crate::PreparedRevision::prepare_with_prepared_audio_sources_device_resources_and_effect_registry_and_inputs(
            project, sources, generation, table, previous, transforms, resources,
            scan_frames, cancel, self.registry, native_input, external_inputs,
        )
    }

    /// Same resource/effect preparation with exact separately verified pitch
    /// metadata. Page and native source custody remain with the host.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_registered_pitch_source_revision(
        &self,
        project: &Project,
        sources: &BTreeMap<AssetId, crate::compile::PreparedAudioSource>,
        pitched: &BTreeMap<crate::StreamSourceKey, Arc<crate::StreamedSourceMetadata>>,
        generation: u64,
        table: Arc<crate::SineTable>,
        previous: Option<&crate::PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        native_input: Option<crate::NativeParameterInputTarget>,
    ) -> Result<crate::PreparedRevision, crate::Invalid> {
        self.prepare_registered_pitch_source_revision_with_external_inputs(
            project,
            sources,
            pitched,
            generation,
            table,
            previous,
            transforms,
            resources,
            scan_frames,
            cancel,
            native_input,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_registered_pitch_source_revision_with_external_inputs(
        &self,
        project: &Project,
        sources: &BTreeMap<AssetId, crate::compile::PreparedAudioSource>,
        pitched: &BTreeMap<crate::StreamSourceKey, Arc<crate::StreamedSourceMetadata>>,
        generation: u64,
        table: Arc<crate::SineTable>,
        previous: Option<&crate::PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        native_input: Option<crate::NativeParameterInputTarget>,
        external_inputs: &[crate::NativeParameterInputTarget],
    ) -> Result<crate::PreparedRevision, crate::Invalid> {
        crate::PreparedRevision::prepare_with_prepared_pitch_sources_device_resources_and_effect_registry_and_inputs(
            project, sources, pitched, generation, table, previous, transforms, resources,
            scan_frames, cancel, self.registry, native_input, external_inputs,
        )
    }

    pub fn quote(
        &self,
        project: &Project,
        sources: usize,
    ) -> Result<super::super::AudioCandidateReservationQuote, AudioStorageError> {
        super::super::AudioCandidateReservationQuote::for_project_with_effect_registry(
            project,
            sources,
            self.registry,
        )
    }

    /// Quote a candidate containing both effects and verified derived streams.
    pub fn quote_with_pitched_streams(
        &self,
        project: &Project,
        sources: usize,
        streams: &[crate::StreamedSourceMetadata],
    ) -> Result<super::super::AudioCandidateReservationQuote, AudioStorageError> {
        super::super::AudioCandidateReservationQuote::for_project_with_effects_and_streams(
            project,
            sources,
            streams,
            self.registry,
        )
    }

    /// Add only the armed slot/growth delta to the existing complete caller quote.
    /// Existing device row envelopes already reserve each automation vector family.
    pub fn quote_with_native_parameter_input(
        &self,
        project: &Project,
        sources: usize,
        input: crate::device_automation::NativeParameterInputTarget,
    ) -> Result<super::super::AudioCandidateReservationQuote, AudioStorageError> {
        if crate::device_automation::native_parameter_input_target(
            project,
            input.device(),
            input.target(),
        )
        .map_err(|_| AudioStorageError::UnsupportedGraph)?
            != input
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        let device = project
            .device(input.device())
            .ok_or(AudioStorageError::SourceMismatch)?;
        let retained = crate::device_automation::quote_with_input(device, Some(input))?
            .checked_sub(crate::device_automation::quote(device)?)
            .ok_or(AudioStorageError::Overflow)?;
        let growth =
            crate::device_automation::input_construction_growth_overlap(device, Some(input))?;
        let mut quote = self.quote(project, sources)?;
        // The optional runtime Box adds one exact exclusive DATA row; it is
        // not an independently transferable processor or shared HANDLE.
        quote.data_rows = quote
            .data_rows
            .checked_add(1)
            .ok_or(AudioStorageError::Overflow)?;
        quote.metadata_data_bytes = quote
            .metadata_data_bytes
            .checked_add(crate::SessionPlayback::native_parameter_input_state_bytes())
            .and_then(|bytes| bytes.checked_add(retained))
            .ok_or(AudioStorageError::Overflow)?;
        quote.compiler_workspace_bytes = quote
            .compiler_workspace_bytes
            .checked_add(growth)
            .ok_or(AudioStorageError::Overflow)?;
        Ok(quote)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_native_parameter_input(
        &self,
        destination: &mut AudioCandidatePreparation,
        project: &Project,
        source_generation: u64,
        context: crate::AudioSourceContext,
        sampler: Option<(u64, &std::sync::atomic::AtomicBool)>,
        input: crate::device_automation::NativeParameterInputTarget,
    ) -> Result<(), AudioStorageError> {
        destination.prepare_with_effect_registry_and_native_parameter_input_on_control(
            project,
            source_generation,
            context,
            self.registry,
            sampler,
            input,
        )
    }

    pub fn prepare(
        &self,
        destination: &mut AudioCandidatePreparation,
        project: &Project,
        source_generation: u64,
        context: crate::AudioSourceContext,
        sampler: Option<(u64, &std::sync::atomic::AtomicBool)>,
    ) -> Result<(), AudioStorageError> {
        destination.prepare_with_effect_registry_on_control(
            project,
            source_generation,
            context,
            self.registry,
            sampler,
        )
    }
}
