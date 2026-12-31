//! Audio clip, alias, fade, warp/pitch, bounce, asset, time-range, and session-grid commands.
use crate::{AssetId, ClipFade, ClipId, TrackId, TrimEdge};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum ClipCommand {
    /// Adopt rendered samples in caller order in one history entry.
    CommitNormalizedAudio(Vec<crate::NormalizedSample>),
    /// Copy one active take over the half-open destination frame interval.
    /// The muted lane must still feed this target. Track automation stays put.
    PromoteTakeRange {
        lane: TrackId,
        target: TrackId,
        start: u64,
        end: u64,
    },
    ExchangeSectionAlternative {
        section: crate::SectionId,
        scene: crate::SceneId,
    },
    CaptureSectionAlternative(crate::SectionId),
    /// Register a decoded source and replace one independent arrangement
    /// clip in a single candidate. Returns the new asset, never a new clip.
    ImportAudioClipReplacement {
        clip: ClipId,
        /// None replaces the whole clip. An event target edits only its own span.
        event: Option<crate::AudioEventSampleTarget>,
        expected_asset: AssetId,
        path: PathBuf,
        source_sample_rate: u32,
        source_frames: u64,
        playback_frames: u64,
        conversion_version: u32,
    },
    /// Change one independent Arrangement clip's media without changing its
    /// source interval, processing, placement or other users of either asset.
    ReplaceAudioClipAsset {
        clip: ClipId,
        /// None replaces the whole clip. An event target edits only its own span.
        event: Option<crate::AudioEventSampleTarget>,
        expected_asset: AssetId,
        asset: AssetId,
    },
    /// Copy Arrangement placements while retaining explicit shared content.
    DuplicateAliasClips(Vec<ClipId>),
    /// Duplicate a selected Arrangement group as aliases at one destination.
    /// Refuse any destination that would change an original member.
    DuplicateAliasClipsAt {
        clips: Vec<ClipId>,
        anchor: ClipId,
        track: TrackId,
        position: crate::ClipGroupPosition,
    },
    /// Insert one Arrangement track and place a linked copy in a single edit.
    DuplicateAliasClipToNewTrack {
        clip: ClipId,
        name: String,
        before_track: Option<TrackId>,
        position: crate::ClipGroupPosition,
        /// Optional finite linear gain in `0..=2`; `None` retains the normal track default.
        initial_gain: Option<f32>,
    },
    /// Atomically insert one new hybrid track per distinct source track in `clips`
    /// before `before_track` (or at the end when `None`) and place linked aliases
    /// of the selected group there, preserving source track order and relative offsets.
    DuplicateAliasClipsToNewTracks {
        clips: Vec<ClipId>,
        anchor: ClipId,
        before_track: Option<TrackId>,
        position: crate::ClipGroupPosition,
        /// Optional finite linear gain in `0..=2`; `None` retains the normal track default.
        initial_gain: Option<f32>,
    },
    /// Detach selected members without copying decoded media.
    MakeClipsUnique(Vec<ClipId>),
    /// Copy current local clip settings to its group, preserving every placement.
    ApplyClipSettingsToAliases(ClipId),
    /// Copy a Console cell to the next empty cell, adding a scene if necessary.
    DuplicateSessionCell {
        track: TrackId,
        scene: crate::SceneId,
        alias: bool,
    },
    /// Copy a block of Console cells, stop cells included, to the next rows
    /// where every target cell is empty, adding scenes as necessary. `scenes`
    /// must be consecutive. Returns [`Created::SessionCells`](crate::Created).
    DuplicateSessionCells {
        tracks: Vec<TrackId>,
        scenes: Vec<crate::SceneId>,
        /// An explicit subset for additive selections. None covers the rectangle.
        only: Option<std::collections::BTreeSet<(TrackId, crate::SceneId)>>,
        alias: bool,
    },
    /// Clear every cell in a block of Console cells as one edit.
    ClearSessionCells {
        tracks: Vec<TrackId>,
        scenes: Vec<crate::SceneId>,
        /// An explicit subset for additive selections. None covers the rectangle.
        only: Option<std::collections::BTreeSet<(TrackId, crate::SceneId)>>,
    },
    /// Adopt all prepared track bounces as one reversible edit. No file I/O.
    /// `adoption` deactivates the bounced clip/range sources in that same
    /// edit with the contextual activation commands; new-track adoption only.
    CommitArrangementBounce {
        target: crate::BounceTarget,
        in_place: bool,
        adoption: crate::BounceAdoption,
        files: Vec<crate::BounceFile>,
    },
    /// Set one authored clip's activation across Arrangement or Session.
    SetClipActive {
        clip: ClipId,
        active: bool,
    },
    /// Split only intersected Arrangement clips at the selected frame edges and
    /// set the selected spans atomically, preserving both exterior fragments.
    /// For group-only selections, toggles authored group output mute ranges
    /// (`active: false` adds the range; `active: true` clears overlapping mutes).
    /// In mixed track/group selections, `active: true` also clears overlapping
    /// group output mutes while `active: false` deactivates ordinary clips only.
    SetTimeRangeActive {
        range: crate::TimeRange,
        active: bool,
    },
    /// Remove every deactivated (muted) clip in `scope` on the targeted tracks
    /// (including descendant tracks of any selected group) in one undoable edit.
    /// Active clips, Console stop markers, assets, devices, automation, and
    /// track structure remain untouched. Stale track IDs refuse before mutation;
    /// tracks with no muted clips in `scope` are a no-op.
    ClearMutedClips {
        tracks: crate::TrackSelectionIds,
        scope: crate::ClearMutedClipsScope,
    },
    /// Apply one clip-wide value to a frozen Arrangement selection atomically.
    /// Flavor also accepts a selection composed entirely of Launcher clips.
    EditClips {
        clips: Vec<ClipId>,
        edit: crate::ClipEdit,
    },
    /// Event IDs come from the clip/revision-scoped editable_audio_events view.
    EditAudioEvents {
        clip: ClipId,
        operation: crate::AudioEventEdit,
    },
    /// Rename any Arrangement or Session clip by stable ID.
    RenameClip {
        clip: ClipId,
        name: String,
    },
    SetClipFlavor {
        clip: ClipId,
        flavor: crate::ClipFlavor,
    },
    /// Unsupported transcription request; refuses without changing content or history.
    ConvertAudioClipToMidi(ClipId),
    /// Adopt a rendered project-rate WAV for a MIDI clip, retaining identity.
    ConvertMidiClipToAudio {
        clip: ClipId,
        path: PathBuf,
        frames: u64,
    },
    DeleteTimeRange {
        range: crate::TimeRange,
    },
    PasteTimeRange {
        clipboard: std::sync::Arc<crate::RangeClipboard>,
        track: TrackId,
        frame: u64,
    },
    /// Paste complete clips, retaining relative timing and stable multi-track owners.
    PasteClips {
        clipboard: std::sync::Arc<crate::ClipClipboard>,
        track: TrackId,
        frame: u64,
        insert: bool,
    },
    /// Restart the clipboard at each selected Arrangement clip, in one edit.
    PasteOverClips {
        clipboard: crate::ArrangementClipboard,
        clips: Vec<ClipId>,
    },
    /// Fill a target time selection with copied complete clips, aligning
    /// multi-track sources to their original tracks (single-track sources may
    /// paste onto another single track) and extending looped-only single-clip
    /// rows continuously.
    PasteClipsInto {
        clipboard: std::sync::Arc<crate::ClipClipboard>,
        target: crate::TimeRange,
    },
    /// Keyboard paste that preserves original track IDs for multi-row clipboards.
    PasteTimeRangeOnSourceTracks {
        clipboard: std::sync::Arc<crate::RangeClipboard>,
        track: TrackId,
        frame: u64,
    },
    /// Fill a target time selection with the copied range clipboard, aligning
    /// multi-track sources to their original tracks (single-track sources may
    /// paste onto another single track) and extending full-span looped clips
    /// continuously.
    PasteTimeRangeInto {
        clipboard: std::sync::Arc<crate::RangeClipboard>,
        target: crate::TimeRange,
    },
    InsertTimeRange {
        clipboard: std::sync::Arc<crate::RangeClipboard>,
        track: TrackId,
        frame: u64,
    },
    /// Keyboard ripple paste that preserves original track IDs for multi-row clipboards.
    InsertTimeRangeOnSourceTracks {
        clipboard: std::sync::Arc<crate::RangeClipboard>,
        track: TrackId,
        frame: u64,
    },
    MoveTimeRange {
        range: crate::TimeRange,
        track: TrackId,
        frame: u64,
    },
    /// Copy a selected time rectangle to a destination in one undoable edit.
    CopyTimeRangeTo {
        range: crate::TimeRange,
        track: TrackId,
        frame: u64,
    },
    /// Atomically insert new track(s) before `before_track` (or at the end when
    /// `None`) and move a selected time rectangle into them at `frame`.
    MoveTimeRangeToNewTracks {
        range: crate::TimeRange,
        before_track: Option<TrackId>,
        frame: u64,
        initial_gain: Option<f32>,
    },
    /// Atomically insert new track(s) before `before_track` (or at the end when
    /// `None`) and copy a selected time rectangle into them at `frame`.
    CopyTimeRangeToNewTracks {
        range: crate::TimeRange,
        before_track: Option<TrackId>,
        frame: u64,
        initial_gain: Option<f32>,
    },
    /// Atomically create one track, its source asset and a full-length one-shot clip.
    ImportAudioTrack {
        name: String,
        path: PathBuf,
        sample_rate: u32,
        frames: u64,
    },
    /// Atomically import original source metadata and project-rate prepared PCM.
    ImportPreparedAudioTrack {
        name: String,
        path: PathBuf,
        source_sample_rate: u32,
        source_frames: u64,
        playback_frames: u64,
        conversion_version: u32,
    },
    /// Atomically insert a new hybrid track before a stable track id (or at the
    /// end when `before_track` is `None`) and place the prepared audio at `start`.
    ImportPreparedAudioTrackAt {
        name: String,
        before_track: Option<TrackId>,
        start: u64,
        path: PathBuf,
        source_sample_rate: u32,
        source_frames: u64,
        playback_frames: u64,
        conversion_version: u32,
    },
    /// Atomically import prepared media and place a full-length clip on an existing hybrid track.
    ImportPreparedAudioClip {
        track: TrackId,
        start: u64,
        path: PathBuf,
        source_sample_rate: u32,
        source_frames: u64,
        playback_frames: u64,
        conversion_version: u32,
    },
    /// Import prepared audio and cut its destination interval from both clip
    /// collections on the target track as one drop-specific edit.
    ImportPreparedAudioClipWithOverwrite {
        track: TrackId,
        start: u64,
        path: PathBuf,
        source_sample_rate: u32,
        source_frames: u64,
        playback_frames: u64,
        conversion_version: u32,
    },
    /// Atomically add prepared media and place a one-shot source in a Session cell.
    ImportPreparedSessionAudioClip {
        track: TrackId,
        scene: crate::SceneId,
        name: String,
        path: PathBuf,
        source_sample_rate: u32,
        source_frames: u64,
        playback_frames: u64,
        conversion_version: u32,
        source_start: u64,
        source_end: u64,
        /// The repeat clock is independent of decoded sample count.
        repeat: crate::SessionAudioRepeat,
    },
    /// Place an existing ordinary, online project asset as one import member,
    /// following the same placement law as the new-asset import commands
    /// without adding an asset. See `crate::import_existing`.
    ImportExistingAudio {
        asset: AssetId,
        placement: crate::ExistingAudioPlacement,
    },
    /// Add source metadata for PCM that is already at the project rate.
    AddAsset {
        path: PathBuf,
        sample_rate: u32,
        frames: u64,
    },
    RemoveAsset(AssetId),
    /// Point offline assets at found files as one history step, bringing them
    /// back online. Undo returns them to offline at their old paths. Paths must
    /// be absolute; only offline, non-device assets can be relinked, and callers
    /// must have prepared media matching the saved rate and frame count.
    RelinkAssets(Vec<(AssetId, PathBuf)>),
    /// Place audio as one atomic hybrid overwrite, retaining old outer fragments.
    PlaceClip {
        track: TrackId,
        asset: AssetId,
        start: u64,
        duration: u64,
        source_offset: u64,
        source_length: u64,
        looping: bool,
    },
    /// Place a new clip after the selected clip using its same media interval.
    DuplicateClip(ClipId),
    /// Copy a frozen whole-clip selection after its complete extent, atomically.
    DuplicateClips(Vec<ClipId>),
    /// Consolidate one or more same-track, same-kind clips into one local
    /// timeline from zero. Preserve original audio sources and other placements.
    GroupClips(Vec<ClipId>),
    /// Split selection edges and group included material independently per track,
    /// retaining the full selected extent including empty margins and internal gaps.
    /// Empty tracks are skipped; returns the last populated track's resulting clip.
    /// All fragments and groups form one atomic edit; mixed media on a row refuses.
    GroupTimeRange(crate::TimeRange),
    /// Repeat the selected audio through the end of the loop crossing its right edge.
    RegroupAudioLoop(crate::TimeRange),
    /// Start a fresh cycle per populated lane, or advance the loops created
    /// by the same held shortcut by one more selection length. Inside an
    /// existing loop, keep the prefix attached as a one-shot lead-in.
    LoopTimeRange {
        range: crate::TimeRange,
        extend: bool,
    },
    /// Group populated lanes, or place blank MIDI clips if the entire range is empty.
    GroupTimeRangeOrCreate(crate::TimeRange),
    /// Extract a selected root-local audio span into one clip, retaining outer fragments.
    GroupAudioEventRange {
        clip: ClipId,
        start: u64,
        end: u64,
    },
    /// Reverse finite audible content atomically, preserving sources and edit settings.
    ReverseClips(Vec<ClipId>),
    /// Split at both boundaries and reflect clip positions and content within the range.
    ReverseTimeRange {
        range: crate::TimeRange,
    },
    /// Replace each targeted Arrangement audio clip with only its kept non-silent
    /// timeline intervals as one atomic, undoable edit. Empty `keep` removes the clip.
    RemoveClipSilence {
        clips: Vec<crate::ClipSilencePlan>,
        /// Optional 1–100 ms ramp only on newly exposed cut edges.
        fade_ms: Option<u16>,
    },
    /// Split a clip at an absolute timeline frame.
    SplitClip {
        clip: ClipId,
        frame: u64,
    },
    /// Split every Arrangement clip crossing one absolute frame on the given
    /// tracks as one atomic edit.
    SplitTracksAtFrame {
        tracks: Vec<TrackId>,
        frame: u64,
    },
    /// Split both boundaries of a finite Arrangement range as one edit. Existing
    /// boundaries and gaps are no-ops; authored material and global time stay put.
    SplitTimeRange {
        range: crate::TimeRange,
    },
    /// Cut Arrangement material and taper the new audio edges in one edit.
    SplitWithAutoFade {
        target: SplitTarget,
        milliseconds: u16,
    },
    /// Run a split or range activation, then discard new pieces below the minimum. See
    /// `Project::resolve_clip_edit_length`.
    SplitWithoutShortPieces(Box<crate::Command>),
    /// Add paired corner fades to selected audio clips with neutral fades.
    FadeUnfadedClips {
        clips: Vec<ClipId>,
        milliseconds: u16,
    },
    /// Trim an absolute timeline edge, clamping to the nearest valid clip region.
    TrimClipEdge {
        clip: ClipId,
        edge: TrimEdge,
        frame: u64,
    },
    /// Resize an Arrangement audio clip with its lower fade endpoint as one edit.
    TrimClipFadeEdge {
        clip: ClipId,
        edge: TrimEdge,
        frame: u64,
    },
    /// Move audio as one atomic hybrid overwrite, preserving its original identity.
    MoveClip {
        clip: ClipId,
        track: TrackId,
        start: u64,
    },
    /// Drop spelling of MoveClip; both use the same final-row overwrite plan.
    MoveClipWithOverwrite {
        clip: ClipId,
        track: TrackId,
        start: u64,
    },
    /// Move/copy one selected Arrangement group with a single prepared history edit.
    MoveClipsWithOverwrite {
        clips: Vec<ClipId>,
        anchor: ClipId,
        track: TrackId,
        position: crate::ClipGroupPosition,
        copy: bool,
    },
    /// Atomically insert one new hybrid track per distinct source track in `clips`
    /// before `before_track` (or at the end when `None`), preserving source track
    /// order and relative timeline offsets, and move or copy the selected group there.
    MoveClipsToNewTracks {
        clips: Vec<ClipId>,
        anchor: ClipId,
        before_track: Option<TrackId>,
        position: crate::ClipGroupPosition,
        copy: bool,
        /// Optional finite linear gain in `0..=2`; `None` retains the normal track default.
        initial_gain: Option<f32>,
    },
    /// Atomically insert a hybrid track before a stable anchor/end and move an
    /// existing audio clip there, preserving its ID and source metadata.
    MoveClipToNewTrack {
        clip: ClipId,
        name: String,
        before_track: Option<TrackId>,
        start: u64,
        /// Optional finite linear gain in `0..=2`; `None` retains the normal track default.
        initial_gain: Option<f32>,
    },
    /// Move one Arrangement clip onto an independent copy of its track setup.
    /// The worker can supply a capture containing the current hosted device states.
    MoveClipWithChain {
        clip: ClipId,
        source: TrackId,
        before_track: Option<TrackId>,
        position: crate::ClipGroupPosition,
        setup: Option<std::sync::Arc<crate::ClipTrackSetup>>,
    },
    /// Copy an Arrangement audio clip to a destination, replacing overlap atomically.
    CopyClipTo {
        clip: ClipId,
        track: TrackId,
        start: u64,
    },
    /// Copy an Arrangement audio clip onto a newly inserted hybrid track.
    CopyClipToNewTrack {
        clip: ClipId,
        name: String,
        before_track: Option<TrackId>,
        start: u64,
        /// Optional finite linear gain in `0..=2`; `None` retains the normal track default.
        initial_gain: Option<f32>,
    },
    /// Explicit source interval; changing the source interval resets loop phase to zero.
    TrimClip {
        clip: ClipId,
        start: u64,
        duration: u64,
        source_offset: u64,
        source_length: u64,
    },
    /// Fit an edge fade or a two-voice source-handle crossfade to a validated
    /// Arrangement selection. Source content never translates; failures are atomic.
    CreateArrangementFades {
        range: crate::TimeRange,
    },
    /// Fit one source-event edge fade. Positions use the retained root's declared
    /// frame/beat clock; Console source windows and event joins explicitly refuse.
    CreateAudioEventFades {
        clip: ClipId,
        start: u64,
        end: u64,
    },
    /// Set linear fade lengths and reanchor them to the clip's current duration.
    SetClipFades {
        clip: ClipId,
        fade_in: u64,
        fade_out: u64,
    },
    /// Reanchor a complete fade envelope to the current Arrangement clip.
    SetClipFadeEnvelope {
        clip: ClipId,
        fade: ClipFade,
    },
    /// Set Arrangement or Session audio clip gain, in -60_000..=24_000 millidecibels.
    SetAudioClipGain {
        clip: ClipId,
        millidb: i32,
    },
    /// Integer cents; resampling is root-anchored and preserves placement duration.
    SetAudioClipPitch {
        clip: ClipId,
        cents: i16,
    },
    SetAudioClipMusical {
        clip: ClipId,
        enabled: bool,
    },
    /// Warp the complete Arrangement source to its reviewed tempo. An optional
    /// source frame aligns its beat to the nearest feasible project beat.
    ApplyAudioBeatGrid {
        clip: ClipId,
        tempo: crate::Tempo,
        first_beat_frame: Option<u64>,
    },
    /// Change the declared original sample tempo while Warp is active.
    SetAudioClipSampleBpm {
        clip: ClipId,
        tempo: crate::Tempo,
    },
    /// Affine retiming of the retained source map; opposite visible edge stays fixed.
    StretchAudioClipEdge {
        clip: ClipId,
        edge: TrimEdge,
        frame: u64,
    },
    /// Recompute a clip-local loop or playback-start operation from current source.
    /// Outer growth carves both clip kinds; cycle edits retain outer occupancy.
    ResizeAudioClipView {
        clip: ClipId,
        operation: crate::AudioViewResizeOperation,
    },
    SetAudioClipWarp {
        clip: ClipId,
        settings: Option<crate::WarpSettings>,
    },
    /// One arrangement stroke. Only source gain and MIDI velocity writes are allowed.
    PaintClipDynamics {
        audio: Vec<(ClipId, Vec<crate::SourceGainPoint>)>,
        velocities: Vec<(ClipId, Vec<(crate::NoteId, u8)>)>,
    },
    SetAudioClipSourceGain {
        clip: ClipId,
        points: Vec<crate::SourceGainPoint>,
    },
    /// Enable or disable the audio clip's source loop; disabling resets its phase.
    SetClipLooping {
        clip: ClipId,
        looping: bool,
    },
    /// Set a looping audio clip's source-relative play position.
    SetClipSourcePhase {
        clip: ClipId,
        phase: u64,
    },
    RemoveClip(ClipId),
    /// Relative commands are resolved against canonical state, so queued repeats
    /// do not overwrite one another using an outdated UI snapshot.
    NudgeClip {
        clip: ClipId,
        frames: i64,
    },
    TrimClipEndBy {
        clip: ClipId,
        frames: i64,
    },
    AddScene {
        name: String,
    },
    /// Insert before an existing stable scene, or explicitly append with None.
    InsertScene {
        name: String,
        before: Option<crate::SceneId>,
    },
    /// Copy a scene immediately after it with fresh IDs for copied MIDI content.
    DuplicateScene(crate::SceneId),
    /// Append a scene with copies of clips from any rows, at most one per
    /// track. Stopped tracks get a stop cell and other tracks an empty one.
    SceneFromClips {
        name: String,
        clips: Vec<ClipId>,
        stopped: Vec<TrackId>,
    },
    /// Reorder one scene before a stable target, or append it when `before` is `None`.
    MoveScene {
        scene: crate::SceneId,
        before: Option<crate::SceneId>,
    },
    RenameScene {
        scene: crate::SceneId,
        name: String,
    },
    /// Configure a bounded deterministic next-scene follow action on a Console scene.
    SetSceneFollowAction {
        scene: crate::SceneId,
        action: crate::SceneFollowAction,
    },
    /// Map a MIDI pad to a console action, replacing the earlier pad of both.
    SetConsolePad(crate::ConsolePad),
    RemoveConsolePad(crate::ConsolePadAction),
    /// Replace the mixer and device values a console scene sets when it starts,
    /// and the bars it takes to reach them. At `0` they apply at once.
    SetSceneRecall {
        scene: crate::SceneId,
        values: Vec<crate::SceneRecallValue>,
        morph_bars: u16,
    },
    /// Set or clear the clip that plays right before a console scene starts.
    SetSceneLeadIn {
        scene: crate::SceneId,
        clip: Option<ClipId>,
    },
    /// Set or clear what a console clip starts after a number of passes.
    SetClipFollowAction {
        clip: ClipId,
        action: Option<crate::ClipFollowAction>,
    },
    RemoveScene(crate::SceneId),
    CreateSessionMidiClip {
        track: TrackId,
        scene: crate::SceneId,
        name: String,
        source_length: crate::BeatTime,
    },
    CreateSessionAudioClip {
        track: TrackId,
        scene: crate::SceneId,
        name: String,
        asset: AssetId,
        source_start: u64,
        source_end: u64,
    },
    CopyArrangementAudioClipToSession {
        source: ClipId,
        scene: crate::SceneId,
    },
    CopyArrangementMidiToSession {
        source: ClipId,
        scene: crate::SceneId,
    },
    /// Capture a finite scene. If console_scene_render_target returns a render,
    /// adopt that pre-device audio with BounceTarget::ConsoleScene instead.
    CopyArrangementSceneToConsole {
        section: crate::SectionId,
        before: Option<crate::SceneId>,
        /// Link scene names and MIDI sources. Audio cells use the same recording
        /// with independent playback windows.
        alias: bool,
    },
    /// Copy finite time-selection fragments to empty cells starting at `track`.
    CopyTimeRangeToConsole {
        range: crate::TimeRange,
        track: TrackId,
        scene: crate::SceneId,
    },
    /// Copy an Arrangement audio or MIDI clip into an empty Console cell.
    CopyArrangementClipToConsoleCell {
        clip: ClipId,
        track: TrackId,
        scene: crate::SceneId,
    },
    /// Copy the current clip from one Console cell into the Arrangement.
    CopyConsoleClipToArrangement {
        source_track: TrackId,
        scene: crate::SceneId,
        clip: ClipId,
        track: TrackId,
        start: crate::BeatTime,
    },
    /// Copy a Console selection, or move it with its devices at a gap.
    PlaceConsoleSelection {
        placements: Vec<crate::ConsolePlacement>,
        target: crate::SessionColumnTarget,
        group: Option<TrackId>,
    },
    /// Write a recorded Console performance over the ranges it played.
    PlaceConsolePerformance(std::sync::Arc<[crate::ConsoleTake]>),
    /// Create one normal track and optional scene, then copy through the same
    /// Session law. Editor prepares the whole candidate and commits one history edge.
    CopyArrangementAudioClipToNewSessionTrack {
        source: ClipId,
        before_track: Option<TrackId>,
        scene: crate::SessionSceneTarget,
        /// Optional finite linear gain in `0..=2`; `None` retains the normal track default.
        initial_gain: Option<f32>,
    },
    CopyArrangementMidiToNewSessionTrack {
        source: ClipId,
        before_track: Option<TrackId>,
        scene: crate::SessionSceneTarget,
        /// Optional finite linear gain in `0..=2`; `None` retains the normal track default.
        initial_gain: Option<f32>,
    },
    /// One drag, including moves that overlap other selected cells.
    TransferSessionClips {
        placements: Vec<crate::SessionClipPlacement>,
        target: crate::SessionColumnTarget,
        copy: bool,
    },
    MoveSessionCell {
        from_track: TrackId,
        from_scene: crate::SceneId,
        to_track: TrackId,
        to_scene: crate::SceneId,
    },
    DuplicateSessionMidiCell {
        track: TrackId,
        from_scene: crate::SceneId,
        to_scene: crate::SceneId,
    },
    DuplicateSessionAudioCell {
        track: TrackId,
        from_scene: crate::SceneId,
        to_scene: crate::SceneId,
    },
    /// Change a Console audio cycle without replacing its retained PCM.
    SetSessionAudioClipLoop {
        clip: ClipId,
        loop_range: Option<crate::SessionAudioLoop>,
    },
    SetSessionAudioClipSource {
        clip: ClipId,
        asset: AssetId,
        source_start: u64,
        source_end: u64,
    },
    ClearSessionCell {
        track: TrackId,
        scene: crate::SceneId,
    },
    /// Explicitly replaces any existing cell content with a stop marker.
    SetSessionStopCell {
        track: TrackId,
        scene: crate::SceneId,
    },
    SetSessionMidiClipSource {
        clip: ClipId,
        source_length: crate::BeatTime,
        source_start: crate::BeatTime,
        loop_start: crate::BeatTime,
        loop_end: crate::BeatTime,
        looping: bool,
    },
    RenameSessionMidiClip {
        clip: ClipId,
        name: String,
    },
}

/// Arrangement split scopes supported by the optional cut-edge fade.
#[derive(Clone, Debug)]
pub enum SplitTarget {
    Clip { clip: ClipId, frame: u64 },
    Tracks { tracks: Vec<TrackId>, frame: u64 },
    Range(crate::TimeRange),
}
