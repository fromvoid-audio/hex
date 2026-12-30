//! Track, return, main, nested, and native-source device, instrument, and modulation commands.
use super::{InstrumentAssetOwner, InstrumentLoadDestination};
use crate::{AssetId, DeviceId, ReturnId, TrackId};
use std::path::PathBuf;

/// Builds the shape of older projects whose tracks share an instrument without
/// a group. Opening such a project moves the instrument to a group where that
/// keeps the sound, so tests still need the shape. The app cannot create it:
/// without the `linked-source-fixtures` feature this type has no values.
#[cfg(any(test, feature = "linked-source-fixtures"))]
#[derive(Debug, Clone)]
pub enum LinkedSourceEdit {
    /// Register an independent, currently unassigned native source chain.
    /// Exactly one device is designated as the instrument; other devices are
    /// source-owned processing, never copied from a track implicitly.
    CreateNativeSource {
        name: String,
        devices: Vec<hex_lattice_contract::NativeDeviceState>,
        instrument_index: usize,
    },
    /// Link this track to a singleton source, or unlink without deleting it.
    /// Additional linked tracks share the same immutable instrument instance.
    BindTrackSource {
        track: TrackId,
        source: Option<crate::SourceId>,
    },
    /// Select the sole track that emits a source's audio, or leave it unselected.
    /// A selected track must already be linked to this source.
    SetNativeSourceReceiver {
        source: crate::SourceId,
        track: Option<TrackId>,
    },
    RenameNativeSource {
        source: crate::SourceId,
        name: String,
    },
    /// Explicit authored-state deletion. The source must be unlinked from every track.
    RemoveNativeSource(crate::SourceId),
}

#[cfg(not(any(test, feature = "linked-source-fixtures")))]
#[derive(Debug, Clone)]
pub enum LinkedSourceEdit {}

#[cfg(any(test, feature = "linked-source-fixtures"))]
impl From<LinkedSourceEdit> for super::Command {
    fn from(edit: LinkedSourceEdit) -> Self {
        DeviceCommand::LinkedSource(edit).into()
    }
}

