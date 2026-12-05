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
            Self::PitchBy { cents } => Command::from(crate::ClipCommand::SetAudioClipPitch {
                clip,
                cents: project
                    .clip(clip)
                    .ok_or(Invalid("selected audio clip no longer exists"))?
                    .audio_edit()
                    .map_or(0, |edit| edit.domain.pitch_cents)
                    .saturating_add(*cents)
                    .clamp(-4_800, 4_800),
            }),
            Self::Pitch { cents } => Command::from(crate::ClipCommand::SetAudioClipPitch {
                clip,
                cents: *cents,
            }),
            Self::Musical { enabled } => Command::from(crate::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: *enabled,
            }),
            Self::SampleBpm { tempo } => Command::from(crate::ClipCommand::SetAudioClipSampleBpm {
                clip,
                tempo: *tempo,
            }),
            Self::WarpEnabled { enabled: false } => {
                Command::from(crate::ClipCommand::SetAudioClipWarp {
                    clip,
                    settings: None,
                })
            }
            Self::WarpEnabled { enabled: true } => {
                Command::from(crate::ClipCommand::SetAudioClipWarp {
                    clip,
                    settings: Some(project.audio_warp_settings_for_enable(clip)?),
                })
            }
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
                Command::from(crate::ClipCommand::SetAudioClipWarp {
                    clip,
                    settings: Some(settings),
                })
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
                Command::from(crate::ClipCommand::SetAudioClipWarp {
                    clip,
                    settings: Some(settings),
                })
            }
            Self::Looping { looping } => Command::from(crate::ClipCommand::SetClipLooping {
                clip,
                looping: *looping,
            }),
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
        use crate::{
            AutomationCommand, ClipCommand, DeviceCommand, MidiCommand, RoutingCommand,
            SectionCommand, TrackCommand,
        };

        match self {
            Self::Automation(c) => match c.as_ref() {
                AutomationCommand::WithLockedAutomation(inner) => inner.clip_scope(),
                AutomationCommand::SpliceGainTouch { .. }
                | AutomationCommand::SpliceGainTouchBatch { .. }
                | AutomationCommand::ReplaceTrackGainEnvelope { .. }
                | AutomationCommand::UpsertTrackGainPoint { .. }
                | AutomationCommand::MoveTrackGainPoint { .. }
                | AutomationCommand::RemoveTrackGainPoint { .. }
                | AutomationCommand::ClearTrackGainEnvelope { .. }
                | AutomationCommand::SetTrackMixerAutomation { .. }
                | AutomationCommand::SpliceDeviceAutomationTouch { .. }
                | AutomationCommand::SpliceVst3AutomationTouchGroup { .. }
                | AutomationCommand::ReplaceDeviceAutomationTarget { .. }
                | AutomationCommand::ReplaceDeviceAutomation { .. }
                | AutomationCommand::SetDeviceAutomationReadSelection { .. }
                | AutomationCommand::ReenableDeviceAutomation => ClipCommandScope::Unrelated,
            },
            Self::Clip(c) => match c.as_ref() {
                ClipCommand::SetClipActive { clip, active } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Active { active: *active },
                },
                ClipCommand::SetAudioClipGain { clip, millidb } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Gain { millidb: *millidb },
                },
                ClipCommand::SetAudioClipPitch { clip, cents } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Pitch { cents: *cents },
                },
                ClipCommand::SetAudioClipMusical { clip, enabled } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Musical { enabled: *enabled },
                },
                ClipCommand::SetAudioClipSampleBpm { clip, tempo } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::SampleBpm { tempo: *tempo },
                },
                ClipCommand::SetClipLooping { clip, looping } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Looping { looping: *looping },
                },
                ClipCommand::SetClipFlavor { clip, flavor } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Flavor { flavor: *flavor },
                },
                ClipCommand::RenameClip { clip, name }
                | ClipCommand::RenameSessionMidiClip { clip, name } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Rename { name: name.clone() },
                },
                ClipCommand::RemoveClip(clip) => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Delete,
                },
                ClipCommand::SetClipFades { clip, .. }
                | ClipCommand::SetClipFadeEnvelope { clip, .. }
                | ClipCommand::SetAudioClipWarp { clip, .. }
                | ClipCommand::SetAudioClipSourceGain { clip, .. }
                | ClipCommand::SetClipSourcePhase { clip, .. } => {
                    ClipCommandScope::FocusedSnapshot { clip: *clip }
                }
                ClipCommand::EditAudioEvents { clip, .. }
                | ClipCommand::CreateAudioEventFades { clip, .. }
                | ClipCommand::SetSessionAudioClipLoop { clip, .. }
                | ClipCommand::SetSessionAudioClipSource { clip, .. }
                | ClipCommand::SetSessionMidiClipSource { clip, .. } => {
                    ClipCommandScope::FocusedSource { clip: *clip }
                }
                ClipCommand::ConvertMidiClipToAudio { clip, .. }
                | ClipCommand::SplitClip { clip, .. }
                | ClipCommand::TrimClipEdge { clip, .. }
                | ClipCommand::TrimClipFadeEdge { clip, .. }
                | ClipCommand::MoveClip { clip, .. }
                | ClipCommand::MoveClipWithOverwrite { clip, .. }
                | ClipCommand::MoveClipToNewTrack { clip, .. }
                | ClipCommand::CopyClipTo { clip, .. }
                | ClipCommand::CopyClipToNewTrack { clip, .. }
                | ClipCommand::TrimClip { clip, .. }
                | ClipCommand::StretchAudioClipEdge { clip, .. }
                | ClipCommand::ResizeAudioClipView { clip, .. }
                | ClipCommand::NudgeClip { clip, .. }
                | ClipCommand::TrimClipEndBy { clip, .. } => {
                    ClipCommandScope::Geometry { clip: *clip }
                }
                ClipCommand::DuplicateClip(clip) | ClipCommand::ConvertAudioClipToMidi(clip) => {
                    ClipCommandScope::Geometry { clip: *clip }
                }
                ClipCommand::CopyArrangementAudioClipToSession { source, .. }
                | ClipCommand::CopyArrangementAudioClipToNewSessionTrack { source, .. }
                | ClipCommand::CopyArrangementMidiToSession { source, .. }
                | ClipCommand::CopyArrangementMidiToNewSessionTrack { source, .. } => {
                    ClipCommandScope::Geometry { clip: *source }
                }
                ClipCommand::SetTimeRangeActive { .. }
                | ClipCommand::EditClips { .. }
                | ClipCommand::DeleteTimeRange { .. }
                | ClipCommand::PasteTimeRange { .. }
                | ClipCommand::PasteClips { .. }
                | ClipCommand::PasteClipsInto { .. }
                | ClipCommand::PasteTimeRangeOnSourceTracks { .. }
                | ClipCommand::PasteTimeRangeInto { .. }
                | ClipCommand::InsertTimeRange { .. }
                | ClipCommand::InsertTimeRangeOnSourceTracks { .. }
                | ClipCommand::MoveTimeRange { .. }
                | ClipCommand::CopyTimeRangeTo { .. }
                | ClipCommand::SplitTracksAtFrame { .. }
                | ClipCommand::SplitTimeRange { .. }
                | ClipCommand::CreateArrangementFades { .. }
                | ClipCommand::MoveClipsWithOverwrite { .. }
                | ClipCommand::GroupAudioEventRange { .. }
                | ClipCommand::GroupTimeRange(_)
                | ClipCommand::GroupTimeRangeOrCreate(_)
                | ClipCommand::GroupClips(_)
                | ClipCommand::DuplicateClips(_)
                | ClipCommand::DuplicateAliasClips(_)
                | ClipCommand::DuplicateAliasClipsAt { .. }
                | ClipCommand::DuplicateAliasClipToNewTrack { .. }
                | ClipCommand::MakeClipsUnique(_)
                | ClipCommand::ApplyClipSettingsToAliases(_)
                | ClipCommand::DuplicateSessionCell { .. }
                | ClipCommand::ReverseClips(_)
                | ClipCommand::RemoveClipSilence { .. } => ClipCommandScope::Explicit,
                ClipCommand::ImportAudioTrack { .. }
                | ClipCommand::CommitArrangementBounce { .. }
                | ClipCommand::ImportPreparedAudioTrack { .. }
                | ClipCommand::ImportPreparedAudioTrackAt { .. }
                | ClipCommand::ImportPreparedAudioClip { .. }
                | ClipCommand::ImportPreparedAudioClipWithOverwrite { .. }
                | ClipCommand::ImportPreparedSessionAudioClip { .. }
                | ClipCommand::ImportExistingAudio { .. }
                | ClipCommand::AddAsset { .. }
                | ClipCommand::RemoveAsset(..)
                | ClipCommand::RelinkAssets(..)
                | ClipCommand::PlaceClip { .. }
                | ClipCommand::AddScene { .. }
                | ClipCommand::InsertScene { .. }
                | ClipCommand::DuplicateScene(..)
                | ClipCommand::MoveScene { .. }
                | ClipCommand::RenameScene { .. }
                | ClipCommand::SetSceneFollowAction { .. }
                | ClipCommand::RemoveScene(..)
                | ClipCommand::CreateSessionMidiClip { .. }
                | ClipCommand::CreateSessionAudioClip { .. }
                | ClipCommand::MoveSessionCell { .. }
                | ClipCommand::DuplicateSessionMidiCell { .. }
                | ClipCommand::DuplicateSessionAudioCell { .. }
                | ClipCommand::ClearSessionCell { .. }
                | ClipCommand::SetSessionStopCell { .. } => ClipCommandScope::Unrelated,
            },
            Self::Midi(c) => match c.as_ref() {
                MidiCommand::RemoveMidiClip(clip) => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Delete,
                },
                MidiCommand::SetMidiClipSource { clip, .. }
                | MidiCommand::ReplaceMidiClipVolume { clip, .. }
                | MidiCommand::SetMidiClipGain { clip, .. }
                | MidiCommand::SetMidiExpressionLane { clip, .. }
                | MidiCommand::SetMidiNoteExpression { clip, .. }
                | MidiCommand::EditMidiNotesWithExpression { clip, .. }
                | MidiCommand::AddMidiNotesWithExpression { clip, .. }
                | MidiCommand::AddMidiNote { clip, .. }
                | MidiCommand::AddMidiNotes { clip, .. }
                | MidiCommand::SetMidiNotesActive { clip, .. }
                | MidiCommand::EditMidiNotes { clip, .. }
                | MidiCommand::EditMidiNotesWithSourceExtent { clip, .. }
                | MidiCommand::DuplicateMidiSourceRange { clip, .. }
                | MidiCommand::UpdateMidiNotes { clip, .. }
                | MidiCommand::UpdateMidiNotesWithSourceExtent { clip, .. }
                | MidiCommand::UpdateMidiNotesWithSourcePrefix { clip, .. }
                | MidiCommand::RemoveMidiNotes { clip, .. } => {
                    ClipCommandScope::FocusedSource { clip: *clip }
                }
                MidiCommand::ResizeMidiClipView { clip, .. }
                | MidiCommand::TrimMidiClipEdge { clip, .. }
                | MidiCommand::ExtendMidiClipWithNotes { clip, .. }
                | MidiCommand::ExtendMidiClipWithExpressiveNotes { clip, .. }
                | MidiCommand::StretchMidiClipEdge { clip, .. }
                | MidiCommand::SplitMidiClip { clip, .. }
                | MidiCommand::MoveMidiClip { clip, .. }
                | MidiCommand::MoveMidiClipWithOverwrite { clip, .. }
                | MidiCommand::MoveMidiClipToNewTrack { clip, .. }
                | MidiCommand::CopyMidiClipTo { clip, .. }
                | MidiCommand::CopyMidiClipToNewTrack { clip, .. } => {
                    ClipCommandScope::Geometry { clip: *clip }
                }
                MidiCommand::DuplicateMidiClip(clip) => ClipCommandScope::Geometry { clip: *clip },
                MidiCommand::UpdateMidiNote { note, .. } | MidiCommand::RemoveMidiNote(note) => {
                    ClipCommandScope::FocusedNote { note: *note }
                }
                MidiCommand::AddMidiTrack { .. }
                | MidiCommand::PlaceMidiClip { .. }
                | MidiCommand::PlaceMidiClipWithOverwrite { .. }
                | MidiCommand::PlaceMidiClipWithNotes { .. }
                | MidiCommand::PlaceMidiClipWithExpressiveNotes { .. }
                | MidiCommand::PlaceMidiClipWithSourceWindow { .. } => ClipCommandScope::Unrelated,
            },
            Self::Section(c) => match c.as_ref() {
                SectionCommand::AddArrangementLocator { .. }
                | SectionCommand::MoveArrangementLocator { .. }
                | SectionCommand::RenameArrangementLocator { .. }
                | SectionCommand::RemoveArrangementLocator(_)
                | SectionCommand::AddArrangementSection { .. }
                | SectionCommand::PlaceLinkedScene { .. }
                | SectionCommand::UnlinkSectionScene(_)
                | SectionCommand::SetArrangementSectionRange { .. }
                | SectionCommand::MoveArrangementSectionMarker { .. }
                | SectionCommand::ResizeArrangementSectionMarker { .. }
                | SectionCommand::RenameArrangementSection { .. }
                | SectionCommand::SetArrangementSectionColor { .. }
                | SectionCommand::RemoveArrangementSection(..)
                | SectionCommand::ReorderSectionBefore { .. }
                | SectionCommand::ReorderSectionAfter { .. }
                | SectionCommand::ResizeArrangementSection { .. }
                | SectionCommand::ResizeArrangementSectionEdge { .. }
                | SectionCommand::ResizeArrangementSectionBoundary { .. }
                | SectionCommand::DeleteArrangementSection(_)
                | SectionCommand::DeleteArrangementTime { .. }
                | SectionCommand::DuplicateArrangementSection(_)
                | SectionCommand::DuplicateArrangementTime { .. }
                | SectionCommand::InsertArrangementTime { .. }
                | SectionCommand::DuplicateArrangementSectionAt { .. }
                | SectionCommand::AppendArrangementSectionCopy { .. }
                | SectionCommand::MoveArrangementSectionBeyondEnd { .. }
                | SectionCommand::ReplaceArrangementSection { .. }
                | SectionCommand::PasteArrangementSection { .. }
                | SectionCommand::SplitArrangementSection { .. }
                | SectionCommand::MergeArrangementSections(_) => ClipCommandScope::Unrelated,
            },
            Self::Routing(c) => match c.as_ref() {
                RoutingCommand::SetRouting(..)
                | RoutingCommand::SetAudioFeed { .. }
                | RoutingCommand::SetSidechain { .. }
                | RoutingCommand::SetDeviceOutputRoute { .. }
                | RoutingCommand::SetMidiSource { .. }
                | RoutingCommand::AssignTrackAudioInput { .. }
                | RoutingCommand::SetTrackOutput { .. }
                | RoutingCommand::SetTrackInputMonitoring { .. }
                | RoutingCommand::SetReturnFeed { .. } => ClipCommandScope::Unrelated,
            },
            Self::Device(c) => match c.as_ref() {
                DeviceCommand::InitializeDevice(_)
                | DeviceCommand::CreateNativeSource { .. }
                | DeviceCommand::BindTrackSource { .. }
                | DeviceCommand::SetNativeSourceReceiver { .. }
                | DeviceCommand::RenameNativeSource { .. }
                | DeviceCommand::RemoveNativeSource(_)
                | DeviceCommand::InsertMainDevice { .. }
                | DeviceCommand::ReplaceMainDevice { .. }
                | DeviceCommand::MoveMainDevice { .. }
                | DeviceCommand::InsertDevice { .. }
                | DeviceCommand::ReplaceTrackDevice { .. }
                | DeviceCommand::InsertMidiProcessor { .. }
                | DeviceCommand::RemoveMidiProcessor { .. }
                | DeviceCommand::ReplaceTrackMidiProcessor { .. }
                | DeviceCommand::InsertInstrument { .. }
                | DeviceCommand::LoadInstrument { .. }
                | DeviceCommand::ReplaceTrackInstrument { .. }
                | DeviceCommand::RemoveInstrument { .. }
                | DeviceCommand::RemoveDevice(..)
                | DeviceCommand::MoveDevice { .. }
                | DeviceCommand::MoveTrackDevice { .. }
                | DeviceCommand::MoveTrackDevices { .. }
                | DeviceCommand::ReorderDevices { .. }
                | DeviceCommand::MoveNativeSourceDevice { .. }
                | DeviceCommand::InsertNestedDevice { .. }
                | DeviceCommand::ReparentDevice { .. }
                | DeviceCommand::ReplaceDeviceModulation { .. }
                | DeviceCommand::ManualDeviceEdit { .. }
                | DeviceCommand::ReplaceDeviceState { .. }
                | DeviceCommand::ReplaceDeviceStateWithIdentityReservation { .. }
                | DeviceCommand::SetDeviceBypass { .. }
                | DeviceCommand::ToggleDeviceBypass { .. }
                | DeviceCommand::CompareDevice { .. }
                | DeviceCommand::ReplaceDeviceComparison { .. }
                | DeviceCommand::InsertReturnDevice { .. }
                | DeviceCommand::ReplaceReturnDevice { .. }
                | DeviceCommand::MoveReturnDevice { .. }
                | DeviceCommand::RemoveDevices { .. }
                | DeviceCommand::PasteDevices { .. }
                | DeviceCommand::ImportDeviceAsset { .. }
                | DeviceCommand::ImportDeviceAssetIntoNewInstrument { .. }
                | DeviceCommand::ImportDeviceAssetReplacingInstrument { .. }
                | DeviceCommand::ImportDeviceAssetForDeviceState { .. } => {
                    ClipCommandScope::Unrelated
                }
            },
            Self::Track(c) => match c.as_ref() {
                TrackCommand::RetrospectiveCapture { .. }
                | TrackCommand::GroupTracks { .. }
                | TrackCommand::UngroupTrack(..)
                | TrackCommand::ReparentTracks { .. }
                | TrackCommand::DuplicateTracks { .. }
                | TrackCommand::SetTuning(..)
                | TrackCommand::SetTrackColor { .. }
                | TrackCommand::ToggleTrackFocalRange { .. }
                | TrackCommand::RemoveTrackFocalRange { .. }
                | TrackCommand::SeedDefaultMarkTypes
                | TrackCommand::AddMarkType { .. }
                | TrackCommand::UpdateMarkType { .. }
                | TrackCommand::RemoveMarkType(..)
                | TrackCommand::InsertTrackWithDevice { .. }
                | TrackCommand::InsertDefaultTrackWithDevice { .. }
                | TrackCommand::InsertDefaultTrackWithDeviceAndGain { .. }
                | TrackCommand::FreezeTrack { .. }
                | TrackCommand::FreezeTrackWithAsset { .. }
                | TrackCommand::UnfreezeTrack { .. }
                | TrackCommand::AddReturnTrack { .. }
                | TrackCommand::AddReturnTrackWithGain { .. }
                | TrackCommand::RemoveReturnTrack(..)
                | TrackCommand::RenameReturnTrack { .. }
                | TrackCommand::ReturnGain { .. }
                | TrackCommand::ReturnMute { .. }
                | TrackCommand::SetReturnSend { .. }
                | TrackCommand::PasteTracks { .. }
                | TrackCommand::AddTrack { .. }
                | TrackCommand::InsertTrack { .. }
                | TrackCommand::InsertDefaultTrack { .. }
                | TrackCommand::InsertDefaultTrackWithGain { .. }
                | TrackCommand::MoveTrackBefore { .. }
                | TrackCommand::MoveTracksBefore { .. }
                | TrackCommand::RemoveTrack(..)
                | TrackCommand::RemoveTracks(..)
                | TrackCommand::SetTrackTags { .. }
                | TrackCommand::RenameTrack { .. }
                | TrackCommand::Gain { .. }
                | TrackCommand::SetTrackGains { .. }
                | TrackCommand::Balance { .. }
                | TrackCommand::MasterGain { .. }
                | TrackCommand::SetProjectTempo { .. }
                | TrackCommand::SetTempoPoint { .. }
                | TrackCommand::SetMeterPoint { .. }
                | TrackCommand::Mute { .. }
                | TrackCommand::ToggleSolo { .. }
                | TrackCommand::ToggleSoloTracks { .. }
                | TrackCommand::SetLoopRegion { .. }
                | TrackCommand::ToggleLoopRegion
                | TrackCommand::ClearLoopRegion
                | TrackCommand::GainBy { .. }
                | TrackCommand::BalanceBy { .. }
                | TrackCommand::MasterGainBy { .. }
                | TrackCommand::ToggleMute(..)
                | TrackCommand::ToggleTracksMute(..) => ClipCommandScope::Unrelated,
            },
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
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "m".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::EditClips {
                    clips: Vec::new(),
                    edit: ClipEdit::Active { active: false },
                }))
                .is_err()
        );
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::EditClips {
                    clips: vec![clip, clip],
                    edit: ClipEdit::Active { active: false },
                }))
                .is_err()
        );
        editor
            .execute(Command::from(crate::ClipCommand::EditClips {
                clips: vec![clip],
                edit: ClipEdit::Active { active: false },
            }))
            .unwrap();
        assert!(!editor.project().midi_clip(clip).unwrap().active());
    }
}
