//! Track, Return, and Main effect-stage processing and `OriginClock` implementation for `SignalRuntime`.

use super::*;

/// One frame's track input samples, block offset, and metering flag for
/// compensated per-frame track processing.
#[derive(Clone, Copy)]
pub(crate) struct TrackFrameInput {
    pub(crate) audio: Frame,
    pub(crate) generator: Frame,
    pub(crate) offset: usize,
    pub(crate) metered: bool,
}

/// Shared compensated block window and sidechain scratch passed across effect
/// stages within one block render.
pub(crate) struct BlockStageWindow<'a> {
    pub(crate) offset: usize,
    pub(crate) stamps: crate::compensation::IncomingStamps<'a>,
    pub(crate) stamp_summary: Option<crate::compensation::IncomingStampSummary>,
    pub(crate) key_taps: &'a [[Frame; 256]],
    pub(crate) key_buf: &'a mut [Frame; 256],
}

impl SignalRuntime {
    pub(crate) fn process_main(
        &mut self,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frames: &mut [Frame],
        offset: usize,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
    ) -> Result<(), Invalid> {
        self.process_main_with_foreign(
            chain,
            frames,
            offset,
            crate::native_parameter_input::StageIo {
                input: None,
                external: None,
                foreign: &mut hex_lattice::foreign::RefuseForeign,
                key: None,
                observer,
            },
        )
    }

    pub(crate) fn process_main_with_foreign(
        &mut self,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frames: &mut [Frame],
        offset: usize,
        mut io: crate::native_parameter_input::StageIo<'_, '_, '_>,
    ) -> Result<(), Invalid> {
        if frames.len() != 1 || chain.len() != self.graph.main_devices.len() {
            return Err(Invalid("main content-origin plan does not match runtime"));
        }
        for index in 0..self.graph.main_devices.len() {
            let node = self.graph.main_devices[index];
            self.process_effect_stage(node, index, chain, &mut frames[0], offset, io.reborrow())?;
        }
        Ok(())
    }

    pub(crate) fn process_track(
        &mut self,
        index: usize,
        track: &Track,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frame_input: TrackFrameInput,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
    ) -> Result<Frame, Invalid> {
        self.process_track_with_foreign(
            index,
            track,
            chain,
            frame_input,
            crate::native_parameter_input::StageIo {
                input: None,
                external: None,
                foreign: &mut hex_lattice::foreign::RefuseForeign,
                key: None,
                observer,
            },
        )
    }

    pub(crate) fn process_track_with_foreign(
        &mut self,
        index: usize,
        track: &Track,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frame_input: TrackFrameInput,
        mut io: crate::native_parameter_input::StageIo<'_, '_, '_>,
    ) -> Result<Frame, Invalid> {
        let TrackFrameInput {
            mut audio,
            mut generator,
            offset,
            metered,
        } = frame_input;
        let printed = if self.graph.tracks[index].printed_merge.is_some() {
            std::mem::replace(&mut audio, [0.0; 2])
        } else {
            [0.0; 2]
        };
        audio = self.edge(self.graph.tracks[index].source_input, audio)?;
        audio[0] += self.inputs[index][0];
        audio[1] += self.inputs[index][1];
        let slot = track.instrument_position();
        self.effects_with_foreign(
            Owner::Track(index),
            0..slot,
            chain,
            &mut audio,
            offset,
            io.reborrow(),
        )?;
        track.apply_instrument_input_gain(std::slice::from_mut(&mut audio));
        if metered {
            track.instrument_meter.observe_input(&[audio]);
        }
        audio = self.edge(self.graph.tracks[index].audio_merge, audio)?;
        if let Some(node) = self.graph.tracks[index].generator
            && self
                .delays
                .stamp_at_delay(self.graph.plan.nodes()[node].output_arrival_frames)
                .is_none()
        {
            generator = [0.0; 2];
        }
        if let Some(edge) = self.graph.tracks[index].generator_merge {
            generator = self.edge(edge, generator)?;
        }
        let mut mixed = [audio[0] + generator[0], audio[1] + generator[1]];
        track.apply_instrument_output_gain(std::slice::from_mut(&mut mixed));
        if metered {
            track.instrument_meter.observe_output(&[mixed]);
        }
        self.effects_with_foreign(
            Owner::Track(index),
            slot..self.graph.tracks[index].devices.len(),
            chain,
            &mut mixed,
            offset,
            io,
        )?;
        if let Some((processed_edge, printed_edge)) = self.graph.tracks[index].printed_merge {
            let processed = self.edge(processed_edge, mixed)?;
            let printed = self.edge(printed_edge, printed)?;
            mixed = [processed[0] + printed[0], processed[1] + printed[1]];
        }
        Ok(mixed)
    }

