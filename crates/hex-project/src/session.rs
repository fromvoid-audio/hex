//! Sparse, independently-owned Session cells. Clips own source data and local
//! processing metadata, without Arrangement placement or a back-reference.
use crate::{
    BeatTime, ClipId, Created, Invalid, MAX_CLIPS, MAX_SCENES, MAX_SESSION_CELLS, MidiSource,
    NoteId, SceneId, TrackId, midi_note_capacity,
};
pub use clip_follow::{
    ClipFollowAction, ClipFollowActionSnapshot, ClipFollowTarget, ClipFollowTargetSnapshot,
    MAX_CLIP_FOLLOW_PASSES, TrackFollowOrder,
};
pub use console_pads::{
    ConsolePad, ConsolePadAction, ConsolePadControl, ConsolePadSnapshot,
    MAX_CONSOLE_PAD_PORT_BYTES, MAX_CONSOLE_PADS,
};
pub use scene_lead_in::SceneLeadInSnapshot;
pub use scene_recall::{
    MAX_SCENE_MORPH_BARS, MAX_SCENE_RECALL_VALUES, SceneRecallSnapshot, SceneRecallTarget,
    SceneRecallValue, SceneRecallValueSnapshot,
};
use std::sync::Arc;

/// Stable scene intent captured before asynchronous Console work. Insert(None)
/// explicitly appends one row; an existing row is never inferred from selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionSceneTarget {
    Existing(SceneId),
    Insert { before: Option<SceneId> },
}
impl SessionSceneTarget {
    pub fn validate(self, project: &crate::Project) -> Result<(), Invalid> {
        let scene = match self {
            Self::Existing(scene) => Some(scene),
            Self::Insert { before } => {
                if project.scenes().len() >= MAX_SCENES {
                    return Err(Invalid("scene limit reached"));
                }
                before
            }
        };
        if scene.is_some_and(|id| !project.scenes().iter().any(|scene| scene.id() == id)) {
            return Err(Invalid("console scene no longer exists"));
        }
        Ok(())
    }
}

/// Bounded bar ceiling for deterministic next-scene Session follow actions.
pub const MAX_SCENE_FOLLOW_BARS: u16 = 64;

/// Bounded deterministic follow action evaluated on a launched Console scene.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SceneFollowAction {
    #[default]
    None,
    /// Launch the next scene in grid order after `after_bars` bars (`1..=64`)
    /// from the scene's launch boundary. Stops cleanly at the end of the grid.
    NextScene { after_bars: u16 },
}

impl SceneFollowAction {
    pub fn validate(self) -> Result<(), Invalid> {
        match self {
            Self::None => Ok(()),
            Self::NextScene { after_bars } => {
                if after_bars == 0 || after_bars > MAX_SCENE_FOLLOW_BARS {
                    return Err(Invalid("scene follow action bars must be in 1..=64"));
                }
                Ok(())
            }
        }
    }
}

/// Sparse persisted representation of a non-default scene follow action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneFollowActionSnapshot {
    pub scene: u64,
    pub after_bars: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub(crate) timeline: Option<std::sync::Arc<SceneTimeline>>,
    pub(crate) alternative_origin: Option<crate::SectionId>,
    pub(crate) id: SceneId,
    pub(crate) name: String,
    pub(crate) follow_action: SceneFollowAction,
    pub(crate) lead_in: Option<ClipId>,
    pub(crate) recall: Arc<[SceneRecallValue]>,
    pub(crate) morph_bars: u16,
}
impl Scene {
    pub fn timeline(&self) -> Option<&SceneTimeline> {
        self.timeline.as_deref()
    }
    /// Historical source of an independent version. Deleting its section
    /// leaves an ordinary playable console scene with no live back-reference.
    pub fn alternative_origin(&self) -> Option<crate::SectionId> {
        self.alternative_origin
    }

    pub fn id(&self) -> SceneId {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn follow_action(&self) -> SceneFollowAction {
        self.follow_action
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMidiClip {
    pub(crate) content_view: Option<crate::ContentWindow>,
    pub(crate) return_length: Option<BeatTime>,
    pub(crate) active: bool,
    pub(crate) playback_offset: BeatTime,
    pub(crate) flavor: crate::ClipFlavor,
    pub(crate) id: ClipId,
    pub(crate) name: Arc<str>,
    pub(crate) source: Arc<MidiSource>,
    pub(crate) volume: crate::MidiClipVolume,
    pub(crate) follow: Option<ClipFollowAction>,
}

/// Repeat intent captured before decoding the source and learning its extent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionAudioRepeat {
    #[default]
    Once,
    Source,
    Musical(BeatTime),
}

impl SessionAudioRepeat {
    pub(crate) fn resolve(self, start: u64, end: u64) -> Result<Option<SessionAudioLoop>, Invalid> {
        match self {
            Self::Once => Ok(None),
            Self::Source => SessionAudioLoop::new(start, end).map(Some),
            Self::Musical(period) => SessionAudioLoop::new(start, end)?
                .with_period(period)
                .map(Some),
        }
    }
}

/// Positive half-open cycle in asset playback frames, independent of launch time.
/// A launch plays source_start..end, then repeats start..end. The retained
/// source_end may include a release tail outside the cycle; stopping a cell
/// follows the existing route-release contract rather than playing that tail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionAudioLoop {
    start: u64,
    end: u64,
    period: Option<BeatTime>,
}
impl SessionAudioLoop {
    pub fn new(start: u64, end: u64) -> Result<Self, Invalid> {
        if start >= end {
            return Err(Invalid("console audio loop must have positive length"));
        }
        Ok(Self {
            start,
            end,
            period: None,
        })
    }

    /// Keep a recorded musical period independently of the rounded PCM extent.
    /// A frame loop made by hand or restored from an older project has none.
    pub fn with_period(mut self, period: BeatTime) -> Result<Self, Invalid> {
        if period == BeatTime::ZERO {
            return Err(Invalid("console audio period must be positive"));
        }
        self.period = Some(period);
        Ok(self)
    }

    pub fn period(self) -> Option<BeatTime> {
        self.period
    }

