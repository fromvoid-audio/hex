//! One accepted group-copy or clip-paste completion; actual Service FIFO owns
//! its terminal.
use super::{EditorMode, EditorView};
use hex_project::{ClipCommand, ClipGroupPosition, ClipId, Command, Project, TrackId};
use hex_session::service::{ArrangementEditViewObservation, Event, Request, ViewState};
use std::sync::Arc;

/// The request whose acknowledged copy births become the selection.
enum Kind {
    Move {
        anchor: ClipId,
        track: TrackId,
        position: ClipGroupPosition,
        count: usize,
        alias: bool,
    },
    NewTrack {
        clip: ClipId,
        before_track: Option<TrackId>,
        position: ClipGroupPosition,
    },
    NewTracks {
        anchor: ClipId,
        before_track: Option<TrackId>,
        position: ClipGroupPosition,
        count: usize,
        alias: bool,
    },
    /// A clip-clipboard paste or insert. Its reported `first..=last` range
    /// holds only pasted clips (hex-project's paste contract), so the expected
    /// count is the number of clips in that range.
    Paste {
        track: TrackId,
        frame: u64,
        insert: bool,
    },
    PasteInto(hex_project::TimeRange),
    PasteOverClips(Vec<ClipId>),
}

pub(super) struct Pending {
    generation: u64,
    revision: u64,
    epoch: u64,
    primary: Option<ClipId>,
    kind: Kind,
    remaining: Option<usize>,
}
impl Pending {
    fn new(view: &EditorView, kind: Kind) -> Option<Self> {
        Some(Self {
            generation: view.project_generation,
            revision: view.state.as_ref()?.revision,
            epoch: view.interaction.clip_selection.epoch,
            primary: view.selected_clip,
            kind,
            remaining: None,
        })
    }
    pub(super) fn capture(view: &EditorView, command: &Command) -> Option<Self> {
        let kind = match command.as_clip()? {
            ClipCommand::MoveClipsWithOverwrite {
                clips,
                anchor,
                track,
                position,
                copy: true,
            } => Kind::Move {
                anchor: *anchor,
                track: *track,
                position: *position,
                count: clips.len(),
                alias: false,
            },
            ClipCommand::DuplicateAliasClipsAt {
                clips,
                anchor,
                track,
                position,
            } => Kind::Move {
                anchor: *anchor,
                track: *track,
                position: *position,
                count: clips.len(),
                alias: true,
            },
            ClipCommand::DuplicateAliasClipToNewTrack {
                clip,
                before_track,
                position,
                ..
            } => Kind::NewTrack {
                clip: *clip,
                before_track: *before_track,
                position: *position,
            },
            ClipCommand::MoveClipsToNewTracks {
                clips,
                anchor,
                before_track,
                position,
                copy: true,
                ..
            } => Kind::NewTracks {
                anchor: *anchor,
                before_track: *before_track,
                position: *position,
                count: clips.len(),
                alias: false,
            },
            ClipCommand::DuplicateAliasClipsToNewTracks {
                clips,
                anchor,
                before_track,
                position,
                ..
            } => Kind::NewTracks {
                anchor: *anchor,
                before_track: *before_track,
                position: *position,
                count: clips.len(),
                alias: true,
            },
            _ => return None,
        };
        Self::new(view, kind)
    }
    /// Capture a time-selection paste/insert request. A range clipboard paste
    /// reports no clip births, so its completion selects nothing.
    pub(super) fn capture_paste(view: &EditorView, request: &Request) -> Option<Self> {
        let kind = match request {
            Request::PasteTimeRange { track, frame }
            | Request::PasteInPlace { track, frame, .. } => Kind::Paste {
                track: *track,
                frame: *frame,
                insert: false,
            },
            Request::PasteTimeRangeInto(range) => Kind::PasteInto(range.clone()),
            Request::PasteOverClips(clips) => Kind::PasteOverClips(clips.clone()),
            Request::InsertTimeRange { track, frame } => Kind::Paste {
                track: *track,
                frame: *frame,
                insert: true,
            },
            _ => return None,
        };
        Self::new(view, kind)
    }
    pub(super) fn submitted(&mut self, remaining: usize) {
        self.remaining = Some(remaining);
    }
    /// The number of committed births the acknowledged range must contain.
    pub(super) fn expected_count(&self, project: &Project, first: ClipId, last: ClipId) -> usize {
        match &self.kind {
            Kind::Move { count, .. } | Kind::NewTracks { count, .. } => *count,
            Kind::NewTrack { .. } => 1,
            Kind::Paste { .. } | Kind::PasteInto(_) | Kind::PasteOverClips(_) if first == last => 1,
            Kind::Paste { .. } | Kind::PasteInto(_) | Kind::PasteOverClips(_) => project
                .tracks()
                .iter()
                .flat_map(|track| {
                    track
                        .clips()
                        .iter()
                        .map(|c| c.id())
                        .chain(track.midi_clips().iter().map(|c| c.id()))
                })
                .filter(|id| *id >= first && *id <= last)
                .count(),
        }
    }
    fn matches(&self, request: &Request) -> bool {
        if self.remaining.is_some() {
            return false;
        }
        match &self.kind {
            Kind::Paste {
                track,
                frame,
                insert,
            } => {
                return match request {
                    Request::PasteTimeRange { track: t, frame: f }
                    | Request::PasteInPlace {
                        track: t, frame: f, ..
                    } => !*insert && t == track && f == frame,
                    Request::InsertTimeRange { track: t, frame: f } => {
                        *insert && t == track && f == frame
                    }
                    _ => false,
                };
            }
            Kind::PasteOverClips(targets) => {
                return matches!(request, Request::PasteOverClips(clips) if clips == targets);
            }
            Kind::PasteInto(target) => {
                return matches!(request, Request::PasteTimeRangeInto(range) if range == target);
            }
            Kind::Move { .. } | Kind::NewTrack { .. } | Kind::NewTracks { .. } => {}
        }
        let command = match request {
            Request::Edit(command) => command,
            Request::MoveExistingClips {
                project_generation,
                revision,
                command,
            } if *project_generation == self.generation && *revision == self.revision => command,
            _ => return false,
        };
        match self.kind {
            Kind::Move {
                anchor,
                track,
                position,
                count,
                alias: false,
            } => {
                matches!(
                    command.as_clip(),
                    Some(ClipCommand::MoveClipsWithOverwrite {
                        clips,
                        anchor: a,
                        track: t,
                        position: p,
                        copy: true,
                    }) if *a == anchor && *t == track && *p == position && clips.len() == count
                )
            }
            Kind::Move {
                anchor,
                track,
                position,
                count,
                alias: true,
            } => {
                matches!(
                    command.as_clip(),
                    Some(ClipCommand::DuplicateAliasClipsAt {
                        clips,
                        anchor: a,
                        track: t,
                        position: p,
                    }) if *a == anchor && *t == track && *p == position && clips.len() == count
                )
            }
            Kind::NewTrack {
                clip,
                before_track,
                position,
            } => {
                matches!(
                    command.as_clip(),
                    Some(ClipCommand::DuplicateAliasClipToNewTrack {
                        clip: c,
                        before_track: b,
                        position: p,
                        ..
                    }) if *c == clip && *b == before_track && *p == position
                )
            }
            Kind::NewTracks {
                anchor,
                before_track,
                position,
                count,
                alias: false,
            } => {
                matches!(
                    command.as_clip(),
                    Some(ClipCommand::MoveClipsToNewTracks {
                        clips,
                        anchor: a,
                        before_track: b,
                        position: p,
                        copy: true,
                        ..
                    }) if *a == anchor && *b == before_track && *p == position && clips.len() == count
                )
            }
            Kind::NewTracks {
                anchor,
                before_track,
                position,
                count,
                alias: true,
            } => {
                matches!(
                    command.as_clip(),
                    Some(ClipCommand::DuplicateAliasClipsToNewTracks {
                        clips,
                        anchor: a,
                        before_track: b,
                        position: p,
                        ..
                    }) if *a == anchor && *b == before_track && *p == position && clips.len() == count
                )
            }
            Kind::Paste { .. } | Kind::PasteInto(_) | Kind::PasteOverClips(_) => false,
        }
    }
    pub(super) fn is_current(&self, view: &EditorView) -> bool {
        self.generation == view.project_generation
            && self.epoch == view.interaction.clip_selection.epoch
            && self.primary == view.selected_clip
            && view
                .state
                .as_ref()
                .is_some_and(|s| self.revision.checked_add(1) == Some(s.revision))
            && view.mode == EditorMode::Arrangement
            && !view.persistence.opening_project
            && !view.persistence.close_prompt_open
            && view.audio_pub.recovery.generation().is_none()
    }
}
impl EditorView {
    /// The worker has committed these rows. Painting them does not acknowledge
    /// the paste or give its selection receipt ownership of later input.
    pub(super) fn observe_paste_view(
        &mut self,
        observation: ArrangementEditViewObservation,
    ) -> bool {
        let Some(installed) = self.state.as_ref().map(|state| state.revision) else {
            return false;
        };
        let predecessor = self
            .pending_edits
            .committed_paste_view
            .as_ref()
            .map_or(installed, |view| view.revision.max(installed));
        if self.project_generation != observation.project_generation
            || observation.first_previous_revision > observation.previous_revision
            || predecessor < observation.first_previous_revision
            || predecessor > observation.previous_revision
        {
            return false;
        }
        let Some(state) = observation.state.upgrade() else {
            return false;
        };
        if observation.previous_revision.checked_add(1) != Some(state.revision) {
            return false;
        }
        self.pending_edits.committed_paste_view = Some(state);
        self.arrangement_paste_view().is_some()
    }

