//! A Loop toggle keeps the draft identity from Begin, even across a wrap.
//! Editor and audio acknowledgements can arrive in either order.
use super::*;

use hex_audio::prepared::AppliedAudioSource;

fn installed_successor(
    before: AppliedAudioSource,
    pending: Option<u64>,
    after: AppliedAudioSource,
) -> bool {
    pending == Some(after.context.editor_revision)
        && before.context.project_generation == after.context.project_generation
        && before.output_identity == after.output_identity
        && before.audio_revision < after.audio_revision
}

impl Touch {
    pub(super) fn live_source(&self) -> hex_audio::prepared::AppliedAudioSource {
        self.loop_source.unwrap_or(self.audio.source)
    }

    pub(super) fn editor_revision(&self) -> u64 {
        self.pending_loop_revision
            .unwrap_or_else(|| self.live_stamp().editor_revision)
    }

    pub(super) fn live_stamp(&self) -> DraftProvenance {
        let Some(source) = self.loop_source else {
            return self.scope.stamp;
        };
        DraftProvenance {
            editor_revision: source.context.editor_revision,
            audio_revision: source.audio_revision,
            ..self.scope.stamp
        }
    }

    fn observe_switch(&mut self, source: hex_audio::prepared::AppliedAudioSource, epoch: u64) {
        let before = self.live_source();
        if self.audio.transport_epoch == epoch
            && installed_successor(before, self.pending_loop_revision, source)
        {
            self.loop_source = Some(source);
            self.pending_loop_revision = None;
        }
    }
}

impl Recorder {
    pub(in crate::editor) fn appending_points(&self) -> bool {
        self.touch
            .as_ref()
            .is_some_and(|t| matches!(t.in_flight, Some((_, Submission::Append))))
    }
    pub(in crate::editor) fn loop_installed(&mut self, generation: u64, revision: u64) {
        for touch in self.touch.iter_mut().chain(&mut self.held) {
            if touch.key().generation == generation
                && touch.editor_revision().checked_add(1) == Some(revision)
                && touch.pending_loop_revision.is_none()
            {
                touch.pending_loop_revision = Some(revision);
            }
        }
        for lane in &mut self.plugins {
            if lane.live_source.context.project_generation == generation
                && lane.live_source.context.editor_revision.checked_add(1) == Some(revision)
            {
                lane.pending_loop_revision = Some(revision);
            }
        }
        if let Some(arm) = self.arm.as_mut()
            && matches!(arm.target, ArmTarget::Native { .. })
            && arm.generation == generation
            && arm.revision.checked_add(1) == Some(revision)
        {
            arm.revision = revision;
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn native_can_toggle_loop(&self) -> bool {
        let rec = &self.recording.native_automation;
        if (rec.touch.is_none() && rec.plugins.is_empty())
            || rec.has_deferred()
            || rec.edit.is_some()
            || rec.next.is_some()
            || rec.plugin_take.is_some()
            || rec.editor_take.is_some()
            || rec.ending_plugins
            || self.recording.take_recovery.unresolved()
        {
            return false;
        }
        let (Some(state), Some(status)) = (self.state.as_ref(), self.audio_status()) else {
            return false;
        };
        let Some(source) = status.recording_source() else {
            return false;
        };
        let epoch = status.transport_epoch.load(Acquire);
        self.project_generation == source.context.project_generation
            && state.revision == source.context.editor_revision
            && status.playing.load(Acquire)
            && rec
                .plugins
                .iter()
                .all(|lane| lane.can_switch_loop(source, epoch))
            && rec.touch.iter().chain(&rec.held).all(|t| {
                t.phase == Phase::Delivering
                    && t.terminal.is_none()
                    && !t.switching
                    && t.end != Some(End::Cancel)
                    && t.pending_loop_revision.is_none()
                    && t.live_source() == source
                    && epoch == t.audio.transport_epoch
            })
    }

    pub(in crate::editor) fn observe_native_loop_source(&mut self) {
        let rec = &self.recording.native_automation;
        if !rec
            .touch
            .iter()
            .chain(&rec.held)
            .any(|t| t.pending_loop_revision.is_some())
            && !rec
                .plugins
                .iter()
                .any(|lane| lane.pending_loop_revision.is_some())
        {
            return;
        }
        let Some(status) = self.audio_status() else {
            return;
        };
        let Some(source) = status.recording_source() else {
            return;
        };
        let epoch = status.transport_epoch.load(Acquire);
        let rec = &mut self.recording.native_automation;
        for touch in rec.touch.iter_mut().chain(&mut rec.held) {
            touch.observe_switch(source, epoch);
        }
        for lane in &mut rec.plugins {
            if lane.scope.stamp.transport_epoch == epoch
                && installed_successor(lane.live_source, lane.pending_loop_revision, source)
            {
                lane.live_source = source;
                lane.pending_loop_revision = None;
            }
        }
    }
}

#[cfg(test)]
#[test]
fn the_loop_successor_must_match_the_live_output_and_epoch() {
    let mut touch = super::touch();
    let old = touch.live_source();
    let epoch = touch.audio.transport_epoch;
    let mut next = old;
    next.context.editor_revision += 1;
    next.audio_revision += 1;
    touch.observe_switch(next, epoch);
    assert_eq!(touch.live_source(), old);
    let mut rec = Recorder {
        touch: Some(touch),
        ..Recorder::default()
    };
    rec.loop_installed(old.context.project_generation, next.context.editor_revision);
    let touch = rec.touch.as_mut().unwrap();
    let mut other = next;
    other.output_identity += 1;
    touch.observe_switch(other, epoch);
    touch.observe_switch(next, epoch + 1);
    touch.observe_switch(old, epoch);
    assert!(touch.pending_loop_revision.is_some());
    touch.observe_switch(next, epoch);
    assert!(touch.pending_loop_revision.is_none());
    assert_eq!(touch.live_source(), next);
    assert_eq!(touch.audio.source, old);
    assert_eq!(
        touch.scope.stamp.editor_revision,
        old.context.editor_revision
    );
}
