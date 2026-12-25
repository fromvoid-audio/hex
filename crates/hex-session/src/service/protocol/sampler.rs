//! Sampler load targets, slot validation, and sampler edit payloads.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SamplerLoadCompletion {
    pub request_id: u64,
    pub project_generation: u64,
    /// Existing track captured by the request. A new track has no captured ID.
    pub track: Option<hex_project::TrackId>,
}
/// A captured existing instrument slot or an ordered insertion in the project.
#[derive(Clone, Debug)]
pub enum SamplerLoadTarget {
    /// Bind an original matching a plain arrangement clip and generate its pattern.
    Slices { clip: hex_project::ClipId },
    Track {
        track: hex_project::TrackId,
        slot: SamplerLoadSlot,
    },
    NewTrack {
        before_track: Option<hex_project::TrackId>,
    },
}

impl SamplerLoadTarget {
    /// The existing track whose instrument the request owns, if any.
    pub fn track(&self) -> Option<hex_project::TrackId> {
        match self {
            Self::Track { track, .. } => Some(*track),
            Self::NewTrack { .. } | Self::Slices { .. } => None,
        }
    }
}

/// The captured instrument slot for a prepared first sample load.
#[derive(Clone, Debug)]
pub enum SamplerLoadSlot {
    /// A new sampler replaces the exact current instrument, if any.
    New(hex_project::InstrumentLoadPlacement),
    /// Import one sample into the captured rack without replacing the track instrument.
    DrumPad {
        device: hex_project::DeviceId,
        expected_state: Box<hex_lattice_contract::NativeDeviceState>,
        pad: std::num::NonZeroU64,
    },
    /// Preserve the exact empty sampler or single-slot instrument.
    Existing {
        device: hex_project::DeviceId,
        expected_state: hex_lattice_contract::NativeDeviceState,
    },
}
impl SamplerLoadSlot {
    /// Native wavetable and public v1 instruments with borrowed PCM accept a sample in
    /// slot one. Refuse unregistered generations and multi-slot states rather
    /// than discarding other bindings on replacement.
    pub fn device_sample_slot(
        state: &hex_lattice_contract::NativeDeviceState,
    ) -> Option<hex_lattice_contract::DeviceAssetSlot> {
        if state.type_id() != hex_devices::wavetable::WAVETABLE_TYPE_ID {
            hex_devices::installed_presentation(state.type_id())?;
        }
        let registry = hex_devices::native_instrument_registry().ok()?;
        let definition = registry.definition(state.type_id())?;
        if !definition.supports_asset_resources() || definition.migrate_state(state).is_err() {
            return None;
        }
        let slot = hex_lattice_contract::DeviceAssetSlot::new(1).ok()?;
        match state.asset_references() {
            [] => Some(slot),
            [reference] if reference.slot == slot => Some(slot),
            _ => None,
        }
    }
}

pub(in crate::service) fn validate_sampler_load_target(
    project: &hex_project::Project,
    target: &SamplerLoadTarget,
) -> Result<(), SessionError> {
    let (track, slot) = match target {
        SamplerLoadTarget::Slices { clip } => {
            if let Some(source) = project.clip(*clip) {
                if !source.active() {
                    return Err(SessionError::Invalid(
                        "cannot slice a muted clip · unmute first",
                    ));
                }
                if source.audio_edit().is_some()
                    || source.looping()
                    || source.source_phase() != 0
                    || project.asset_offline(source.asset())
                {
                    return Err(SessionError::Invalid(
                        "slicing needs plain online audio · bounce the clip first",
                    ));
                }
                return Ok(());
            }
            if let Some(source) = project.session_audio_clip(*clip) {
                if !source.active() {
                    return Err(SessionError::Invalid(
                        "cannot slice a muted clip · unmute first",
                    ));
                }
                if project.asset_offline(source.asset()) {
                    return Err(SessionError::Invalid(
                        "slicing needs plain online audio · bounce the clip first",
                    ));
                }
                return Ok(());
            }
            return Err(SessionError::Invalid("source clip changed"));
        }
        SamplerLoadTarget::Track { track, slot } => (*track, slot),
        SamplerLoadTarget::NewTrack { before_track } => {
            return if before_track.is_none_or(|anchor| project.track(anchor).is_some()) {
                Ok(())
            } else {
                Err(SessionError::Invalid(
                    "sampler track insertion anchor changed",
                ))
            };
        }
    };
    let track = project
        .track(track)
        .ok_or(SessionError::Invalid("sampler track no longer exists"))?;
    let slot_current = match slot {
        SamplerLoadSlot::New(placement) => {
            project
                .own_instrument(track.id())
                .map(hex_project::Device::id)
                == placement.replacement()
        }
        SamplerLoadSlot::DrumPad {
            device,
            expected_state,
            pad,
        } => track.instrument().is_some_and(|instrument| {
            instrument.id() == *device
                && instrument.state() == expected_state.as_ref()
                && !instrument.bypassed()
                && hex_engine::drum_rack_drop::full_grid(expected_state)
                    .is_ok_and(|pads| pads.iter().any(|entry| entry.pad_id == *pad))
        }),
        SamplerLoadSlot::Existing {
            device,
            expected_state,
        } => track.instrument().is_some_and(|instrument| {
            instrument.id() == *device
                && instrument.state() == expected_state
                && !instrument.bypassed()
                && (hex_engine::is_empty_sampler_state_on_control(expected_state)
                    || SamplerLoadSlot::device_sample_slot(expected_state).is_some())
        }),
    };
    // An existing instrument is edited where it lives: on its group, if borrowed.
    if !slot_current
        || (project.own_instrument(track.id()).is_some() && !track.receives_source_audio())
        || (matches!(
            slot,
            SamplerLoadSlot::DrumPad { .. } | SamplerLoadSlot::Existing { .. }
        ) && !track.receives_source_audio())
    {
        return Err(SessionError::Invalid(
            "sampler load target changed or is ineligible",
        ));
    }
    Ok(())
}

