use super::{MAX_REFERENCE_GAIN, MonitorBand, ReferenceMedia, Shared, Snapshot};
use hex_engine::{Audio, Invalid};
use rtrb::{Consumer, Producer, PushError};
use std::sync::{
    Arc,
    atomic::Ordering::{Acquire, Release, SeqCst},
};

pub struct Control {
    pub(super) incoming: Producer<ReferenceMedia>,
    pub(super) retired: Consumer<ReferenceMedia>,
    pub(super) pending: Option<ReferenceMedia>,
    pub(super) shared: Arc<Shared>,
    pub(super) rate: u32,
    pub(super) last_generation: u64,
    pub(super) total_frames: u64,
    pub(super) loop_enabled: bool,
    pub(super) loop_start: u64,
    pub(super) loop_end: u64,
    pub(super) closing: bool,
    pub(super) status: Option<Arc<crate::prepared::Status>>,
}

impl Control {
    pub(crate) fn bind_status(&mut self, status: Arc<crate::prepared::Status>) {
        self.status = Some(status);
    }

    fn permitted(&self) -> bool {
        !self.closing
            && self
                .status
                .as_ref()
                .is_none_or(|status| status.preview_permitted())
    }

    /// Load decoded output-rate reference audio onto the player. Resets playback
    /// to paused at frame 0 and retires any previous PCM on the control thread.
    pub fn load(&mut self, audio: Arc<Audio>) -> Result<u64, Invalid> {
        let epoch = self.shared.fault_epoch.load(SeqCst);
        if !self.permitted() {
            return Err(Invalid("reference player output is unavailable"));
        }
        if epoch == u64::MAX {
            return Err(Invalid("reference player fault counter exhausted"));
        }
        if audio.sample_rate() != self.rate {
            return Err(Invalid("reference track rate does not match audio output"));
        }
        if audio.frames().is_empty() {
            return Err(Invalid("reference track audio must not be empty"));
        }
        let generation = self
            .last_generation
            .checked_add(1)
            .ok_or(Invalid("reference player generation counter exhausted"))?;
        if let Some(status) = &self.status {
            status.mark_preview_used();
        }
        let total_frames = audio.frames().len() as u64;
        self.last_generation = generation;
        self.total_frames = total_frames;
        self.shared.playing.store(false, Release);
        self.shared.seek_frame.store(0, Release);
        let _ = self.shared.seek_epoch.fetch_add(1, Release);
        self.write_loop_bounds(false, 0, 0);
        self.shared.generation.store(generation, SeqCst);
        if self.shared.fault_epoch.load(SeqCst) != epoch || !self.permitted() {
            let _ = self.shared.generation.compare_exchange(
                generation,
                0,
                std::sync::atomic::Ordering::AcqRel,
                Acquire,
            );
            self.total_frames = 0;
            return Err(Invalid("reference player output failed"));
        }
        self.pending = Some(ReferenceMedia { generation, audio });
        self.reclaim();
        Ok(generation)
    }

    /// Unload the active reference track, pause playback, return A/B monitoring
    /// to the real project mix, and reclaim retired PCM on control.
    pub fn clear(&mut self) {
        self.shared.playing.store(false, Release);
        self.shared.monitor_reference.store(false, Release);
        self.shared.generation.store(0, Release);
        self.total_frames = 0;
        self.write_loop_bounds(false, 0, 0);
        self.pending = None;
        self.reclaim();
    }

    /// Start or pause reference track playback. Starting at EOF automatically
    /// rewinds to the loop start (when looping) or frame 0.
    pub fn set_playing(&mut self, playing: bool) -> Result<(), Invalid> {
        if !self.permitted() {
            return Err(Invalid("reference player output is unavailable"));
        }
        if !playing {
            self.shared.playing.store(false, Release);
            return Ok(());
        }
        let generation = self.shared.generation.load(Acquire);
        if generation == 0 || self.total_frames == 0 {
            return Err(Invalid("no reference track is loaded"));
        }
        let current = self.current_position();
        let loop_end = if self.loop_end == 0 {
            self.total_frames
        } else {
            self.loop_end.min(self.total_frames)
        };
        if self.loop_enabled && loop_end > self.loop_start && current >= loop_end {
            self.seek_unchecked(self.loop_start);
        } else if !self.loop_enabled && current >= self.total_frames {
            self.seek_unchecked(0);
        }
        let _ = self.shared.play_epoch.fetch_add(1, Release);
        self.shared.playing.store(true, Release);
        Ok(())
    }

    /// Seek the reference playhead immediately (clamped to track length).
    pub fn seek(&mut self, frame: u64) -> Result<(), Invalid> {
        if !self.permitted() {
            return Err(Invalid("reference player output is unavailable"));
        }
        if self.shared.generation.load(Acquire) == 0 {
            return Err(Invalid("no reference track is loaded"));
        }
        let clamped = frame.min(self.total_frames);
        self.seek_unchecked(clamped);
        Ok(())
    }

