//! App-worker composition of checked helper provenance, selected source identity
//! and the existing Root. No source/endpoint custody or registry escapes here.
use super::*;
use crate::prepared::PublicationControl;
use hex_engine::{AudioCandidateEffects, ProcessorChainOwner};
use hex_plugin_host::{
    native,
    protocol::{PresentationLatency, PresentationPlan},
};
use hex_plugin_state::{BinaryIdentity, ClassId};
use hex_plugin_worker::macos::{build_identity::InstanceBuild, package::InstancePackage};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Parameters for preparing one private offline VST3 effect on control.
pub struct OfflineEffectRequest<'a> {
    pub selection: EffectSelection<'a>,
    pub owner: ProcessorChainOwner,
    pub device_id: u64,
    pub sample_rate: u32,
    pub profile: PluginProfile,
    pub state: &'a NativeDeviceState,
    pub authored: Option<&'a AuthoredSelection>,
    pub bypassed: bool,
}

/// Parameters for beginning one user-selected live VST3 effect on control.
pub struct BeginEffectRequest<'a> {
    pub selection: EffectSelection<'a>,
    pub owner: ProcessorChainOwner,
    pub device_id: u64,
    pub graph: u64,
    pub sample_rate: u32,
    pub profile: PluginProfile,
    pub restore: Option<NativeDeviceState>,
    pub timings: Option<&'a mut EffectStartupTimings>,
}

/// Borrowed explicit catalog choice. Hashes identify the selected bytes rather
/// than permission or authenticity. Compare both hashes before native spawn;
/// Root revalidates the original inputs again before admission.
pub struct EffectSelection<'a> {
    pub module: &'a Path,
    pub executable: &'a str,
    pub cid: [u8; 16],
    pub executable_sha256: &'a str,
    pub info_sha256: &'a str,
}
impl EffectSelection<'_> {
    fn inspect_on_control(&self) -> Result<native::Source, String> {
        let expected = BinaryIdentity {
            executable_sha256: digest(self.executable_sha256)?,
            info_sha256: digest(self.info_sha256)?,
        };
        let source = native::Source::inspect_on_control(
            self.module,
            self.executable,
            ClassId::new(self.cid).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        if source.identity().binary != expected {
            return Err("selected vst3 source changed · scan the module again".into());
        }
        Ok(source)
    }
}

/// Both caller-derived graph/device contributions in project frames. Use a
/// presentation plan for independently known or unknown directions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectPresentation {
    pub input_frames: u32,
    pub output_frames: u32,
}

impl EffectPresentation {
    pub fn plan(self) -> PresentationPlan {
        PresentationPlan::Known(PresentationLatency {
            input_frames: self.input_frames,
            output_frames: self.output_frames,
        })
    }
}

/// Fixed audio-bus shape for the selected project device slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginProfile {
    Effect,
    Instrument,
}

/// Borrowed selection, placement, and authored program for private offline
/// native processor preparation.
pub struct OfflineProcessorRequest<'a> {
    pub selection: EffectSelection<'a>,
    pub owner: ProcessorChainOwner,
    pub device_id: u64,
    pub sample_rate: u32,
    pub profile: PluginProfile,
    pub state: &'a NativeDeviceState,
    pub authored: Option<&'a AuthoredSelection>,
}

const MAX_CACHED_INSPECTED_SOURCES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
struct InspectedSourceKey {
    module: PathBuf,
    executable: String,
    cid: [u8; 16],
}

#[derive(Default)]
struct InspectedSourceCache {
    entries: VecDeque<(InspectedSourceKey, native::Source)>,
}

impl InspectedSourceCache {
    fn get(&self, key: &InspectedSourceKey) -> Option<native::Source> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, source)| source.clone())
    }

    fn insert(&mut self, key: InspectedSourceKey, source: native::Source) {
        if let Some(existing) = self.entries.iter_mut().find(|(k, _)| k == &key) {
            existing.1 = source;
            return;
        }
        if self.entries.len() >= MAX_CACHED_INSPECTED_SOURCES {
            self.entries.pop_front();
        }
        self.entries.push_back((key, source));
    }
}

