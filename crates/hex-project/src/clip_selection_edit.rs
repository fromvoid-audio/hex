//! One immutable selection-wide property intent. Target membership is validated
//! before mutation; each member reuses canonical scalar semantics. Geometry-changing
//! properties must not run overwrite against another row member midway through a
//! batch. Arrangement rows are therefore detached once, each selected member is
//! edited in isolation, and complete restored rows undergo final validation. No
//! partial history, intermediate cuts, source transplantation or DSP work occurs.
use crate::audio_edit::{DEFAULT_WARP_MODE, initial_audio_warp};
use crate::{
    BeatsPreserve, BeatsTail, ClipFlavor, ClipId, Command, Created, Invalid, MAX_CLIPS, NoteId,
    Project, Tempo, TrackContent, WarpMode, WarpSettings,
};
use std::collections::BTreeSet;

/// A clip-wide value applied to one frozen Arrangement selection. Audio-only
/// values explicitly leave selected MIDI clips unchanged; zero eligible clips refuse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipEdit {
    Active {
        active: bool,
    },
    Gain {
        millidb: i32,
    },
    Pitch {
        cents: i16,
    },
    /// Relative controls preserve each member's own value. Gain overflow or an
    /// out-of-range result refuses the whole edit, matching scalar gain edits.
    GainBy {
        millidb: i32,
    },
    /// Pitch follows the scalar control's saturating -4800..4800-cent limit.
    PitchBy {
        cents: i16,
    },
    Musical {
        enabled: bool,
    },
    SampleBpm {
        tempo: Tempo,
    },
    WarpEnabled {
        enabled: bool,
    },
    /// Choosing an algorithm enables warp, retaining each member's own markers.
    WarpMode {
        mode: WarpMode,
    },
    /// Relative controls retain each algorithm and markers; as with the
    /// existing SetAudioClipWarp(Some) edit, a successful adjustment enables warp.
    WarpAdjust {
        adjustment: WarpAdjustment,
    },
    Looping {
        looping: bool,
    },
    Flavor {
        flavor: ClipFlavor,
    },
    Rename {
        name: String,
    },
    Delete,
}

impl Project {
    /// Retain authored Warp markers. For a new neutral full-source long clip,
    /// choose a pitch-preserving mode with bounded file-backed playback.
    /// The edit and its worker still validate the resulting source and map.
    pub fn audio_warp_settings_for_enable(&self, clip: ClipId) -> Result<WarpSettings, Invalid> {
        let source = self
            .clip(clip)
            .ok_or(Invalid("selected audio clip no longer exists"))?;
        if let Some(settings) = source
            .audio_edit()
            .and_then(|edit| edit.domain.warp.as_ref())
        {
            return Ok(settings.clone());
        }
        let asset_frames = self
            .asset(source.asset())
            .ok_or(Invalid("selected audio clip media is missing"))?
            .playback_frames();
        initial_audio_warp(source, self.tempo_map(), asset_frames)
    }
}

