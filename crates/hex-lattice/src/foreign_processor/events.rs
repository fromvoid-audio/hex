//! Foreign MIDI note/expression event buffers and the `ForeignProcessors` callback contract.

use super::ForeignProcessorNode;
use crate::{
    DeviceContractError, NativeInstrumentClock, StereoFrame, foreign::ForeignModulationSamples,
};
use hex_lattice_contract::ForeignParameterPoint;

/// The MIDI message carried by a foreign instrument note or expression event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForeignNoteKind {
    On,
    Off,
    PolyPressure,
    /// Channel Control Change (`pitch` = cc 0..=127, `value` = data 0..=127).
    ControlChange,
    /// Channel 14-bit Pitch Bend (`pitch` = 7-bit LSB, `value` = 7-bit MSB).
    PitchBend,
    /// Channel Pressure / Aftertouch (`value` = pressure 0..=127, 2-byte MIDI).
    ChannelPressure,
}

impl ForeignNoteKind {
    pub fn gate(on: bool) -> Self {
        if on { Self::On } else { Self::Off }
    }
}

/// One MIDI 1.0 note or expression event at an offset within the supplied render segment.
/// The caller owns note scheduling and sends release events through the same
/// endpoint as the matching note-on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForeignNote {
    pub frame: u16,
    pub channel: u8,
    pub pitch: u8,
    pub kind: ForeignNoteKind,
    /// Seven-bit note velocity, polyphonic/channel pressure, CC value, or pitch-bend MSB.
    pub value: u8,
    /// Graph-assigned identity shared by the onset, its pressure and its release.
    pub note_id: Option<std::num::NonZeroU32>,
    /// True for live monitored hardware or computer-keyboard input; false for
    /// sequenced clip playback.
    pub is_live: bool,
}

impl ForeignNote {
    /// Construct a MIDI 1.0 Control Change event (`0xBn cc value`).
    pub const fn control_change(
        frame: u16,
        channel: u8,
        cc: u8,
        value: u8,
        note_id: Option<std::num::NonZeroU32>,
        is_live: bool,
    ) -> Self {
        Self {
            frame,
            channel,
            pitch: cc,
            kind: ForeignNoteKind::ControlChange,
            value,
            note_id,
            is_live,
        }
    }

    /// Construct a MIDI 1.0 14-bit Pitch Bend event (`0xEn lsb msb`) from signed
    /// `-8192..=8191` (`0` = center `0x2000`).
    pub fn pitch_bend(
        frame: u16,
        channel: u8,
        bend: i16,
        note_id: Option<std::num::NonZeroU32>,
        is_live: bool,
    ) -> Self {
        let raw = (i32::from(bend).clamp(-8192, 8191) + 8192) as u16;
        Self {
            frame,
            channel,
            pitch: (raw & 0x7f) as u8,
            kind: ForeignNoteKind::PitchBend,
            value: ((raw >> 7) & 0x7f) as u8,
            note_id,
            is_live,
        }
    }

    /// Construct a MIDI 1.0 Channel Pressure event (`0xDn pressure`).
    pub const fn channel_pressure(
        frame: u16,
        channel: u8,
        value: u8,
        note_id: Option<std::num::NonZeroU32>,
        is_live: bool,
    ) -> Self {
        Self {
            frame,
            channel,
            pitch: 0,
            kind: ForeignNoteKind::ChannelPressure,
            value,
            note_id,
            is_live,
        }
    }
}

/// Maximum MIDI output events drained from one foreign processor per segment
/// (matching `hex_plugin_host::transport::MAX_EVENTS`).
pub const MAX_FOREIGN_OUTPUT_NOTES: usize = 64;

/// Fixed-capacity, allocation-free buffer of MIDI events emitted by a foreign
/// processor during one render segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForeignOutputEvents {
    events: [ForeignNote; MAX_FOREIGN_OUTPUT_NOTES],
    len: usize,
}

impl Default for ForeignOutputEvents {
    fn default() -> Self {
        Self::new()
    }
}

impl ForeignOutputEvents {
    const EMPTY_NOTE: ForeignNote = ForeignNote {
        frame: 0,
        channel: 0,
        pitch: 0,
        kind: ForeignNoteKind::Off,
        value: 0,
        note_id: None,
        is_live: false,
    };

