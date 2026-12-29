//! Track, return-bus, mixer, mark-type, transport, and project-setting commands.
use super::{CapturedNoteBatch, Command, TrackDeviceSlot};
use crate::{AssetId, ReturnId, TrackId};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum TrackCommand {
    /// Insert a muted recording track routed to the destination above which it sits.
    AddTakeLane {
        target: TrackId,
    },
    /// Apply an edit so any track newly created inside or moved into a group
    /// automatically inherits that group's color in the same history step.
    WithAutoGroupColor(Box<Command>),
    /// One retrospective performance, prepared and committed in a single history step.
    RetrospectiveCapture {
        commands: Vec<Command>,
        session_notes: Option<CapturedNoteBatch>,
    },
    /// Group selected subtrees in display order at the last member's position
    /// and parent. A selected ancestor owns the position of its descendants.
    GroupTracks {
        tracks: crate::TrackSelectionIds,
        name: String,
    },
    /// Remove the group bus, retaining ordered children under its former parent.
    UngroupTrack(TrackId),
    /// Move complete subtrees to an explicitly captured parent/child boundary.
    ReparentTracks {
        tracks: crate::TrackSelectionIds,
        destination: crate::TrackDestination,
    },
    /// Duplicate the complete selected subtrees after their last source root.
    DuplicateTracks {
        tracks: crate::TrackSelectionIds,
        without_clips: bool,
    },
    /// Replace validated project tuning and audition settings in one history step.
    SetTuning(hex_tuning::ProjectTuning),
    EditGroove(crate::GrooveEdit),
    SetTrackColor {
        track: TrackId,
        color: crate::ElementColor,
    },
    /// Copy a group's color to every descendant track in its subtree in one
    /// undoable edit. Rejects missing or non-group targets before mutation.
    ApplyGroupColorToTracks(TrackId),
    /// Toggle or paint an Arrangement mark range across the selected tracks.
    ToggleTrackFocalRange {
        tracks: Vec<TrackId>,
        start: crate::BeatTime,
        end: crate::BeatTime,
        mark_type: crate::FocalMarkTarget,
    },
    /// Remove any Arrangement mark overlap across `[start, end)` on one track.
    RemoveTrackFocalRange {
        track: TrackId,
        start: crate::BeatTime,
        end: crate::BeatTime,
    },
    /// Clear just this type on one track, keeping the project catalog intact.
    ClearTrackMarks {
        track: TrackId,
        mark_type: crate::MarkTypeId,
    },
    /// Seed starter mark types when a project has none.
    SeedDefaultMarkTypes,
    /// Add a new project-level mark type.
    AddMarkType {
        name: String,
        color: crate::ElementColor,
    },
    /// Rename or recolor an existing project-level mark type.
    UpdateMarkType {
        mark_type: crate::MarkTypeId,
        name: String,
        color: crate::ElementColor,
    },
    /// Remove a project-level mark type and every track mark range using it.
    RemoveMarkType(crate::MarkTypeId),
    /// One prepared history operation creates a normal hybrid track with a device.
    InsertTrackWithDevice {
        name: String,
        before_track: Option<TrackId>,
        slot: TrackDeviceSlot,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Create a loaded pad and connect its MIDI input and audio output in one edit.
    InsertDrumPad {
        rack: TrackId,
        receive_note: u8,
        play_note: u8,
        name: String,
        state: hex_lattice_contract::NativeDeviceState,
    },
    /// Move to another key on the same rack, swapping if occupied. A copy
    /// requires an empty destination and owns new source and device IDs.
    TransferDrumPad {
        track: TrackId,
        receive_note: u8,
        copy: bool,
    },
    SetDrumPadPlayNote {
        track: TrackId,
        play_note: u8,
    },
    /// Like `InsertTrackWithDevice`, with an automatic name: `device_name` for an
    /// instrument slot, otherwise the model-owned default name.
    InsertDefaultTrackWithDevice {
        before_track: Option<TrackId>,
        slot: TrackDeviceSlot,
        state: hex_lattice_contract::NativeDeviceState,
        device_name: String,
    },
    /// Create an automatically named device-bearing track with finite linear gain in `0..=2`.
    InsertDefaultTrackWithDeviceAndGain {
        before_track: Option<TrackId>,
        slot: TrackDeviceSlot,
        state: hex_lattice_contract::NativeDeviceState,
        device_name: String,
        gain: f32,
    },
    /// Freeze an ordinary track by adopting a newly rendered project-rate WAV asset,
    /// leaving all original clips, MIDI, instrument, devices, and automation intact.
    FreezeTrack {
        track: TrackId,
        path: PathBuf,
        start: u64,
        duration: u64,
        frames: u64,
    },
    /// Freeze an ordinary track using an already registered project-rate asset.
    FreezeTrackWithAsset {
        track: TrackId,
        asset: AssetId,
        start: u64,
        duration: u64,
    },
    /// Unfreeze a frozen track, restoring live playback of its untouched original content.
    UnfreezeTrack {
        track: TrackId,
    },
    AddReturnTrack {
        name: String,
    },
    /// Create a return bus with finite linear gain in `0..=2` in one edit.
    AddReturnTrackWithGain {
        name: String,
        gain: f32,
    },
    RemoveReturnTrack(ReturnId),
    RenameReturnTrack {
        return_track: ReturnId,
        name: String,
    },
    ReturnGain {
        return_track: ReturnId,
        gain: f32,
    },
    SetReturnPreFader {
        return_track: ReturnId,
        pre_fader: bool,
    },
    /// Invert the current bus state when applied, even if earlier edits are pending.
    ToggleReturnMute(ReturnId),
    ReturnMute {
        return_track: ReturnId,
        muted: bool,
    },
    /// Zero removes the sparse send; positive levels use the linear 0..2 domain.
    SetReturnSend {
        track: TrackId,
        return_track: ReturnId,
        gain: f32,
    },
    /// Insert complete captured tracks in canonical order with fresh identities.
    PasteTracks {
        clipboard: std::sync::Arc<crate::TrackClipboard>,
        destination: crate::TrackDestination,
    },
    AddTrack {
        name: String,
    },
    /// Insert an empty hybrid track before a stable anchor, or append with None.
    InsertTrack {
        name: String,
        before_track: Option<TrackId>,
    },
    /// Insert an ordinary track named by the model (`track N`); the name stays
    /// automatic until the user renames it.
    InsertDefaultTrack {
        before_track: Option<TrackId>,
    },
    /// Insert an automatically named track with a validated initial linear gain.
    InsertDefaultTrackWithGain {
        destination: crate::TrackDestination,
        gain: f32,
    },
    /// Move a complete ordinary track before a stable anchor, or to the end
    /// with None. Already adjacent, self, and already-last drops are no-ops.
    /// Returns use distinct ReturnId owners and remain in their own partition;
    /// Main is not a Track. Neither can be addressed by this typed command.
    MoveTrackBefore {
        track: TrackId,
        before: Option<TrackId>,
    },
    /// Move complete selected ordinary tracks as one block in canonical order.
    /// A selected anchor or an already-adjacent block is a no-op. Identity-owned
    /// content, routing and automation remain attached; one history edit owns it.
    MoveTracksBefore {
        tracks: crate::TrackSelectionIds,
        before: Option<TrackId>,
    },
    RemoveTrack(TrackId),
    /// Remove explicit tracks through the existing cleanup as one history edit.
    RemoveTracks(Vec<TrackId>),
    /// Replace all prior assignments with one tag in one edit. Existing project colors win.
    AssignTrackTag {
        track: TrackId,
        tag: crate::TrackTag,
        color: crate::ElementColor,
    },
    SetTrackTags {
        track: TrackId,
        tags: Vec<crate::TrackTag>,
    },
    /// Set or clear a visual-only track-count warning limit (`1..=999`) on a
    /// group track. Has no effect on audio or on adding/moving tracks.
    SetGroupTrackLimit {
        track: TrackId,
        limit: Option<u16>,
    },
    RenameTrack {
        track: TrackId,
        name: String,
    },
    Gain {
        track: TrackId,
        gain: f32,
    },
    /// Change a bounded set of static track gains atomically in one history step.
    SetTrackGains {
        gains: Vec<(TrackId, f32)>,
    },
    /// Set original Hex stereo balance.
    Balance {
        track: TrackId,
        balance: f32,
    },
    MasterGain {
        gain: f32,
    },
    /// Set or clear the project-wide meter target gain in dBFS (`-60.0..=0.0`).
    SetTargetGain {
        target_db: Option<f32>,
    },
    /// Replace all project tempo points and retain musical clip onsets.
    /// Audio keeps its source processing; colliding tails are non-destructively
    /// cropped at the next placed clip's onset, preserving all clip identities.
    SetProjectTempo {
        tempo: crate::Tempo,
    },
    SetTempoPoint {
        beat: crate::BeatTime,
        tempo: crate::Tempo,
    },
    SetMeterPoint {
        beat: crate::BeatTime,
        meter: crate::Meter,
    },
    Mute {
        track: TrackId,
        muted: bool,
    },
    /// Toggle track solo. Exclusive solo clears other solos only when enabling.
    ToggleSolo {
        track: TrackId,
        exclusive: bool,
    },
    /// Toggle one frozen selection atomically. Mixed states enable every member;
    /// all-soloed members disable together. Exclusive enabling clears outsiders,
    /// while disabling preserves them. Stale membership refuses before mutation.
    ToggleSoloTracks {
        tracks: crate::TrackSelectionIds,
        exclusive: bool,
    },
    /// Toggle isolated solo for one frozen selection atomically: when the
    /// selection is already the exact set of soloed tracks, disables solo on
    /// all tracks; otherwise enables solo for the selection and disables solo
    /// for every other track. Stale membership refuses before mutation.
    IsolateSoloTracks {
        tracks: crate::TrackSelectionIds,
    },
    /// Disable solo on every soloed track atomically. Retains locked solos.
    ClearAllSolos,
    /// Toggle locked solo on one track. Enabling clears regular solo on that
    /// same track so child tracks can be audited cleanly inside a locked group.
    ToggleSoloLock {
        track: TrackId,
    },
    /// Toggle locked solo atomically across one frozen track selection. Mixed
    /// states enable lock on every member (clearing regular solo on those
    /// tracks); all-locked members unlock together. Stale membership refuses
    /// before mutation.
    ToggleSoloLockTracks {
        tracks: crate::TrackSelectionIds,
    },
    /// Toggle processing bypass on one track, disabling all non-instrument
    /// devices (audio effects and MIDI processor) while preserving individual
    /// device switches.
    ToggleProcessingBypass {
        track: TrackId,
    },
    /// Toggle processing bypass on the Main track, disabling all Main devices
    /// while preserving individual device switches.
    ToggleMainProcessingBypass,
    /// Toggle mono summing (`0.5 * (L + R)`) on the Main track output stage.
    ToggleMainMono,
    SetLoopRegion {
        start: u64,
        end: u64,
        enabled: bool,
    },
    ToggleLoopRegion,
    ClearLoopRegion,
    GainBy {
        track: TrackId,
        amount: f32,
    },
    BalanceBy {
        track: TrackId,
        amount: f32,
    },
    MasterGainBy {
        amount: f32,
    },
    ToggleMute(TrackId),
    /// Mute every explicit member if any is unmuted; otherwise unmute all.
    /// Reject stale membership before mutation; one command is one undo step.
    ToggleTracksMute(crate::TrackSelectionIds),
    /// Import a newly decoded audio asset and set it as the project's reference track.
    SetReferenceTrackWithAsset(Box<crate::ReferenceTrackAssetImport>),
    /// Set the project's reference track to an already-registered project asset.
    SetReferenceTrack {
        asset: AssetId,
        name: String,
    },
    /// Clear the project's stored reference track and its cue/loop slots.
    ClearReferenceTrack,
    /// Set the reference track level-matching gain trim in millidecibels (`-24000..=12000`).
    SetReferenceGain {
        gain_millidb: i32,
    },
    /// Capture a reference cue and select it in a single history entry.
    CaptureReferenceSlot {
        index: u8,
        slot: crate::ReferenceSlot,
    },
    /// Store, update, or clear one of the 4 reference track cue/loop slots (`0..4`).
    SetReferenceSlot {
        index: u8,
        slot: Option<crate::ReferenceSlot>,
    },
    /// Select or clear the active reference cue/loop slot (`None` or `Some(0..4)`).
    SetReferenceActiveSlot {
        slot: Option<u8>,
    },
}
