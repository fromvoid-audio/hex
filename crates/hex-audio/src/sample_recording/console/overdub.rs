//! An existing loop keeps its sounding route. Its replay index belongs
//! to the confirmed MIDI recorder until the terminal receipt, then to that
//! precise graph until a replacement is installed.
use super::*;
use crate::midi_recording::{OverdubEnd, Target};
use hex_engine::midi_capture::MidiCaptureRoute;

pub(super) struct Overdub {
    pub take_id: u64,
    pub target: hex_engine::midi_capture::replay::OverdubTarget,
    finished_revision: AtomicU64,
}

impl Control {
    pub(crate) fn prepare_overdub(
        &mut self,
        target: Target,
        scene: u64,
        replay: Replay,
    ) -> Result<(), Invalid> {
        let MidiCaptureRoute::SessionMidi { clip, origin, .. } = target.capture.route else {
            return Err(Invalid("overdub requires a sounding console clip"));
        };
        let mut take = Take::pending(
            self.rate,
            target.capture.track.value(),
            scene,
            target.project_generation,
            target.transport_epoch,
            Some(UNSET),
        )?;
        let schedule = replay
            .overdub_schedule(take.cell.serial, UNSET)
            .ok_or(Invalid("overdub is missing its source loop"))?;
        if schedule.launch_frame <= target.capture.first_frame
            || schedule.launch_frame > target.capture.end_frame
        {
            return Err(Invalid("overdub clock does not match the capture window"));
        }
        take.overdub = Some(Overdub {
            take_id: target.capture.take_id,
            target: (clip, origin),
            finished_revision: AtomicU64::new(0),
        });
        self.publish_take(take, None, Some(Box::new(replay)))
    }

    pub(crate) fn cancel_overdub(&self, id: u64) {
        if let Some(take) = self.console.active.as_ref().filter(|t| t.is_overdub(id)) {
            take.cancel();
        }
    }
}

impl Take {
    pub(super) fn is_overdub(&self, id: u64) -> bool {
        self.overdub.as_ref().is_some_and(|o| o.take_id == id)
    }
}

impl Callback {
    pub(crate) fn complete_overdub(&mut self, id: u64, end: Option<OverdubEnd>) {
        if let Ok(queued) = self.console.incoming.peek()
            && queued.source.take.is_overdub(id)
        {
            // A cancellation or refused arm can precede the first render.
            queued.source.take.cancel();
        }
        let Some(source) = self
            .console
            .active
            .as_mut()
            .map(|b| &mut b.source)
            .filter(|s| s.take.is_overdub(id))
        else {
            return;
        };
        if let (Some(close), Some(replay), Some(overdub)) = (
            end,
            source.replay.as_deref_mut(),
            source.take.overdub.as_ref(),
        ) && replay.finish_overdub(close.frame).is_ok()
        {
            overdub
                .finished_revision
                .store(close.audio_revision, Release);
        } else {
            source.take.cancel();
        }
    }

    pub(crate) fn check_overdub(
        &self,
        revision: u64,
        selected: impl FnOnce(u64, hex_engine::midi_capture::replay::OverdubTarget) -> bool,
    ) {
        let Some(take) = self.console_take() else {
            return;
        };
        let Some(o) = &take.overdub else { return };
        let finished = o.finished_revision.load(Acquire);
        if (finished != 0 && finished != revision) || !selected(take.cell.track, o.target) {
            take.cancel();
        }
    }
}
