use super::*;

pub(super) fn duplicate_scene(
    project: &mut crate::Project,
    scene: SceneId,
) -> Result<Created, Invalid> {
    let source_index = project
        .session
        .scenes
        .iter()
        .position(|item| item.id == scene)
        .ok_or(Invalid("scene no longer exists"))?;
    let source = &project.session.scenes[source_index];
    let mut name = String::new();
    name.try_reserve_exact(source.name.len())
        .map_err(|_| Invalid("could not reserve scene name storage"))?;
    name.push_str(&source.name);
    let copy = SceneCopy {
        index: source_index + 1,
        name,
        follow_action: source.follow_action,
        lead_in: source.lead_in,
        recall: source.recall.clone(),
        morph_bars: source.morph_bars,
        timeline: source.timeline().cloned(),
        stopped: &[],
    };
    insert_scene_copy(project, copy, |cell| cell.scene == scene)
}

/// Copy clips from any rows into one new scene, with a stop cell on each
/// stopped track.
pub(super) fn scene_from_clips(
    project: &mut crate::Project,
    name: String,
    clips: &[ClipId],
    stopped: &[TrackId],
) -> Result<Created, Invalid> {
    crate::edit::name_valid(&name)?;
    if clips.is_empty() {
        return Err(Invalid("a scene needs at least one playing clip"));
    }
    if clips.len() > MAX_SESSION_CELLS || stopped.len() > project.tracks().len() {
        return Err(Invalid("session cell limit reached"));
    }
    let mut tracks = std::collections::BTreeSet::new();
    for clip in clips {
        let cell = project
            .session
            .cells
            .iter()
            .find(|cell| cell.clip_id() == Some(*clip))
            .ok_or(Invalid("session clip no longer exists"))?;
        if !tracks.insert(cell.track) {
            return Err(Invalid("a scene holds one clip per track"));
        }
    }
    for track in stopped {
        if project.track(*track).is_none() {
            return Err(Invalid("track no longer exists"));
        }
        if !tracks.insert(*track) {
            return Err(Invalid("a stopped track cannot also play a clip"));
        }
    }
    let copy = SceneCopy {
        index: project.session.scenes.len(),
        name,
        follow_action: SceneFollowAction::None,
        lead_in: None,
        recall: super::scene_recall::none(),
        morph_bars: 0,
        timeline: None,
        stopped,
    };
    insert_scene_copy(project, copy, |cell| {
        cell.clip_id().is_some_and(|clip| clips.contains(&clip))
    })
}

/// The scene that receives copied cells.
struct SceneCopy<'a> {
    index: usize,
    name: String,
    follow_action: SceneFollowAction,
    lead_in: Option<ClipId>,
    recall: Arc<[super::SceneRecallValue]>,
    morph_bars: u16,
    timeline: Option<super::SceneTimeline>,
    /// Tracks that get a stop cell besides the copied cells.
    stopped: &'a [TrackId],
}