    pub(crate) fn process_return(
        &mut self,
        index: usize,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frame: &mut Frame,
        offset: usize,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
    ) -> Result<(), Invalid> {
        self.effects_with_foreign(
            Owner::Return(index),
            0..self.graph.returns[index].devices.len(),
            chain,
            frame,
            offset,
            crate::native_parameter_input::StageIo {
                input: None,
                external: None,
                foreign: &mut hex_lattice::foreign::RefuseForeign,
                key: None,
                observer,
            },
        )
    }

    pub(crate) fn effects_with_foreign(
        &mut self,
        owner: Owner,
        stages: std::ops::Range<usize>,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frame: &mut Frame,
        offset: usize,
        mut io: crate::native_parameter_input::StageIo<'_, '_, '_>,
    ) -> Result<(), Invalid> {
        for index in stages {
            let node = match owner {
                Owner::Track(track) => self.graph.tracks[track].devices[index],
                Owner::Return(bus) => self.graph.returns[bus].devices[index],
            };
            self.process_effect_stage(node, index, chain, frame, offset, io.reborrow())?;
        }
        Ok(())
    }

    pub(in super::super) fn process_effect_stage(
        &mut self,
        node: usize,
        index: usize,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frame: &mut Frame,
        offset: usize,
        mut io: crate::native_parameter_input::StageIo<'_, '_, '_>,
    ) -> Result<(), Invalid> {
        let mut primary = [[0.; 2]];
        let mut bindings = None;
        let key = super::keys::ControlRuntime {
            graph: &self.graph,
            delay_graph: &self.delay_graph,
            delays: &mut self.delays,
            key_taps: &self.key_taps,
            extra_keys: &mut self.extra_keys,
        }
        .align_keys(
            node,
            std::slice::from_mut(frame),
            &mut primary,
            None,
            &mut bindings,
        )?;
        let planned = &self.graph.plan.nodes()[node];
        let input_stamp = self.delays.stamp_at_delay(planned.input_arrival_frames);
        let clock = OriginClock(input_stamp.as_ref());
        let output_stamp = if planned.input_arrival_frames == planned.output_arrival_frames {
            input_stamp
        } else {
            self.delays.stamp_at_delay(planned.output_arrival_frames)
        };
        let output_clock = OriginClock(output_stamp.as_ref());
        crate::native_parameter_input::process_range_with_key(
            chain,
            index..index + 1,
            std::slice::from_mut(frame),
            crate::native_parameter_input::StageTiming {
                offset,
                clock: Some(&clock),
                output_clock: Some(&output_clock),
                input_arrival: planned.input_arrival_frames,
                output_arrival: planned.output_arrival_frames,
            },
            io.with_key(key),
        )?;
        if output_stamp.is_none() {
            *frame = [0.0; 2];
        }
        Ok(())
    }

