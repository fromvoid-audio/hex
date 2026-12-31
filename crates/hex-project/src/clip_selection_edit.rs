//! One immutable selection-wide property intent. Target membership is validated
//! before mutation; each member reuses canonical scalar semantics. Geometry-changing
//! properties must not run overwrite against another row member midway through a
//! batch. Arrangement rows are therefore detached once, each selected member is
//! edited in isolation, and complete restored rows undergo final validation. No
//! partial history, intermediate cuts, source transplantation or DSP work occurs.
use crate::audio_edit::{DEFAULT_WARP_MODE, initial_audio_warp};
use crate::{
    BeatsPreserve, BeatsTail, Clip, ClipFade, ClipFlavor, ClipId, Command, Created, FadeCurveLaw,
    Invalid, MAX_CLIPS, Project, Tempo, TempoMap, TrackContent, WarpMode, WarpSettings,
};
use std::collections::BTreeSet;

/// A clip-wide value for an Arrangement selection or, for color only, a
/// Launcher selection. Targets cannot mix these two surfaces. Audio-only
/// values explicitly leave selected MIDI clips unchanged; zero eligible clips refuse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipEdit {
    Active {
        active: bool,
    },
    Gain {
        millidb: i32,
    },
    /// One variation on independent arrangement audio. Linked pitch edits
    /// would also change an unselected peer while gain remains local.
    PitchAndGain {
        cents: i16,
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
    /// Repeat-resize every selected audio and MIDI placement in one overwrite plan.
    RepeatEdge(crate::RepeatEdge),
    /// Extend each placement by its own length from the start of the key hold.
    LoopDuplicate(Vec<crate::LoopStep>),
    Looping {
        looping: bool,
    },
    /// Instance one fade-side edit across every active selected audio clip,
    /// clamping lengths to each clip's span while preserving its unedited side.
    Fade(ClipFadeEdit),
    Flavor {
        flavor: ClipFlavor,
    },
    Rename {
        name: String,
    },
    Delete,
}

/// A fade-side edit instanced across a frozen selection of active audio clips.
///
/// Each target clip fits the edited side to its own local duration (clamping
/// the opposite ramp if the two would exceed the clip span) while preserving
/// its own unedited side and leaving MIDI or muted clips untouched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipFadeEdit {
    /// Set fade-in length (clamped to clip span; pushes fade-out if needed),
    /// activating default S-curve law when opening a ramp from zero.
    FadeIn { frames: u64 },
    /// Set fade-out length (clamped to clip span; pushes fade-in if needed),
    /// activating default S-curve law when opening a ramp from zero.
    FadeOut { frames: u64 },
    /// Set fade-in curve shape (`curve`, `position`, `law`).
    InCurve {
        curve: i16,
        position: u16,
        law: FadeCurveLaw,
    },
    /// Set fade-out curve shape (`curve`, `position`, `law`).
    OutCurve {
        curve: i16,
        position: u16,
        law: FadeCurveLaw,
    },
    /// Set fade-in endpoint floor (`0..=1000` thousandths of unity).
    InFloor { floor: u16 },
    /// Set fade-out endpoint floor (`0..=1000` thousandths of unity).
    OutFloor { floor: u16 },
    /// Reset only fade-in (length 0, floor 0, straight linear ramp).
    ResetIn,
    /// Reset only fade-out (length 0, floor 0, straight linear ramp).
    ResetOut,
    /// Reset both fade-in and fade-out to neutral.
    ResetBoth,
}