#[derive(Debug, Clone)]
pub enum DeviceCommand {
    RecallTrackSound {
        track: TrackId,
        slot: crate::DeviceVariant,
        only: Option<DeviceId>,
    },
    CaptureTrackSound {
        track: TrackId,
        slot: crate::DeviceVariant,
        overwrite: bool,
    },
    /// Initialize active and A/B state as one edit through existing constructors.
    InitializeDevice(Box<crate::DeviceInitialization>),
    /// Test fixture only. The payload has no values in the app.
    LinkedSource(LinkedSourceEdit),
    /// Insert an opaque effect state on the singleton Main bus. Preparation
    /// validates provider class before a Session history transaction commits.
    InsertMainDevice {
        before: Option<DeviceId>,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Replace one exact top-level Main effect with a fresh authored identity.
    ReplaceMainDevice {
        replacing: DeviceId,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Reorder within Main; cross-owner moves retain their existing commands.
    MoveMainDevice {
        device: DeviceId,
        before: Option<DeviceId>,
    },
    InsertDevice {
        track: TrackId,
        before: Option<DeviceId>,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Replace one direct effect on an ordinary track with a fresh identity.
    /// The local ordinal and the separately authored instrument gap survive.
    ReplaceTrackDevice {
        track: TrackId,
        replacing: DeviceId,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Insert one bounded pre-instrument native MIDI processor on an ordinary track.
    InsertMidiProcessor {
        track: TrackId,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Remove the pre-instrument native MIDI processor from an ordinary track.
    RemoveMidiProcessor {
        track: TrackId,
    },
    /// Replace the pre-instrument native MIDI processor on an ordinary track with a fresh identity.
    ReplaceTrackMidiProcessor {
        track: TrackId,
        replacing: DeviceId,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Fill a removed native instrument slot with a new stable device identity.
    InsertInstrument {
        track: TrackId,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Browser instrument load: fill the empty slot (`replacing: None`) or replace
    /// the captured current instrument, and rename an automatic-named track to
    /// `device_name` in the same edit. See `track_name` for the naming policy.
    LoadInstrument {
        track: TrackId,
        replacing: Option<DeviceId>,
        state: hex_lattice_contract::NativeDeviceState,
        device_name: String,
    },
    RemoveInstrument {
        track: TrackId,
    },
    /// Replace the exact instrument on its receiving track with a fresh device identity.
    /// The source binding and effects survive, and the track's instrument comes first.
    ReplaceTrackInstrument {
        track: TrackId,
        replacing: DeviceId,
        state: hex_lattice_contract::NativeDeviceState,
    },
    RemoveDevice(DeviceId),
    MoveDevice {
        device: DeviceId,
        track: TrackId,
        before: Option<DeviceId>,
    },
    /// Move any effect or the optional instrument in the canonical ordered
    /// chain. Effects and an instrument can cross tracks when the destination
    /// has capacity and, for an instrument, an empty slot. `before` may identify
    /// either node class on the destination; `None` appends.
    MoveTrackDevice {
        device: DeviceId,
        track: TrackId,
        before: Option<DeviceId>,
    },
    /// Append a selection from another track in canonical source order as one edit.
    MoveTrackDevices {
        source: TrackId,
        selected: crate::DeviceSelectionIds,
        destination: TrackId,
    },
    /// Move the selected units together to a gap in their current chain.
    ReorderDevices {
        owner: crate::DeviceChainOwner,
        selected: crate::DeviceSelectionIds,
        before: Option<DeviceId>,
    },
    /// Insert an effect into an explicit chain section (`Main` or `Out`).
    /// `before: Some(id)` inserts a sibling of the anchor. `None` appends
    /// a root at the end of `section`.
    InsertDeviceInSection {
        owner: crate::DeviceChainOwner,
        section: crate::DeviceChainSection,
        before: Option<DeviceId>,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Move selected units together to a gap inside an explicit section (`Main` or `Out`),
    /// allowing intra-section reorder and cross-section moves within one owner.
    ReorderDevicesInSection {
        owner: crate::DeviceChainOwner,
        section: crate::DeviceChainSection,
        selected: crate::DeviceSelectionIds,
        before: Option<DeviceId>,
    },
    /// Insert captured devices into an explicit chain section (`Main` or `Out`).
    PasteDevicesInSection {
        clipboard: std::sync::Arc<crate::DeviceClipboard>,
        owner: crate::DeviceChainOwner,
        section: crate::DeviceChainSection,
        before: Option<DeviceId>,
    },
    /// Move a complete unit within one retained source, keeping its parent.
    /// The designated instrument moves with its children. None appends; invalid
    /// membership placement must stay inside the owning chain.
    MoveNativeSourceDevice {
        source: crate::SourceId,
        device: DeviceId,
        before: Option<DeviceId>,
    },
    /// Create a fresh last child of a local/Main/Return effect or an unbound
    /// retained source parent in one candidate. Bound source edits still refuse.
    InsertNestedDevice {
        parent: DeviceId,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Wrap complete sibling effect units at the first selected position.
    GroupDevices {
        selected: crate::DeviceSelectionIds,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Attach a complete local/Main/Return effect unit as the parent's last
    /// child. None detaches it immediately after its former top-level unit.
    /// Unbound source units use the same rule. An unchanged parent is a no-op;
    /// bound source edits and foreign parents refuse.
    ReparentDevice {
        device: DeviceId,
        parent: Option<DeviceId>,
    },
    /// Replace a complete validated module/route bank in one history edge.
    ReplaceDeviceModulation {
        device: DeviceId,
        modulation: crate::DeviceModulation,
    },
    /// One explicit manual edit selects base only for touched retained lanes.
    /// Ordinary state/preset/comparison replacements retain their read selection.
    ManualDeviceEdit {
        device: DeviceId,
        state: hex_lattice_contract::NativeDeviceState,
        targets: Vec<hex_lattice_contract::DeviceAutomationTarget>,
    },
    ReplaceDeviceState {
        device: DeviceId,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Atomically replace opaque device state and reserve fresh identities.
    /// Expected source, active A/B slot and allocator cursor prevent stale UI edits overwriting
    /// another edit; history preserves the allocator high-water mark on undo.
    ReplaceDeviceStateWithIdentityReservation {
        /// None preserves inventory; Some atomically replaces it after an exact
        /// authored-inventory comparison, without inferring provider-ID mappings.
        automation: Option<crate::DeviceAutomationReplacement>,
        device: DeviceId,
        expected_state: hex_lattice_contract::NativeDeviceState,
        expected_variant: crate::DeviceVariant,
        state: hex_lattice_contract::NativeDeviceState,
        expected_next_id: u64,
        reserved_ids: u64,
    },
    SetDeviceBypass {
        device: DeviceId,
        bypassed: bool,
    },
    /// Set bypass state on multiple existing devices as one atomic history edit.
    SetDevicesBypass {
        devices: Vec<DeviceId>,
        bypassed: bool,
    },
    /// Toggle the device's current canonical bypass state as one history edit.
    ToggleDeviceBypass {
        device: DeviceId,
    },
    /// Compare provider settings without changing bypass, routing or host trims.
    CompareDevice {
        device: DeviceId,
        expected: crate::DeviceVariant,
        action: crate::DeviceComparisonAction,
    },
    /// Restore a validated complete comparison pair (for current-format presets).
    ReplaceDeviceComparison {
        device: DeviceId,
        state: hex_lattice_contract::NativeDeviceState,
        comparison: Option<crate::DeviceComparison>,
    },
    InsertReturnDevice {
        return_track: ReturnId,
        before: Option<DeviceId>,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Replace one exact top-level Return effect with a fresh authored identity.
    ReplaceReturnDevice {
        return_track: ReturnId,
        replacing: DeviceId,
        state: hex_lattice_contract::NativeDeviceState,
    },
    MoveReturnDevice {
        device: DeviceId,
        before: Option<DeviceId>,
    },
    /// Remove one validated chain selection as one history edit.
    RemoveDevices {
        owner: crate::DeviceChainOwner,
        selected: crate::DeviceSelectionIds,
    },
    /// Insert captured devices with fresh identities and complete authored state.
    PasteDevices {
        clipboard: std::sync::Arc<crate::DeviceClipboard>,
        owner: crate::DeviceChainOwner,
        before: Option<DeviceId>,
    },
    /// Original device source. Conversion metadata describes the expected clip
    /// playback shape; this command does not materialize a converted derivative.
    ImportDeviceAsset {
        path: PathBuf,
        sample_rate: u32,
        frames: u64,
    },
    /// One prepared import binds the source to a new instrument on an existing
    /// or newly inserted track. Exact replacements use the native placement rule.
    /// The unbound state template has no asset references; the new source
    /// ID is bound inside this candidate, never predicted by a UI caller.
    ImportDeviceAssetIntoNewInstrument {
        destination: InstrumentLoadDestination,
        path: PathBuf,
        sample_rate: u32,
        frames: u64,
        state: hex_lattice_contract::NativeDeviceState,
        source_slot: hex_lattice_contract::DeviceAssetSlot,
    },
    /// Atomically import an original source and bind or rebind an existing instrument.
    /// Captured identity/state/provider must still match; no IDs are predicted.
    ImportDeviceAssetReplacingInstrument {
        owner: InstrumentAssetOwner,
        device: DeviceId,
        expected_state: hex_lattice_contract::NativeDeviceState,
        path: PathBuf,
        sample_rate: u32,
        frames: u64,
        state: hex_lattice_contract::NativeDeviceState,
        source_slot: hex_lattice_contract::DeviceAssetSlot,
    },
    /// Atomically import an original device source and replace one existing
    /// device's state (e.g. a Drum Rack pad sample drop) in a single canonical
    /// history step. Captured device state and next asset identity must match
    /// exactly so stale targets or concurrent edits fail cleanly without
    /// mutating prior pads or media.
    ImportDeviceAssetForDeviceState {
        device: DeviceId,
        expected_state: hex_lattice_contract::NativeDeviceState,
        path: PathBuf,
        sample_rate: u32,
        frames: u64,
        expected_asset: AssetId,
        next_state: hex_lattice_contract::NativeDeviceState,
    },
}