/// Relative algorithm controls retain every member's other settings and markers.
/// A member with an incompatible algorithm refuses the complete selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WarpAdjustment {
    Grain(i16),
    Fluctuation(i8),
    Seed,
    Preserve,
    Tail(BeatsTail),
    Decay(i8),
    Formants(i8),
    Resolution(i16),
}
impl WarpAdjustment {
    fn apply(self, mode: &mut WarpMode) -> Result<(), Invalid> {
        match (self, mode) {
            (
                Self::Grain(delta),
                WarpMode::Tones { grain_ms } | WarpMode::Texture { grain_ms, .. },
            ) => *grain_ms = (i32::from(*grain_ms) + i32::from(delta)).clamp(8, 200) as u16,
            (Self::Fluctuation(delta), WarpMode::Texture { fluctuation, .. }) => {
                *fluctuation = (i16::from(*fluctuation) + i16::from(delta)).clamp(0, 100) as u8
            }
            (Self::Seed, WarpMode::Texture { seed, .. }) => *seed = seed.wrapping_add(1),
            (Self::Preserve, WarpMode::Beats { preserve, .. }) => {
                *preserve = match *preserve {
                    BeatsPreserve::Transients => BeatsPreserve::Division(
                        crate::BeatTime::from_raw(crate::BeatTime::ONE.raw() / 4),
                    ),
                    BeatsPreserve::Division(beat)
                        if beat.raw() < crate::BeatTime::ONE.raw() * 2 =>
                    {
                        BeatsPreserve::Division(crate::BeatTime::from_raw(beat.raw() * 2))
                    }
                    _ => BeatsPreserve::Transients,
                }
            }
            (Self::Tail(selected), WarpMode::Beats { tail, .. }) => *tail = selected,
            (Self::Decay(delta), WarpMode::Beats { decay, .. }) => {
                *decay = (i16::from(*decay) + i16::from(delta)).clamp(0, 100) as u8
            }
            (Self::Formants(delta), WarpMode::ComplexPro { formants, .. }) => {
                *formants = (i16::from(*formants) + i16::from(delta)).clamp(0, 100) as u8
            }
            (Self::Resolution(delta), WarpMode::ComplexPro { envelope, .. }) => {
                *envelope = (i32::from(*envelope) + i32::from(delta)).clamp(32, 512) as u16
            }
            _ => {
                return Err(Invalid(
                    "warp adjustment is unavailable for a selected clip algorithm",
                ));
            }
        }
        Ok(())
    }
}

/// Declared target semantics, independent of UI selection/focus. This exhaustive
/// classification forces every new command to choose its owning scope. A property
/// may be widened by the caller; indexed source edits and geometry cannot be
/// copied to other sources merely because their clips are selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipCommandScope {
    Property {
        clip: ClipId,
        edit: ClipEdit,
    },
    /// Typed source-coordinate edits retain their explicit source owner.
    FocusedSource {
        clip: ClipId,
    },
    /// Whole-source snapshots cannot be broadcast to different retained roots;
    /// a caller explicitly opts into its focused source when multi-selected.
    FocusedSnapshot {
        clip: ClipId,
    },
    FocusedNote {
        note: NoteId,
    },
    Geometry {
        clip: ClipId,
    },
    Explicit,
    Unrelated,
}

impl ClipEdit {
    fn audio_only(&self) -> bool {
        !matches!(
            self,
            Self::Active { .. } | Self::Flavor { .. } | Self::Rename { .. } | Self::Delete
        )
    }
    pub(crate) fn audio_command(
        &self,
        project: &Project,
        clip: ClipId,
    ) -> Result<Command, Invalid> {
        Ok(match self {
            Self::PitchBy { cents } => Command::SetAudioClipPitch {
                clip,
                cents: project
                    .clip(clip)
                    .ok_or(Invalid("selected audio clip no longer exists"))?
                    .audio_edit()
                    .map_or(0, |edit| edit.domain.pitch_cents)
                    .saturating_add(*cents)
                    .clamp(-4_800, 4_800),
            },
            Self::Pitch { cents } => Command::SetAudioClipPitch {
                clip,
                cents: *cents,
            },
            Self::Musical { enabled } => Command::SetAudioClipMusical {
                clip,
                enabled: *enabled,
            },
            Self::SampleBpm { tempo } => Command::SetAudioClipSampleBpm {
                clip,
                tempo: *tempo,
            },
            Self::WarpEnabled { enabled: false } => Command::SetAudioClipWarp {
                clip,
                settings: None,
            },
            Self::WarpEnabled { enabled: true } => Command::SetAudioClipWarp {
                clip,
                settings: Some(project.audio_warp_settings_for_enable(clip)?),
            },
            Self::WarpMode { mode } => {
                let source = project
                    .clip(clip)
                    .ok_or(Invalid("selected audio clip no longer exists"))?;
                mode.validate()?;
                let mut settings = match source
                    .audio_edit()
                    .and_then(|edit| edit.domain.warp.as_ref())
                {
                    Some(settings) => settings.clone(),
                    None => {
                        crate::default_audio_warp(source, project.tempo_map(), DEFAULT_WARP_MODE)?
                    }
                };
                if std::mem::discriminant(mode) != std::mem::discriminant(&settings.mode) {
                    settings.mode = *mode;
                }
                Command::SetAudioClipWarp {
                    clip,
                    settings: Some(settings),
                }
            }
            Self::WarpAdjust { adjustment } => {
                let source = project
                    .clip(clip)
                    .ok_or(Invalid("selected audio clip no longer exists"))?;
                let mut settings = source
                    .audio_edit()
                    .and_then(|edit| edit.domain.warp.as_ref())
                    .ok_or(Invalid("enable warp to edit its algorithm controls"))?
                    .clone();
                adjustment.apply(&mut settings.mode)?;
                Command::SetAudioClipWarp {
                    clip,
                    settings: Some(settings),
                }
            }
            Self::Looping { looping } => Command::SetClipLooping {
                clip,
                looping: *looping,
            },
            Self::Active { .. }
            | Self::Flavor { .. }
            | Self::Rename { .. }
            | Self::Delete
            | Self::Gain { .. }
            | Self::GainBy { .. } => {
                return Err(Invalid("expected an audio processing edit"));
            }
        })
    }
}

