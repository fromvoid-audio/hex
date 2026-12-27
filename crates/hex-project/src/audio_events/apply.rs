//! Clip-level audio event queries, edit previews, and project command application.
use super::*;
use std::borrow::Cow;

impl Clip {
    pub fn audio_event_root(&self) -> AudioClipEdit {
        self.audio_edit()
            .cloned()
            .unwrap_or_else(|| AudioClipEdit::capture(self))
    }
    /// Split only the editable view boundaries, retaining hidden source intervals.
    /// The returned local IDs are materialized by the next actual inner edit.
    pub fn editable_audio_events(&self) -> Result<AudioEvents, Invalid> {
        Ok(self.editable_audio_events_view()?.into_owned())
    }
    /// Borrow an existing complete sequence. Only cropped sources need virtual
    /// fragments. A placement exposes the full event timeline in the editor,
    /// so its playback markers must never create editable event boundaries.
    pub fn editable_audio_events_view(&self) -> Result<Cow<'_, AudioEvents>, Invalid> {
        let events = self.audio_events_view();
        let Some(root) = self.audio_edit() else {
            return Ok(events);
        };
        if root.placement.is_some()
            || root.domain.looping
            || (root.view_start == 0 && root.view_end == root.domain.clock.length())
        {
            return Ok(events);
        }
        events
            .split_virtual_view_bounds(root.view_start, root.view_end, root.domain.clock.length())
            .map(Cow::Owned)
    }
    /// Compute the event sequence used by both a local preview and the
    /// canonical clip edit. Media and placement admission remain with Project.
    pub fn preview_audio_event_edit(
        &self,
        operation: AudioEventEdit,
        tempo: &crate::TempoMap,
    ) -> Result<AudioEvents, Invalid> {
        let root = self.audio_event_root();
        self.editable_audio_events_view()?
            .edited_in_root(operation, &root, tempo)
    }
    /// The implicit initial event keeps legacy clips allocation-free until edited.
    pub fn audio_events(&self) -> AudioEvents {
        self.audio_events_view().into_owned()
    }
    fn audio_events_view(&self) -> Cow<'_, AudioEvents> {
        let edit = self.audio_edit();
        match edit.and_then(|edit| edit.domain.events.as_deref()) {
            Some(events) => Cow::Borrowed(events),
            None => Cow::Owned(AudioEvents::identity(
                edit.map_or(self.duration(), |edit| edit.domain.clock.length()),
            )),
        }
    }
}

pub(crate) fn apply(
    project: &mut Project,
    clip: ClipId,
    operation: AudioEventEdit,
) -> Result<(), Invalid> {
    let original = project.clip(clip).ok_or_else(|| {
        if project.session_audio_clip(clip).is_some() {
            Invalid("audio event editing is unavailable for console source windows")
        } else {
            Invalid("clip no longer exists")
        }
    })?;
    if matches!(
        operation,
        AudioEventEdit::SetFade { .. } | AudioEventEdit::DefaultFades { .. }
    ) && !original.active()
    {
        return Err(Invalid("fade edits are disabled for muted clips"));
    }
    if matches!(
        operation,
        AudioEventEdit::SetPitch { .. } | AudioEventEdit::SetWarpMode { .. }
    ) {
        let candidate = super::processing::prepare(project, original, operation)?;
        *project.clip_mut(clip)? = candidate;
        return Ok(());
    }
    if matches!(
        operation,
        AudioEventEdit::Reverse { .. } | AudioEventEdit::ReverseRange { .. }
    ) {
        let candidate = super::prepare_reverse(project, original, &operation)?;
        *project.clip_mut(clip)? = candidate;
        return Ok(());
    }
    if let AudioEventEdit::Transform(transform) = &operation {
        let candidate = super::prepare_transform(project, original, transform)?;
        *project.clip_mut(clip)? = candidate;
        return Ok(());
    }
    if let AudioEventEdit::GroupRange { start, end } = operation {
        let candidate = crate::audio_event_group::prepare(project, clip, start, end)?;
        *project.clip_mut(clip)? = candidate;
        return Ok(());
    }
    if matches!(
        operation,
        AudioEventEdit::Place { .. }
            | AudioEventEdit::PlaceSelection { .. }
            | AudioEventEdit::PlaceRange { .. }
            | AudioEventEdit::Duplicate { .. }
            | AudioEventEdit::DuplicateRange { .. }
    ) {
        let candidate = crate::audio_event_timeline::prepare(project, clip, &operation)?;
        *project.clip_mut(clip)? = candidate;
        return Ok(());
    }
    let mut edit = original
        .audio_edit()
        .cloned()
        .unwrap_or_else(|| AudioClipEdit::capture(original));
    let events = original.editable_audio_events_view()?;
    let retained_source = match &operation {
        AudioEventEdit::SetRetainedActive { source, .. } => Some(*source),
        AudioEventEdit::SetRetainedPathActive { sources, .. }
        | AudioEventEdit::SetRetainedGain { sources, .. } => sources.first().copied(),
        _ => None,
    };
    let warp_event = match &operation {
        AudioEventEdit::SetRetainedWarp { event, .. } => Some(*event),
        _ => None,
    };
    let next = events.edited_in_root(operation, &edit, project.tempo_map())?;
    if next == *events {
        return Ok(());
    }
    let changed_source = retained_source.or_else(|| {
        warp_event.and_then(|id| {
            next.events
                .iter()
                .find(|event| event.id == id)
                .map(|event| event.source)
        })
    });
    // Validate retained roots against their original media and processing clock
    // before installing any changed source into the candidate clip.
    if let Some(root) = changed_source.and_then(|id| next.sources.iter().find(|root| root.id == id))
    {
        project.restore_retained_audio_root(
            root.id,
            root.clip.retained_snapshot(),
            Arc::clone(&root.tempo),
        )?;
    }
    Arc::make_mut(&mut edit.domain).events = Some(Arc::new(next));
    let mut candidate = original.clone();
    candidate.edit = Some(Arc::new(edit));
    crate::audio_edit::validate_clip(project, &candidate)?;
    *project.clip_mut(clip)? = candidate;
    Ok(())
}