    pub(super) fn arrangement_paste_view(&self) -> Option<&Arc<ViewState>> {
        if self.mode != EditorMode::Arrangement
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
        {
            return None;
        }
        self.pending_edits.committed_paste_view.as_ref()
    }

    pub(super) fn retire_abandoned_group_copy(&mut self) -> bool {
        let abandoned = self
            .pending_edits
            .pending_group_copy
            .as_ref()
            .is_some_and(|p| {
                let deferred_for_self = self
                    .audio_pub
                    .recovery
                    .deferred_edit
                    .as_ref()
                    .is_some_and(|edit| p.matches(&edit.request));
                p.generation != self.project_generation
                    || p.epoch != self.interaction.clip_selection.epoch
                    || p.primary != self.selected_clip
                    || self.persistence.opening_project
                    || self.persistence.close_prompt_open
                    || self.mode != EditorMode::Arrangement
                    || (self.audio_pub.recovery.generation().is_some() && !deferred_for_self)
                    || (p.remaining.is_none() && !self.queued_requests().any(|r| p.matches(r)))
            });
        if abandoned {
            self.pending_edits.pending_group_copy = None;
        }
        abandoned
    }
    pub(super) fn pending_group_copy_matches(&self, request: &Request) -> bool {
        self.pending_edits
            .pending_group_copy
            .as_ref()
            .is_some_and(|p| p.generation == self.project_generation && p.matches(request))
    }
    pub(super) fn group_copy_submitted(&mut self) {
        if let Some(pending) = &mut self.pending_edits.pending_group_copy {
            pending.submitted(self.worker_requests_pending);
        }
    }
    pub(super) fn group_copy_request_complete(&mut self, event: &Event) -> Option<Pending> {
        let pending = self.pending_edits.pending_group_copy.as_mut()?;
        if event.project_replaced || pending.generation != self.project_generation {
            self.pending_edits.pending_group_copy = None;
            return None;
        }
        if event.request_complete
            && let Some(remaining) = &mut pending.remaining
        {
            *remaining = remaining.saturating_sub(1);
            if *remaining == 0 {
                return self.pending_edits.pending_group_copy.take();
            }
        }
        None
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