/// Checked helper artifact held by the canonical worker. Actual native source,
/// worker, endpoint, cancellation and retirement owners remain in its output Root.
#[derive(Clone)]
pub struct Hosting {
    build: InstanceBuild,
    limits: native::Limits,
    grouped_editor_callbacks: bool,
    transport_space: bool,
    inspected_sources: Arc<Mutex<InspectedSourceCache>>,
}
impl Hosting {
    /// Inspect or fast-revalidate a catalog-selected plugin source on the
    /// control thread, avoiding redundant multi-MB Mach-O SHA-256 reads when
    /// the bundle's canonical non-symlink path and `Info.plist`/executable
    /// `stat` fingerprints are unchanged.
    fn inspect_selection_on_control(
        &self,
        selection: &EffectSelection<'_>,
    ) -> Result<native::Source, String> {
        let expected = BinaryIdentity {
            executable_sha256: digest(selection.executable_sha256)?,
            info_sha256: digest(selection.info_sha256)?,
        };
        let key = InspectedSourceKey {
            module: selection.module.to_path_buf(),
            executable: selection.executable.to_owned(),
            cid: selection.cid,
        };
        let cached = self
            .inspected_sources
            .lock()
            .ok()
            .and_then(|cache| cache.get(&key));
        if let Some(source) = cached
            && source.identity().binary == expected
            && source.revalidate_on_control().is_ok()
        {
            return Ok(source);
        }
        let source = selection.inspect_on_control()?;
        if let Ok(mut cache) = self.inspected_sources.lock() {
            cache.insert(key, source.clone());
        }
        Ok(source)
    }

