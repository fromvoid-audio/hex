use super::{
    MAX_WINDOW_FRAMES, Phase, Preview, PublishRefusal, Snapshot, Window, WindowAdmission,
    WindowRefusal, WindowRefusalReason,
};
use hex_engine::{Audio, Invalid};
use rtrb::{Consumer, Producer, PushError};
use std::sync::{
    Arc,
    atomic::{
        AtomicU32, AtomicU64,
        Ordering::{Acquire, Release, SeqCst},
    },
};

pub struct Control {
    pub(super) incoming: Producer<Preview>,
    pub(super) retired: Consumer<Preview>,
    pub(super) pending: Option<Preview>,
    pub(super) windows: Option<WindowAdmission>,
    pub(super) generation: Arc<AtomicU64>,
    pub(super) fault_epoch: Arc<AtomicU64>,
    pub(super) started: Arc<AtomicU64>,
    pub(super) finished: Arc<AtomicU64>,
    pub(super) position: Arc<AtomicU64>,
    pub(super) target_gain: Arc<AtomicU32>,
    pub(super) start: usize,
    pub(super) frames: usize,
    pub(super) rate: u32,
    pub(super) last_generation: u64,
    pub(super) closing: bool,
    pub(super) status: Option<Arc<crate::prepared::Status>>,
    #[cfg(test)]
    pub(super) request_gate: Option<Arc<std::sync::Barrier>>,
}

impl Control {
    /// Set the linear gain for active and future previews. A newer value
    /// supersedes older values before the next callback render.
    pub fn set_gain(&mut self, gain: f32) -> Result<(), Invalid> {
        if !(0.0..=1.0).contains(&gain) {
            return Err(Invalid(
                "sample preview gain must be between zero and unity",
            ));
        }
        self.target_gain.store(gain.to_bits(), Release);
        Ok(())
    }

    pub fn snapshot(&self) -> Snapshot {
        let generation = self.generation.load(Acquire);
        let phase = if !self.permitted()
            || self.status.as_ref().is_some_and(|status| {
                status.device_fault.load(Acquire) || status.render_fault.load(Acquire)
            }) {
            Phase::Unavailable
        } else if generation == 0 {
            Phase::Idle
        } else if (self.windows.is_some() && self.start == self.frames)
            || self.finished.load(Acquire) == generation
        {
            Phase::Finished
        } else if self.started.load(Acquire) == generation {
            Phase::Playing
        } else {
            Phase::Preparing
        };
        let frame = match phase {
            Phase::Preparing => self.start as u64,
            Phase::Playing => self.position.load(Acquire).min(self.frames as u64),
            Phase::Finished => self.frames as u64,
            _ => 0,
        };
        Snapshot {
            started: generation != 0 && self.started.load(Acquire) == generation,
            generation,
            phase,
            frame,
            frames: self.frames as u64,
        }
    }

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

    /// Silence the previous request, including queued PCM, before decode starts.
    /// The returned token is scoped to this output instance.
    pub fn request(&mut self) -> Result<u64, Invalid> {
        // The sequentially consistent epoch and generation stores order this
        // request against the callback's fault invalidation, even if recovery
        // clears the fault flag before the request reaches its second check.
        let epoch = self.fault_epoch.load(SeqCst);
        if !self.permitted() {
            return Err(Invalid("sample preview output is unavailable"));
        }
        if epoch == u64::MAX {
            return Err(Invalid("sample preview fault counter exhausted"));
        }
        #[cfg(test)]
        if let Some(gate) = &self.request_gate {
            gate.wait();
            gate.wait();
        }
        let generation = self
            .last_generation
            .checked_add(1)
            .ok_or(Invalid("sample preview request counter exhausted"))?;
        if let Some(status) = &self.status {
            status.mark_preview_used();
        }
        self.start = 0;
        self.frames = 0;
        self.windows = None;
        self.last_generation = generation;
        self.generation.store(generation, SeqCst);
        if self.fault_epoch.load(SeqCst) != epoch || !self.permitted() {
            let _ = self.generation.compare_exchange(
                generation,
                0,
                std::sync::atomic::Ordering::AcqRel,
                Acquire,
            );
            return Err(Invalid("sample preview output failed"));
        }
        self.pending = None;
        self.reclaim();
        Ok(generation)
    }

    /// Admit immutable, validated PCM. Stale completions are disposed on control.
    pub fn publish(&mut self, generation: u64, audio: Audio) -> Result<(), PublishRefusal> {
        self.publish_from(generation, audio, 0)
    }

    /// Control-side offset admission; no PCM slicing/copying or callback seek work.
    /// The exact end is valid and completes silently when consumed.
    pub fn publish_from(
        &mut self,
        generation: u64,
        audio: Audio,
        frame: usize,
    ) -> Result<(), PublishRefusal> {
        self.publish_mode(generation, audio, frame, false, None)
    }

    /// Repeat exactly the submitted excerpt until another preview or Stop.
    pub fn publish_loop(&mut self, generation: u64, audio: Audio) -> Result<(), PublishRefusal> {
        self.publish_mode(generation, audio, 0, true, None)
    }

