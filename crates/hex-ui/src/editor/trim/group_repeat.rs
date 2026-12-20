//! Freeze selected source metadata once per option gesture. The active and
//! pending owners share the same projection until the worker installs the edit.
use super::*;
use hex_project::{ClipEdit, ClipId, RepeatEdge};
use std::{cell::OnceCell, collections::BTreeMap};

pub(super) type Capture = Rc<OnceCell<Selection>>;

#[derive(Debug)]
enum Original {
    Audio(Box<Clip>),
    Midi(Rc<MidiClip>),
}

#[derive(Debug)]
pub(super) struct Selection {
    ids: Vec<ClipId>,
    rows: BTreeMap<TrackId, BTreeMap<ClipId, Original>>,
    pub(super) repeat: Cell<Option<RepeatEdge>>,
}

impl Selection {
    pub(super) fn request(&self, repeat: RepeatEdge) -> Request {
        self.repeat.set(Some(repeat));
        Request::Edit(Command::from(ClipCommand::EditClips {
            clips: self.ids.clone(),
            edit: ClipEdit::RepeatEdge(repeat),
        }))
    }
}

impl EditorView {
    pub(super) fn capture_repeat(&self, capture: &Capture, anchor: ClipId) {
        if !self.clip_is_selected(anchor) || self.selected_clip_count() < 2 {
            return;
        }
        let Some(state) = &self.state else { return };
        capture.get_or_init(|| {
            let ids = self.selected_clip_ids();
            let mut rows = BTreeMap::new();
            for track in state.project.tracks() {
                let mut row = BTreeMap::new();
                for clip in track
                    .clips()
                    .iter()
                    .filter(|c| self.clip_is_selected(c.id()))
                {
                    row.insert(clip.id(), Original::Audio(Box::new(clip.clone())));
                }
                for clip in track
                    .midi_clips()
                    .iter()
                    .filter(|c| self.clip_is_selected(c.id()))
                {
                    row.insert(clip.id(), Original::Midi(Rc::new(clip.clone())));
                }
                if !row.is_empty() {
                    rows.insert(track.id(), row);
                }
            }
            Selection {
                ids,
                rows,
                repeat: Cell::new(None),
            }
        });
    }

    fn repeat_selection(&self) -> Option<(&Selection, RepeatEdge)> {
        let state = self.state.as_ref()?;
        // Motion and release validate the anchor geometry. Paint only checks
        // the immutable source revision so it never scans the anchor lane per clip.
        let current = |generation, revision, canceled: bool| {
            !canceled
                && generation == self.project_generation
                && revision == state.revision
                && drag_admitted(self)
        };
        let selection = if let Some(drag) = &self.interaction.active_trim_drag {
            let group = drag.group.get()?;
            if !current(drag.project_generation, drag.revision, drag.canceled.get()) {
                return None;
            }
            group
        } else if let Some(drag) = &self.midi_editor.active_trim_drag {
            let group = drag.group.get()?;
            if !current(drag.project_generation, drag.revision, drag.canceled.get()) {
                return None;
            }
            group
        } else {
            let pending = self.interaction.pending_trim.as_ref()?;
            let PendingTrimDisplay::Group(group) = &pending.display else {
                return None;
            };
            if pending.generation != self.project_generation || pending.revision != state.revision {
                return None;
            }
            group.get()?
        };
        Some((selection, selection.repeat.get()?))
    }

    pub(in crate::editor) fn repeat_members(
        &self,
        track: TrackId,
    ) -> Option<impl Iterator<Item = ClipId> + '_> {
        Some(self.repeat_selection()?.0.rows.get(&track)?.keys().copied())
    }

    pub(super) fn repeat_audio_display(&self, track: TrackId, id: ClipId) -> Option<(Clip, Clip)> {
        let (group, repeat) = self.repeat_selection()?;
        let Original::Audio(original) = group.rows.get(&track)?.get(&id)? else {
            return None;
        };
        let prospective = repeat
            .preview_audio(&self.state.as_ref()?.project, original)
            .ok()?;
        Some((original.as_ref().clone(), prospective))
    }

    pub(super) fn repeat_midi_display(
        &self,
        track: TrackId,
        id: ClipId,
    ) -> Option<(Rc<MidiClip>, MidiEdgePreview)> {
        let (group, repeat) = self.repeat_selection()?;
        let Original::Midi(original) = group.rows.get(&track)?.get(&id)? else {
            return None;
        };
        let prospective = repeat
            .preview_midi(self.state.as_ref()?.project.tempo_map(), original)
            .ok()?;
        Some((original.clone(), MidiEdgePreview::Loop(prospective)))
    }
}

impl TrimDrag {
    pub(super) fn repeat_edge(&self, frame: u64) -> Option<RepeatEdge> {
        let delta = i128::from(frame) - i128::from(edge_frame(&self.clip, self.edge)?);
        Some(RepeatEdge::frames(self.edge, i64::try_from(delta).ok()?))
    }
}
