//! Callback-safe SPSC packet writer, frame validation, and mono-to-stereo framing
//! for physical audio input capture and live input monitoring.
use super::*;

pub(super) struct MonitorWriter<T> {
    pub(super) output: Producer<Block<T>>,
    pub(super) overrun: Arc<AtomicBool>,
}
impl<T> MonitorWriter<T> {
    fn publish(&mut self, block: Block<T>) -> bool {
        if self.overrun.load(Acquire) || self.output.is_abandoned() {
            return false;
        }
        if self.output.push(block).is_err() {
            self.overrun.store(true, Release);
            return false;
        }
        true
    }
}
pub(super) enum WriterOutput<T> {
    Recording {
        output: Producer<Block<T>>,
        monitor: Option<MonitorWriter<T>>,
    },
    Monitoring(MonitorWriter<T>),
}
pub(super) struct Writer<T> {
    pub(super) output: WriterOutput<T>,
    pub(super) shared: Arc<Shared>,
    pub(super) channels: usize,
    pub(super) sequence: u64,
    pub(super) previous: Option<T>,
}
impl<T: Copy + Ord> Writer<T> {
    pub(super) fn submit<S: cpal::Sample>(&mut self, input: &[S], stamp: T)
    where
        f32: cpal::FromSample<S>,
    {
        let phase = self.shared.phase.load(Acquire);
        if self.shared.stop.load(Acquire)
            || !matches!(phase, STARTING | CAPTURING)
            || input.is_empty()
        {
            return;
        }
        if !input.len().is_multiple_of(self.channels)
            || input.len() / self.channels > MAX_CALLBACK_FRAMES
            || input
                .iter()
                .any(|sample| !sample.to_sample::<f32>().is_finite())
        {
            self.shared.fail(INVALID_BUFFER);
            return;
        }
        if self.previous.is_some_and(|previous| stamp < previous) {
            self.shared.fail(CLOCK_CHANGED);
            return;
        }
        self.previous = Some(stamp);
        for (part, samples) in input.chunks(FRAMES * self.channels).enumerate() {
            let Some(next) = self.sequence.checked_add(1) else {
                self.shared.fail(INVALID_BUFFER);
                return;
            };
            let mut block = Block {
                stamp,
                offset_frames: (part * FRAMES) as u32,
                sequence: self.sequence,
                frames: samples.len() / self.channels,
                pcm: [[0.0; 2]; FRAMES],
            };
            for (frame, input) in block
                .pcm
                .iter_mut()
                .zip(samples.chunks_exact(self.channels))
            {
                let left = input[0].to_sample::<f32>();
                let right = if self.channels == 1 {
                    left
                } else {
                    input[1].to_sample::<f32>()
                };
                *frame = [left, right];
            }
            match &mut self.output {
                WriterOutput::Recording { output, monitor } => {
                    if output.push(block).is_err() {
                        self.shared.fail(BACKPRESSURE);
                        return;
                    }
                    if let Some(monitor) = monitor {
                        // Monitor loss does not stop or truncate a take.
                        monitor.publish(block);
                    }
                }
                WriterOutput::Monitoring(monitor) => {
                    if !monitor.publish(block) {
                        self.shared.stop.store(true, Release);
                        return;
                    }
                }
            }
            self.sequence = next;
        }
    }
}