/// Insert a scene holding independent copies of the selected cells.
fn insert_scene_copy(
    project: &mut crate::Project,
    copy: SceneCopy<'_>,
    selected: impl Fn(&SessionCell) -> bool,
) -> Result<Created, Invalid> {
    if project.session.scenes.len() >= MAX_SCENES {
        return Err(Invalid("scene limit reached"));
    }

    let mut source_cell_count = copy.stopped.len();
    let mut midi_clip_count = 0_usize;
    let mut source_note_count = 0_usize;
    for cell in project.session.cells.iter().filter(|cell| selected(cell)) {
        source_cell_count = source_cell_count
            .checked_add(1)
            .ok_or(Invalid("session cell count overflow"))?;
        match &cell.content {
            SessionCellContent::Midi(clip) => {
                midi_clip_count = midi_clip_count
                    .checked_add(1)
                    .ok_or(Invalid("session clip count overflow"))?;
                source_note_count = source_note_count
                    .checked_add(clip.source.notes.len())
                    .ok_or(Invalid("session note count overflow"))?;
            }
            SessionCellContent::Audio(_) => {
                midi_clip_count = midi_clip_count
                    .checked_add(1)
                    .ok_or(Invalid("session clip count overflow"))?
            }
            SessionCellContent::Stop => {}
        }
    }
    if project
        .session
        .cells
        .len()
        .checked_add(source_cell_count)
        .filter(|count| *count <= MAX_SESSION_CELLS)
        .is_none()
    {
        return Err(Invalid("session cell limit reached"));
    }
    ensure_clip_room(project, midi_clip_count)?;
    ensure_note_room(project, source_note_count)?;
    let id_count = 1_usize
        .checked_add(midi_clip_count)
        .and_then(|count| count.checked_add(source_note_count))
        .ok_or(Invalid("project id space exhausted"))?;
    let id_count_u64 =
        u64::try_from(id_count).map_err(|_| Invalid("project id space exhausted"))?;
    project
        .next_id
        .checked_add(id_count_u64)
        .ok_or(Invalid("project id space exhausted"))?;

    project
        .session
        .scenes
        .try_reserve(1)
        .map_err(|_| Invalid("could not reserve scene storage"))?;
    project
        .session
        .cells
        .try_reserve(source_cell_count)
        .map_err(|_| Invalid("could not reserve session cell storage"))?;
    let mut duplicated_cells = Vec::new();
    duplicated_cells
        .try_reserve_exact(source_cell_count)
        .map_err(|_| Invalid("could not reserve duplicated session cells"))?;
    for cell in project.session.cells.iter().filter(|cell| selected(cell)) {
        let content = match &cell.content {
            SessionCellContent::Stop => SessionCellContent::Stop,
            SessionCellContent::Midi(clip) => SessionCellContent::Midi(SessionMidiClip {
                active: clip.active,
                playback_offset: clip.playback_offset,
                flavor: clip.flavor,
                id: ClipId(0),
                name: clip.name.clone(),
                volume: clip.volume.clone(),
                source: Arc::new(clip.source.private_copy()?),
                follow: clip.follow,
            }),
            SessionCellContent::Audio(clip) => SessionCellContent::Audio(SessionAudioClip {
                active: clip.active,
                flavor: clip.flavor,
                id: ClipId(0),
                name: clip.name.clone(),
                asset: clip.asset,
                source_start: clip.source_start,
                source_end: clip.source_end,
                loop_range: clip.loop_range,
                gain: clip.gain,
                follow: clip.follow,
            }),
        };
        duplicated_cells.push(SessionCell {
            track: cell.track,
            scene: SceneId(0),
            content,
        });
    }

    duplicated_cells.extend(copy.stopped.iter().map(|track| SessionCell {
        track: *track,
        scene: SceneId(0),
        content: SessionCellContent::Stop,
    }));

    let (first_id, _) = project.allocate_id_range(id_count)?;
    let mut next_id = first_id;
    let duplicate_id = SceneId(next_id);
    next_id = next_id
        .checked_add(1)
        .ok_or(Invalid("project id space exhausted"))?;
    for cell in &mut duplicated_cells {
        cell.scene = duplicate_id;
        if let SessionCellContent::Midi(clip) = &mut cell.content {
            clip.id = ClipId(next_id);
            next_id = next_id
                .checked_add(1)
                .ok_or(Invalid("project id space exhausted"))?;
            let source = Arc::get_mut(&mut clip.source)
                .ok_or(Invalid("duplicated midi source is shared"))?;
            for note in &mut source.notes {
                note.id = NoteId(next_id);
                next_id = next_id
                    .checked_add(1)
                    .ok_or(Invalid("project id space exhausted"))?;
            }
        } else if let SessionCellContent::Audio(clip) = &mut cell.content {
            clip.id = ClipId(next_id);
            next_id = next_id
                .checked_add(1)
                .ok_or(Invalid("project id space exhausted"))?;
        }
    }
    let timeline = copy
        .timeline
        .map(|mut timeline| {
            timeline.assign_ids(project)?;
            Ok::<_, Invalid>(Arc::new(timeline))
        })
        .transpose()?;
    project.session.scenes.insert(
        copy.index,
        Scene {
            timeline,
            alternative_origin: None,
            id: duplicate_id,
            name: copy.name,
            follow_action: copy.follow_action,
            lead_in: copy.lead_in,
            recall: copy.recall,
            morph_bars: copy.morph_bars,
        },
    );
    project.session.cells.extend(duplicated_cells);
    Ok(Created::Scene(duplicate_id))
}

pub(super) fn move_scene(
    project: &mut crate::Project,
    scene: SceneId,
    before: Option<SceneId>,
) -> Result<Created, Invalid> {
    let source_index = project
        .session
        .scenes
        .iter()
        .position(|item| item.id == scene)
        .ok_or(Invalid("scene no longer exists"))?;
    let target_index = match before {
        Some(target) if target == scene => return Ok(Created::None),
        Some(target) => Some(
            project
                .session
                .scenes
                .iter()
                .position(|item| item.id == target)
                .ok_or(Invalid("scene insertion target no longer exists"))?,
        ),
        None => None,
    };
    let moved = project.session.scenes.remove(source_index);
    let insertion_index = match target_index {
        Some(index) if source_index < index => index - 1,
        Some(index) => index,
        None => project.session.scenes.len(),
    };
    project.session.scenes.insert(insertion_index, moved);
    Ok(Created::None)
}

