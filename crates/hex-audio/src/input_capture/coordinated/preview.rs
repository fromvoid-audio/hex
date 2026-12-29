//! Join written input with the confirmed playback history on the coordinator.
//! Full take validation and edit admission remain separate from this display.
use crate::{
    input_capture::{
        Block, InputTiming, MAX_CALLBACK_FRAMES, OutputWindow, PACKETS, SharedClock,
        timeline_overlap, timeline_overlap::frame_offset,
    },
    sample_recording::{LiveWaveform, OutputClockIndex, OutputClockOrigin},
};
use cpal::StreamInstant;
use rtrb::{Consumer, RingBuffer};

pub(super) struct Preview {
    origin: OutputClockOrigin,
    queue: Consumer<Block<StreamInstant>>,
    pending: Option<Block<StreamInstant>>,
    packet: usize,
    span: usize,
}

impl Preview {
    pub(super) fn channel(
        origin: OutputClockOrigin,
    ) -> (crate::input_capture::take::PreviewSender, Self) {
        let (sender, queue) = RingBuffer::new(PACKETS);
        (
            sender,
            Self {
                origin,
                queue,
                pending: None,
                packet: 0,
                span: 0,
            },
        )
    }

    /// Keep a partially covered input block until output catches up. Both
    /// cursors only advance. A full ring drops display packets, never audio.
    pub(super) fn drain(&mut self, index: &OutputClockIndex, wave: &LiveWaveform) {
        let rate = index.sample_rate();
        // Bound catch-up even if input resumes after a long gap.
        for _ in 0..MAX_CALLBACK_FRAMES {
            let Some(packet) = index.packet(self.packet) else {
                break;
            };
            let Some(span) = packet.timing.get(self.span) else {
                self.packet += 1;
                self.span = 0;
                continue;
            };
            let mut clock = packet.clock;
            let Some(offset) = clock
                .graph_latency_frames
                .and_then(|delay| clock.offset_frames.checked_add(delay))
            else {
                return;
            };
            if !self.origin.shares_clock(clock.origin) {
                return;
            }
            clock.offset_frames = offset;
            let Ok(window) = OutputWindow::from_recorded(clock, packet.frames as usize, *span)
            else {
                return;
            };
            if self.pending.is_none() {
                self.pending = self.queue.pop().ok();
            }
            let Some(block) = &self.pending else {
                break;
            };
            let input = InputTiming {
                take_start: 0,
                frames: block.frames as u32,
                offset_frames: block.offset_frames,
                captured_at: block.stamp,
            };
            let Ok(overlap) = timeline_overlap(SharedClock, rate, rate, input, window) else {
                return;
            };
            let Some(overlap) = overlap else {
                // A window can precede the first written block or follow an
                // input that no longer has matching playback history.
                let Ok(distance) = frame_offset(
                    rate,
                    block.stamp,
                    u64::from(block.offset_frames),
                    clock.playback,
                    u64::from(offset) + span.take_end,
                ) else {
                    return;
                };
                if distance >= 0 {
                    self.span += 1;
                } else {
                    self.pending = None;
                }
                continue;
            };
            let start = overlap.take_start as usize;
            let end = start + overlap.frames as usize;
            wave.append_at(overlap.timeline_start, &block.pcm[start..end]);
            if end == block.frames {
                self.pending = None;
            } else {
                self.span += 1;
            }
        }
    }
}
