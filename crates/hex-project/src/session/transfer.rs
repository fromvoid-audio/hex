//! A Console drag is validated against the original grid. Removing one
//! source at a time would refuse overlaps or silently pick up a moved clip.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionClipPlacement {
    pub clip: ClipId,
    /// Destination column, or the source column to reproduce at a gap.
    pub track: TrackId,
    pub scene: SceneId,
}

#[derive(Debug, Clone)]
pub enum SessionColumnTarget {
    Existing,
    Insert {
        before: Option<TrackId>,
        initial_gain: Option<f32>,
    },
    WithChain {
        before: Option<TrackId>,
        setups: Option<Arc<BTreeMap<TrackId, crate::ClipTrackSetup>>>,
    },
}

fn editable(project: &crate::Project, track: TrackId, scene: SceneId) -> Result<(), Invalid> {
    require_known_cell_key(project, track, scene)?;
    if project
        .track(track)
        .is_none_or(|t| t.is_group() || t.is_drum_pad() || t.is_frozen())
    {
        return Err(Invalid("choose an editable clip track"));
    }
    Ok(())
}

pub(super) fn apply(
    project: &mut crate::Project,
    placements: Vec<SessionClipPlacement>,
    target: SessionColumnTarget,
    copy: bool,
) -> Result<Created, Invalid> {
    if placements.is_empty()
        || placements.len() > MAX_SESSION_CELLS
        || (copy && matches!(target, SessionColumnTarget::WithChain { .. }))
    {
        return Err(Invalid("invalid console clip selection"));
    }
    let indices: BTreeMap<_, _> = project
        .session
        .cells
        .iter()
        .enumerate()
        .filter_map(|(i, c)| Some((c.content.clip_id()?, i)))
        .collect();
    let mut sources = BTreeSet::new();
    let mut destinations = BTreeSet::new();
    let mut columns = BTreeSet::new();
    let mut notes = 0usize;
    for p in &placements {
        let i = *indices
            .get(&p.clip)
            .ok_or(Invalid("console source no longer exists"))?;
        let cell = &project.session.cells[i];
        editable(project, cell.track, cell.scene)?;
        editable(project, p.track, p.scene)?;
        if !sources.insert(p.clip) || !destinations.insert((p.track, p.scene)) {
            return Err(Invalid("repeated console source or destination"));
        }
        if !matches!(target, SessionColumnTarget::Existing) && cell.track != p.track {
            return Err(Invalid("console source track changed"));
        }
        columns.insert(p.track);
        if let SessionCellContent::Midi(midi) = &cell.content {
            notes = notes
                .checked_add(midi.source().notes().len())
                .ok_or(Invalid("too many console notes"))?;
        }
    }
    if copy {
        ensure_clip_room(project, placements.len())?;
        ensure_note_room(project, notes)?;
        if placements.len() > MAX_SESSION_CELLS.saturating_sub(project.session.cells.len()) {
            return Err(Invalid("session cell limit reached"));
        }
    }
    let (inserted, created) = if matches!(target, SessionColumnTarget::Existing) {
        for cell in &project.session.cells {
            if destinations.contains(&(cell.track, cell.scene))
                && (copy
                    || !cell
                        .content
                        .clip_id()
                        .is_some_and(|id| sources.contains(&id)))
            {
                return Err(Invalid("session target cell is occupied"));
            }
        }
        (BTreeMap::new(), Created::None)
    } else {
        insert_columns(project, &columns, &target)?
    };
    for p in placements {
        let track = inserted.get(&p.track).copied().unwrap_or(p.track);
        let index = indices[&p.clip];
        if copy {
            reserve_cell(project)?;
            let mut cell = project.session.cells[index].clone();
            match &mut cell.content {
                SessionCellContent::Audio(audio) => {
                    audio.body_mut().id = ClipId(project.allocate_id()?)
                }
                SessionCellContent::Midi(midi) => {
                    (midi.id, midi.source) = project.copy_midi_source(&midi.source)?
                }
                SessionCellContent::Stop => return Err(Invalid("cannot copy a stop as a clip")),
            }
            cell.track = track;
            cell.scene = p.scene;
            project.session.cells.push(cell);
        } else {
            let cell = &mut project.session.cells[index];
            cell.track = track;
            cell.scene = p.scene;
        }
    }
    Ok(created)
}