fn row(project: &mut Project, index: usize) -> Result<&mut TrackContent, Invalid> {
    project
        .tracks
        .get_mut(index)
        .map(|track| &mut *track.content)
        .ok_or(Invalid("clip edit track changed"))
}

/// Placement metadata cannot change occupancy or a shared source. Read
/// through untouched rows before acquiring mutable clip storage.
fn edit_metadata(
    project: &mut Project,
    selected: &BTreeSet<ClipId>,
    audio: impl Fn(&mut crate::Clip),
    midi: impl Fn(&mut crate::MidiClip),
) {
    for track in &mut project.tracks {
        for index in 0..track.clips().len() {
            if selected.contains(&track.clips()[index].id()) {
                audio(&mut track.content.audio_clips[index]);
            }
        }
        for index in 0..track.midi_clips().len() {
            if selected.contains(&track.midi_clips()[index].id()) {
                midi(&mut track.content.midi_clips[index]);
            }
        }
    }
}

pub(crate) fn selection_ids(clips: &[ClipId]) -> Result<BTreeSet<ClipId>, Invalid> {
    if clips.is_empty() || clips.len() > MAX_CLIPS {
        return Err(Invalid("clip selection must contain 1..16384 clips"));
    }
    let selected: BTreeSet<_> = clips.iter().copied().collect();
    if selected.len() != clips.len() {
        return Err(Invalid("clip selection contains duplicate ids"));
    }
    Ok(selected)
}