impl ClipFadeEdit {
    /// Compute the resulting corner-anchored [`ClipFade`] for `clip` under `tempo`.
    pub fn apply_to_clip(self, clip: &Clip, tempo: &TempoMap) -> Result<ClipFade, Invalid> {
        let span = clip.duration();
        let local = clip.visible_corner_fade(tempo)?;
        let rebuild = |fade_in: u64,
                       fade_out: u64,
                       in_curve: i16,
                       out_curve: i16,
                       in_position: u16,
                       out_position: u16,
                       in_floor: u16,
                       out_floor: u16,
                       laws: [FadeCurveLaw; 2]|
         -> Result<ClipFade, Invalid> {
            ClipFade::new(span, 0, fade_in, fade_out)?
                .with_shape(0, 0, in_curve, out_curve)?
                .with_curve_positions(in_position, out_position)?
                .with_endpoint_floors(in_floor, out_floor)
                .map(|next| next.with_curve_laws(laws))
        };
        let local_in = local.fade_in().min(span);
        let local_out = local.fade_out().min(span);
        match self {
            Self::FadeIn { frames } => {
                let fade_in = frames.min(span);
                let fade_out = local.fade_out().min(span - fade_in);
                rebuild(
                    fade_in,
                    fade_out,
                    local.in_curve(),
                    local.out_curve(),
                    local.in_position(),
                    local.out_position(),
                    local.in_floor(),
                    local.out_floor(),
                    local.curve_laws(),
                )
                .map(|next| next.with_new_ramp_defaults(local))
            }
            Self::FadeOut { frames } => {
                let fade_out = frames.min(span);
                let fade_in = local.fade_in().min(span - fade_out);
                rebuild(
                    fade_in,
                    fade_out,
                    local.in_curve(),
                    local.out_curve(),
                    local.in_position(),
                    local.out_position(),
                    local.in_floor(),
                    local.out_floor(),
                    local.curve_laws(),
                )
                .map(|next| next.with_new_ramp_defaults(local))
            }
            Self::InCurve {
                curve,
                position,
                law,
            } => {
                if local_in == 0 {
                    return Ok(clip.retained_fade());
                }
                let mut laws = local.curve_laws();
                laws[0] = law;
                rebuild(
                    local_in,
                    local_out,
                    curve,
                    local.out_curve(),
                    position,
                    local.out_position(),
                    local.in_floor(),
                    local.out_floor(),
                    laws,
                )
            }
            Self::OutCurve {
                curve,
                position,
                law,
            } => {
                if local_out == 0 {
                    return Ok(clip.retained_fade());
                }
                let mut laws = local.curve_laws();
                laws[1] = law;
                rebuild(
                    local_in,
                    local_out,
                    local.in_curve(),
                    curve,
                    local.in_position(),
                    position,
                    local.in_floor(),
                    local.out_floor(),
                    laws,
                )
            }
            Self::InFloor { floor } => rebuild(
                local_in,
                local_out,
                local.in_curve(),
                local.out_curve(),
                local.in_position(),
                local.out_position(),
                floor,
                local.out_floor(),
                local.curve_laws(),
            ),
            Self::OutFloor { floor } => rebuild(
                local_in,
                local_out,
                local.in_curve(),
                local.out_curve(),
                local.in_position(),
                local.out_position(),
                local.in_floor(),
                floor,
                local.curve_laws(),
            ),
            Self::ResetIn => rebuild(
                0,
                local_out,
                local.in_curve(),
                local.out_curve(),
                local.in_position(),
                local.out_position(),
                0,
                local.out_floor(),
                local.curve_laws(),
            )
            .map(|next| next.straighten_ramp(false)),
            Self::ResetOut => rebuild(
                local_in,
                0,
                local.in_curve(),
                local.out_curve(),
                local.in_position(),
                local.out_position(),
                local.in_floor(),
                0,
                local.curve_laws(),
            )
            .map(|next| next.straighten_ramp(true)),
            Self::ResetBoth => ClipFade::neutral(span),
        }
    }
}