    pub(crate) fn process_effect_stage_block(
        &mut self,
        node: usize,
        index: usize,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frames: &mut [Frame],
        window: &mut BlockStageWindow<'_>,
        mut io: crate::native_parameter_input::StageIo<'_, '_, '_>,
    ) -> Result<(), Invalid> {
        let count = frames.len();
        let mut bindings = None;
        let key = super::keys::ControlRuntime {
            graph: &self.graph,
            delay_graph: &self.delay_graph,
            delays: &mut self.delays,
            key_taps: &self.key_taps,
            extra_keys: &mut self.extra_keys,
        }
        .align_keys(
            node,
            frames,
            &mut window.key_buf[..count],
            Some(window.key_taps),
            &mut bindings,
        )?;
        let planned = &self.graph.plan.nodes()[node];
        let input_arrival = planned.input_arrival_frames;
        let output_arrival = planned.output_arrival_frames;
        let input_clock = crate::compensation::OriginWindow::from_incoming(
            &self.delays,
            window.stamps,
            input_arrival,
            window.stamp_summary,
        );
        let output_clock = crate::compensation::OriginWindow::from_incoming(
            &self.delays,
            window.stamps,
            output_arrival,
            window.stamp_summary,
        );
        let uniform_streak = match window.stamp_summary {
            Some(summary) if summary.transport_is_running => self.delays.running_stamp_streak(),
            Some(_) => self.delays.stopped_stamp_streak(),
            None => 0,
        };
        if input_arrival <= uniform_streak && output_arrival <= uniform_streak {
            return crate::native_parameter_input::process_range_with_key(
                chain,
                index..index + 1,
                frames,
                crate::native_parameter_input::StageTiming {
                    offset: window.offset,
                    clock: Some(&input_clock),
                    output_clock: Some(&output_clock),
                    input_arrival,
                    output_arrival,
                },
                io.with_key(key),
            );
        }
        // Pre-roll or Play/Pause transition: partition `[0..count]` into
        // maximal contiguous runs with constant input/output running state and
        // authored clock epoch so every stage sees the exact same clock state
        // as per-frame processing and silences output frames whose content
        // origin has not yet arrived.
        let mut sub_start = 0usize;
        while sub_start < count {
            let output_missing = output_clock.transport_is_running_at(sub_start).is_none();
            let sub_end = crate::compensation::OriginWindow::next_clock_subrun_end(
                &input_clock,
                &output_clock,
                sub_start,
                count,
            );
            let sub_in = input_clock.subwindow(sub_start);
            let sub_out = output_clock.subwindow(sub_start);
            crate::native_parameter_input::process_range_with_key(
                chain,
                index..index + 1,
                &mut frames[sub_start..sub_end],
                crate::native_parameter_input::StageTiming {
                    offset: window.offset + sub_start,
                    clock: Some(&sub_in),
                    output_clock: Some(&sub_out),
                    input_arrival,
                    output_arrival,
                },
                io.reborrow().with_key(
                    key.as_ref()
                        .map(|k| k.window(sub_start..sub_end))
                        .transpose()?,
                ),
            )?;
            if output_missing {
                frames[sub_start..sub_end].fill([0.0; 2]);
            }
            sub_start = sub_end;
        }
        Ok(())
    }

    pub(crate) fn process_main_block(
        &mut self,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frames: &mut [Frame],
        window: &mut BlockStageWindow<'_>,
        mut io: crate::native_parameter_input::StageIo<'_, '_, '_>,
    ) -> Result<(), Invalid> {
        if chain.len() != self.graph.main_devices.len() {
            return Err(Invalid("main content-origin plan does not match runtime"));
        }
        for index in 0..self.graph.main_devices.len() {
            let node = self.graph.main_devices[index];
            self.process_effect_stage_block(node, index, chain, frames, window, io.reborrow())?;
        }
        Ok(())
    }
}

/// A frame-local clock borrowed from the current compensation transaction.
pub(crate) struct OriginClock<'a>(pub(crate) Option<&'a TransportStamp>);
impl hex_lattice::NativeInstrumentClock for OriginClock<'_> {
    fn arrangement_meter_at_offset(&self, offset: usize) -> Option<(u8, u8)> {
        if offset != 0 {
            return None;
        }
        let meter = self.0?.meter?;
        Some((meter.numerator(), meter.denominator()))
    }
    fn arrangement_cycle_at_offset(&self, offset: usize) -> Option<(u64, u64)> {
        if offset != 0 {
            return None;
        }
        self.0?.cycle_beats_raw
    }
    fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
        if offset != 0 {
            return None;
        }
        self.0.and_then(|stamp| stamp.tempo_micro_bpm)
    }
    fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
        if offset != 0 {
            return None;
        }
        self.0.and_then(|stamp| stamp.arrangement_beat_raw)
    }
    fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
        if offset != 0 {
            return None;
        }
        self.0
            .filter(|stamp| stamp.transport_is_running)
            .map(|stamp| stamp.performance_frame)
    }
    fn transport_is_running(&self) -> Option<bool> {
        self.0.map(|stamp| stamp.transport_is_running)
    }
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        if offset != 0 {
            return None;
        }
        self.0.map(|stamp| stamp.performance_beat_raw)
    }
    fn arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        if offset != 0 {
            return None;
        }
        self.0.map(|stamp| stamp.arrangement_frame)
    }
    fn authored_clock_epoch_at_offset(&self, offset: usize) -> Option<std::num::NonZeroU64> {
        if offset != 0 {
            return None;
        }
        self.0?.authored_clock_epoch
    }
    fn authored_arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        self.performance_frame_at_offset(offset)?;
        self.arrangement_frame_at_offset(offset)
    }
    fn loop_pass_at_offset(&self, offset: usize) -> Option<u64> {
        if offset != 0 {
            return None;
        }
        self.0.map(|stamp| stamp.loop_pass)
    }
}