    pub(crate) fn remap_frames(self, start: u64, end: u64) -> Result<Self, Invalid> {
        let mut cycle = Self::new(start, end)?;
        cycle.period = self.period;
        Ok(cycle)
    }

    pub fn start(self) -> u64 {
        self.start
    }
    pub fn end(self) -> u64 {
        self.end
    }
    pub fn validate_source(self, source_start: u64, source_end: u64) -> Result<(), Invalid> {
        if source_start >= self.end || self.end > source_end {
            return Err(Invalid("console audio loop is outside its source window"));
        }
        Ok(())
    }
    /// Bounded constant-work lookup, including arbitrarily late launches.
    /// Returns None for a mismatched source start; never adds elapsed to an
    /// absolute source position before reducing it into the positive cycle.
    pub fn frame_at(self, source_start: u64, elapsed: u64) -> Option<u64> {
        let first = self.end.checked_sub(source_start).filter(|n| *n > 0)?;
        if elapsed < first {
            source_start.checked_add(elapsed)
        } else {
            Some(self.start + (elapsed - first) % (self.end - self.start))
        }
    }
}

/// Source frame audible `elapsed` playback frames after a launch: plays
/// `source_start..` and then repeats the loop cycle, or ends at `source_end`
/// without one. Constant work. The Session renderer and the clip-editor
/// playback line share this law so the cursor cannot drift from the audio.
pub fn session_audio_source_frame(
    source_start: u64,
    source_end: u64,
    loop_range: Option<SessionAudioLoop>,
    elapsed: u64,
) -> Option<u64> {
    match loop_range {
        Some(range) => range.frame_at(source_start, elapsed),
        None => source_start
            .checked_add(elapsed)
            .filter(|frame| *frame < source_end),
    }
}

/// A complete placement plays on its launch clock. Historical cells instead
/// read a source window with an optional independent intro and cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAudioClip {
    pub(crate) body: Arc<crate::Clip>,
    pub(crate) complete: bool,
    pub(crate) launch_repeat: bool,
    pub(crate) loop_range: Option<SessionAudioLoop>,
    pub(crate) follow: Option<ClipFollowAction>,
}
impl SessionAudioClip {
    pub(crate) fn from_placement(clip: crate::Clip) -> Self {
        Self {
            body: Arc::new(clip),
            complete: true,
            launch_repeat: false,
            loop_range: None,
            follow: None,
        }
    }

    pub(crate) fn window(
        id: ClipId,
        name: Arc<str>,
        asset: crate::AssetId,
        range: std::ops::Range<u64>,
    ) -> Result<Self, Invalid> {
        let duration = range
            .end
            .checked_sub(range.start)
            .ok_or(Invalid("invalid session audio window"))?;
        let body = crate::Clip {
            id,
            name,
            asset,
            active: true,
            flavor: crate::ClipFlavor::default(),
            start: 0,
            duration,
            source_offset: range.start,
            source_length: duration,
            source_phase: 0,
            looping: false,
            gain: crate::ClipGain::UNITY,
            fade: crate::ClipFade::neutral(duration)?,
            edit: None,
        };
        Ok(Self {
            body: Arc::new(body),
            complete: false,
            launch_repeat: false,
            loop_range: None,
            follow: None,
        })
    }

    pub(crate) fn source_window(
        id: ClipId,
        original: &crate::Clip,
        end: u64,
    ) -> Result<Self, Invalid> {
        let mut cell = Self::window(
            id,
            original.name.clone(),
            original.asset(),
            original.source_offset()..end,
        )?;
        let body = cell.body_mut();
        body.active = original.active();
        body.flavor = original.flavor();
        body.gain = original.gain();
        Ok(cell)
    }

    pub(crate) fn replace_window(
        &mut self,
        asset: crate::AssetId,
        range: std::ops::Range<u64>,
    ) -> Result<(), Invalid> {
        if self.complete {
            return Err(Invalid("edit the source in the audio placement"));
        }
        let duration = range
            .end
            .checked_sub(range.start)
            .filter(|n| *n > 0)
            .ok_or(Invalid("invalid session audio window"))?;
        let body = self.body_mut();
        body.asset = asset;
        body.source_offset = range.start;
        body.source_length = duration;
        body.duration = duration;
        body.fade = crate::ClipFade::neutral(duration)?;
        Ok(())
    }
    pub(crate) fn body_mut(&mut self) -> &mut crate::Clip {
        Arc::make_mut(&mut self.body)
    }
    /// A finite clip can contain repeats without being a cycling launcher cell.
    pub fn launch_repeats(&self) -> bool {
        self.launch_repeat
    }

    /// The render clock includes the intro exactly once. A phase-shifted
    /// start plays one rotated cycle, so wrapping returns to the same phase.
    pub fn placement_cycle(
        &self,
        tempo: &crate::TempoMap,
    ) -> Result<Option<SessionAudioLoop>, Invalid> {
        if !self.launch_repeat {
            return Ok(None);
        }
        let body = &self.body;
        if !body.repeats() {
            return Err(Invalid("cycling console placement has no repeat"));
        }
        let lead = body
            .audio_edit()
            .and_then(|edit| edit.repeat_lead_in)
            .unwrap_or(0);
        let start = if lead == 0 {
            0
        } else {
            crate::AudioViewProjection::new(body, tempo)?
                .frame_at_elapsed(lead)?
                .checked_sub(body.start())
                .ok_or(Invalid("console repeat precedes clip"))?
        };
        SessionAudioLoop::new(start, body.duration()).map(Some)
    }

    /// The follow clock counts the first seam even when playback begins
    /// partway through a rotated cycle.
    pub fn first_pass_frames(&self, tempo: &crate::TempoMap) -> Result<u64, Invalid> {
        if let Some(edit) = self.body.audio_edit()
            && let Some(view) = edit.placement
            && self.launch_repeat
            && view.cycle_phase != 0
            && edit.content_view.is_none()
        {
            let ticks = view
                .outer_length
                .length()
                .checked_sub(view.cycle_phase)
                .ok_or(Invalid("console repeat phase exceeds gate"))?;
            return crate::AudioViewProjection::new(&self.body, tempo)?
                .frame_at_elapsed(ticks)?
                .checked_sub(self.body.start())
                .ok_or(Invalid("console repeat precedes clip"));
        }
        Ok(self.body.duration())
    }

