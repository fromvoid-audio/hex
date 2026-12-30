//! Canonical device identity and provider state; preparation stays outside the model.
//!
//! # Serial host-unit extension contract
//!
//! This is the selected extension boundary, not a claim that nested devices are
//! processed. `Device` and `DeviceSnapshot` retain bounded serial membership;
//! the engine's
//! `compile::prepare_source_instruments` also refuses multi-device sources.
//! Parallel Audio Rack branches and reusable modulation remain separate owners.
//!
//! A serial unit is one existing `Device` followed by its contiguous child units
//! in the canonical owner chain. Each node stores its stable parent identity;
//! bounded preorder validation avoids a second registry and preserves existing
//! identity, automation, capacity and provider-state codecs. Keep the suffix in
//! the canonical model, not in opaque provider payloads, a UI tree, or a second Rack registry. Signal order is
//! processor then children in preorder, followed by the next sibling. This does
//! not introduce parallel branches, another instrument position or MIDI routing.
//! Session/engine provider admission permits compatible effects as children;
//! additional generators and unsupported provider resources must refuse.
//!
//! Each authored node has one globally unique `DeviceId`. Moves within an owner
//! preserve the entire subtree and identities; copies reserve fresh identities
//! and remap internal references atomically. Reject self/descendant insertion,
//! duplicate/missing identities, stale anchors and unsupported owner transfers.
//! A retained-source definition is counted once, never once per track binding.
//! Its immutable binding views must still be replaced together by
//! `Project::edit_device` / `edit_source_device`, not mutated independently.
//!
//! Bound depth to eight nodes including the root. Count every descendant against
//! the existing owning-chain and global device budgets: 224 local/Main/Return
//! effect nodes, or 225 nodes in a source including its designated instrument.
//! Do not raise those budgets by nesting. Validate depth, counts, identity ranges
//! and checked payload/resource quotes before allocation or partial mutation.
//! Provider-internal Rack resources retain their own admission/accounting; they
//! are not extra free capacity hidden in a serial node.
//!
//! Existing state/bypass/comparison/automation queries, clipboard, snapshot and
//! edit paths must share a bounded canonical traversal/location contract. Extend
//! `DeviceChainOwner` only with real supported owners/child destinations. Do not
//! make unrelated callers decode a provider payload to locate a child. A first
//! model/storage increment must include an engine refusal gate for unsupported
//! nonempty units; silently preparing only the parent is never an intermediate
//! implementation. Allocate a fresh storage schema at implementation time,
//! preserve earlier flat snapshots as empty suffixes, and refuse future/malformed
//! trees without rewriting source files. The current storage ceiling is owned by
//! `hex-storage`, not by this module or an assumed next schema number.
//!
//! Authored `bypassed` remains local to each node. Effective bypass includes all
//! ancestors: an effect unit passes its dry input around the entire suffix; an
//! instrument unit produces no source output. Child switches/settings remain
//! authored and recover when the ancestor is enabled. Flattened preparation may
//! reuse existing serial processors and bypass machinery, but must propagate
//! that effective state, PDC, stable parameter targets and resource custody.
//! Preparation/publication is all-or-nothing through the existing session,
//! engine and audio candidate owners; callbacks acquire no new tree ownership.
//!
//! NativeSource processing is a distinct runtime increment. The singleton-only
//! binding and preparation guards must not be relaxed merely because children
//! are now representable. The complete source unit must run once for its merged
//! MIDI contributors and deliver audio only to its explicit receiver; local track
//! processing stays separate. Cover Arrangement and Session together before
//! admitting a bound instrument's nonempty suffix.
//!
//! Portable presets capture the authored unit: provider states, each node's
//! A/B bank, host gains, authored power, children and supported host macros,
//! modulators and mappings. Song automation, source/track bindings, receiver,
//! transport and live DSP instances are not portable unit state. Internal targets
//! use relative identities remapped on insertion; unavailable external mappings
//! refuse rather than silently retarget. Asset references in every provider/A/B
//! variant need retained media capture and destination remapping, reusing the
//! clipboard/resource owners, not temporary original-project IDs or file paths.
//!
//! The existing preset schemas 1/2 stay state-only operations: loading one into
//! an existing unit must retain its children, host gains and power as today's
//! state replacement does. Fresh legacy insertion creates an ordinary empty
//! suffix. A new full-unit envelope uses a new schema and explicit structural
//! replacement, preserving the target root identity and allocating new child
//! identities in one prepared history transaction. Reuse DeviceInitialization
//! and worker preset/default publication; do not apply children piecemeal or
//! claim future modulation/provider capabilities from an empty serialized stub.
use crate::{Command, DeviceCommand, DeviceId, Invalid, Project, TrackId};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};