    /// Configure the reference loop region (`end == 0` means end of track).
    pub fn set_loop(&mut self, enabled: bool, start: u64, end: u64) -> Result<(), Invalid> {
        if !self.permitted() {
            return Err(Invalid("reference player output is unavailable"));
        }
        if end != 0 && end <= start {
            return Err(Invalid("reference loop end must exceed loop start"));
        }
        self.write_loop_bounds(enabled, start, end);
        Ok(())
    }

    /// Set linear gain trim for the reference track (0.0..=4.0, covering -inf..+12 dB).
    pub fn set_gain(&mut self, gain: f32) -> Result<(), Invalid> {
        if !gain.is_finite() || !(0.0..=MAX_REFERENCE_GAIN).contains(&gain) {
            return Err(Invalid(
                "reference track gain must be finite and within [0.0, 4.0]",
            ));
        }
        self.shared.target_gain_bits.store(gain.to_bits(), Release);
        Ok(())
    }

    /// Audition a band of the current output, even without reference media.
    pub fn set_monitor_band(&self, band: MonitorBand) -> Result<(), Invalid> {
        self.set_monitor_selection(band.into())
    }

    /// Publish the latest prepared range, coalescing rapid pointer motion.
    pub fn set_monitor_selection(&self, selection: super::MonitorSelection) -> Result<(), Invalid> {
        if selection.band() != MonitorBand::Full && !self.permitted() {
            return Err(Invalid("monitor output is unavailable"));
        }
        self.shared.monitor.publish(selection, self.rate)
    }

    /// Switch A/B monitoring between the project mix (`false`) and reference track (`true`).
    pub fn set_monitor(&mut self, monitor: bool) -> Result<(), Invalid> {
        if !self.permitted() {
            return Err(Invalid("reference player output is unavailable"));
        }
        if monitor && self.shared.generation.load(Acquire) == 0 {
            self.shared.monitor_reference.store(false, Release);
            return Err(Invalid("no reference track is loaded"));
        }
        self.shared.monitor_reference.store(monitor, Release);
        Ok(())
    }

    /// Read a lock-free snapshot of the current reference player state.
    pub fn snapshot(&self) -> Snapshot {
        let available = self.permitted()
            && !self.status.as_ref().is_some_and(|status| {
                status.device_fault.load(Acquire) || status.render_fault.load(Acquire)
            });
        let generation = self.shared.generation.load(Acquire);
        let loaded = generation != 0 && self.total_frames > 0;
        let play_epoch = self.shared.play_epoch.load(Acquire);
        let playing = available
            && loaded
            && self.shared.playing.load(Acquire)
            && self.shared.eof_play_epoch.load(Acquire) != play_epoch;
        let monitor_reference = available && loaded && self.shared.monitor_reference.load(Acquire);
        let position = if loaded { self.current_position() } else { 0 };
        Snapshot {
            generation,
            loaded,
            playing,
            monitor_reference,
            monitor: self.shared.monitor.selection(),
            loop_enabled: self.loop_enabled,
            loop_start: self.loop_start,
            loop_end: self.loop_end,
            position,
            total_frames: self.total_frames,
            gain: f32::from_bits(self.shared.target_gain_bits.load(Acquire)),
            sample_rate: self.rate,
            available,
        }
    }

    /// Reclaim retired PCM owners on the control thread and advance any pending load.
    pub fn reclaim(&mut self) {
        for _ in 0..2 {
            let Ok(media) = self.retired.pop() else {
                break;
            };
            drop(media);
        }
        if let Some(media) = self.pending.take()
            && let Err(PushError::Full(media)) = self.incoming.push(media)
        {
            self.pending = Some(media);
        }
    }

    pub(crate) fn shutdown(&mut self) {
        self.clear();
        self.closing = true;
    }

    fn current_position(&self) -> u64 {
        let seek_epoch = self.shared.seek_epoch.load(Acquire);
        if self.shared.acked_seek_epoch.load(Acquire) != seek_epoch {
            self.shared.seek_frame.load(Acquire).min(self.total_frames)
        } else {
            self.shared.position.load(Acquire).min(self.total_frames)
        }
    }

    fn seek_unchecked(&mut self, frame: u64) {
        self.shared.seek_frame.store(frame, Release);
        let _ = self.shared.seek_epoch.fetch_add(1, Release);
    }

    fn write_loop_bounds(&mut self, enabled: bool, start: u64, end: u64) {
        self.loop_enabled = enabled;
        self.loop_start = start;
        self.loop_end = end;
        let seq = self.shared.loop_seq.load(Acquire);
        let odd = seq.wrapping_add(1);
        let even = seq.wrapping_add(2);
        self.shared.loop_seq.store(odd, Release);
        std::sync::atomic::fence(Release);
        self.shared.loop_enabled.store(enabled, Release);
        self.shared.loop_start.store(start, Release);
        self.shared.loop_end.store(end, Release);
        std::sync::atomic::fence(Release);
        self.shared.loop_seq.store(even, Release);
    }
}