    pub fn placement(&self) -> Option<&crate::Clip> {
        self.complete.then_some(&self.body)
    }
    pub fn active(&self) -> bool {
        self.body.active
    }
    pub fn flavor(&self) -> crate::ClipFlavor {
        self.body.flavor
    }
    pub fn id(&self) -> ClipId {
        self.body.id
    }
    pub fn name(&self) -> &str {
        &self.body.name
    }
    pub fn referenced_assets(&self) -> impl Iterator<Item = crate::AssetId> + '_ {
        self.body.referenced_assets()
    }
    pub fn asset(&self) -> crate::AssetId {
        self.body.asset
    }
    pub fn source_start(&self) -> u64 {
        self.body.source_offset
    }
    pub fn gain(&self) -> crate::ClipGain {
        self.body.gain
    }
    pub fn loop_range(&self) -> Option<SessionAudioLoop> {
        self.loop_range
    }
    pub fn source_end(&self) -> u64 {
        self.body.source_offset + self.body.source_length
    }
    pub fn source_frame_at(&self, elapsed: u64) -> Option<u64> {
        session_audio_source_frame(
            self.source_start(),
            self.source_end(),
            self.loop_range,
            elapsed,
        )
    }
}
impl crate::Clip {
    /// Whether a raw Console source interval would change the authored read.
    pub fn requires_console_placement(&self) -> bool {
        self.audio_edit().is_some()
            || self.repeats()
            || self.source_phase() != 0
            || self.duration() > self.source_length()
            || crate::ClipFade::neutral(self.duration()) != Ok(self.fade())
    }
}

impl crate::Project {
    /// Clip-local edits share one body. Arrangement geometry and operations
    /// that create or remove lanes must continue using Project::clip.
    pub fn editable_audio_clip(&self, id: ClipId) -> Option<&crate::Clip> {
        self.clip(id)
            .or_else(|| self.session_audio_clip(id).map(|audio| audio.body.as_ref()))
    }

    fn session_audio_mut(&mut self, id: ClipId) -> Result<&mut SessionAudioClip, Invalid> {
        self.session
            .cells
            .iter_mut()
            .find_map(|cell| match &mut cell.content {
                SessionCellContent::Audio(audio) if audio.id() == id => Some(audio),
                _ => None,
            })
            .ok_or(Invalid("audio clip no longer exists"))
    }

    pub(crate) fn editable_audio_clip_mut(
        &mut self,
        id: ClipId,
    ) -> Result<&mut crate::Clip, Invalid> {
        if self.clip(id).is_some() {
            return self.clip_mut(id);
        }
        let audio = self.session_audio_mut(id)?;
        if audio.loop_range.is_some() {
            return Err(Invalid(
                "disable the console source loop before editing its placement",
            ));
        }
        audio.complete = true;
        Ok(audio.body_mut())
    }

    /// The first inner edit promotes a source window to a full placement.
    /// Both validation and worker selection must know this before staging.
    pub fn edits_console_audio_body(&self, command: &crate::ClipCommand) -> bool {
        self.console_audio_target(command).is_some()
    }

    fn console_audio_target(&self, command: &crate::ClipCommand) -> Option<ClipId> {
        use crate::ClipCommand::*;
        let id = match command {
            SetAudioClipPitch { clip, .. }
            | SetAudioClipMusical { clip, .. }
            | SetAudioClipWarp { clip, .. }
            | SetAudioClipSampleBpm { clip, .. }
            | StretchAudioClipEdge { clip, .. }
            | SetAudioClipSourceGain { clip, .. }
            | EditAudioEvents { clip, .. }
            | CreateAudioEventFades { clip, .. }
            | SetClipFadeEnvelope { clip, .. }
            | SetClipFades { clip, .. }
            | ResizeAudioClipView { clip, .. }
            | SetClipLooping { clip, .. }
            | SetClipSourcePhase { clip, .. } => *clip,
            _ => return None,
        };
        self.session_audio_clip(id).map(|_| id)
    }

