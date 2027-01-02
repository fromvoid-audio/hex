//! Worker-side scene capture. Compare callback timestamps in their shared
//! clock domain. The position on the Arrangement can wrap during the take.
use super::PairCapture;
use crate::{
    input_capture::{
        CoordinatedFailure as Failure, InputEnd, InputPacket, InputPhase,
        timeline_overlap::frame_offset,
    },
    sample_recording::{End, OutputClockIndex, OutputClockOrigin, Reader},
};

/// Own both streams from writer readiness through the last acknowledged frame.
/// At most one set of input packets waits for its corresponding output stamp.
pub struct SceneInput {
    input: PairCapture,
    pub(crate) output: Reader,
    clock: Clock,
    sequence: u64,
    next: Option<i128>,
    pending: bool,
    confirmed: u64,
    state: State,
}

#[derive(PartialEq)]
enum State {
    Recording,
    Draining,
    Finished,
    Failed,
}

struct Clock {
    index: OutputClockIndex,
    origin: OutputClockOrigin,
    checked: usize,
    through: u64,
    packet: usize,
    base: u64,
}

impl Clock {
    fn poll(&mut self, output: &mut Reader) -> Result<Option<End>, Failure> {
        let end = self.index.poll(output).map_err(Failure::OutputIndex)?;
        for n in self.checked..self.index.len() {
            let packet = self.index.packet(n).ok_or(Failure::ConsoleWindow)?;
            let clock = packet.clock;
            if !self.origin.shares_clock(clock.origin) {
                return Err(Failure::ConsoleClockUnavailable);
            }
            if clock.graph_latency_frames.is_none() {
                return Err(Failure::OutputLatencyUnavailable);
            }
            if n > 0 {
                let previous = self.index.packet(n - 1).ok_or(Failure::ConsoleWindow)?;
                if clock.graph_latency_frames != previous.clock.graph_latency_frames {
                    return Err(Failure::OutputLatencyChanged);
                }
                if frame_offset(
                    self.index.sample_rate(),
                    clock.playback,
                    u64::from(clock.offset_frames),
                    previous.clock.playback,
                    u64::from(previous.clock.offset_frames) + u64::from(previous.frames),
                )
                .map_err(Failure::PrerollClock)?
                    != 0
                {
                    return Err(Failure::ConsoleWindow);
                }
            }
            let mut covered = 0;
            for span in packet.timing.iter() {
                if span.take_start != covered {
                    return Err(Failure::ConsoleWindow);
                }
                covered = span.take_end;
            }
            if covered != u64::from(packet.frames) {
                return Err(Failure::ConsoleWindow);
            }
            self.through += covered;
        }
        self.checked = self.index.len();
        Ok(end)
    }

    /// Check drift against the moving output clock at every packet split.
    /// Two streams drifting together retain their relative sample positions.
    fn verify(&mut self, input: &InputPacket, cursor: i128, end: u64) -> Result<(), Failure> {
        let mut at = cursor.max(0) as u64;
        while at < end {
            let packet = self
                .index
                .packet(self.packet)
                .ok_or(Failure::ConsoleWindow)?;
            let next = self.base + u64::from(packet.frames);
            if at >= next {
                self.packet += 1;
                self.base = next;
                continue;
            }
            let delta = frame_offset(
                self.index.sample_rate(),
                input.captured_at,
                u64::from(input.offset_frames) + (i128::from(at) - cursor) as u64,
                packet.clock.playback,
                u64::from(packet.clock.offset_frames) + at - self.base,
            )
            .map_err(Failure::PrerollClock)?;
            if delta.abs() > 1 {
                return Err(Failure::ConsoleDrift);
            }
            at = next.min(end);
        }
        Ok(())
    }
}

impl SceneInput {
    /// Call once after the writer has reserved all its files and the selected
    /// interface is ready. Refusing the stream also retracts the whole punch.
    pub fn begin_on_worker(input: PairCapture, output: Reader) -> Result<Self, Failure> {
        let origin = OutputClockOrigin::for_backend(input.source().0.cpal_id().host().name());
        Self::with_origin(input, output, origin)
    }
    pub(super) fn with_origin(
        input: PairCapture,
        output: Reader,
        origin: OutputClockOrigin,
    ) -> Result<Self, Failure> {
        let index = OutputClockIndex::new(&output);
        let scene = Self {
            input,
            output,
            clock: Clock {
                index,
                origin,
                checked: 0,
                through: 0,
                packet: 0,
                base: 0,
            },
            sequence: 0,
            next: None,
            pending: false,
            confirmed: 0,
            state: State::Recording,
        };
        if origin == OutputClockOrigin::Unknown {
            return Err(Failure::ConsoleClockUnavailable);
        }
        if scene.input.config.sample_rate != scene.output.sample_rate()
            || scene.output.scene_inputs.is_empty()
            || scene.input.inputs.len() != scene.output.scene_inputs.len()
        {
            return Err(Failure::ConsoleWindow);
        }
        if !(scene.input.phase() == InputPhase::Capturing || scene.input.start_on_control()) {
            return Err(Failure::InputInterrupted);
        }
        if !scene.output.ready() {
            return Err(Failure::OutputNotReady);
        }
        Ok(scene)
    }
    /// Number of accepted interface packets, including pre-roll. The writer
    /// uses changes to distinguish a slow grid from a stalled input.
    pub(crate) fn packets(&self) -> u64 {
        self.sequence
    }