pub(crate) fn apply(
    project: &mut Project,
    clips: Vec<ClipId>,
    edit: ClipEdit,
) -> Result<Created, Invalid> {
    let selected = selection_ids(&clips)?;
    let mut found = 0_usize;
    let mut audio = 0_usize;
    let mut audio_rows = [false; crate::MAX_TRACKS];
    for (index, track) in project.tracks().iter().enumerate() {
        let audio_in_track = track
            .clips()
            .iter()
            .filter(|clip| selected.contains(&clip.id()))
            .count();
        audio_rows[index] = audio_in_track != 0;
        audio += audio_in_track;
        found += audio_in_track;
        found += track
            .midi_clips()
            .iter()
            .filter(|clip| selected.contains(&clip.id()))
            .count();
    }
    if found != clips.len() {
        return Err(Invalid("selected arrangement clip no longer exists"));
    }
    if edit.audio_only() && audio == 0 {
        return Err(Invalid("clip property requires a selected audio clip"));
    }

    match edit {
        ClipEdit::Gain { millidb } | ClipEdit::GainBy { millidb } => {
            // Resolve relative bounds for every placement before touching any row.
            let mut gains = Vec::new();
            gains
                .try_reserve_exact(audio)
                .map_err(|_| Invalid("could not reserve clip gain edits"))?;
            for (row, track) in project.tracks().iter().enumerate() {
                for (index, clip) in track.clips().iter().enumerate() {
                    if !selected.contains(&clip.id()) {
                        continue;
                    }
                    let value = if matches!(edit, ClipEdit::GainBy { .. }) {
                        clip.gain()
                            .millidb()
                            .checked_add(millidb)
                            .ok_or(Invalid("relative clip gain exceeds numeric range"))?
                    } else {
                        millidb
                    };
                    let gain = crate::ClipGain::new(value)?;
                    if gain != clip.gain() {
                        gains.push((row, index, gain));
                    }
                }
            }
            for (row, index, gain) in gains {
                project.tracks[row].content.audio_clips[index].gain = gain;
            }
            return Ok(Created::None);
        }
        ClipEdit::Delete => {
            for track in &mut project.tracks {
                let mut ids = track
                    .clips()
                    .iter()
                    .map(|clip| clip.id())
                    .chain(track.midi_clips().iter().map(|clip| clip.id()));
                if !ids.any(|id| selected.contains(&id)) {
                    continue;
                }
                // Copy only survivors. History may still own the complete original row.
                track.content = TrackContent {
                    audio_clips: track
                        .clips()
                        .iter()
                        .filter(|clip| !selected.contains(&clip.id()))
                        .cloned()
                        .collect(),
                    midi_clips: track
                        .midi_clips()
                        .iter()
                        .filter(|clip| !selected.contains(&clip.id()))
                        .cloned()
                        .collect(),
                }
                .into();
            }
            return Ok(Created::None);
        }
        ClipEdit::Active { active } => {
            edit_metadata(
                project,
                &selected,
                |clip| clip.active = active,
                |clip| clip.active = active,
            );
            return Ok(Created::None);
        }
        ClipEdit::Flavor { flavor } => {
            edit_metadata(
                project,
                &selected,
                |clip| clip.flavor = flavor,
                |clip| clip.flavor = flavor,
            );
            return Ok(Created::None);
        }
        ClipEdit::Rename { name } => {
            crate::edit::name_valid(&name)?;
            let label: std::sync::Arc<str> = name.as_str().into();
            edit_metadata(
                project,
                &selected,
                |clip| clip.name = label.clone(),
                |clip| clip.name = label.clone(),
            );
            return Ok(Created::None);
        }
        _ => (),
    }

    let mut candidate = project.clone();
    let mut rows = Vec::new();
    rows.try_reserve_exact(candidate.tracks.len())
        .map_err(|_| Invalid("could not reserve clip edit rows"))?;
    for track in &mut candidate.tracks {
        rows.push(std::mem::take(&mut track.content));
    }
    for (index, original) in rows.iter_mut().enumerate() {
        // Avoid detaching shared clip vectors on tracks with no audio edits.
        if !audio_rows[index] {
            continue;
        }
        for source in &mut original.audio_clips {
            if !selected.contains(&source.id()) {
                continue;
            }
            row(&mut candidate, index)?
                .audio_clips
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve clip edit member"))?;
            row(&mut candidate, index)?.audio_clips.push(source.clone());
            let command = edit.audio_command(&candidate, source.id())?;
            candidate.apply(command)?;
            let active = &mut row(&mut candidate, index)?.audio_clips;
            let changed = active.pop().ok_or(Invalid("clip edit lost its member"))?;
            if !active.is_empty() || changed.id() != source.id() {
                return Err(Invalid("clip edit changed member identity"));
            }
            *source = changed;
        }
    }
    for (track, original) in candidate.tracks.iter_mut().zip(rows) {
        track.content = original;
    }
    if candidate.aliases.sources.is_empty() {
        Project::from_snapshot(candidate.snapshot())?;
    }
    *project = candidate;
    Ok(Created::None)
}