    /// Match the first committed edit of a historical source cycle without
    /// cloning the grid or changing the cell during pointer motion.
    pub(crate) fn audio_event_preview_body(
        &self,
        id: ClipId,
    ) -> Result<std::borrow::Cow<'_, crate::Clip>, Invalid> {
        use std::borrow::Cow;
        if let Some(clip) = self.clip(id) {
            return Ok(Cow::Borrowed(clip));
        }
        let cell = self
            .session_audio_clip(id)
            .ok_or(Invalid("clip no longer exists"))?;
        if cell.loop_range.is_none() {
            return Ok(Cow::Borrowed(&cell.body));
        }
        let body = crate::console_to_arrangement::arrangement_audio(cell, 0, self)?;
        Ok(Cow::Owned(
            self.resized_console_cycle(&body)?.unwrap_or(body),
        ))
    }

    pub(crate) fn prepare_console_audio_edit(
        &mut self,
        command: &crate::ClipCommand,
    ) -> Result<Option<ClipId>, Invalid> {
        use crate::{AudioViewResizeOperation as Resize, ClipCommand};
        let Some(id) = self.console_audio_target(command) else {
            return Ok(None);
        };
        if let Some(audio) = self
            .session_audio_clip(id)
            .filter(|audio| audio.loop_range.is_some())
        {
            let body = crate::console_to_arrangement::arrangement_audio(audio, 0, self)?;
            let item = self.session_audio_mut(id)?;
            item.body = Arc::new(body);
            item.complete = true;
            item.loop_range = None;
            item.launch_repeat = true;
            self.fit_console_cycle(id)?;
        }
        let looping = match command {
            ClipCommand::SetClipLooping { looping, .. }
            | ClipCommand::ResizeAudioClipView {
                operation: Resize::CycleRange { looping, .. } | Resize::ScopeRange { looping, .. },
                ..
            } => Some(*looping),
            ClipCommand::ResizeAudioClipView {
                operation:
                    Resize::FollowScope { .. }
                    | Resize::RepeatOuterStart { .. }
                    | Resize::RepeatOuterEnd { .. },
                ..
            } => Some(true),
            _ => None,
        };
        if let Some(enabled) = looping {
            self.session_audio_mut(id)?.launch_repeat = enabled;
        }
        Ok(Some(id))
    }

    /// The Arrangement gate stays fixed on a scope edit. A cycling cell
    /// instead needs the intro and exactly one complete period for rendering.
    pub(crate) fn fit_console_cycle(&mut self, id: ClipId) -> Result<(), Invalid> {
        let Some(audio) = self.session_audio_clip(id).filter(|a| a.launch_repeats()) else {
            return Ok(());
        };
        if let Some(body) = self.resized_console_cycle(&audio.body)? {
            self.session_audio_mut(id)?.body = Arc::new(body);
        }
        Ok(())
    }

    fn resized_console_cycle(&self, clip: &crate::Clip) -> Result<Option<crate::Clip>, Invalid> {
        let Some(edit) = clip.audio_edit().filter(|e| e.content_view.is_none()) else {
            return Ok(None);
        };
        let Some(view) = edit
            .placement
            .filter(|v| v.mode == crate::AudioViewMode::Repeat)
        else {
            return Ok(None);
        };
        let ticks = edit
            .repeat_lead_in
            .unwrap_or(0)
            .checked_add(
                edit.repeat_period
                    .unwrap_or(edit.view_end - edit.view_start),
            )
            .ok_or(Invalid("console repeat length overflow"))?;
        if view.outer_length.length() != ticks {
            let mut body = clip.clone();
            let placement = body
                .audio_edit_mut()
                .and_then(|e| e.placement.as_mut())
                .ok_or(Invalid("missing console cycle"))?;
            placement.outer_length = match view.outer_length {
                crate::AudioDomainClock::Frames(_) => crate::AudioDomainClock::Frames(ticks),
                crate::AudioDomainClock::Beats(_) => {
                    crate::AudioDomainClock::Beats(crate::BeatTime::from_raw(ticks))
                }
            };
            crate::audio_edit::project_clip(&mut body, self.tempo_map())?;
            crate::audio_edit::validate_clip(self, &body)?;
            return Ok(Some(body));
        }
        Ok(None)
    }

    /// Complete audio placements, excluding simple source windows and cycles.
    pub fn session_audio_placements(&self) -> impl Iterator<Item = &crate::Clip> {
        self.session_cells()
            .iter()
            .filter_map(|cell| match cell.content() {
                SessionCellContent::Audio(a) => a.placement(),
                _ => None,
            })
    }
}

impl SessionMidiClip {
    pub fn content_view(&self) -> Option<crate::ContentWindow> {
        self.content_view
    }

    /// A directed launch schedules the occurrences inside this finite pass.
    /// Plain cells use the ongoing source clock instead.
    pub fn directed_playback(&self) -> Result<Option<crate::MidiSourcePlayback>, crate::Invalid> {
        let Some(window) = self.content_view else {
            return Ok(None);
        };
        self.source
            .playback_for_duration(BeatTime::from_raw(window.length()?))?
            .with_content_window(window)
            .map(Some)
    }

    /// The editor reads the original source clock, even when the scheduler
    /// uses a reflected set of occurrences.
    pub fn launch_source_phase(&self, elapsed: BeatTime) -> Option<BeatTime> {
        if let Some(playback) = self.directed_playback().ok()? {
            let length = playback.arrangement_duration().raw();
            let local = if self.source.looping() {
                BeatTime::from_raw(elapsed.raw() % length)
            } else if elapsed.raw() < length {
                elapsed
            } else {
                return None;
            };
            return playback.source_phase_at_elapsed(local);
        }
        self.source
            .playback_for_duration(BeatTime::from_raw(1))
            .ok()?
            .with_playback_offset(self.playback_offset)
            .ok()?
            .source_phase_at_elapsed(elapsed)
    }

