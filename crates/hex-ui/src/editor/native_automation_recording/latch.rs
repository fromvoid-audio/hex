use super::*;

impl EditorView {
    pub(super) fn resume_native_latch(
        &mut self,
        gesture: GestureTarget,
        value: ParameterValue,
    ) -> Result<GestureKey, &'static str> {
        let rec = &mut self.recording.native_automation;
        if let Some(next) = rec.next.as_mut() {
            if next.gesture == gesture && next.end == Some(End::Release) {
                next.end = None;
                return Ok(next.key);
            }
            return Err("automation is switching parameters");
        }
        let touch = rec
            .touch
            .as_mut()
            .filter(|t| {
                t.latch
                    && !t.switching
                    && t.terminal.is_none()
                    && matches!(t.phase, Phase::Starting | Phase::Delivering)
                    && t.end != Some(End::Cancel)
            })
            .ok_or("finish the current automation touch first")?;
        let status = self
            .audio
            .as_ref()
            .and_then(|a| a.status())
            .ok_or("automation output unavailable")?;
        if touch.key().generation != self.project_generation
            || !status.playing.load(Acquire)
            || touch.pending_loop_revision.is_some()
            || status.recording_source() != Some(touch.live_source())
            || status.transport_epoch.load(Acquire) != touch.audio.transport_epoch
        {
            return Err("automation source changed");
        }
        if touch.gesture == gesture {
            if touch.end.is_none() {
                return Err("finish the current automation touch first");
            }
            touch.end = None;
            touch.end_sent = None;
            return Ok(touch.key());
        }
        let key = if let Some(held) = rec.held.iter().find(|t| t.gesture == gesture) {
            held.key()
        } else {
            GestureKey {
                generation: self.project_generation,
                token: rec
                    .serial
                    .checked_add(1)
                    .ok_or("automation gesture limit reached")?,
            }
        };
        touch.end = Some(End::Release);
        rec.serial = rec.serial.max(key.token);
        rec.next = Some(NextTouch {
            gesture,
            key,
            latest: value,
            end: None,
            stamp: touch.live_stamp(),
        });
        Ok(key)
    }

    pub(super) fn start_next_latch(&mut self) -> bool {
        let Some(next) = self.recording.native_automation.next.take() else {
            return false;
        };
        let stamp = next.stamp;
        let status = self.audio.as_ref().and_then(|a| a.status());
        if self.automation_write_mode() != Some(hex_project::AutomationMode::Latch)
            || self.project_generation != stamp.project_generation
            || self
                .state
                .as_ref()
                .is_none_or(|s| s.revision != stamp.editor_revision)
            || status.is_none_or(|s| {
                !s.playing.load(Acquire) || s.transport_epoch.load(Acquire) != stamp.transport_epoch
            })
            || self
                .audio
                .as_ref()
                .and_then(|a| a.control.output_identity())
                != Some(stamp.output_identity)
        {
            self.error = Some("automation target changed before recording could start".into());
            return true;
        }
        if status
            .and_then(|s| s.recording_source())
            .is_none_or(|s| s.context.editor_revision != stamp.editor_revision)
        {
            if !self.audio_publication_pending() {
                self.error = Some("automation source changed before recording could start".into());
                return true;
            }
            self.recording.native_automation.next = Some(next);
            return false;
        }
        let rec = &mut self.recording.native_automation;
        if let Some(index) = rec.held.iter().position(|t| t.key() == next.key) {
            let mut resumed = rec.held.swap_remove(index);
            self.tick_latch_preview(&mut resumed);
            resumed.end = next.end;
            resumed.end_sent = None;
            self.recording.native_automation.touch = Some(resumed);
            if let Err(reason) =
                self.update_native_automation_touch(NumericEventPhase::Change, next.latest)
            {
                self.error = Some(reason.into());
            }
            return true;
        }
        if let Err(reason) =
            self.begin_native_automation(next.gesture, next.latest, next.end, Some(next.key))
        {
            self.error = Some(reason.into());
        }
        true
    }
}

impl Recorder {
    pub(in crate::editor) fn latch_count(&self) -> u64 {
        (self.held.len() + self.plugins.len()) as u64 + u64::from(self.touch.is_some())
    }

    pub(in crate::editor) fn editable_latch(&self) -> Option<DraftProvenance> {
        if self.ending_plugins || self.edit.is_some() || self.has_deferred() {
            return None;
        }
        let Some(t) = self.touch.as_ref() else {
            return self.plugins.first().map(|p| p.scope.stamp);
        };
        (t.latch
            && t.pending_loop_revision.is_none()
            && !t.switching
            && self.next.is_none()
            && t.end != Some(End::Cancel)
            && matches!(t.phase, Phase::Starting | Phase::Delivering)
            && t.terminal.is_none())
        .then(|| t.live_stamp())
    }

    pub(in crate::editor) fn flush_latch(&mut self) {
        self.finish_plugins();
        if let Some(touch) = self.touch.as_mut()
            && touch.latch
            && touch.end != Some(End::Cancel)
        {
            touch.end = Some(End::Release);
            touch.switching = true;
        }
    }

    pub(in crate::editor) fn switching_latch(&self) -> bool {
        self.edit.is_some()
            || self.next.is_some()
            || self.touch.as_ref().is_some_and(|t| t.switching)
    }
}
