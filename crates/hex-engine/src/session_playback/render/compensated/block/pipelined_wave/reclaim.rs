//! Reclaim and post-processing helpers for pipelined compensated waves.
use super::*;

pub(super) struct ObservedPipelinedTrackCall<'a, 'p, P: MediaPages + ?Sized> {
    pub(super) index: usize,
    pub(super) device_count: usize,
    pub(super) track_ctx: &'a RouteBlockContext<'a>,
    pub(super) scratch: &'a mut RouteBlockScratch,
    pub(super) pages: Option<&'p mut P>,
    pub(super) inputs: RenderBlockInputs<'a>,
}

impl SessionPlayback {
    pub(super) fn finish_pipelined_return_into_main(
        &mut self,
        index: usize,
        r_offset: usize,
        buf: &mut [Frame],
        main_accum: &mut [Frame],
        capture: &mut Option<&mut dyn CaptureSink>,
    ) -> Result<(), SessionPlaybackError> {
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let bus = &self.revision.arrangement().return_buses()[index];
        apply_return_bus_mix(buf, bus, &mut self.scratch.return_fade, None);
        let main_edge = compensation.graph.returns[index].main;
        compensation
            .edge_block(main_edge, buf)
            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        if let Some(capture) = capture.as_mut() {
            capture.add(OutputCaptureId::Return(bus.id), r_offset, buf)?;
        }
        add_main_track(main_accum, buf);
        Ok(())
    }

    pub(super) fn render_observed_pipelined_track<
        const BLOCK_FRAMES: usize,
        P: MediaPages + ?Sized,
    >(
        &mut self,
        call: ObservedPipelinedTrackCall<'_, '_, P>,
        return_written_mask: &mut u64,
        main_accum: &mut [Frame],
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
        capture: &mut Option<&mut dyn CaptureSink>,
    ) -> Result<(), SessionPlaybackError> {
        let ObservedPipelinedTrackCall {
            index,
            device_count,
            track_ctx,
            scratch,
            pages,
            inputs,
        } = call;
        let audio = &mut scratch.audio[..BLOCK_FRAMES];
        let generator = &mut scratch.generator[..BLOCK_FRAMES];
        self.prepare_parallel_track_audio(index, track_ctx, audio, generator, pages, inputs)?;
        let mut stage_window = crate::signal_graph::BlockStageWindow {
            offset: track_ctx.frame_offset,
            stamps: track_ctx.stamps,
            stamp_summary: track_ctx.stamp_summary,
            key_taps: &self.scratch.resident_sources,
            key_buf: &mut scratch.key,
        };
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        for stage in 0..device_count {
            let node = compensation.graph.tracks[index].devices[stage];
            compensation
                .process_effect_stage_block(
                    node,
                    stage,
                    &mut self.device_chains[index],
                    audio,
                    &mut stage_window,
                    crate::native_parameter_input::StageIo {
                        input: None,
                        external: None,
                        foreign: &mut hex_lattice::foreign::RefuseForeign,
                        key: None,
                        observer,
                    },
                )
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        }
        self.finish_pipelined_track_into_main::<BLOCK_FRAMES>(
            index,
            audio,
            track_ctx,
            PipelinedTrackMix {
                send_buf: &mut scratch.send[..BLOCK_FRAMES],
                ret_accum: None,
                return_written_mask,
                main_accum,
            },
            capture,
        )
    }

    pub(super) fn finish_pipelined_track_into_main<const BLOCK_FRAMES: usize>(
        &mut self,
        index: usize,
        audio: &mut [Frame],
        track_ctx: &RouteBlockContext<'_>,
        mix: PipelinedTrackMix<'_>,
        capture: &mut Option<&mut dyn CaptureSink>,
    ) -> Result<(), SessionPlaybackError> {
        let PipelinedTrackMix {
            send_buf,
            ret_accum,
            return_written_mask,
            main_accum,
        } = mix;
        self.finish_pipelined_main_track_audio::<BLOCK_FRAMES>(
            index,
            audio,
            track_ctx,
            send_buf,
            ret_accum,
            return_written_mask,
        )?;
        let track_id = self.scratch.routes[index].id;
        let capture_selected = capture
            .as_deref()
            .is_some_and(|sink| sink.selects(OutputCaptureId::Track(track_id)));
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let crate::signal_graph::TrackOutput::Main { edge } =
            compensation.graph.tracks[index].output
        else {
            return Err(SessionPlaybackError::DeviceRuntime);
        };
        if !capture_selected {
            compensation
                .edge_add_block(edge, audio, main_accum)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        } else {
            compensation
                .edge_block(edge, audio)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            if let Some(capture) = capture.as_mut() {
                capture.add(
                    OutputCaptureId::Track(track_id),
                    track_ctx.frame_offset,
                    audio,
                )?;
            }
            add_main_track(main_accum, audio);
        }
        Ok(())
    }
}