pub(in crate::service) fn new_sampler_load_destination(
    frames: usize,
    destination: hex_project::InstrumentLoadDestination,
) -> Result<crate::native_assets::NativeAssetDestination, SessionError> {
    let (state, source_slot) =
        hex_engine::native_device_resources::sampler_import_template_on_control(frames)?;
    Ok(
        crate::native_assets::NativeAssetDestination::NewInstrument {
            destination,
            state,
            source_slot,
        },
    )
}

/// Captured owner of a sampler parameter edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SamplerParameterOwner {
    /// The instrument of an existing track.
    Track(hex_project::TrackId),
    /// An unassigned retained source; binding it invalidates this target.
    Source(hex_project::SourceId),
}
/// One completed sampler parameter gesture, bound to its captured canonical target.
#[derive(Clone, Debug)]
pub struct SamplerParameterEdit {
    pub request_id: u64,
    pub project_generation: u64,
    pub revision: u64,
    pub owner: SamplerParameterOwner,
    pub device: hex_project::DeviceId,
    pub parameter: hex_engine::SamplerParameter,
    pub value: f64,
    pub cancel: Arc<AtomicBool>,
}
/// A marker edit or an analysis request. Only the worker reads original PCM.
#[derive(Clone, Debug, PartialEq)]
pub enum SamplerSliceAction {
    Markers(hex_engine::SamplerSliceEdit),
    Detect,
}

impl From<hex_engine::SamplerSliceEdit> for SamplerSliceAction {
    fn from(edit: hex_engine::SamplerSliceEdit) -> Self {
        Self::Markers(edit)
    }
}

impl SamplerSliceAction {
    pub(in crate::service) fn into_markers(
        self,
    ) -> Result<hex_engine::SamplerSliceEdit, crate::SessionError> {
        match self {
            Self::Markers(edit) => Ok(edit),
            Self::Detect => Err(crate::SessionError::Invalid(
                "sampler slice analysis was not prepared",
            )),
        }
    }
}

/// One sampler slice-marker edit, bound to its captured canonical target.
#[derive(Clone, Debug)]
pub struct SamplerSliceEditRequest {
    pub request_id: u64,
    pub project_generation: u64,
    pub revision: u64,
    pub owner: SamplerParameterOwner,
    pub device: hex_project::DeviceId,
    pub edit: SamplerSliceAction,
    pub cancel: Arc<AtomicBool>,
}
/// Atomic Classic loop window shift (moves start and end together in one Undo step).
#[derive(Clone, Debug)]
pub struct SamplerLoopRegionEdit {
    pub request_id: u64,
    pub project_generation: u64,
    pub revision: u64,
    pub owner: SamplerParameterOwner,
    pub device: hex_project::DeviceId,
    pub loop_start: u64,
    pub loop_end: u64,
    pub cancel: Arc<AtomicBool>,
}
/// Clear a loaded sampler back to its explicit empty state in one Undo step.
#[derive(Clone, Debug)]
pub struct SamplerClearEdit {
    pub request_id: u64,
    pub project_generation: u64,
    pub revision: u64,
    pub owner: SamplerParameterOwner,
    pub device: hex_project::DeviceId,
    pub cancel: Arc<AtomicBool>,
}
/// One captured existing-device source replacement; all file work stays on control.
#[derive(Clone, Debug)]
pub struct SamplerReplacementEdit {
    pub request_id: u64,
    pub project_generation: u64,
    pub revision: u64,
    pub owner: hex_project::InstrumentAssetOwner,
    pub device: hex_project::DeviceId,
    pub expected_state: hex_lattice_contract::NativeDeviceState,
    pub path: PathBuf,
    pub cancel: Arc<AtomicBool>,
}
/// One captured canonical MIDI composition command, never retargeted by UI selection.
#[derive(Debug)]
pub struct SamplerMidiEdit {
    pub request_id: u64,
    pub project_generation: u64,
    pub revision: u64,
    pub command: Box<Command>,
    pub cancel: Arc<AtomicBool>,
}
/// Global history intent bound to one project revision, never to UI selection.
#[derive(Clone, Debug)]
pub struct SamplerHistoryEdit {
    pub request_id: u64,
    pub project_generation: u64,
    pub revision: u64,
    pub redo: bool,
    pub cancel: Arc<AtomicBool>,
}