    /// A finite Arrangement gate that cannot be inferred from the source pass.
    /// This does not limit an ongoing Console launch.
    pub fn return_length(&self) -> Option<BeatTime> {
        self.return_length
    }
    /// Authored clip activation, independent of track mute or selection.
    pub fn active(&self) -> bool {
        self.active
    }
    /// Elapsed source-playback window origin in quarter-note beats.
    pub fn playback_offset(&self) -> BeatTime {
        self.playback_offset
    }
    pub fn volume(&self) -> &crate::MidiClipVolume {
        &self.volume
    }
    pub fn flavor(&self) -> crate::ClipFlavor {
        self.flavor
    }
    pub fn id(&self) -> ClipId {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn source(&self) -> &MidiSource {
        &self.source
    }
    pub fn source_identity(&self) -> crate::MidiSourceIdentity {
        crate::MidiSourceIdentity::of(&self.source)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCellContent {
    Midi(SessionMidiClip),
    Audio(SessionAudioClip),
    /// An explicit stop cell. Missing cells are structurally empty.
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCell {
    pub(crate) track: TrackId,
    pub(crate) scene: SceneId,
    pub(crate) content: SessionCellContent,
}
impl SessionCell {
    pub fn track(&self) -> TrackId {
        self.track
    }
    pub fn scene(&self) -> SceneId {
        self.scene
    }
    pub fn content(&self) -> &SessionCellContent {
        &self.content
    }
    /// The cell's clip, or `None` for a stop cell.
    pub fn clip_id(&self) -> Option<ClipId> {
        match &self.content {
            SessionCellContent::Midi(clip) => Some(clip.id),
            SessionCellContent::Audio(clip) => Some(clip.id()),
            SessionCellContent::Stop => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionGrid {
    pub(crate) scenes: Vec<Scene>,
    pub(crate) cells: Vec<SessionCell>,
    /// MIDI pads that trigger console actions, in the order they were mapped.
    pub(crate) pads: Vec<ConsolePad>,
}

pub(crate) fn apply(
    project: &mut crate::Project,
    command: crate::ClipCommand,
) -> Result<Created, Invalid> {
    use crate::ClipCommand;
    match command {
        ClipCommand::AddScene { name } => {
            apply(project, ClipCommand::InsertScene { name, before: None })
        }
        ClipCommand::InsertScene { name, before } => {
            crate::edit::name_valid(&name)?;
            let index = match before {
                Some(anchor) => project
                    .session
                    .scenes
                    .iter()
                    .position(|scene| scene.id == anchor)
                    .ok_or(Invalid("scene insertion anchor no longer exists"))?,
                None => project.session.scenes.len(),
            };
            if project.session.scenes.len() >= MAX_SCENES {
                return Err(Invalid("scene limit reached"));
            }
            project
                .session
                .scenes
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve scene storage"))?;
            let id = SceneId(project.allocate_id()?);
            project.session.scenes.insert(
                index,
                Scene {
                    timeline: None,
                    alternative_origin: None,
                    id,
                    name,
                    follow_action: SceneFollowAction::None,
                    lead_in: None,
                    recall: scene_recall::none(),
                    morph_bars: 0,
                },
            );
            Ok(Created::Scene(id))
        }
        ClipCommand::DuplicateScene(scene) => duplicate_scene(project, scene),
        ClipCommand::SceneFromClips {
            name,
            clips,
            stopped,
        } => scene_from_clips(project, name, &clips, &stopped),
        ClipCommand::MoveScene { scene, before } => move_scene(project, scene, before),
        ClipCommand::RenameScene { scene, name } => {
            crate::edit::name_valid(&name)?;
            let target = project
                .session
                .scenes
                .iter_mut()
                .find(|item| item.id == scene)
                .ok_or(Invalid("scene no longer exists"))?;
            target.name = name.clone();
            for section in project.arrangement_sections.iter_mut() {
                if section.linked_scene == Some(scene) {
                    section.name = name.clone();
                }
            }
            Ok(Created::None)
        }
        ClipCommand::SetSceneFollowAction { scene, action } => {
            action.validate()?;
            let target = project
                .session
                .scenes
                .iter_mut()
                .find(|item| item.id == scene)
                .ok_or(Invalid("scene no longer exists"))?;
            target.follow_action = action;
            Ok(Created::None)
        }
        ClipCommand::SetConsolePad(pad) => console_pads::set(project, pad),
        ClipCommand::RemoveConsolePad(action) => console_pads::remove(project, action),
        ClipCommand::SetSceneLeadIn { scene, clip } => scene_lead_in::set(project, scene, clip),
        ClipCommand::SetSceneRecall {
            scene,
            values,
            morph_bars,
        } => scene_recall::set(project, scene, values, morph_bars),
        ClipCommand::SetClipFollowAction { clip, action } => {
            clip_follow::set(project, clip, action)
        }
        ClipCommand::RemoveScene(scene) => {
            let index = project
                .session
                .scenes
                .iter()
                .position(|item| item.id == scene)
                .ok_or(Invalid("scene no longer exists"))?;
            project.session.scenes.remove(index);
            project.session.cells.retain(|cell| cell.scene != scene);
            for section in project.arrangement_sections.iter_mut() {
                if section.linked_scene == Some(scene) {
                    section.linked_scene = None;
                }
            }
            Ok(Created::None)
        }
        ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name,
            source_length,
        } => {
            crate::edit::name_valid(&name)?;
            require_known_cell_key(project, track, scene)?;
            ensure_empty(project, track, scene)?;
            crate::midi::validate_source(
                source_length,
                BeatTime::ZERO,
                BeatTime::ZERO,
                source_length,
                true,
            )?;
            ensure_clip_room(project, 1)?;
            reserve_cell(project)?;
            let id = ClipId(project.allocate_id()?);
            let mut source = MidiSource::defaults(source_length);
            source.looping = true;
            project.session.cells.push(SessionCell {
                track,
                scene,
                content: SessionCellContent::Midi(SessionMidiClip {
                    content_view: None,
                    return_length: None,
                    active: true,
                    playback_offset: crate::BeatTime::ZERO,
                    flavor: crate::ClipFlavor::default(),
                    id,
                    name: name.into(),
                    volume: crate::MidiClipVolume::default(),
                    source: Arc::new(source),
                    follow: None,
                }),
            });
            Ok(Created::SessionClip(id))
        }
        ClipCommand::CreateSessionAudioClip {
            track,
            scene,
            name,
            asset,
            source_start,
            source_end,
        } => {
            crate::edit::name_valid(&name)?;
            require_known_cell_key(project, track, scene)?;
            ensure_empty(project, track, scene)?;
            let media = project
                .asset(asset)
                .ok_or(Invalid("session audio asset no longer exists"))?;
            validate_audio_source(source_start, source_end, media.playback_frames())?;
            ensure_clip_room(project, 1)?;
            reserve_cell(project)?;
            let id = ClipId(project.allocate_id()?);
            project.session.cells.push(SessionCell {
                track,
                scene,
                content: SessionCellContent::Audio(crate::SessionAudioClip::window(
                    id,
                    name.into(),
                    asset,
                    source_start..source_end,
                )?),
            });
            Ok(Created::SessionClip(id))
        }
        ClipCommand::CopyTimeRangeToConsole {
            range,
            track,
            scene,
        } => scene_capture::copy_range(project, &range, track, scene),
        ClipCommand::ExchangeSectionAlternative { section, scene } => {
            scene_capture::exchange(project, section, scene)
        }
        ClipCommand::CaptureSectionAlternative(section) => {
            scene_capture::capture_alternative(project, section)
        }
        ClipCommand::CopyArrangementSceneToConsole {
            section,
            before,
            alias,
        } => scene_capture::copy(project, section, before, alias, false),
        ClipCommand::CopyArrangementClipToConsoleCell { clip, track, scene } => {
            if project.clip(clip).is_some() {
                copy_arrangement_audio_placement_to_session(project, clip, scene, track)
            } else {
                copy_arrangement_midi_to_session(project, clip, scene, Some(track), false)
            }
        }
        ClipCommand::CopyArrangementAudioClipToSession { source, scene } => {
            copy_arrangement_audio_to_session(project, source, scene)
        }
        ClipCommand::CopyArrangementMidiToSession { source, scene } => {
            copy_arrangement_midi_to_session(project, source, scene, None, false)
        }
        ClipCommand::CopyArrangementAudioClipToNewSessionTrack {
            source,
            before_track,
            scene,
            initial_gain,
        } => copy_to_new_session_track(project, source, before_track, scene, false, initial_gain),
        ClipCommand::CopyArrangementMidiToNewSessionTrack {
            source,
            before_track,
            scene,
            initial_gain,
        } => copy_to_new_session_track(project, source, before_track, scene, true, initial_gain),
        ClipCommand::TransferSessionClips {
            placements,
            target,
            copy,
        } => transfer::apply(project, placements, target, copy),
        ClipCommand::MoveSessionCell {
            from_track,
            from_scene,
            to_track,
            to_scene,
        } => {
            require_known_cell_key(project, from_track, from_scene)?;
            require_known_cell_key(project, to_track, to_scene)?;
            let index = project
                .session
                .cells
                .iter()
                .position(|cell| cell.track == from_track && cell.scene == from_scene)
                .ok_or(Invalid("session source cell is empty"))?;
            match &project.session.cells[index].content {
                SessionCellContent::Midi(_) => require_known_cell_key(project, to_track, to_scene)?,
                SessionCellContent::Audio(_) => {
                    require_known_cell_key(project, to_track, to_scene)?
                }
                SessionCellContent::Stop => require_known_cell_key(project, to_track, to_scene)?,
            }
            if from_track == to_track && from_scene == to_scene {
                return Ok(Created::None);
            }
            ensure_empty(project, to_track, to_scene)?;
            project.session.cells[index].track = to_track;
            project.session.cells[index].scene = to_scene;
            Ok(Created::None)
        }
        ClipCommand::DuplicateSessionMidiCell {
            track,
            from_scene,
            to_scene,
        } => {
            require_known_cell_key(project, track, from_scene)?;
            require_known_cell_key(project, track, to_scene)?;
            ensure_empty(project, track, to_scene)?;
            let source_note_count = match project
                .session
                .cells
                .iter()
                .find(|cell| cell.track == track && cell.scene == from_scene)
                .map(|cell| &cell.content)
            {
                Some(SessionCellContent::Midi(clip)) => clip.source.notes.len(),
                Some(SessionCellContent::Audio(_)) => {
                    return Err(Invalid("session cell contains audio"));
                }
                Some(SessionCellContent::Stop) => {
                    return Err(Invalid("cannot duplicate a session stop cell"));
                }
                None => return Err(Invalid("session cell is empty")),
            };
            ensure_clip_room(project, 1)?;
            ensure_note_room(project, source_note_count)?;
            reserve_cell(project)?;
            let mut duplicate = match project
                .session
                .cells
                .iter()
                .find(|cell| cell.track == track && cell.scene == from_scene)
                .map(|cell| &cell.content)
            {
                Some(SessionCellContent::Midi(clip)) => clip.clone(),
                _ => return Err(Invalid("session midi clip no longer exists")),
            };
            let (id, source) = project.copy_midi_source(&duplicate.source)?;
            duplicate.id = id;
            duplicate.source = source;
            project.session.cells.push(SessionCell {
                track,
                scene: to_scene,
                content: SessionCellContent::Midi(duplicate),
            });
            Ok(Created::SessionClip(id))
        }
        ClipCommand::DuplicateSessionAudioCell {
            track,
            from_scene,
            to_scene,
        } => {
            require_known_cell_key(project, track, from_scene)?;
            require_known_cell_key(project, track, to_scene)?;
            ensure_empty(project, track, to_scene)?;
            let mut duplicate = match project
                .session
                .cells
                .iter()
                .find(|cell| cell.track == track && cell.scene == from_scene)
                .map(|cell| &cell.content)
            {
                Some(SessionCellContent::Audio(clip)) => clip.clone(),
                Some(SessionCellContent::Midi(_)) => {
                    return Err(Invalid("session cell contains midi"));
                }
                Some(SessionCellContent::Stop) => {
                    return Err(Invalid("cannot duplicate a session stop cell"));
                }
                None => return Err(Invalid("session cell is empty")),
            };
            ensure_clip_room(project, 1)?;
            reserve_cell(project)?;
            duplicate.body_mut().id = ClipId(project.allocate_id()?);
            let id = duplicate.id();
            project.session.cells.push(SessionCell {
                track,
                scene: to_scene,
                content: SessionCellContent::Audio(duplicate),
            });
            Ok(Created::SessionClip(id))
        }
        ClipCommand::SetSessionAudioClipLoop { clip, loop_range } => {
            if let Some(body) = project
                .session_audio_clip(clip)
                .and_then(|cell| cell.placement())
            {
                let command = if let Some(range) = loop_range {
                    if range.period().is_some() {
                        return Err(Invalid("a source period requires a console source window"));
                    }
                    let relative = |frame: u64| {
                        frame
                            .checked_sub(body.source_offset())
                            .ok_or(Invalid("loop precedes edited audio"))
                    };
                    if body.audio_edit().is_some_and(|e| {
                        matches!(e.domain.clock, crate::AudioDomainClock::Beats(_))
                    }) {
                        return Err(Invalid("edit the loop in the musical audio view"));
                    }
                    ClipCommand::ResizeAudioClipView {
                        clip,
                        operation: crate::AudioViewResizeOperation::ScopeRange {
                            start: relative(range.start())?,
                            end: relative(range.end())?,
                            looping: true,
                        },
                    }
                } else {
                    ClipCommand::SetClipLooping {
                        clip,
                        looping: false,
                    }
                };
                return project.apply(command.into());
            }
            let item = project
                .session
                .cells
                .iter_mut()
                .find_map(|cell| match &mut cell.content {
                    SessionCellContent::Audio(item) if item.id() == clip => Some(item),
                    _ => None,
                })
                .ok_or(Invalid("session audio clip no longer exists"))?;
            if let Some(range) = loop_range {
                range.validate_source(item.source_start(), item.source_end())?;
            }
            item.loop_range = loop_range;
            Ok(Created::None)
        }
        ClipCommand::SetSessionAudioClipSource {
            clip,
            asset,
            source_start,
            source_end,
        } => {
            if project.session_audio_clip(clip).is_none() {
                return Err(Invalid("session audio clip no longer exists"));
            }
            let media = project
                .asset(asset)
                .ok_or(Invalid("session audio asset no longer exists"))?;
            validate_audio_source(source_start, source_end, media.playback_frames())?;
            if let Some(range) = project.session_audio_clip(clip).and_then(|c| c.loop_range) {
                range.validate_source(source_start, source_end)?;
            }
            let target_cell = project.session.cells.iter_mut().find(|cell| matches!(&cell.content, SessionCellContent::Audio(item) if item.id() == clip)).ok_or(Invalid("session audio clip no longer exists"))?;
            if let SessionCellContent::Audio(item) = &mut target_cell.content {
                item.replace_window(asset, source_start..source_end)?;
            } else {
                return Err(Invalid("session audio clip no longer exists"));
            }
            Ok(Created::None)
        }
        ClipCommand::ClearSessionCell { track, scene } => {
            require_known_cell_key(project, track, scene)?;
            project
                .session
                .cells
                .retain(|cell| !(cell.track == track && cell.scene == scene));
            Ok(Created::None)
        }
        ClipCommand::SetSessionStopCell { track, scene } => {
            require_known_cell_key(project, track, scene)?;
            if let Some(cell) = project
                .session
                .cells
                .iter_mut()
                .find(|cell| cell.track == track && cell.scene == scene)
            {
                cell.content = SessionCellContent::Stop;
            } else {
                reserve_cell(project)?;
                project.session.cells.push(SessionCell {
                    track,
                    scene,
                    content: SessionCellContent::Stop,
                });
            }
            Ok(Created::None)
        }
        ClipCommand::SetSessionMidiClipSource {
            clip,
            source_length,
            source_start,
            loop_start,
            loop_end,
            looping,
        } => {
            crate::midi::validate_source(
                source_length,
                source_start,
                loop_start,
                loop_end,
                looping,
            )?;
            let target = project
                .session_midi_clip(clip)
                .ok_or(Invalid("session midi clip no longer exists"))?;
            crate::midi::validate_source_boundary(
                source_length,
                source_start,
                loop_start,
                loop_end,
                looping,
                target.source.one_shot_boundary(),
            )?;
            if let Some(g) = target.source.generator() {
                g.validate(source_length)?;
            }
            target.volume.validate_source_length(source_length)?;
            for note in target.source.notes() {
                crate::midi::validate_note(
                    note.start,
                    note.duration,
                    source_length,
                    note.pitch,
                    note.channel,
                    note.velocity,
                )?;
            }
            let target = project
                .session
                .cells
                .iter_mut()
                .find_map(|cell| match &mut cell.content {
                    SessionCellContent::Midi(item) if item.id == clip => Some(item),
                    _ => None,
                })
                .ok_or(Invalid("session midi clip no longer exists"))?;
            let source = Arc::make_mut(&mut target.source);
            if source.source_length != source_length {
                source.source_length = source_length;
            }
            source.source_start = source_start;
            source.loop_start = loop_start;
            source.loop_end = loop_end;
            source.looping = looping;
            Ok(Created::None)
        }
        ClipCommand::RenameSessionMidiClip { clip, name } => {
            crate::edit::name_valid(&name)?;
            let target = project
                .session
                .cells
                .iter_mut()
                .find_map(|cell| match &mut cell.content {
                    SessionCellContent::Midi(item) if item.id == clip => Some(item),
                    _ => None,
                })
                .ok_or(Invalid("session midi clip no longer exists"))?;
            target.name = name.into();
            Ok(Created::None)
        }
        _ => Err(Invalid("not a session command")),
    }
}

pub(crate) mod clip_follow;
mod commands;
mod transfer;
pub(crate) use transfer::place_in_arrangement;
pub use transfer::{SessionClipPlacement, SessionColumnTarget};
pub(crate) mod console_pads;
pub(crate) mod scene_capture;
pub(crate) mod scene_lead_in;
pub(crate) mod scene_recall;
mod timeline;
use commands::*;
pub use timeline::SceneTimeline;
#[cfg(test)]
mod scene_command_tests {
    use super::*;
    use crate::{Command, Editor, Project};

    #[test]
    fn importing_a_grid_take_preserves_its_acknowledged_period_in_one_edit() {
        let mut editor = Editor::new(Project::new(44_100).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(
                crate::TrackCommand::AddTrack {
                    name: "input".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Scene(scene) = editor
            .execute(
                crate::ClipCommand::AddScene {
                    name: "pass".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("scene")
        };
        let period = BeatTime::from_ratio(4, 3).unwrap();
        let import = |repeat| {
            Command::from(crate::ClipCommand::ImportPreparedSessionAudioClip {
                track,
                scene,
                name: "take".into(),
                path: "recording.wav".into(),
                source_sample_rate: 44_100,
                source_frames: 27_780,
                playback_frames: 27_780,
                conversion_version: crate::IDENTITY_CONVERSION,
                source_start: 0,
                source_end: 27_780,
                repeat,
            })
        };
        let prior = editor.project().snapshot();
        assert!(
            editor
                .execute(import(SessionAudioRepeat::Musical(BeatTime::ZERO)))
                .is_err()
        );
        assert_eq!(prior, editor.project().snapshot());
        let Created::SessionClip(id) = editor
            .execute(import(SessionAudioRepeat::Musical(period)))
            .unwrap()
        else {
            panic!("take")
        };
        let check = |project: &Project| {
            let audio = project.session_audio_clip(id).unwrap();
            let range = audio.loop_range().unwrap();
            assert_eq!(range.period(), Some(period));
            assert_eq!((range.start(), range.end()), (0, 27_780));
        };
        check(editor.project());
        assert!(editor.undo());
        assert!(editor.project().session_cells().is_empty());
        assert!(editor.redo());
        check(editor.project());
    }

    fn fixture(with_note: bool) -> (Project, TrackId, SceneId) {
        let mut editor = Editor::new(Project::new(48_000).expect("project"), 8).expect("editor");
        let track = match editor
            .execute(Command::from(crate::MidiCommand::AddMidiTrack {
                name: "instrument".into(),
            }))
            .expect("track")
        {
            Created::Track(id) => id,
            _ => panic!("track result"),
        };
        let scene = match editor
            .execute(Command::from(crate::ClipCommand::AddScene {
                name: "scene".into(),
            }))
            .expect("scene")
        {
            Created::Scene(id) => id,
            _ => panic!("scene result"),
        };
        let clip = match editor
            .execute(Command::from(crate::ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "cell".into(),
                source_length: BeatTime::from_quarters(4).expect("source length"),
            }))
            .expect("session clip")
        {
            Created::SessionClip(id) => id,
            _ => panic!("session clip result"),
        };
        if with_note {
            editor
                .execute(Command::from(crate::MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::ZERO,
                    duration: BeatTime::ONE,
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                }))
                .expect("note");
        }
        (editor.project().clone(), track, scene)
    }

    fn assert_duplicate_refused_without_mutation(mut project: Project, scene: SceneId) {
        let before = project.clone();
        assert!(apply(&mut project, crate::ClipCommand::DuplicateScene(scene)).is_err());
        assert_eq!(project, before);
    }

    #[test]
    fn duplicate_scene_preflights_all_model_limits_and_id_exhaustion() {
        let (base, _, scene) = fixture(false);

        let mut scenes_full = base.clone();
        let template = scenes_full.session.scenes[0].clone();
        scenes_full
            .session
            .scenes
            .resize_with(MAX_SCENES, || template.clone());
        assert_duplicate_refused_without_mutation(scenes_full, scene);

        let mut cells_full = base.clone();
        let template = cells_full.session.cells[0].clone();
        cells_full
            .session
            .cells
            .resize_with(MAX_SESSION_CELLS, || template.clone());
        assert_duplicate_refused_without_mutation(cells_full, scene);

        let mut clips_full = base.clone();
        let template = clips_full.session.cells[0].clone();
        clips_full
            .session
            .cells
            .resize_with(MAX_CLIPS, || template.clone());
        assert_duplicate_refused_without_mutation(clips_full, scene);

        let (mut notes_full, _, notes_scene) = fixture(true);
        if let SessionCellContent::Midi(clip) = &mut notes_full.session.cells[0].content {
            let template = clip.source.notes[0].clone();
            Arc::make_mut(&mut clip.source)
                .notes
                .resize(midi_note_capacity(), template);
        }
        assert_duplicate_refused_without_mutation(notes_full, notes_scene);

        let mut ids_exhausted = base;
        ids_exhausted.next_id = u64::MAX - 1;
        assert_duplicate_refused_without_mutation(ids_exhausted, scene);
    }

    #[test]
    fn move_scene_preserves_cell_identity_and_does_not_allocate_ids() {
        let (mut project, _, scene) = fixture(true);
        let extra = Scene {
            timeline: None,
            alternative_origin: None,
            id: SceneId(project.next_id),
            name: "second".into(),
            follow_action: SceneFollowAction::None,
            lead_in: None,
            recall: scene_recall::none(),
            morph_bars: 0,
        };
        project.next_id += 1;
        project.session.scenes.push(extra.clone());
        let last = Scene {
            timeline: None,
            alternative_origin: None,
            id: SceneId(project.next_id),
            name: "third".into(),
            follow_action: SceneFollowAction::None,
            lead_in: None,
            recall: scene_recall::none(),
            morph_bars: 0,
        };
        project.next_id += 1;
        project.session.scenes.push(last.clone());
        let next_id = project.next_id;
        let cells = project.session.cells.clone();

        assert_eq!(
            apply(
                &mut project,
                crate::ClipCommand::MoveScene {
                    scene: last.id,
                    before: Some(scene),
                },
            )
            .unwrap(),
            Created::None
        );
        assert_eq!(
            project
                .session
                .scenes
                .iter()
                .map(Scene::id)
                .collect::<Vec<_>>(),
            vec![last.id, scene, extra.id]
        );
        assert_eq!(project.session.cells, cells);
        assert_eq!(project.next_id, next_id);
    }

    #[test]
    fn set_scene_follow_action_validates_bounds_undoes_and_duplicates() {
        let mut editor = crate::Editor::new(crate::Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Scene(s1) = editor
            .execute(Command::from(crate::ClipCommand::AddScene {
                name: "intro".into(),
            }))
            .unwrap()
        else {
            panic!("scene");
        };
        assert_eq!(
            editor.project().scenes()[0].follow_action(),
            SceneFollowAction::None
        );

        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::SetSceneFollowAction {
                    scene: s1,
                    action: SceneFollowAction::NextScene { after_bars: 0 },
                }))
                .is_err()
        );
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::SetSceneFollowAction {
                    scene: s1,
                    action: SceneFollowAction::NextScene {
                        after_bars: MAX_SCENE_FOLLOW_BARS + 1,
                    },
                }))
                .is_err()
        );
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::SetSceneFollowAction {
                    scene: SceneId(999),
                    action: SceneFollowAction::NextScene { after_bars: 2 },
                }))
                .is_err()
        );

        editor
            .execute(Command::from(crate::ClipCommand::SetSceneFollowAction {
                scene: s1,
                action: SceneFollowAction::NextScene { after_bars: 4 },
            }))
            .unwrap();
        assert_eq!(
            editor.project().scenes()[0].follow_action(),
            SceneFollowAction::NextScene { after_bars: 4 }
        );

        let Created::Scene(s2) = editor
            .execute(Command::from(crate::ClipCommand::DuplicateScene(s1)))
            .unwrap()
        else {
            panic!("dup");
        };
        assert_eq!(
            editor
                .project()
                .scenes()
                .iter()
                .find(|s| s.id() == s2)
                .unwrap()
                .follow_action(),
            SceneFollowAction::NextScene { after_bars: 4 }
        );

        assert!(editor.undo());
        assert!(editor.undo());
        assert_eq!(
            editor.project().scenes()[0].follow_action(),
            SceneFollowAction::None
        );
        assert!(editor.redo());
        assert_eq!(
            editor.project().scenes()[0].follow_action(),
            SceneFollowAction::NextScene { after_bars: 4 }
        );
    }
}