pub(super) fn require_known_cell_key(
    project: &crate::Project,
    track: TrackId,
    scene: SceneId,
) -> Result<(), Invalid> {
    project
        .track(track)
        .ok_or(Invalid("track no longer exists"))?;
    let target = project
        .session
        .scenes
        .iter()
        .find(|item| item.id == scene)
        .ok_or(Invalid("scene no longer exists"))?;
    if target.timeline().is_some() {
        return Err(Invalid("edit the timed scene in arrangement"));
    }
    Ok(())
}
pub(super) fn validate_audio_source(start: u64, end: u64, frames: u64) -> Result<(), Invalid> {
    if start >= end || end > frames {
        Err(Invalid("session audio source interval is outside media"))
    } else {
        Ok(())
    }
}
pub(super) fn ensure_empty(
    project: &crate::Project,
    track: TrackId,
    scene: SceneId,
) -> Result<(), Invalid> {
    if project
        .session
        .cells
        .iter()
        .any(|cell| cell.track == track && cell.scene == scene)
    {
        Err(Invalid("session target cell is occupied"))
    } else {
        Ok(())
    }
}
pub(super) fn reserve_cell(project: &mut crate::Project) -> Result<(), Invalid> {
    if project.session.cells.len() >= MAX_SESSION_CELLS {
        return Err(Invalid("session cell limit reached"));
    }
    project
        .session
        .cells
        .try_reserve(1)
        .map_err(|_| Invalid("could not reserve session cell storage"))
}
pub(super) fn ensure_clip_room(project: &crate::Project, additional: usize) -> Result<(), Invalid> {
    let current = project
        .tracks
        .iter()
        .map(|track| track.clips().len() + track.midi_clips().len())
        .sum::<usize>()
        + project
            .session
            .cells
            .iter()
            .filter(|cell| {
                matches!(
                    cell.content,
                    SessionCellContent::Midi(_) | SessionCellContent::Audio(_)
                )
            })
            .count();
    if current
        .checked_add(additional)
        .filter(|count| *count <= MAX_CLIPS)
        .is_none()
    {
        Err(Invalid("clip limit reached"))
    } else {
        Ok(())
    }
}
pub(super) fn ensure_note_room(project: &crate::Project, additional: usize) -> Result<(), Invalid> {
    let current = crate::midi::note_count(project);
    if current
        .checked_add(additional)
        .filter(|count| *count <= midi_note_capacity())
        .is_none()
    {
        Err(Invalid("note limit reached"))
    } else {
        Ok(())
    }
}

/// A Console one-shot can reproduce an untransformed frame interval, with the
/// Arrangement clip's gain and active state. A fade or repeat would change sound.
pub(super) fn console_audio_copy_end(clip: &crate::Clip) -> Result<u64, Invalid> {
    if clip.audio_edit().is_some() {
        return Err(Invalid(
            "transformed or musically anchored arrangement audio cannot yet transfer to an unwarped session one-shot",
        ));
    }
    if clip.repeats() || clip.duration() > clip.source_length() {
        return Err(Invalid("console one-shots cannot retain repeating audio"));
    }
    if clip.fade() != crate::ClipFade::neutral(clip.duration())? {
        return Err(Invalid(
            "console audio clips cannot yet retain arrangement fades",
        ));
    }
    clip.source_offset()
        .checked_add(clip.duration())
        .ok_or(Invalid("source end overflow"))
}

pub(super) fn copy_arrangement_audio_to_session(
    project: &mut crate::Project,
    source: ClipId,
    scene: SceneId,
    destination: Option<TrackId>,
) -> Result<Created, Invalid> {
    let (track, original) = project
        .tracks
        .iter()
        .find_map(|track| {
            track
                .clips()
                .iter()
                .find(|clip| clip.id() == source)
                .map(|clip| (track.id(), clip.clone()))
        })
        .ok_or(Invalid("arrangement audio clip no longer exists"))?;
    // The existing source-copy actions bring the retained media interval into
    // a one-shot, including when its Arrangement placement repeats it.
    if original.audio_edit().is_some() {
        return Err(Invalid(
            "transformed or musically anchored arrangement audio cannot yet transfer to an unwarped session one-shot",
        ));
    }
    let source_end = original
        .source_offset()
        .checked_add(original.source_length())
        .ok_or(Invalid("source end overflow"))?;
    insert_arrangement_audio_cell(
        project,
        &original,
        destination.unwrap_or(track),
        scene,
        source_end,
    )
}

pub(super) fn copy_arrangement_audio_placement_to_session(
    project: &mut crate::Project,
    source: ClipId,
    scene: SceneId,
    track: TrackId,
) -> Result<Created, Invalid> {
    let original = project
        .clip(source)
        .ok_or(Invalid("arrangement audio clip no longer exists"))?
        .clone();
    let source_end = console_audio_copy_end(&original)?;
    insert_arrangement_audio_cell(project, &original, track, scene, source_end)
}