    /// Prepare a private offline source. Its reserved root is never admitted
    /// by the live output. The owner must join the instance before publishing.
    pub fn prepare_offline_processor_on_control(
        &self,
        request: OfflineProcessorRequest<'_>,
    ) -> Result<NativeEffect, String> {
        let OfflineProcessorRequest {
            selection,
            owner,
            device_id,
            sample_rate,
            profile,
            state,
            authored,
        } = request;
        let identity =
            ProcessorInstanceIdentity::new(owner, device_id).map_err(|e| e.to_string())?;
        let pending = native::Pending::prepare_offline_restored_on_control(
            &self.build,
            self.inspect_selection_on_control(&selection)?,
            native::Preparation {
                binding: Binding {
                    root: u64::MAX,
                    instance: device_id,
                    graph: 1,
                    epoch: 1,
                },
                sample_rate: f64::from(sample_rate),
                quantum: MAX_FRAMES as u16,
                input_channels: match profile {
                    PluginProfile::Effect => 2,
                    PluginProfile::Instrument => 0,
                },
                output_channels: 2,
                limits: self.limits,
            },
            state.clone(),
            native::PreparationCancellation::new_on_control().map_err(|e| e.to_string())?,
            native::TrustUserCode::Acknowledged,
        )
        .map_err(|e| e.to_string())?;
        // A private bounce has no device presentation and this source is
        // configured before the isolated downstream graph has been compiled.
        let instance = pending
            .complete_with_plan_on_control(PresentationPlan::AllowUnknown)
            .map_err(|e| e.to_string())?;
        let data_limit = Self::source_data_reservation()?.max_retained_data_bytes;
        NativeEffect::prepare_with_renewal_on_control(
            identity,
            instance,
            data_limit,
            authored.map(AuthoredSelection::parameters),
            None,
            authored.and_then(AuthoredSelection::dense_parameter),
        )
        .map_err(|e| e.finish_on_control().to_string())
    }
    /// Hold a real private offline source at zero PCM while its sole graph is
    /// compiled. Completion applies graph timing and constructs the final pair.
    pub fn prepare_offline_effect_on_control(
        &self,
        request: OfflineEffectRequest<'_>,
    ) -> Result<OfflineEffectPreparation, String> {
        let OfflineEffectRequest {
            selection,
            owner,
            device_id,
            sample_rate,
            profile,
            state,
            authored,
            bypassed,
        } = request;
        let effect = self.prepare_offline_processor_on_control(OfflineProcessorRequest {
            selection,
            owner,
            device_id,
            sample_rate,
            profile,
            state,
            authored,
        })?;
        OfflineEffectPreparation::from_effect_on_control(
            effect,
            Self::source_data_reservation()?.max_retained_data_bytes,
            authored.cloned(),
            bypassed,
        )
    }
    /// Maximum payload for the single pending native capture response.
    pub const CAPTURE_RESPONSE_DATA_BYTES: usize = hex_plugin_state::MAX_ENVELOPE_BYTES;
    /// Inspect the saved envelope's copied class/binary identity. This resolves
    /// no file, grants no native source and never replaces opaque state.
    pub fn saved_identity_on_control(
        state: &NativeDeviceState,
    ) -> Result<hex_plugin_state::Identity, String> {
        hex_plugin_state::decode(state)
            .map(|state| state.identity)
            .map_err(|error| error.to_string())
    }
    /// Listed retained helper provenance, inline host metadata and one bounded
    /// captured state payload for the pending consumer response. Inventory
    /// map-node/allocator backing remains an opaque bounded obligation as in
    /// InstanceBuild; this is not a process-memory measurement.
    pub fn control_data_bytes(&self) -> Option<usize> {
        self.build
            .retained_storage()?
            .data_bytes
            .checked_add(std::mem::size_of::<Self>())?
            .checked_add(Self::CAPTURE_RESPONSE_DATA_BYTES)
    }
    /// Per-source listed DATA includes two packets, initial, restored, and
    /// distinct canonical state, one worker capture response, the largest
    /// admitted dense transport rings, and bounded metadata. Reserve both
    /// bounded helper/source file workspaces and protocol work before any load.
    /// Root compares actual source-specific quotes against these limits.
    pub fn source_data_reservation() -> Result<crate::NativeSourceDataReservation, String> {
        let transport_bytes = hex_plugin_host::transport::dense_channel_storage_bound()
            .ok_or("native dense transport reservation overflow")?
            .data_bytes;
        let retained = 2_usize
            .checked_mul(hex_plugin_host::protocol::PACKET_LIMIT)
            .and_then(|bytes| {
                bytes.checked_add(4_usize.checked_mul(hex_plugin_state::MAX_ENVELOPE_BYTES)?)
            })
            .and_then(|bytes| bytes.checked_add(transport_bytes))
            .and_then(|bytes| bytes.checked_add(2 * 1024 * 1024))
            .ok_or("native source retained reservation overflow")?;
        let peak = usize::try_from(hex_plugin_worker::MAX_BINARY)
            .ok()
            .and_then(|file| file.checked_mul(2))
            .and_then(|files| retained.checked_add(files))
            .and_then(|bytes| bytes.checked_add(hex_plugin_host::protocol::MAX_WORKING_DATA_BYTES))
            .ok_or("native source reservation overflow")?;
        Ok(crate::NativeSourceDataReservation {
            max_retained_data_bytes: retained,
            max_construction_peak_data_bytes: peak,
        })
    }
    /// Enable production hosting from the running app or independently
    /// verified source-launch tools. Inspection precedes any helper startup.
    pub fn current_on_control() -> Result<Self, String> {
        Ok(Self::from_package(InstancePackage::current_on_control()?))
    }
    /// Explicit qualified package inspection for headless delivery consumers,
    /// retaining the running app's fixed layout and inventory requirements.
    pub fn inspect_package_on_control(app: &Path) -> Result<Self, String> {
        Ok(Self::from_package(InstancePackage::inspect(app)?))
    }
    /// Use the source-launch verifier with an explicit headless fixture app.
    #[cfg(feature = "allocation-probe")]
    pub fn inspect_source_launch_fixture_on_control(app: &Path) -> Result<Self, String> {
        Ok(Self::from_package(InstancePackage::inspect_source_launch(
            app,
        )?))
    }
    /// Nondefault headless integration control. Explicit original fixture
    /// receipts retain normal InstanceBuild validation; production discovery
    /// never calls this or falls back to an original bootstrap receipt.
    #[cfg(feature = "allocation-probe")]
    pub fn inspect_fixture_on_control(receipt: &Path) -> Result<Self, String> {
        Ok(Self {
            build: InstanceBuild::inspect(receipt)?,
            grouped_editor_callbacks: false,
            transport_space: false,
            limits: native::Limits {
                startup: Duration::from_secs(3),
                exchange: Duration::from_secs(1),
                retirement: Duration::from_secs(3),
            },
            inspected_sources: Arc::new(Mutex::new(InspectedSourceCache::default())),
        })
    }
    /// Explicit headless fixture metadata, read without native execution.
    #[cfg(feature = "allocation-probe")]
    pub fn inspect_fixture_binary(
        path: &Path,
        executable: &str,
        cid: [u8; 16],
    ) -> Result<([u8; 32], [u8; 32]), String> {
        let source = native::Source::inspect_on_control(
            path,
            executable,
            ClassId::new(cid).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let binary = source.identity().binary;
        Ok((binary.executable_sha256, binary.info_sha256))
    }
    fn from_package(package: InstancePackage) -> Self {
        Self {
            build: package.build,
            grouped_editor_callbacks: false,
            transport_space: false,
            limits: native::Limits {
                startup: Duration::from_secs(30),
                exchange: Duration::from_secs(1),
                retirement: Duration::from_secs(3),
            },
            inspected_sources: Arc::new(Mutex::new(InspectedSourceCache::default())),
        }
    }
    /// Opt in before a live SDK controller is constructed. This grants no
    /// recorder scope and does not affect the isolated offline constructor.
    pub fn with_grouped_editor_callbacks(mut self) -> Self {
        self.grouped_editor_callbacks = true;
        self
    }
    pub fn with_transport_space(mut self) -> Self {
        self.transport_space = true;
        self
    }
    /// Begin an explicit user-selected effect, including restoration of its
    /// saved identity from a user-opened project, on a configured output.
    /// A catalog match remains copied metadata; this revalidates the files.
    /// Quantum comes from that output, never the UI. Root allocates the actual
    /// binding/cancellation for the captured owner/planned canonical device.
    /// Timing optionally fills a fresh control-side observation for new sources.
    pub fn begin_on_control(
        &self,
        output: &mut PublicationControl,
        request: BeginEffectRequest<'_>,
    ) -> Result<Binding, crate::prepared::NativeControlError> {
        self.begin_with_canonical_state_on_control(output, request, None)
    }

    /// Reserve a private monitor effect and return before the helper responds.
    /// Poll and retire the binding through the normal source lifecycle.
    pub fn begin_paused_on_control(
        &self,
        output: &mut PublicationControl,
        request: BeginEffectRequest<'_>,
    ) -> Result<Binding, crate::prepared::NativeControlError> {
        let request = self.source_request(output, request, false)?;
        output.begin_paused_source(request)
    }

    /// Begin an explicit user-selected effect whose newly spawned helper
    /// restores live captured runtime bytes (`request.restore`) while retaining
    /// the device's unchanged canonical project state (`canonical_state`) for
    /// host configuration and save/edit matching.
    pub fn begin_with_canonical_state_on_control(
        &self,
        output: &mut PublicationControl,
        request: BeginEffectRequest<'_>,
        canonical_state: Option<NativeDeviceState>,
    ) -> Result<Binding, crate::prepared::NativeControlError> {
        self.begin_source(output, request, canonical_state, false)
    }

    /// Interactive inserts may initialize AppKit after processor startup.
    /// The graph receipt still gates the actual editor request.
    pub fn begin_insert_on_control(
        &self,
        output: &mut PublicationControl,
        request: BeginEffectRequest<'_>,
        opens_editor: bool,
    ) -> Result<Binding, crate::prepared::NativeControlError> {
        self.begin_source(output, request, None, opens_editor)
    }

    fn begin_source(
        &self,
        output: &mut PublicationControl,
        request: BeginEffectRequest<'_>,
        canonical_state: Option<NativeDeviceState>,
        opens_editor: bool,
    ) -> Result<Binding, crate::prepared::NativeControlError> {
        let request = self.source_request(output, request, opens_editor)?;
        output.begin_native_source_preparation_with_canonical(request, canonical_state)
    }

    /// Start two independent copies using separate reserved workers. Both
    /// bindings require the usual facts, endpoint and graph acknowledgements.
    pub fn begin_copies_on_control(
        &self,
        output: &mut PublicationControl,
        [first, second]: [BeginEffectRequest<'_>; 2],
    ) -> Result<[Binding; 2], crate::prepared::NativeControlError> {
        if first.restore.is_none()
            || second.restore.is_none()
            || first.device_id == second.device_id
            || first.graph != second.graph
        {
            return Err(crate::prepared::NativeControlError::failed(
                "invalid vst3 copy pair",
            ));
        }
        let requests = [
            self.source_request(output, first, false)?,
            self.source_request(output, second, false)?,
        ];
        output.begin_native_source_pair(requests)
    }

    fn source_request<'a>(
        &'a self,
        output: &PublicationControl,
        request: BeginEffectRequest<'a>,
        opens_editor: bool,
    ) -> Result<
        crate::candidate_custody::NativeSourcePreparationRequest<'a>,
        crate::prepared::NativeControlError,
    > {
        let BeginEffectRequest {
            selection,
            owner,
            device_id,
            graph,
            sample_rate,
            profile,
            restore,
            mut timings,
        } = request;
        use crate::prepared::NativeControlError;
        let quantum = output.plugin_callback_quantum_on_control().ok_or_else(|| {
            NativeControlError::failed("vst3 hosting requires the plugin output profile")
        })?;
        let root = output
            .output_identity()
            .ok_or_else(|| NativeControlError::failed("native output is unavailable"))?;
        let identity = ProcessorInstanceIdentity::new(owner, device_id)
            .map_err(|error| NativeControlError::failed(error.to_string()))?;
        let inspected_at = timings.as_ref().map(|_| Instant::now());
        let source = self.inspect_selection_on_control(&selection);
        if let Some((started, timings)) = inspected_at.zip(timings.as_deref_mut()) {
            timings.selection_inspection = started.elapsed();
        }
        let source = source.map_err(NativeControlError::failed)?;
        let source = if opens_editor && restore.is_none() {
            source.with_editor_panel_preparation()
        } else {
            source
        };
        let source = if self.grouped_editor_callbacks {
            source.with_grouped_editor_callbacks()
        } else {
            source
        };
        let source = if self.transport_space {
            source.with_transport_space()
        } else {
            source
        };
        Ok(crate::candidate_custody::NativeSourcePreparationRequest {
            identity,
            graph,
            build: &self.build,
            source,
            preparation: native::Preparation {
                // Initial request only; Root replaces this entire binding.
                binding: Binding {
                    root,
                    instance: device_id,
                    graph,
                    epoch: 1,
                },
                sample_rate: f64::from(sample_rate),
                quantum,
                input_channels: match profile {
                    PluginProfile::Effect => 2,
                    PluginProfile::Instrument => 0,
                },
                output_channels: 2,
                limits: self.limits,
            },
            restore,
            trust: native::TrustUserCode::Acknowledged,
            timings,
        })
    }
    /// Complete the original source with known contributions or explicit unknown.
    /// Ok acknowledges Root custody, including retained native refusal/disposal;
    /// inspect actual progress before constructing or publishing endpoints.
    pub fn complete_on_control(
        &self,
        output: &mut PublicationControl,
        binding: Binding,
        presentation: PresentationPlan,
    ) -> Result<(), crate::prepared::NativeControlError> {
        output.complete_native_source_preparation(binding, presentation)
    }
    /// Borrow actual Root-held definitions through the ordinary compiler facade.
    /// No registry, source or publication authority escapes this synchronous call.
    pub fn prepare_on_control(
        output: &PublicationControl,
        bindings: &[Binding],
        unavailable: &[super::UnavailableEffect<'_>],
        prepare: &mut dyn FnMut(
            &AudioCandidateEffects<'_, '_>,
        )
            -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
    ) -> Result<hex_engine::PreparedRevision, crate::prepared::NativeControlError> {
        output.with_native_effect_definition(bindings, |definition| {
            let definition = definition
                .including_unavailable(unavailable)
                .map_err(|error| error.to_string())?;
            definition
                .with_candidate_effects(prepare)
                .map_err(|error| error.to_string())
        })
    }

    /// Borrow isolated canonical facts only through this synchronous compiler
    /// call. Facts grant no worker/endpoint custody or graph publication.
    pub fn prepare_with_canonical_bases_on_control(
        output: &PublicationControl,
        bindings: &[Binding],
        unavailable: &[super::UnavailableEffect<'_>],
        canonical: &[CapturedCanonicalBases],
        retained: Option<RetainedTrackEffectSource>,
        prepare: &mut dyn FnMut(
            &AudioCandidateEffects<'_, '_>,
        )
            -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
    ) -> Result<hex_engine::PreparedRevision, crate::prepared::NativeControlError> {
        if let Some(retained) = retained
            && output.status.recording_source() != Some(retained.predecessor)
        {
            return Err(crate::prepared::NativeControlError::failed(
                "original vst3 move source is no longer installed",
            ));
        }
        output.with_native_effect_definition(bindings, |definition| {
            let definition = definition
                .including_unavailable(unavailable)
                .and_then(|definition| definition.including_canonical_bases(canonical))
                .and_then(|definition| match retained {
                    Some(route) => definition.including_retained_effect_source(route),
                    None => Ok(definition),
                })
                .map_err(|error| error.to_string())?;
            let candidate = definition
                .with_candidate_effects(prepare)
                .map_err(|error| error.to_string())?;
            if let Some(route) = retained
                && output.status.recording_source() != Some(route.predecessor)
            {
                return Err("original vst3 effect move source is no longer installed".into());
            }
            Ok(candidate)
        })
    }

    /// Compile exact resource-free Off metadata without touching any SDK owner.
    pub fn prepare_powered_off_on_control(
        entry: super::PoweredOffEffect<'_>,
        prepare: &mut dyn FnMut(
            &AudioCandidateEffects<'_, '_>,
        )
            -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
    ) -> Result<hex_engine::PreparedRevision, String> {
        let definition =
            NativeEffectDefinition::powered_off(&[entry]).map_err(|error| error.to_string())?;
        AudioCandidateEffects::with_host_definitions(&[&definition], prepare)
            .map_err(|error| error.to_string())
    }

    /// Preserve validated opaque devices without claiming native processing.
    /// The prepared graph contains identity placeholders, not foreign factories.
    /// Callers must expose their absence through the applied graph observation.
    pub fn prepare_unavailable_on_control(
        unavailable: &[super::UnavailableEffect<'_>],
        prepare: &mut dyn FnMut(
            &AudioCandidateEffects<'_, '_>,
        )
            -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
    ) -> Result<hex_engine::PreparedRevision, String> {
        let definition =
            NativeEffectDefinition::unavailable(unavailable).map_err(|error| error.to_string())?;
        definition
            .with_candidate_effects(prepare)
            .map_err(|error| error.to_string())
    }
}

fn digest(value: &str) -> Result<[u8; 32], String> {
    if value.len() != 64 {
        return Err("invalid selected vst3 digest".into());
    }
    let mut bytes = [0; 32];
    for (dest, pair) in bytes.iter_mut().zip(value.as_bytes().chunks_exact(2)) {
        let nibble = |byte| match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            _ => Err("invalid selected vst3 digest".to_owned()),
        };
        *dest = nibble(pair[0])? * 16 + nibble(pair[1])?;
    }
    Ok(bytes)
}

crate::include_vst3_sdk_tests! {
    #[cfg(test)]
    impl Hosting {
        pub(crate) fn from_test_build(build: InstanceBuild, limits: native::Limits) -> Self {
            Self {
                build,
                limits,
                grouped_editor_callbacks: false,
                transport_space: false,
                inspected_sources: Arc::new(Mutex::new(InspectedSourceCache::default())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_identity_validation_precedes_source_inspection() {
        let valid = "1".repeat(64);
        for malformed in [
            String::new(),
            "a".repeat(63),
            "A".repeat(64),
            "é".repeat(32),
        ] {
            for wrong_executable in [false, true] {
                let selection = EffectSelection {
                    module: Path::new("/unopened-selection.vst3"),
                    executable: "Contents/MacOS/fixture",
                    cid: [1; 16],
                    executable_sha256: if wrong_executable { &malformed } else { &valid },
                    info_sha256: if wrong_executable { &valid } else { &malformed },
                };
                assert_eq!(
                    selection.inspect_on_control().unwrap_err(),
                    "invalid selected vst3 digest"
                );
            }
        }
        let selection = EffectSelection {
            module: Path::new("/unopened-selection.vst3"),
            executable: "Contents/MacOS/fixture",
            cid: [0; 16],
            executable_sha256: &valid,
            info_sha256: &valid,
        };
        assert_eq!(
            selection.inspect_on_control().unwrap_err(),
            "vst3 class identity is invalid"
        );
        assert_eq!(digest(&"ab".repeat(32)).unwrap(), [0xab; 32]);
    }

    #[test]
    fn source_data_reservation_covers_max_state_packets_and_dense_transport_rings() {
        let reservation = Hosting::source_data_reservation().unwrap();
        let dense_transport = hex_plugin_host::transport::dense_channel_storage_bound()
            .unwrap()
            .data_bytes;
        let minimum = 2 * hex_plugin_host::protocol::PACKET_LIMIT
            + 4 * hex_plugin_state::MAX_ENVELOPE_BYTES
            + dense_transport
            + hex_plugin_host::NATIVE_DIAGNOSTIC_DATA_BYTES;
        assert!(
            reservation.max_retained_data_bytes > minimum,
            "retained reservation {} must exceed worst-case state + packets + dense rings ({minimum})",
            reservation.max_retained_data_bytes
        );
        assert!(
            reservation.max_construction_peak_data_bytes >= reservation.max_retained_data_bytes
        );
    }
}
