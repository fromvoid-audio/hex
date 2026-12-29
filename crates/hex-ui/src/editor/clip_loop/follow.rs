//! Follow is a per-clip editor choice. Only the resulting playback geometry
//! belongs to the project and its Undo history.
use super::*;
use hex_project::{AudioViewProjection, BeatTime, Project};

fn pinned(project: &Project, clip: ClipId) -> bool {
    if let Some(item) = project.clip(clip) {
        let root = item.audio_event_root();
        return root.is_view_looping(item.looping())
            && root.content_view.is_none()
            && AudioViewProjection::new(item, project.tempo_map())
                .and_then(|projection| projection.play_start_position())
                .is_ok_and(|start| start == Some(root.loop_bounds().0));
    }
    let Some(source) = project.midi_source(clip) else {
        return false;
    };
    source.looping()
        && source.source_start() == source.loop_start()
        && project.midi_clip(clip).is_none_or(|item| {
            item.content_view().is_none() && item.playback_offset() == BeatTime::ZERO
        })
}

impl State {
    pub(in crate::editor) fn reconcile_follow(&mut self, project: &Project, replaced: bool) {
        if replaced {
            self.following.clear();
        } else {
            // Manual start edits, turning looping off and Undo can break the lock.
            self.following.retain(|&clip| pinned(project, clip));
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn clip_follows_scope(&self, clip: ClipId) -> bool {
        self.audio_detail.clip_loop.following.contains(&clip)
    }

    pub(in crate::editor) fn toggle_clip_scope_follow(&mut self, clip: ClipId) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let following = &mut self.audio_detail.clip_loop.following;
        if following.remove(&clip) {
            return;
        }
        following.insert(clip);
        if pinned(&state.project, clip) {
            return;
        }
        if let Some(item) = state.project.clip(clip) {
            let (start, end) = item.audio_event_root().loop_bounds();
            self.commit_audio_clip_loop(clip, AudioViewResizeOperation::FollowScope { start, end });
        } else if let Some(item) = state.project.midi_clip(clip) {
            self.commit_midi_clip_scope_range(clip, item.loop_start(), item.loop_end(), true);
        } else if let Some(mut values) = SourceValues::for_clip(&state.project, clip) {
            values.source_start = values.loop_start;
            values.looping = true;
            values.clip_end = values.loop_end;
            self.commit_midi_clip_loop(clip, values);
        }
        if !self.audio_detail.clip_loop.has_pending() {
            self.audio_detail.clip_loop.following.remove(&clip);
        }
    }

    pub(super) fn audio_scope_operation(
        &self,
        clip: ClipId,
        start: u64,
        end: u64,
        looping: bool,
    ) -> AudioViewResizeOperation {
        if looping && self.clip_follows_scope(clip) {
            AudioViewResizeOperation::FollowScope { start, end }
        } else {
            AudioViewResizeOperation::ScopeRange {
                start,
                end,
                looping,
            }
        }
    }
}