    pub const fn new() -> Self {
        Self {
            events: [Self::EMPTY_NOTE; MAX_FOREIGN_OUTPUT_NOTES],
            len: 0,
        }
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_slice(&self) -> &[ForeignNote] {
        &self.events[..self.len]
    }

    pub fn push(&mut self, note: ForeignNote) -> bool {
        if self.len >= MAX_FOREIGN_OUTPUT_NOTES {
            return false;
        }
        self.events[self.len] = note;
        self.len += 1;
        true
    }
}

/// Unique borrowed view of the host's already retained foreign endpoints.
/// Each call stages the next contiguous graph segment of one actual physical
/// callback. It must be bounded and free of allocation, I/O, waiting, waking,
/// owning-handle destruction or native DSP. Returned PCM is copied output from
/// the fixed pipeline; a missing/malformed reply is a failure, never replay.
///
/// This interface deliberately has no commit/dispatch method. Engine success
/// is not host delivery: the audio owner alone accepts pending input after the
/// complete final host-format conversion. Refusal permanently revokes the
/// epoch; consumed replies and foreign history cannot be rolled back. Bypass
/// still advances the same endpoint and returns aligned dry samples under its
/// unchanged declared latency. The view cannot transfer resource custody.
pub trait ForeignProcessors {
    /// True only when this endpoint applies the supplied host output trim to
    /// active wet output itself and returns post-trim PCM. The host must not
    /// apply it a second time. Steady bypass output is untrimmed aligned dry;
    /// an endpoint may transition between the two while keeping them aligned.
    fn returns_post_trim(&self, _node: ForeignProcessorNode<'_>) -> bool {
        false
    }
    fn process_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError>;
    /// Stage provider parameter points through the same segment/source and
    /// final host acceptance as PCM. Providers validate raw IDs and metadata;
    /// this data cannot grant resource custody or mutate canonical state.
    /// Hosts without this capability must refuse nonempty input explicitly.
    fn process_segment_with_parameters(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        parameters: &[ForeignParameterPoint],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        if parameters.is_empty() && node.automation.is_none() {
            self.process_segment(node, frame_offset, frames, clock)
        } else {
            self.reject_callback();
            frames.fill([0.0; 2]);
            Err(DeviceContractError::ForeignProcessingUnavailable)
        }
    }
    /// Stage a dense value lane through the same endpoint and host acceptance
    /// as PCM. Values are normalized f64 at the supplied segment's offsets.
    /// Hosts without the exact reservation must refuse before dispatch.
    fn process_segment_with_modulation(
        &mut self,
        _node: ForeignProcessorNode<'_>,
        _frame_offset: usize,
        frames: &mut [StereoFrame],
        _lane: ForeignModulationSamples<'_>,
        _clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.reject_callback();
        frames.fill([0.0; 2]);
        Err(DeviceContractError::ForeignProcessingUnavailable)
    }
    /// Stage one or more modulated continuous parameter lanes (and optional
    /// ordered note events for VST3 instruments) through the same endpoint and
    /// host acceptance as PCM. Single-lane audio effects default to
    /// `process_segment_with_modulation` for backwards compatibility.
    fn process_segment_with_modulations(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        lanes: &[ForeignModulationSamples<'_>],
        notes: &[ForeignNote],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        if lanes.len() == 1 && notes.is_empty() {
            return self.process_segment_with_modulation(
                node,
                frame_offset,
                frames,
                lanes[0],
                clock,
            );
        }
        self.reject_callback();
        frames.fill([0.0; 2]);
        Err(DeviceContractError::ForeignProcessingUnavailable)
    }
    /// Stage ordered note events along with the segment. Like PCM, staged
    /// events become visible to the worker only after host acceptance.
    fn process_segment_with_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        parameters: &[ForeignParameterPoint],
        notes: &[ForeignNote],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        if notes.is_empty() {
            self.process_segment_with_parameters(node, frame_offset, frames, parameters, clock)
        } else {
            self.reject_callback();
            frames.fill([0.0; 2]);
            Err(DeviceContractError::ForeignProcessingUnavailable)
        }
    }
    /// Stage main stereo audio alongside an aligned external stereo sidechain
    /// key segment (for VST3 `kAux` sidechain input buses). Endpoints without
    /// sidechain transport fall back to ordinary parameter/PCM staging.
    fn process_segment_with_sidechain(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        _sidechain: &[StereoFrame],
        parameters: &[ForeignParameterPoint],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.process_segment_with_parameters(node, frame_offset, frames, parameters, clock)
    }
    /// Drain validated MIDI output events emitted by `node` during the most
    /// recently staged segment of the current callback, in sample-offset order.
    /// Endpoints without MIDI output routing leave `out` untouched and return `Ok(0)`.
    fn drain_output_notes(
        &mut self,
        _node: ForeignProcessorNode<'_>,
        _out: &mut ForeignOutputEvents,
    ) -> Result<usize, DeviceContractError> {
        Ok(0)
    }
    /// Copy one discrete auxiliary stereo output bus (`bus_index >= 1`) produced
    /// by `node` during the most recently staged segment starting at `frame_offset`
    /// into `dst`.
    ///
    /// Returns `Ok(true)` when `bus_index` is an active auxiliary output for `node`
    /// and every frame of `dst` was written; returns `Ok(false)` (leaving `dst`
    /// untouched) when this endpoint has no active auxiliary output at `bus_index`.
    /// Endpoints without discrete multi-output transport return `Ok(false)`.
    fn read_auxiliary_output(
        &mut self,
        _node: ForeignProcessorNode<'_>,
        _bus_index: usize,
        _frame_offset: usize,
        _dst: &mut [StereoFrame],
    ) -> Result<bool, DeviceContractError> {
        Ok(false)
    }
    /// Read an accepted drain observation from this exact retained endpoint.
    /// Pending zeros must not advance the proof; pending renewed input must
    /// invalidate it. Missing/unknown/revoked endpoints return false. This query
    /// stages no work and grants no endpoint destruction/return authority.
    fn committed_tail_is_drained(&self, _node: ForeignProcessorNode<'_>) -> bool {
        false
    }
    /// Queue-independent, idempotent revocation of all staged foreign work for
    /// this physical callback. No native teardown/join may run on this lane.
    fn reject_callback(&mut self);
}

/// Explicit context for renderers without admitted foreign endpoints. A
/// foreign node refuses instead of silently bypassing its required processing.
pub struct RefuseForeign;
impl ForeignProcessors for RefuseForeign {
    fn process_segment(
        &mut self,
        _node: ForeignProcessorNode<'_>,
        _frame_offset: usize,
        _frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        Err(DeviceContractError::ForeignProcessingUnavailable)
    }
    fn reject_callback(&mut self) {}
}