    /// The common, gap-free input prefix available for persistence.
    pub fn confirmed_frames(&self) -> u64 {
        self.confirmed
    }

    /// Called by the writer, never by a device callback. A completed result
    /// requires both stream terminals. The writer owns the wall-clock timeout.
    pub fn poll_on_worker(&mut self) -> Result<Option<u64>, Failure> {
        match self.state {
            State::Finished => return Ok(Some(self.confirmed)),
            State::Failed => return Err(Failure::InputInterrupted),
            _ => {}
        }
        let result = self.poll();
        if result.is_err() {
            self.abort();
        }
        result
    }

    fn poll(&mut self) -> Result<Option<u64>, Failure> {
        if self.output.scene_cancelled() {
            return Err(Failure::InputInterrupted);
        }
        let output_end = self.clock.poll(&mut self.output)?;
        if let Some(reason) = output_end
            && (reason != End::Stopped || self.state != State::Draining)
        {
            return Err(Failure::OutputStopped(reason));
        }
        for _ in 0..self.input.inputs[0].buffer().capacity() {
            if !self.pending {
                match self.input.try_read_on_control() {
                    Ok(Some(_)) => self.pending = true,
                    Ok(None) => break,
                    Err(InputEnd::Stopped) if self.state == State::Draining => {
                        if output_end.is_some() {
                            self.state = State::Finished;
                            return Ok(Some(self.confirmed));
                        }
                        break;
                    }
                    Err(_) => return Err(Failure::InputInterrupted),
                }
            }
            if self.state == State::Recording && !self.consume()? {
                break;
            }
            self.pending = false;
        }
        // A paired print may still be receiving its compensated final
        // samples after the interface has reached the common cut.
        if self.state == State::Draining
            && output_end.is_none()
            && self
                .output
                .console
                .as_ref()
                .is_none_or(|lane| lane.available() >= self.confirmed)
        {
            self.output.stop();
        }
        if self.input.failure().is_some() {
            return Err(Failure::InputInterrupted);
        }
        Ok(None)
    }

    fn consume(&mut self) -> Result<bool, Failure> {
        let input = &self.input.packets[0];
        if input.sequence != self.sequence {
            return Err(Failure::InputInterrupted);
        }
        let Some(first) = self.clock.index.packet(0) else {
            return Ok(false);
        };
        let latency = first
            .clock
            .graph_latency_frames
            .ok_or(Failure::OutputLatencyUnavailable)?;
        let cursor = match self.next {
            Some(next) => next,
            None => frame_offset(
                self.input.config.sample_rate,
                input.captured_at,
                u64::from(input.offset_frames),
                first.clock.playback,
                u64::from(first.clock.offset_frames),
            )
            .map_err(Failure::PrerollClock)?,
        };
        let next = cursor + input.frames as i128;
        let leader = &self.output.scene_inputs[0];
        let start = leader
            .punch()
            .map(|(punch, _)| {
                let origin = leader.input_origin().ok_or(Failure::ConsoleWindow)?;
                punch
                    .checked_sub(origin)
                    .and_then(|n| n.checked_add(u64::from(latency)))
                    .ok_or(Failure::ConsoleWindow)
            })
            .transpose()?;
        let limit = start
            .zip(leader.length())
            .map(|(at, n)| at.checked_add(n).ok_or(Failure::ConsoleWindow))
            .transpose()?;
        let end = u64::try_from(next.max(0))
            .map_err(|_| Failure::ConsoleWindow)?
            .min(limit.unwrap_or(u64::MAX));
        if end > self.clock.through {
            return Ok(false);
        }
        if end > 0 {
            self.clock.verify(input, cursor, end)?;
            if let Some(start) = start {
                let at = start
                    .checked_add(self.confirmed)
                    .ok_or(Failure::ConsoleWindow)?;
                if cursor > i128::from(at) || limit.is_some_and(|last| last < at) {
                    return Err(Failure::ConsoleWindow);
                }
                if end > at {
                    let skip = (i128::from(at) - cursor) as usize;
                    let len = (end - at) as usize;
                    for (lane, input) in self.output.scene_inputs.iter().zip(&self.input.packets) {
                        let samples = input
                            .frames()
                            .get(skip..skip + len)
                            .ok_or(Failure::ConsoleWindow)?;
                        if !lane.write(self.confirmed, samples) {
                            return Err(Failure::ConsoleWindow);
                        }
                    }
                    self.confirmed += len as u64;
                }
                if Some(end) == limit {
                    self.state = State::Draining;
                    self.input.stop_on_control();
                }
            } else {
                for lane in &self.output.scene_inputs {
                    lane.input_ready();
                }
            }
        }
        self.sequence += 1;
        self.next = Some(next);
        Ok(true)
    }
    fn abort(&mut self) {
        self.output.abort_scene();
        self.input.stop_on_control();
        self.state = State::Failed;
    }
    #[cfg(test)]
    pub(super) fn finish_input(&self) {
        crate::input_capture::finish_worker(
            crate::input_capture::Custody::default(),
            None,
            &self.input.worker.shared,
        );
    }
}
impl Drop for SceneInput {
    fn drop(&mut self) {
        if matches!(self.state, State::Recording | State::Draining) {
            self.abort();
        }
    }
}