fn insert_columns(
    project: &mut crate::Project,
    columns: &BTreeSet<TrackId>,
    target: &SessionColumnTarget,
) -> Result<(BTreeMap<TrackId, TrackId>, Created), Invalid> {
    let mut inserted = BTreeMap::new();
    let mut created = Created::None;
    // Preserve the visible left-to-right order regardless of which clip
    // was grabbed or the order in which the user selected the tracks.
    let ordered: Vec<_> = project
        .tracks()
        .iter()
        .map(|t| t.id())
        .filter(|id| columns.contains(id))
        .collect();
    for source in ordered {
        let track = match target {
            SessionColumnTarget::Existing => unreachable!(),
            SessionColumnTarget::Insert {
                before,
                initial_gain,
            } => {
                let name = project
                    .track(source)
                    .ok_or(Invalid("missing console column"))?
                    .name()
                    .to_owned();
                crate::edit::insert_track_before_with_gain(project, name, *before, *initial_gain)?
            }
            SessionColumnTarget::WithChain { before, setups } => {
                let captured;
                let setup = if let Some(setups) = setups {
                    setups
                        .get(&source)
                        .ok_or(Invalid("missing source track setup"))?
                } else {
                    captured = crate::ClipTrackSetup::capture(project, source, *before)?;
                    &captured
                };
                setup.insert_clip_track(project, source, *before)?
            }
        };
        if inserted.is_empty() {
            created = Created::Track(track);
        }
        inserted.insert(source, track);
    }
    Ok((inserted, created))
}

pub(crate) fn place_in_arrangement(
    project: &mut crate::Project,
    placements: Vec<crate::ConsolePlacement>,
    target: SessionColumnTarget,
    group: Option<TrackId>,
) -> Result<Created, Invalid> {
    if placements.is_empty() || placements.len() > MAX_SESSION_CELLS {
        return Err(Invalid("invalid console selection"));
    }
    if let Some(id) = group
        && (!matches!(target, SessionColumnTarget::Insert { before: None, .. })
            || !project.track(id).is_some_and(crate::Track::is_group))
    {
        return Err(Invalid("invalid console group destination"));
    }
    let mut sources = BTreeSet::new();
    let mut columns = BTreeSet::new();
    let mut incoming = Vec::with_capacity(placements.len());
    for p in placements {
        editable(project, p.source_track, p.scene)?;
        editable(project, p.track, p.scene)?;
        if !sources.insert(p.clip)
            || (!matches!(target, SessionColumnTarget::Existing) && p.track != p.source_track)
        {
            return Err(Invalid("invalid console selection source"));
        }
        columns.insert(p.source_track);
        incoming.push(project.preview_console_clip_in_arrangement(
            p.source_track,
            p.scene,
            p.clip,
            p.track,
            p.start,
        )?);
    }
    let mut created = Created::None;
    if !matches!(target, SessionColumnTarget::Existing) {
        let (inserted, first) = insert_columns(project, &columns, &target)?;
        if let Some(parent) = group {
            let ids =
                crate::TrackSelectionIds::new(&inserted.values().copied().collect::<Vec<_>>())?;
            project.reparent_tracks(
                &ids,
                crate::TrackDestination {
                    parent_group: Some(parent),
                    before: None,
                },
            )?;
        }
        for item in &mut incoming {
            item.track = inserted[&item.track];
        }
        created = first;
    }
    if matches!(target, SessionColumnTarget::WithChain { .. }) {
        project
            .session
            .cells
            .retain(|c| !c.content.clip_id().is_some_and(|id| sources.contains(&id)));
    }
    let clips = crate::clip_group::place_batch(project, incoming, &[])?;
    crate::clip_group::validate_replacement(project)?;
    Ok(if created == Created::None {
        clips
    } else {
        created
    })
}