pub(super) fn insert_arrangement_audio_cell(
    project: &mut crate::Project,
    original: &crate::Clip,
    track: TrackId,
    scene: SceneId,
    source_end: u64,
) -> Result<Created, Invalid> {
    require_known_cell_key(project, track, scene)?;
    ensure_empty(project, track, scene)?;
    ensure_clip_room(project, 1)?;
    reserve_cell(project)?;
    let id = ClipId(project.allocate_id()?);
    let name = original.name.clone();
    crate::edit::name_valid(&name)?;
    project.session.cells.push(SessionCell {
        track,
        scene,
        content: SessionCellContent::Audio(SessionAudioClip {
            active: original.active,
            flavor: original.flavor,
            id,
            name,
            loop_range: None,
            gain: original.gain(),
            follow: None,
            asset: original.asset(),
            source_start: original.source_offset(),
            source_end,
        }),
    });
    Ok(Created::SessionClip(id))
}
pub(super) fn copy_arrangement_midi_to_session(
    project: &mut crate::Project,
    source: ClipId,
    scene: SceneId,
    destination: Option<TrackId>,
    alias: bool,
) -> Result<Created, Invalid> {
    require_forward_arrangement_midi(project, source)?;
    let (track, original) = project
        .tracks
        .iter()
        .find_map(|track| {
            track
                .midi_clips()
                .iter()
                .find(|clip| clip.id == source)
                .map(|clip| (track.id, clip.clone()))
        })
        .ok_or(Invalid("arrangement midi clip no longer exists"))?;
    insert_arrangement_midi_cell(
        project,
        &original,
        destination.unwrap_or(track),
        scene,
        alias,
    )
}

pub(super) fn insert_arrangement_midi_cell(
    project: &mut crate::Project,
    original: &crate::MidiClip,
    track: TrackId,
    scene: SceneId,
    alias: bool,
) -> Result<Created, Invalid> {
    require_known_cell_key(project, track, scene)?;
    ensure_empty(project, track, scene)?;
    ensure_clip_room(project, 1)?;
    if !alias {
        ensure_note_room(project, original.notes().len())?;
    }
    reserve_cell(project)?;
    let (id, source) = if alias {
        let id = crate::clip_alias_commands::alias_midi_source(project, original)?;
        (id, original.source.clone())
    } else {
        project.copy_midi_source(&original.source)?
    };
    project.session.cells.push(SessionCell {
        track,
        scene,
        content: SessionCellContent::Midi(SessionMidiClip {
            active: original.active,
            playback_offset: original.playback_offset,
            flavor: original.flavor,
            id,
            name: original.name.clone(),
            volume: original.volume.clone(),
            source,
            follow: None,
        }),
    });
    Ok(Created::SessionClip(id))
}
pub(super) fn require_forward_arrangement_midi(
    project: &crate::Project,
    source: ClipId,
) -> Result<(), Invalid> {
    if project
        .midi_clip(source)
        .is_some_and(|clip| clip.content_view().is_some())
    {
        return Err(Invalid(
            "directed arrangement midi cannot yet transfer to an ongoing session clip; use a forward clip",
        ));
    }
    Ok(())
}
pub(super) fn copy_to_new_session_track(
    project: &mut crate::Project,
    source: ClipId,
    before_track: Option<TrackId>,
    scene: SessionSceneTarget,
    midi: bool,
    initial_gain: Option<f32>,
) -> Result<Created, Invalid> {
    // Refuse before allocating a track, scene or fresh source identities.
    if midi {
        require_forward_arrangement_midi(project, source)?;
    }
    scene.validate(project)?;
    let name = if midi {
        project.midi_clip(source).map(|clip| clip.name().to_owned())
    } else {
        project.clip(source).map(|clip| clip.name().to_owned())
    }
    .ok_or(Invalid("arrangement source no longer exists"))?;
    let track =
        crate::edit::insert_track_before_with_gain(project, name, before_track, initial_gain)?;
    let scene = match scene {
        SessionSceneTarget::Existing(scene) => scene,
        SessionSceneTarget::Insert { before } => {
            let name = format!("scene {}", project.scenes().len() + 1);
            let Created::Scene(scene) =
                apply(project, crate::ClipCommand::InsertScene { name, before })?
            else {
                return Err(Invalid("console insertion did not create a scene"));
            };
            scene
        }
    };
    if midi {
        copy_arrangement_midi_to_session(project, source, scene, Some(track), false)?;
    } else {
        copy_arrangement_audio_to_session(project, source, scene, Some(track))?;
    }
    Ok(Created::Track(track))
}
