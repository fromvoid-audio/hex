//! Device-resource and control-sampler preparation entrypoints and foreign
//! automation installation for [`PreparedRevision`].
use super::*;

impl PreparedRevision {
    /// Compile through the ordinary registered-instrument path against exact original-source
    /// configurations. The returned revision owns no PCM; playback construction must supply the
    /// same set. The caller reserves every factory's two full PCM scans, including repeated
    /// Arrangement/Session/shared-context preparation, with no hidden precomputed sampler cache.
    /// This is aggregate compiler frame work, not maximum source extent: an enabled instrument
    /// currently has three factory invocations, each with two PCM scans (two invocations when
    /// bypassed). Consumers must reserve this separate bounded work without reducing or increasing
    /// their original resident import/storage extent limit.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_device_resources(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        max_scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Self, Invalid> {
        let effects = hex_devices::native_registry()
            .map_err(|_| Invalid("invalid built-in native device registry"))?;
        Self::prepare_with_device_resources_and_effect_registry(
            project,
            media,
            sine_table,
            previous_session,
            transforms,
            resources,
            max_scan_frames,
            cancel,
            &effects,
            None,
        )
    }

    /// The same registered-resource compiler with host-provided effect
    /// definitions. Original sampler leases, transformations, cancellation and
    /// scan reservations retain their existing owners and validation. Foreign
    /// facts grant no native source/endpoint or publication custody; the host
    /// must separately retain the matching actual instances through delivery.
    #[allow(clippy::too_many_arguments)] // Existing complete resident inputs plus the effect registry.
    pub fn prepare_with_device_resources_and_effect_registry(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        max_scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
        native_input: Option<crate::NativeParameterInputTarget>,
    ) -> Result<Self, Invalid> {
        Self::prepare_with_device_resources_and_effect_registry_and_inputs(
            project,
            media,
            sine_table,
            previous_session,
            transforms,
            resources,
            max_scan_frames,
            cancel,
            effects,
            native_input,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_device_resources_and_effect_registry_and_inputs(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        max_scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
        native_input: Option<crate::NativeParameterInputTarget>,
        external_inputs: &[crate::NativeParameterInputTarget],
    ) -> Result<Self, Invalid> {
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
        resources.validate_project(project)?;
        let preparation = crate::native_device_resources::CompilerDeviceResources::new(
            resources,
            max_scan_frames,
            cancel,
        );
        Self::prepare_with_source_bank(
            project,
            crate::compile::SourceBank::Resident(media),
            sine_table,
            previous_session,
            effects,
            &instruments,
            transforms,
            Some(&preparation),
            native_input,
            external_inputs,
        )
    }

    /// The same registered-resource compiler accepting both host-provided effect
    /// and instrument registries (including admitted installed native packages,
    /// `#3002`). Retains exact `PreparedDeviceResources` custody, scan budgets,
    /// cancellation, and runtime lease obligations with zero alternate scheduler.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_device_resources_and_registries(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        max_scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
        instruments: &hex_lattice::NativeInstrumentRegistry<'_>,
        native_input: Option<crate::NativeParameterInputTarget>,
    ) -> Result<Self, Invalid> {
        resources.validate_project(project)?;
        let preparation = crate::native_device_resources::CompilerDeviceResources::new(
            resources,
            max_scan_frames,
            cancel,
        );
        Self::prepare_with_source_bank(
            project,
            crate::compile::SourceBank::Resident(media),
            sine_table,
            previous_session,
            effects,
            instruments,
            transforms,
            Some(&preparation),
            native_input,
            &[],
        )
    }

    /// Prepare mixed resident/file-backed clips through the full ordinary native-resource
    /// compiler. Resource identity, factory scans, authored MIDI and runtime budgets retain
    /// their ordinary contracts. Source facts alone grant no page readiness or publication.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_prepared_audio_sources_and_device_resources(
        project: &Project,
        sources: &BTreeMap<AssetId, PreparedAudioSource>,
        expected_generation: u64,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        max_scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Self, Invalid> {
        let effects = hex_devices::native_registry()
            .map_err(|_| Invalid("invalid built-in native device registry"))?;
        Self::prepare_with_prepared_audio_sources_device_resources_and_effect_registry(
            project,
            sources,
            expected_generation,
            sine_table,
            previous_session,
            transforms,
            resources,
            max_scan_frames,
            cancel,
            &effects,
            None,
        )
    }

    /// Same mixed-file/resource compiler with host-borrowed effect facts.
    /// Original file catalogs, sampler leases and all input validation remain
    /// required. Registry facts confer no native source, page or publication
    /// custody; the host must retain the actual matching native instances.
    #[allow(clippy::too_many_arguments)] // Complete existing mixed inputs plus borrowed effect definitions.
    pub fn prepare_with_prepared_audio_sources_device_resources_and_effect_registry(
        project: &Project,
        sources: &BTreeMap<AssetId, PreparedAudioSource>,
        expected_generation: u64,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        max_scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
        native_input: Option<crate::NativeParameterInputTarget>,
    ) -> Result<Self, Invalid> {
        Self::prepare_with_prepared_audio_sources_device_resources_and_effect_registry_and_inputs(
            project,
            sources,
            expected_generation,
            sine_table,
            previous_session,
            transforms,
            resources,
            max_scan_frames,
            cancel,
            effects,
            native_input,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_prepared_audio_sources_device_resources_and_effect_registry_and_inputs(
        project: &Project,
        sources: &BTreeMap<AssetId, PreparedAudioSource>,
        expected_generation: u64,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        max_scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
        native_input: Option<crate::NativeParameterInputTarget>,
        external_inputs: &[crate::NativeParameterInputTarget],
    ) -> Result<Self, Invalid> {
        if expected_generation == 0 {
            return Err(Invalid("stream source generation must be positive"));
        }
        resources.validate_project(project)?;
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
        let preparation = crate::native_device_resources::CompilerDeviceResources::new(
            resources,
            max_scan_frames,
            cancel,
        );
        Self::prepare_with_source_bank(
            project,
            crate::compile::SourceBank::Mixed(sources, expected_generation),
            sine_table,
            previous_session,
            effects,
            &instruments,
            transforms,
            Some(&preparation),
            native_input,
            external_inputs,
        )
    }

    /// Prepare Arrangement and Session together with separately verified
    /// full-source pitch metadata. Session clips retain their raw asset source.
    /// The host must retain matching worker and native source custody; these
    /// metadata bindings alone grant neither readiness nor publication.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_prepared_pitch_sources_and_device_resources(
        project: &Project,
        sources: &BTreeMap<AssetId, PreparedAudioSource>,
        pitched: &BTreeMap<crate::StreamSourceKey, Arc<crate::StreamedSourceMetadata>>,
        expected_generation: u64,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        max_scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Self, Invalid> {
        let effects = hex_devices::native_registry()
            .map_err(|_| Invalid("invalid built-in native device registry"))?;
        Self::prepare_with_prepared_pitch_sources_device_resources_and_effect_registry(
            project,
            sources,
            pitched,
            expected_generation,
            sine_table,
            previous_session,
            transforms,
            resources,
            max_scan_frames,
            cancel,
            &effects,
            None,
        )
    }

    /// Same preparation with the host's borrowed effect registry and input.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_prepared_pitch_sources_device_resources_and_effect_registry(
        project: &Project,
        sources: &BTreeMap<AssetId, PreparedAudioSource>,
        pitched: &BTreeMap<crate::StreamSourceKey, Arc<crate::StreamedSourceMetadata>>,
        expected_generation: u64,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        max_scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
        native_input: Option<crate::NativeParameterInputTarget>,
    ) -> Result<Self, Invalid> {
        Self::prepare_with_prepared_pitch_sources_device_resources_and_effect_registry_and_inputs(
            project,
            sources,
            pitched,
            expected_generation,
            sine_table,
            previous_session,
            transforms,
            resources,
            max_scan_frames,
            cancel,
            effects,
            native_input,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_prepared_pitch_sources_device_resources_and_effect_registry_and_inputs(
        project: &Project,
        sources: &BTreeMap<AssetId, PreparedAudioSource>,
        pitched: &BTreeMap<crate::StreamSourceKey, Arc<crate::StreamedSourceMetadata>>,
        expected_generation: u64,
        sine_table: Arc<SineTable>,
        previous_session: Option<&PreparedSessionInventory>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        max_scan_frames: u64,
        cancel: &std::sync::atomic::AtomicBool,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
        native_input: Option<crate::NativeParameterInputTarget>,
        external_inputs: &[crate::NativeParameterInputTarget],
    ) -> Result<Self, Invalid> {
        if expected_generation == 0 {
            return Err(Invalid("stream source generation must be positive"));
        }
        resources.validate_project(project)?;
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
        let preparation = crate::native_device_resources::CompilerDeviceResources::new(
            resources,
            max_scan_frames,
            cancel,
        );
        Self::prepare_with_source_bank(
            project,
            crate::compile::SourceBank::MixedWithPitch(sources, pitched, expected_generation),
            sine_table,
            previous_session,
            effects,
            &instruments,
            transforms,
            Some(&preparation),
            native_input,
            external_inputs,
        )
    }

    /// Control-only scalar compilation against an exact sealed source sidecar.
    /// The returned graph owns no source bank; generic runtime constructors
    /// refuse it without the matching sidecar. Applications must keep it private.
    pub fn prepare_control_sampler_export(
        project: &Project,
        media: &BTreeMap<AssetId, crate::Audio>,
        sine_table: Arc<SineTable>,
        transforms: &crate::audio_transform::AudioTransformPreparation,
        sources: &crate::native_device_resources::ControlSamplerSources,
    ) -> Result<Self, Invalid> {
        sources.validate_project(project)?;
        let effects = hex_devices::native_registry()
            .map_err(|_| Invalid("invalid built-in native device registry"))?;
        let instruments = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
        Self::prepare_with_registries_and_sampler_sources(
            project,
            media,
            sine_table,
            None,
            &effects,
            &instruments,
            transforms,
            Some(sources),
        )
    }
    /// Whether playback/export must receive the exact ordinary resource set used by compilation.
    /// This scalar grants no source identity, owning handle or publication/admission authority.
    pub fn requires_device_resources(&self) -> bool {
        self.device_resource_scope.is_some()
    }
    pub fn requires_control_sampler_sources(&self) -> bool {
        self.resource_scope.is_some()
    }

    /// Install preflighted authored programs before publishing this revision.
    /// The preparation owner must prove the program bounds for the transport
    /// profile and ensure the original armed worker starts with this program
    /// at a physical quantum boundary. A refusal leaves this revision intact.
    pub fn install_foreign_automation_on_control(
        &mut self,
        programs: Vec<crate::foreign_automation::BoundProgram>,
        reserved_bytes: usize,
    ) -> Result<(), Invalid> {
        if !self.foreign_automation.is_empty() {
            return Err(Invalid("foreign automation is already prepared"));
        }
        self.foreign_automation = crate::foreign_automation::Programs::prepare(
            programs,
            self.arrangement.as_ref(),
            reserved_bytes,
        )?;
        Ok(())
    }
}