impl Command {
    pub fn clip_scope(&self) -> ClipCommandScope {
        match self {
            Self::WithLockedAutomation(inner) => inner.clip_scope(),
            Self::SetClipActive { clip, active } => ClipCommandScope::Property {
                clip: *clip,
                edit: ClipEdit::Active { active: *active },
            },
            Self::SetAudioClipGain { clip, millidb } => ClipCommandScope::Property {
                clip: *clip,
                edit: ClipEdit::Gain { millidb: *millidb },
            },
            Self::SetAudioClipPitch { clip, cents } => ClipCommandScope::Property {
                clip: *clip,
                edit: ClipEdit::Pitch { cents: *cents },
            },
            Self::SetAudioClipMusical { clip, enabled } => ClipCommandScope::Property {
                clip: *clip,
                edit: ClipEdit::Musical { enabled: *enabled },
            },
            Self::SetAudioClipSampleBpm { clip, tempo } => ClipCommandScope::Property {
                clip: *clip,
                edit: ClipEdit::SampleBpm { tempo: *tempo },
            },
            Self::SetClipLooping { clip, looping } => ClipCommandScope::Property {
                clip: *clip,
                edit: ClipEdit::Looping { looping: *looping },
            },
            Self::SetClipFlavor { clip, flavor } => ClipCommandScope::Property {
                clip: *clip,
                edit: ClipEdit::Flavor { flavor: *flavor },
            },
            Self::RenameClip { clip, name } => ClipCommandScope::Property {
                clip: *clip,
                edit: ClipEdit::Rename { name: name.clone() },
            },
            Self::RenameSessionMidiClip { clip, name } => ClipCommandScope::Property {
                clip: *clip,
                edit: ClipEdit::Rename { name: name.clone() },
            },
            Self::RemoveClip(clip) => ClipCommandScope::Property {
                clip: *clip,
                edit: ClipEdit::Delete,
            },
            Self::RemoveMidiClip(clip) => ClipCommandScope::Property {
                clip: *clip,
                edit: ClipEdit::Delete,
            },
            Self::SetClipFades { clip, .. }
            | Self::SetClipFadeEnvelope { clip, .. }
            | Self::SetAudioClipWarp { clip, .. }
            | Self::SetAudioClipSourceGain { clip, .. }
            | Self::SetClipSourcePhase { clip, .. } => {
                ClipCommandScope::FocusedSnapshot { clip: *clip }
            }
            Self::EditAudioEvents { clip, .. }
            | Self::CreateAudioEventFades { clip, .. }
            | Self::SetSessionAudioClipLoop { clip, .. }
            | Self::SetSessionAudioClipSource { clip, .. }
            | Self::SetSessionMidiClipSource { clip, .. }
            | Self::SetMidiClipSource { clip, .. }
            | Self::ReplaceMidiClipVolume { clip, .. }
            | Self::SetMidiClipGain { clip, .. }
            | Self::SetMidiExpressionLane { clip, .. }
            | Self::SetMidiNoteExpression { clip, .. }
            | Self::EditMidiNotesWithExpression { clip, .. }
            | Self::AddMidiNotesWithExpression { clip, .. }
            | Self::AddMidiNote { clip, .. }
            | Self::AddMidiNotes { clip, .. }
            | Self::SetMidiNotesActive { clip, .. }
            | Self::EditMidiNotes { clip, .. }
            | Self::EditMidiNotesWithSourceExtent { clip, .. }
            | Self::DuplicateMidiSourceRange { clip, .. }
            | Self::UpdateMidiNotes { clip, .. }
            | Self::UpdateMidiNotesWithSourceExtent { clip, .. }
            | Self::UpdateMidiNotesWithSourcePrefix { clip, .. }
            | Self::RemoveMidiNotes { clip, .. } => ClipCommandScope::FocusedSource { clip: *clip },
            Self::ConvertMidiClipToAudio { clip, .. }
            | Self::SplitClip { clip, .. }
            | Self::TrimClipEdge { clip, .. }
            | Self::TrimClipFadeEdge { clip, .. }
            | Self::MoveClip { clip, .. }
            | Self::MoveClipWithOverwrite { clip, .. }
            | Self::MoveClipToNewTrack { clip, .. }
            | Self::CopyClipTo { clip, .. }
            | Self::CopyClipToNewTrack { clip, .. }
            | Self::TrimClip { clip, .. }
            | Self::StretchAudioClipEdge { clip, .. }
            | Self::ResizeAudioClipView { clip, .. }
            | Self::ResizeMidiClipView { clip, .. }
            | Self::NudgeClip { clip, .. }
            | Self::TrimClipEndBy { clip, .. }
            | Self::TrimMidiClipEdge { clip, .. }
            | Self::ExtendMidiClipWithNotes { clip, .. }
            | Self::ExtendMidiClipWithExpressiveNotes { clip, .. }
            | Self::StretchMidiClipEdge { clip, .. }
            | Self::SplitMidiClip { clip, .. }
            | Self::MoveMidiClip { clip, .. }
            | Self::MoveMidiClipWithOverwrite { clip, .. }
            | Self::MoveMidiClipToNewTrack { clip, .. }
            | Self::CopyMidiClipTo { clip, .. }
            | Self::CopyMidiClipToNewTrack { clip, .. } => {
                ClipCommandScope::Geometry { clip: *clip }
            }
            Self::DuplicateClip(clip) => ClipCommandScope::Geometry { clip: *clip },
            Self::DuplicateMidiClip(clip) => ClipCommandScope::Geometry { clip: *clip },
            Self::ConvertAudioClipToMidi(clip) => ClipCommandScope::Geometry { clip: *clip },
            Self::CopyArrangementAudioClipToSession { source, .. }
            | Self::CopyArrangementAudioClipToNewSessionTrack { source, .. } => {
                ClipCommandScope::Geometry { clip: *source }
            }
            Self::CopyArrangementMidiToSession { source, .. }
            | Self::CopyArrangementMidiToNewSessionTrack { source, .. } => {
                ClipCommandScope::Geometry { clip: *source }
            }
            Self::UpdateMidiNote { note, .. } | Self::RemoveMidiNote(note) => {
                ClipCommandScope::FocusedNote { note: *note }
            }
            Self::SetTimeRangeActive { .. }
            | Self::EditClips { .. }
            | Self::DeleteTimeRange { .. }
            | Self::PasteTimeRange { .. }
            | Self::PasteClips { .. }
            | Self::PasteClipsInto { .. }
            | Self::PasteTimeRangeOnSourceTracks { .. }
            | Self::PasteTimeRangeInto { .. }
            | Self::InsertTimeRange { .. }
            | Self::InsertTimeRangeOnSourceTracks { .. }
            | Self::MoveTimeRange { .. }
            | Self::CopyTimeRangeTo { .. }
            | Self::SplitTracksAtFrame { .. }
            | Self::SplitTimeRange { .. }
            | Self::CreateArrangementFades { .. }
            | Self::MoveClipsWithOverwrite { .. }
            | Self::GroupAudioEventRange { .. }
            | Self::GroupTimeRange(_)
            | Self::GroupTimeRangeOrCreate(_)
            | Self::GroupClips(_)
            | Self::DuplicateClips(_)
            | Self::DuplicateAliasClips(_)
            | Self::DuplicateAliasClipsAt { .. }
            | Self::DuplicateAliasClipToNewTrack { .. }
            | Self::MakeClipsUnique(_)
            | Self::ApplyClipSettingsToAliases(_)
            | Self::DuplicateSessionCell { .. }
            | Self::ReverseClips(_) => ClipCommandScope::Explicit,
            Self::InitializeDevice(_)
            | Self::AddArrangementLocator { .. }
            | Self::MoveArrangementLocator { .. }
            | Self::RenameArrangementLocator { .. }
            | Self::RemoveArrangementLocator(_)
            | Self::AddArrangementSection { .. }
            | Self::PlaceLinkedScene { .. }
            | Self::UnlinkSectionScene(_)
            | Self::SetArrangementSectionRange { .. }
            | Self::MoveArrangementSectionMarker { .. }
            | Self::ResizeArrangementSectionMarker { .. }
            | Self::RenameArrangementSection { .. }
            | Self::SetArrangementSectionColor { .. }
            | Self::RemoveArrangementSection(..)
            | Self::ReorderSectionBefore { .. }
            | Self::ReorderSectionAfter { .. }
            | Self::ResizeArrangementSection { .. }
            | Self::ResizeArrangementSectionEdge { .. }
            | Self::ResizeArrangementSectionBoundary { .. }
            | Self::DeleteArrangementSection(_)
            | Self::DeleteArrangementTime { .. }
            | Self::DuplicateArrangementSection(_)
            | Self::DuplicateArrangementTime { .. }
            | Self::InsertArrangementTime { .. }
            | Self::DuplicateArrangementSectionAt { .. }
            | Self::AppendArrangementSectionCopy { .. }
            | Self::MoveArrangementSectionBeyondEnd { .. }
            | Self::ReplaceArrangementSection { .. }
            | Self::PasteArrangementSection { .. }
            | Self::SplitArrangementSection { .. }
            | Self::MergeArrangementSections(_)
            | Self::SetTuning(..)
            | Self::SetTrackColor { .. }
            | Self::ToggleTrackFocalRange { .. }
            | Self::RemoveTrackFocalRange { .. }
            | Self::SeedDefaultMarkTypes
            | Self::AddMarkType { .. }
            | Self::UpdateMarkType { .. }
            | Self::RemoveMarkType(..)
            | Self::InsertTrackWithDevice { .. }
            | Self::InsertDefaultTrackWithDevice { .. }
            | Self::InsertDefaultTrackWithDeviceAndGain { .. }
            | Self::SpliceGainTouch { .. }
            | Self::SpliceGainTouchBatch { .. }
            | Self::ReplaceTrackGainEnvelope { .. }
            | Self::UpsertTrackGainPoint { .. }
            | Self::MoveTrackGainPoint { .. }
            | Self::RemoveTrackGainPoint { .. }
            | Self::ClearTrackGainEnvelope { .. }
            | Self::SetTrackMixerAutomation { .. }
            | Self::FreezeTrack { .. }
            | Self::FreezeTrackWithAsset { .. }
            | Self::UnfreezeTrack { .. }
            | Self::SetRouting(..)
            | Self::SetAudioFeed { .. }
            | Self::SetSidechain { .. }
            | Self::SetDeviceOutputRoute { .. }
            | Self::SetMidiSource { .. }
            | Self::AssignTrackAudioInput { .. }
            | Self::SetTrackOutput { .. }
            | Self::SetTrackInputMonitoring { .. }
            | Self::SetReturnFeed { .. }
            | Self::InsertMainDevice { .. }
            | Self::ReplaceMainDevice { .. }
            | Self::MoveMainDevice { .. }
            | Self::InsertDevice { .. }
            | Self::ReplaceTrackDevice { .. }
            | Self::InsertInstrument { .. }
            | Self::LoadInstrument { .. }
            | Self::ReplaceTrackInstrument { .. }
            | Self::RemoveInstrument { .. }
            | Self::RemoveDevice(..)
            | Self::MoveDevice { .. }
            | Self::MoveTrackDevice { .. }
            | Self::MoveNativeSourceDevice { .. }
            | Self::ReparentDevice { .. }
            | Self::InsertNestedDevice { .. }
            | Self::SpliceDeviceAutomationTouch { .. }
            | Self::SpliceVst3AutomationTouchGroup { .. }
            | Self::ReplaceDeviceModulation { .. }
            | Self::ReplaceDeviceAutomationTarget { .. }
            | Self::ReplaceDeviceAutomation { .. }
            | Self::ManualDeviceEdit { .. }
            | Self::SetDeviceAutomationReadSelection { .. }
            | Self::ReenableDeviceAutomation
            | Self::ReplaceDeviceState { .. }
            | Self::ReplaceDeviceStateWithIdentityReservation { .. }
            | Self::SetDeviceBypass { .. }
            | Self::ToggleDeviceBypass { .. }
            | Self::CompareDevice { .. }
            | Self::ReplaceDeviceComparison { .. }
            | Self::AddReturnTrack { .. }
            | Self::AddReturnTrackWithGain { .. }
            | Self::RemoveReturnTrack(..)
            | Self::RenameReturnTrack { .. }
            | Self::ReturnGain { .. }
            | Self::ReturnMute { .. }
            | Self::SetReturnSend { .. }
            | Self::InsertReturnDevice { .. }
            | Self::ReplaceReturnDevice { .. }
            | Self::MoveReturnDevice { .. }
            | Self::GroupTracks { .. }
            | Self::UngroupTrack(..)
            | Self::ReparentTracks { .. }
            | Self::DuplicateTracks { .. }
            | Self::AddTrack { .. }
            | Self::InsertTrack { .. }
            | Self::InsertDefaultTrack { .. }
            | Self::InsertDefaultTrackWithGain { .. }
            | Self::MoveTrackBefore { .. }
            | Self::MoveTracksBefore { .. }
            | Self::PasteTracks { .. }
            | Self::PasteDevices { .. }
            | Self::RemoveDevices { .. }
            | Self::MoveTrackDevices { .. }
            | Self::ReorderDevices { .. }
            | Self::ImportAudioTrack { .. }
            | Self::CommitArrangementBounce { .. }
            | Self::ImportPreparedAudioTrack { .. }
            | Self::ImportPreparedAudioTrackAt { .. }
            | Self::ImportPreparedAudioClip { .. }
            | Self::ImportPreparedAudioClipWithOverwrite { .. }
            | Self::ImportPreparedSessionAudioClip { .. }
            | Self::ImportExistingAudio { .. }
            | Self::RemoveTrack(..)
            | Self::RemoveTracks(..)
            | Self::SetTrackTags { .. }
            | Self::RenameTrack { .. }
            | Self::Gain { .. }
            | Self::SetTrackGains { .. }
            | Self::Balance { .. }
            | Self::MasterGain { .. }
            | Self::SetProjectTempo { .. }
            | Self::SetTempoPoint { .. }
            | Self::SetMeterPoint { .. }
            | Self::Mute { .. }
            | Self::ToggleSolo { .. }
            | Self::ToggleSoloTracks { .. }
            | Self::SetLoopRegion { .. }
            | Self::ToggleLoopRegion
            | Self::ClearLoopRegion
            | Self::AddAsset { .. }
            | Self::ImportDeviceAsset { .. }
            | Self::ImportDeviceAssetIntoNewInstrument { .. }
            | Self::ImportDeviceAssetReplacingInstrument { .. }
            | Self::ImportDeviceAssetForDeviceState { .. }
            | Self::RemoveAsset(..)
            | Self::RelinkAssets(..)
            | Self::PlaceClip { .. }
            | Self::GainBy { .. }
            | Self::BalanceBy { .. }
            | Self::MasterGainBy { .. }
            | Self::ToggleMute(..)
            | Self::ToggleTracksMute(..)
            | Self::AddMidiTrack { .. }
            | Self::AddScene { .. }
            | Self::InsertScene { .. }
            | Self::DuplicateScene(..)
            | Self::MoveScene { .. }
            | Self::RenameScene { .. }
            | Self::SetSceneFollowAction { .. }
            | Self::RemoveScene(..)
            | Self::CreateSessionMidiClip { .. }
            | Self::CreateSessionAudioClip { .. }
            | Self::MoveSessionCell { .. }
            | Self::DuplicateSessionMidiCell { .. }
            | Self::DuplicateSessionAudioCell { .. }
            | Self::ClearSessionCell { .. }
            | Self::SetSessionStopCell { .. }
            | Self::PlaceMidiClip { .. }
            | Self::BindTrackSource { .. }
            | Self::SetNativeSourceReceiver { .. }
            | Self::CreateNativeSource { .. }
            | Self::RenameNativeSource { .. }
            | Self::RemoveNativeSource(_)
            | Self::PlaceMidiClipWithOverwrite { .. }
            | Self::PlaceMidiClipWithNotes { .. }
            | Self::InsertMidiProcessor { .. }
            | Self::RemoveMidiProcessor { .. }
            | Self::ReplaceTrackMidiProcessor { .. }
            | Self::RetrospectiveCapture { .. }
            | Self::PlaceMidiClipWithExpressiveNotes { .. } => ClipCommandScope::Unrelated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BeatTime, Editor};

    #[test]
    fn edit_clips_applies_to_selection_and_rejects_empty_or_duplicate_ids() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::AddTrack { name: "m".into() })
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = editor
            .execute(Command::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            })
            .unwrap()
        else {
            panic!("clip")
        };
        assert!(
            editor
                .execute(Command::EditClips {
                    clips: Vec::new(),
                    edit: ClipEdit::Active { active: false },
                })
                .is_err()
        );
        assert!(
            editor
                .execute(Command::EditClips {
                    clips: vec![clip, clip],
                    edit: ClipEdit::Active { active: false },
                })
                .is_err()
        );
        editor
            .execute(Command::EditClips {
                clips: vec![clip],
                edit: ClipEdit::Active { active: false },
            })
            .unwrap();
        assert!(!editor.project().midi_clip(clip).unwrap().active());
    }
}