impl Project {
    /// Retain authored Warp markers. For a new neutral full-source long clip,
    /// choose a pitch-preserving mode with bounded file-backed playback.
    /// The edit and its worker still validate the resulting source and map.
    pub fn audio_warp_settings_for_enable(&self, clip: ClipId) -> Result<WarpSettings, Invalid> {
        let source = self
            .editable_audio_clip(clip)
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
mod scope;
pub use scope::ClipCommandScope;

impl ClipEdit {
    fn audio_only(&self) -> bool {
        !matches!(
            self,
            Self::RepeatEdge(_)
                | Self::LoopDuplicate(_)
                | Self::Active { .. }
                | Self::Flavor { .. }
                | Self::Rename { .. }
                | Self::Delete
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
            Self::Pitch { cents } | Self::PitchAndGain { cents, .. } => {
                Command::from(crate::ClipCommand::SetAudioClipPitch {
                    clip,
                    cents: *cents,
                })
            }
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
            Self::Fade(fade_edit) => {
                let source = project
                    .clip(clip)
                    .ok_or(Invalid("selected audio clip no longer exists"))?;
                let fade = fade_edit.apply_to_clip(source, project.tempo_map())?;
                Command::from(crate::ClipCommand::SetClipFadeEnvelope { clip, fade })
            }
            Self::RepeatEdge(_)
            | Self::LoopDuplicate(_)
            | Self::Active { .. }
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
    let mut active_audio = 0_usize;
    let mut audio_rows = [false; crate::MAX_TRACKS];
    for (index, track) in project.tracks().iter().enumerate() {
        let mut audio_in_track = 0_usize;
        for clip in track.clips() {
            if selected.contains(&clip.id()) {
                audio_in_track += 1;
                if clip.active() {
                    active_audio += 1;
                }
            }
        }
        audio_rows[index] = audio_in_track != 0;
        audio += audio_in_track;
        found += audio_in_track;
        found += track
            .midi_clips()
            .iter()
            .filter(|clip| selected.contains(&clip.id()))
            .count();
    }
    if found == 0
        && let ClipEdit::Flavor { flavor } = edit
    {
        use crate::SessionCellContent;
        // A group may include both audio and MIDI. Validate the entire frozen
        // selection before writing placement colors, including after a move.
        let selected_cell =
            |cell: &crate::SessionCell| cell.clip_id().is_some_and(|id| selected.contains(&id));
        if project
            .session_cells()
            .iter()
            .filter(|cell| selected_cell(cell))
            .count()
            != selected.len()
        {
            return Err(Invalid("selected Launcher clip no longer exists"));
        }
        for cell in &mut project.session.cells {
            if selected_cell(cell) {
                match &mut cell.content {
                    SessionCellContent::Audio(clip) => clip.body_mut().flavor = flavor,
                    SessionCellContent::Midi(clip) => clip.flavor = flavor,
                    SessionCellContent::Stop => {}
                }
            }
        }
        return Ok(Created::None);
    }
    if found != clips.len() {
        return Err(Invalid("selected arrangement clip no longer exists"));
    }
    if edit.audio_only() && audio == 0 {
        return Err(Invalid("clip property requires a selected audio clip"));
    }
    if matches!(edit, ClipEdit::Fade(_)) && active_audio == 0 {
        return Err(Invalid("fade edits are disabled for muted clips"));
    }

    match edit {
        ClipEdit::RepeatEdge(repeat) => return repeat.apply(project, &selected),
        ClipEdit::LoopDuplicate(steps) => {
            return crate::clip_group::duplicate_loops(project, &selected, steps);
        }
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

    let paired_gain = if let ClipEdit::PitchAndGain { millidb, .. } = edit {
        if clips.iter().any(|id| project.clip_alias(*id).is_some()) {
            return Err(Invalid("unlink clips before varying pitch and gain"));
        }
        Some(crate::ClipGain::new(millidb)?)
    } else {
        None
    };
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
            if !selected.contains(&source.id())
                || (matches!(edit, ClipEdit::Fade(_)) && !source.active())
            {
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
            let mut changed = active.pop().ok_or(Invalid("clip edit lost its member"))?;
            if !active.is_empty() || changed.id() != source.id() {
                return Err(Invalid("clip edit changed member identity"));
            }
            if let Some(gain) = paired_gain {
                changed.gain = gain;
            }
            *source = changed;
        }
    }
    for (track, original) in candidate.tracks.iter_mut().zip(rows) {
        track.content = original;
    }
    if candidate.aliases.sources.is_empty() {
        candidate.validate_in_place()?;
    }
    *project = candidate;
    Ok(Created::None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BeatTime, Editor};

    #[test]
    fn pitch_and_gain_variations_are_atomic_and_require_independent_clips() {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(
                crate::ClipCommand::ImportAudioTrack {
                    name: "voice".into(),
                    path: "voice.wav".into(),
                    sample_rate: 48000,
                    frames: 96000,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("import")
        };
        let edit = |cents, millidb| {
            Command::from(crate::ClipCommand::EditClips {
                clips: vec![clip],
                edit: ClipEdit::PitchAndGain { cents, millidb },
            })
        };
        let original = editor.project().clone();
        assert!(editor.execute(edit(4801, -3000)).is_err());
        assert!(editor.execute(edit(100, 24001)).is_err());
        assert_eq!(editor.project(), &original);
        editor.execute(edit(-200, -3000)).unwrap();
        let changed = editor.project().clip(clip).unwrap();
        assert_eq!(changed.gain().millidb(), -3000);
        assert_eq!(changed.audio_edit().unwrap().domain.pitch_cents, -200);
        assert!(editor.undo());
        assert_eq!(editor.project(), &original);
        assert!(editor.redo());
        assert_eq!(editor.project().clip(clip).unwrap().gain().millidb(), -3000);
        editor
            .execute(crate::ClipCommand::DuplicateAliasClips(vec![clip]).into())
            .unwrap();
        let linked = editor.project().clone();
        assert!(editor.execute(edit(100, 1000)).is_err());
        assert_eq!(editor.project(), &linked);
    }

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

    #[test]
    fn edit_clips_fade_instances_across_active_audio_clips_and_undoes_atomically() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track_a) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "a".into(),
            }))
            .unwrap()
        else {
            panic!("track a")
        };
        let Created::Track(track_b) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "b".into(),
            }))
            .unwrap()
        else {
            panic!("track b")
        };
        let Created::Asset(asset) = editor
            .execute(Command::from(crate::ClipCommand::AddAsset {
                path: std::path::PathBuf::from("a.wav"),
                sample_rate: 48_000,
                frames: 96_000,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        let Created::Clip(long_clip) = editor
            .execute(Command::from(crate::ClipCommand::PlaceClip {
                track: track_a,
                asset,
                start: 0,
                duration: 96_000,
                source_offset: 0,
                source_length: 96_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("long clip")
        };
        let Created::Clip(short_clip) = editor
            .execute(Command::from(crate::ClipCommand::PlaceClip {
                track: track_b,
                asset,
                start: 0,
                duration: 24_000,
                source_offset: 0,
                source_length: 96_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("short clip")
        };
        let Created::Clip(muted_clip) = editor
            .execute(Command::from(crate::ClipCommand::PlaceClip {
                track: track_a,
                asset,
                start: 96_000,
                duration: 48_000,
                source_offset: 0,
                source_length: 96_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("muted clip")
        };
        let Created::Clip(midi_clip) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track: track_b,
                start: BeatTime::from_quarters(4).unwrap(),
                length: BeatTime::from_quarters(2).unwrap(),
            }))
            .unwrap()
        else {
            panic!("midi clip")
        };
        // Give short_clip an existing fade-out and mute muted_clip.
        editor
            .execute(Command::from(crate::ClipCommand::SetClipFades {
                clip: short_clip,
                fade_in: 0,
                fade_out: 10_000,
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::EditClips {
                clips: vec![muted_clip],
                edit: ClipEdit::Active { active: false },
            }))
            .unwrap();

        let before_long = editor.project().clip(long_clip).unwrap().retained_fade();
        let before_short = editor.project().clip(short_clip).unwrap().retained_fade();
        let before_muted = editor.project().clip(muted_clip).unwrap().retained_fade();

        // 1. FadeIn across mixed selection applies to active audio clips, clamps opposite
        //    fade-out on shorter clip, skips muted audio & MIDI clips, and undoes in one step.
        editor
            .execute(Command::from(crate::ClipCommand::EditClips {
                clips: vec![long_clip, short_clip, muted_clip, midi_clip],
                edit: ClipEdit::Fade(ClipFadeEdit::FadeIn { frames: 20_000 }),
            }))
            .unwrap();
        let long_after = editor.project().clip(long_clip).unwrap().retained_fade();
        let short_after = editor.project().clip(short_clip).unwrap().retained_fade();
        assert_eq!(long_after.fade_in(), 20_000);
        assert_eq!(long_after.fade_out(), 0);
        assert_eq!(long_after.curve_laws()[0], ClipFade::DEFAULT_S_CURVE);
        assert_eq!(short_after.fade_in(), 20_000);
        assert_eq!(short_after.fade_out(), 4_000);
        assert_eq!(short_after.curve_laws()[0], ClipFade::DEFAULT_S_CURVE);
        assert_eq!(
            editor.project().clip(muted_clip).unwrap().retained_fade(),
            before_muted
        );
        assert!(editor.undo());
        assert_eq!(
            editor.project().clip(long_clip).unwrap().retained_fade(),
            before_long
        );
        assert_eq!(
            editor.project().clip(short_clip).unwrap().retained_fade(),
            before_short
        );
        assert!(editor.redo());

        // 2. Curve and floor edits preserve each clip's own ramp lengths and opposite side,
        //    and curve edits leave zero-length ramps untouched.
        editor
            .execute(Command::from(crate::ClipCommand::EditClips {
                clips: vec![long_clip, short_clip],
                edit: ClipEdit::Fade(ClipFadeEdit::OutCurve {
                    curve: -300,
                    position: 420,
                    law: FadeCurveLaw::Linear,
                }),
            }))
            .unwrap();
        assert_eq!(
            editor
                .project()
                .clip(long_clip)
                .unwrap()
                .retained_fade()
                .out_curve(),
            0,
            "curve edit must not dirty a zero-length fade-out ramp"
        );
        assert_eq!(
            editor
                .project()
                .clip(short_clip)
                .unwrap()
                .retained_fade()
                .out_curve(),
            -300
        );
        editor
            .execute(Command::from(crate::ClipCommand::EditClips {
                clips: vec![long_clip, short_clip],
                edit: ClipEdit::Fade(ClipFadeEdit::InCurve {
                    curve: 350,
                    position: 620,
                    law: FadeCurveLaw::Linear,
                }),
            }))
            .unwrap();
        for id in [long_clip, short_clip] {
            let fade = editor.project().clip(id).unwrap().retained_fade();
            assert_eq!(fade.in_curve(), 350);
            assert_eq!(fade.in_position(), 620);
            assert_eq!(fade.curve_laws()[0], FadeCurveLaw::Linear);
        }
        assert_eq!(
            editor
                .project()
                .clip(short_clip)
                .unwrap()
                .retained_fade()
                .fade_out(),
            4_000
        );

        editor
            .execute(Command::from(crate::ClipCommand::EditClips {
                clips: vec![long_clip, short_clip],
                edit: ClipEdit::Fade(ClipFadeEdit::InFloor { floor: 250 }),
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::EditClips {
                clips: vec![long_clip, short_clip],
                edit: ClipEdit::Fade(ClipFadeEdit::OutFloor { floor: 400 }),
            }))
            .unwrap();
        for id in [long_clip, short_clip] {
            let fade = editor.project().clip(id).unwrap().retained_fade();
            assert_eq!(fade.in_floor(), 250);
            assert_eq!(fade.out_floor(), 400);
        }

        // 3. FadeOut larger than short_clip clamps to its duration and pushes its fade_in to 0,
        //    while long_clip preserves its own fade_in.
        editor
            .execute(Command::from(crate::ClipCommand::EditClips {
                clips: vec![long_clip, short_clip],
                edit: ClipEdit::Fade(ClipFadeEdit::FadeOut { frames: 30_000 }),
            }))
            .unwrap();
        let long_f = editor.project().clip(long_clip).unwrap().retained_fade();
        let short_f = editor.project().clip(short_clip).unwrap().retained_fade();
        assert_eq!((long_f.fade_in(), long_f.fade_out()), (20_000, 30_000));
        assert_eq!((short_f.fade_in(), short_f.fade_out()), (0, 24_000));

        // 4. ResetIn clears only fade-in & in-floor while retaining fade-out & out-floor.
        editor
            .execute(Command::from(crate::ClipCommand::EditClips {
                clips: vec![long_clip, short_clip],
                edit: ClipEdit::Fade(ClipFadeEdit::ResetIn),
            }))
            .unwrap();
        let long_f = editor.project().clip(long_clip).unwrap().retained_fade();
        assert_eq!(
            (
                long_f.fade_in(),
                long_f.in_floor(),
                long_f.fade_out(),
                long_f.out_floor()
            ),
            (0, 0, 30_000, 400)
        );
        let short_f = editor.project().clip(short_clip).unwrap().retained_fade();
        assert_eq!(
            (
                short_f.fade_in(),
                short_f.in_floor(),
                short_f.fade_out(),
                short_f.out_floor()
            ),
            (0, 0, 24_000, 400)
        );

        // 5. ResetOut clears fade-out & out-floor; ResetBoth returns neutral envelopes.
        editor
            .execute(Command::from(crate::ClipCommand::EditClips {
                clips: vec![long_clip, short_clip],
                edit: ClipEdit::Fade(ClipFadeEdit::ResetOut),
            }))
            .unwrap();
        for id in [long_clip, short_clip] {
            let fade = editor.project().clip(id).unwrap().retained_fade();
            assert_eq!(
                (fade.fade_in(), fade.fade_out(), fade.out_floor()),
                (0, 0, 0)
            );
        }

        // 6. Muted-only / MIDI-only selections refuse cleanly.
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::EditClips {
                    clips: vec![muted_clip, midi_clip],
                    edit: ClipEdit::Fade(ClipFadeEdit::FadeIn { frames: 4_000 }),
                }))
                .is_err()
        );
    }

    #[test]
    fn launcher_group_color_is_one_atomic_audio_and_midi_edit() {
        use crate::{ClipCommand, TrackCommand};
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported {
            track,
            asset,
            clip: arrangement,
        } = editor
            .execute(
                ClipCommand::ImportAudioTrack {
                    name: "voice".into(),
                    path: "voice.wav".into(),
                    sample_rate: 48_000,
                    frames: 48_000,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("import")
        };
        let Created::Track(instrument) = editor
            .execute(
                TrackCommand::InsertTrackWithDevice {
                    name: "keys".into(),
                    before_track: None,
                    slot: crate::TrackDeviceSlot::Instrument,
                    state: crate::test_instrument_state().unwrap(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("instrument")
        };
        let Created::Scene(scene) = editor
            .execute(
                ClipCommand::AddScene {
                    name: "first".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("scene")
        };
        let Created::SessionClip(audio) = editor
            .execute(
                ClipCommand::CreateSessionAudioClip {
                    track,
                    scene,
                    name: "voice".into(),
                    asset,
                    source_start: 0,
                    source_end: 48000,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("audio")
        };
        let Created::SessionClip(midi) = editor
            .execute(
                ClipCommand::CreateSessionMidiClip {
                    track: instrument,
                    scene,
                    name: "keys".into(),
                    source_length: BeatTime::ONE,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("midi")
        };
        let original = editor.project().clone();
        let flavor = ClipFlavor::Rgb([17, 120, 204]);
        let change = |clips| {
            Command::from(ClipCommand::EditClips {
                clips,
                edit: ClipEdit::Flavor { flavor },
            })
        };
        assert!(editor.execute(change(vec![audio, arrangement])).is_err());
        assert_eq!(editor.project(), &original);
        editor.execute(change(vec![audio, midi])).unwrap();
        for id in [audio, midi] {
            assert_eq!(editor.project().clip_flavor(id), Some(flavor));
        }
        assert_eq!(
            editor.project().clip_flavor(arrangement),
            original.clip_flavor(arrangement)
        );
        assert!(editor.undo());
        assert_eq!(editor.project(), &original);
        assert!(editor.redo());
        assert_eq!(editor.project().clip_flavor(audio), Some(flavor));
        assert_eq!(editor.project().clip_flavor(midi), Some(flavor));
    }
}