    /// Repeat one full resident loop at the audible arrangement phase.
    /// The caller specifies its length in quarter notes. Changing tempo
    /// changes playback speed and pitch. An inactive clock ends the preview.
    pub fn publish_synced(
        &mut self,
        generation: u64,
        audio: Audio,
        beats: std::num::NonZeroU32,
    ) -> Result<(), PublishRefusal> {
        self.publish_mode(generation, audio, 0, true, Some(beats))
    }

    fn publish_mode(
        &mut self,
        generation: u64,
        audio: Audio,
        frame: usize,
        repeat: bool,
        sync_beats: Option<std::num::NonZeroU32>,
    ) -> Result<(), PublishRefusal> {
        if !self.permitted() {
            return Err(PublishRefusal {
                reason: Invalid("sample preview output is unavailable"),
                audio,
            });
        }
        if generation == 0 {
            return Err(PublishRefusal {
                reason: Invalid("sample preview requires a valid request"),
                audio,
            });
        }
        if generation != self.generation.load(Acquire) {
            return Ok(());
        }
        if self.windows.is_some() {
            return Err(PublishRefusal {
                reason: Invalid("sample preview request already uses windows"),
                audio,
            });
        }
        if audio.sample_rate() != self.rate {
            return Err(PublishRefusal {
                reason: Invalid("sample preview rate does not match audio output"),
                audio,
            });
        }
        if frame > audio.frames().len() || (repeat && audio.frames().is_empty()) {
            return Err(PublishRefusal {
                reason: Invalid("sample preview offset exceeds source"),
                audio,
            });
        }
        self.start = frame;
        self.frames = audio.frames().len();
        self.pending = Some(Preview {
            generation,
            audio,
            position: frame,
            repeat,
            sync_beats,
            window: None,
        });
        self.reclaim();
        Ok(())
    }

    /// Start an ordered output-rate window sequence at an absolute frame.
    /// A seek starts a fresh request. At exact EOF completion is immediate.
    pub fn begin_windows(
        &mut self,
        generation: u64,
        start: usize,
        total: usize,
    ) -> Result<(), Invalid> {
        if !self.permitted()
            || generation == 0
            || self.generation.load(Acquire) != generation
            || self.windows.is_some()
            || self.frames != 0
            || start > total
        {
            return Err(Invalid("invalid sample preview window request"));
        }
        self.start = start;
        self.frames = total;
        self.windows = Some(WindowAdmission { next: start, total });
        Ok(())
    }

    /// Admit the next nonempty, contiguous window. The single input slot
    /// applies backpressure; retry a full submission after the callback runs.
    /// Each window's PCM length and backing capacity are at most 4096 frames.
    pub fn publish_window(
        &mut self,
        generation: u64,
        start: usize,
        audio: Audio,
    ) -> Result<(), WindowRefusal> {
        let length = audio.frames().len();
        let Some(end) = start.checked_add(length) else {
            return Err(WindowRefusal {
                reason: WindowRefusalReason::Invalid,
                audio,
            });
        };
        let valid = self.permitted()
            && generation != 0
            && generation == self.generation.load(Acquire)
            && audio.sample_rate() == self.rate
            && (1..=MAX_WINDOW_FRAMES).contains(&length)
            && audio.pcm_capacity_frames() <= MAX_WINDOW_FRAMES
            && self
                .windows
                .as_ref()
                .is_some_and(|w| start == w.next && end <= w.total);
        if !valid {
            return Err(WindowRefusal {
                reason: WindowRefusalReason::Invalid,
                audio,
            });
        }
        let Some(windows) = self.windows.as_mut() else {
            return Err(WindowRefusal {
                reason: WindowRefusalReason::Invalid,
                audio,
            });
        };
        let total = windows.total;
        let preview = Preview {
            generation,
            audio,
            position: 0,
            repeat: false,
            sync_beats: None,
            window: Some(Window { start, total }),
        };
        match self.incoming.push(preview) {
            Ok(()) => {
                windows.next = end;
                Ok(())
            }
            Err(PushError::Full(preview)) => Err(WindowRefusal {
                reason: WindowRefusalReason::Full,
                audio: preview.audio,
            }),
        }
    }

    pub(crate) fn reclaim(&mut self) {
        for _ in 0..2 {
            let Ok(preview) = self.retired.pop() else {
                break;
            };
            drop(preview);
        }
        if let Some(preview) = self.pending.take()
            && let Err(PushError::Full(preview)) = self.incoming.push(preview)
        {
            self.pending = Some(preview);
        }
    }

    pub(crate) fn shutdown(&mut self) {
        self.cancel();
        self.closing = true;
    }

    /// Silence and invalidate playback without disturbing project transport.
    pub fn cancel(&mut self) {
        self.generation.store(0, Release);
        self.start = 0;
        self.frames = 0;
        self.windows = None;
        self.pending = None;
        self.reclaim();
    }
}
