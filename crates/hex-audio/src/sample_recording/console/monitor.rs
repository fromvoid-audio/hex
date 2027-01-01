//! A monitor belongs to the audio callback, never to the shared capture
//! reader. Stage once per performance interval. Speculative graph retries
//! and shorter render spans borrow the same samples.
use super::*;
use crate::input_capture::MonitorStream;

pub(in crate::sample_recording) struct Bundle {
    pub(in crate::sample_recording) source: Source,
    pub(super) monitors: Box<[Lane]>,
}

pub(super) struct Lane {
    pub(super) track: u64,
    stream: Box<MonitorStream>,
    audio: [Frame; FRAMES],
    start: u64,
    len: usize,
}

impl Reader {
    /// Attach an interface monitor to one physical destination before
    /// arming. This endpoint is distinct from the recording consumer.
    pub fn monitor_scene_input(
        &mut self,
        track: u64,
        stream: Box<MonitorStream>,
    ) -> Result<(), Invalid> {
        if self.console.is_some()
            || self.state.load(Acquire) != PENDING
            || stream.source().1.sample_rate != self.rate
            || track == 0
            || self.scene_monitors.len() >= crate::input_capture::MAX_INPUT_PAIRS
            || self.scene_monitors.iter().any(|(id, _)| *id == track)
        {
            return Err(Invalid("select a distinct matching scene monitor"));
        }
        self.scene_monitors.push((track, stream));
        Ok(())
    }
}

impl Lane {
    pub(super) fn new((track, stream): (u64, Box<MonitorStream>)) -> Self {
        Self {
            track,
            stream,
            audio: [[0.; 2]; FRAMES],
            start: 0,
            len: 0,
        }
    }

    fn stage(&mut self, take: &Take, frame: u64, frames: usize) {
        let end = take.end.load(Acquire).min(take.stop_at.load(Acquire));
        if take.cancelled.load(Acquire) || frame >= end || take.monitor_failed.load(Relaxed) {
            self.len = 0;
            return;
        }
        let count = frames.min(end.saturating_sub(frame) as usize);
        if count > FRAMES {
            self.len = 0;
            take.monitor_failed.store(true, Release);
            return;
        }
        // A callback may split at a launch and then retry the entire block.
        // Retain the last full quantum, appending only newly requested PCM.
        let until = frame.saturating_add(count as u64);
        let previous_end = self.start.saturating_add(self.len as u64);
        if self.len != 0 && frame < self.start {
            // The input cannot seek outside the retained quantum.
            self.len = 0;
            take.monitor_failed.store(true, Release);
            return;
        }
        if until <= previous_end {
            return;
        }
        let append = (until - previous_end.max(frame)) as usize;
        let keep = if frame <= previous_end {
            self.len.min(FRAMES - append)
        } else {
            0
        };
        if keep > 0 && keep < self.len {
            self.audio.copy_within(self.len - keep..self.len, 0);
        }
        self.len = keep + append;
        self.start = until - self.len as u64;
        if self
            .stream
            .read_block(&mut self.audio[keep..self.len])
            .is_err()
        {
            self.len = 0;
            take.monitor_failed.store(true, Release);
        }
    }

    pub(super) fn mix(&self, take: &Take, frame: u64, output: &mut [Frame]) {
        if take.cancelled.load(Acquire) {
            return;
        }
        let first = take.start.load(Acquire).max(self.start).max(frame);
        let end = take
            .end
            .load(Acquire)
            .min(take.stop_at.load(Acquire))
            .min(self.start.saturating_add(self.len as u64));
        if first >= end {
            return;
        }
        let src = (first - self.start) as usize;
        let dst = (first - frame) as usize;
        for (out, input) in output
            .iter_mut()
            .skip(dst)
            .zip(&self.audio[src..src + (end - first) as usize])
        {
            out[0] += input[0];
            out[1] += input[1];
        }
    }
}

impl Callback {
    pub(crate) fn stage_scene_monitors(&mut self, frame: u64, frames: usize) {
        let Some(active) = &mut self.console.active else {
            return;
        };
        for lane in &mut active.monitors {
            if let Some(take) = active
                .source
                .take
                .lanes()
                .find(|t| t.scene_track() == lane.track)
            {
                lane.stage(take, frame, frames)
            }
        }
    }
}

impl Control {
    pub(crate) fn scene_monitor_failed(&self, cell: RecordedCell) -> bool {
        self.console
            .live()
            .any(|t| t.current_cell() == cell && t.monitor_failed.load(Acquire))
    }
}