#[cfg(test)]
#[path = "device_unit_order_tests.rs"]
mod unit_order_tests;
#[path = "device_unit_parent.rs"]
mod unit_parent;
#[cfg(test)]
#[path = "device_unit_removal_tests.rs"]
mod unit_removal_tests;
#[cfg(test)]
#[path = "device_unit_track_tests.rs"]
mod unit_track_tests;

/// Keep the full track/return inventory plus instruments within 16-bit indices.
/// Only the actual chain is stored and charged to playback.
pub const MAX_DEVICES_PER_TRACK: usize = 224;
/// Maximum number of pre-instrument native MIDI processors chained on one ordinary track.
pub const MAX_MIDI_PROCESSORS_PER_TRACK: usize = 8;
pub const MAX_DEVICES: usize = crate::MAX_TRACKS * (MAX_DEVICES_PER_TRACK + 1)
    + crate::MAX_RETURN_TRACKS * MAX_DEVICES_PER_TRACK;
/// The plain sine instrument that only test builds register.
pub const TEST_INSTRUMENT_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.test.sine");

/// State for [`TEST_INSTRUMENT_TYPE_ID`]. For tests only.
pub fn test_instrument_state() -> Result<NativeDeviceState, Invalid> {
    NativeDeviceState::new(TEST_INSTRUMENT_TYPE_ID, 1, Vec::new())
        .map_err(|_| Invalid("could not construct test instrument state"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub(crate) modulation: crate::DeviceModulation,
    pub(crate) parent: Option<DeviceId>,
    pub(crate) automation: Vec<crate::DeviceAutomation>,
    /// `automation` with the lanes of the tracks inside this group added. Derived.
    pub(crate) combined_automation: Option<std::sync::Arc<Vec<crate::DeviceAutomation>>>,
    pub(crate) id: DeviceId,
    pub(crate) state: NativeDeviceState,
    pub(crate) bypassed: bool,
    pub(crate) comparison: Option<crate::DeviceComparison>,
}
impl Device {
    /// An effect inserted before another effect is its sibling. A new root
    /// between a parent and its descendants would split the serial unit.
    /// At an instrument or section boundary the next effect is always a root.
    pub(crate) fn insert_serial_leaf(
        chain: &mut Vec<Self>,
        index: usize,
        id: DeviceId,
        state: NativeDeviceState,
    ) {
        let mut device = Self::fresh_serial_leaf(id, state);
        device.parent = chain.get(index).and_then(Self::parent);
        chain.insert(index, device);
    }

    pub(crate) fn fresh_serial_leaf(id: DeviceId, state: NativeDeviceState) -> Self {
        Self {
            modulation: Default::default(),
            parent: None,
            automation: Vec::new(),
            combined_automation: None,
            id,
            state,
            bypassed: false,
            comparison: None,
        }
    }

    pub fn modulation(&self) -> &crate::DeviceModulation {
        &self.modulation
    }
    /// Serial-unit parent in this canonical chain; `None` identifies a root.
    pub fn parent(&self) -> Option<DeviceId> {
        self.parent
    }
    pub fn id(&self) -> DeviceId {
        self.id
    }
    pub fn state(&self) -> &NativeDeviceState {
        &self.state
    }
    pub fn bypassed(&self) -> bool {
        self.bypassed
    }
}

impl Project {
    /// Local editor and analyzer identity, scoped to the owning chain.
    pub const fn pad_device_key(pitch: u8, slot: u8) -> u64 {
        u64::MAX - u16::from_be_bytes([pitch, slot]) as u64
    }

    /// Detached model for a device editor embedded in the current rack.
    /// The ID is only a widget/cache key. It is outside this project's allocated
    /// range and cannot target a project edit. Persist changes via the rack.
    pub fn preview_pad_device(
        &self,
        pitch: u8,
        slot: u8,
        state: NativeDeviceState,
    ) -> Option<Device> {
        let key = Self::pad_device_key(pitch, slot);
        (key > self.next_identity()).then(|| Device::fresh_serial_leaf(DeviceId(key), state))
    }

    /// Control-side, history-free preview of an existing device-state edit.
    /// Reuse the canonical command implementation on an isolated metadata copy;
    /// this grants no media/runtime/source ownership or identity reservation.
    /// Commands that change routing, identity or other model owners refuse.
    pub fn preview_device_edit(&self, command: &Command) -> Result<Self, Invalid> {
        if !matches!(
            command.as_device(),
            Some(DeviceCommand::ReplaceDeviceState { .. } | DeviceCommand::ManualDeviceEdit { .. })
        ) {
            return Err(Invalid("command has no device-state preview"));
        }
        let mut candidate = self.clone();
        candidate.apply(command.clone())?;
        candidate.validate_device_modulation()?;
        Ok(candidate)
    }
}

mod apply;
#[cfg(test)]
mod out_section_tests;
mod reorder;
#[cfg(test)]
mod tests;

pub(crate) use apply::apply;
use reorder::move_local_unit;
pub(crate) use reorder::move_serial_unit;
