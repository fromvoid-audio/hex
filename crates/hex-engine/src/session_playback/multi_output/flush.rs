//! SessionPlayback control installation, metering queries, and multi-output bus flushing.

use super::*;

#[inline]
fn apply_static_return_mix(buf: &mut [Frame], bus: &crate::ReturnBus) {
    if let Some(matrix) = bus.matrix {
        for frame in buf.iter_mut() {
            *frame = matrix.apply(*frame);
        }
    }
    if bus.muted {
        buf.fill([0.0; 2]);
    } else {
        for frame in buf.iter_mut() {
            frame[0] *= bus.gain;
            frame[1] *= bus.gain;
        }
    }
}

#[inline]
fn add_frames(dst: &mut [Frame], src: &[Frame]) {
    for (out, &sample) in dst.iter_mut().zip(src.iter()) {
        out[0] += sample[0];
        out[1] += sample[1];
    }
}

impl SessionPlayback {
    /// Prepare and install a validated [`MultiOutputRouteTable`] on control
    /// before live or offline callback rendering. Passing an empty table clears
    /// any active multi-output router.
    ///
    /// Per-instrument PDC alignment delays are derived automatically from the
    /// prepared signal graph's Main arrival minus the instrument generator's
    /// latency so all routed buses land phase-aligned with Bus 0 and parallel
    /// tracks. Rejects while transport is playing.
    pub fn install_multi_output_routes_on_control(
        &mut self,
        table: &MultiOutputRouteTable,
    ) -> Result<(), SessionPlaybackError> {
        if self.clocks.playing {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let tracks = self.revision.arrangement().tracks();
        let return_buses = self.revision.arrangement().return_buses();
        let signal_graph = self
            .compensation
            .as_ref()
            .map(|runtime| runtime.graph.as_ref());
        self.aux_routers.multi_output_router =
            MultiOutputState::prepare(table, tracks, return_buses, signal_graph)?;
        Ok(())
    }

    /// Project canonical `hex_project::Project::device_output_routes()` against
    /// each hosted instrument's active bus inventory and install it on control.
    pub fn install_project_multi_output_routes_on_control(
        &mut self,
        project: &hex_project::Project,
        active_inventory: &[(u64, &[u16])],
    ) -> Result<(), SessionPlaybackError> {
        let table = MultiOutputRouteTable::from_project(project, active_inventory)
            .map_err(SessionPlaybackError::MultiOutputRouting)?;
        self.install_multi_output_routes_on_control(&table)
    }

    /// Latest committed peak stereo meter for `(device_id, bus_index)`.
    pub fn multi_output_bus_meter(
        &self,
        device_id: u64,
        bus_index: u16,
    ) -> Option<MultiOutputBusMeter> {
        self.aux_routers
            .multi_output_router
            .as_deref()?
            .meter(device_id, bus_index)
    }

    /// Control-computed PDC alignment delay (in frames) applied to routed
    /// auxiliary buses of `device_id`.
    pub fn multi_output_pdc_frames(&self, device_id: u64) -> Option<usize> {
        self.aux_routers
            .multi_output_router
            .as_deref()?
            .pdc_frames(device_id)
    }

    /// Route all staged multi-output instrument buses for the current chunk of
    /// `count` frames into `output` (Main input before `main_chain`) and
    /// `capture` (`OutputCapture` / `MeterCapture` / `ProjectOutputTap`) with
    /// zero callback heap allocations.
    pub(in super::super) fn flush_multi_output_routes(
        &mut self,
        count: usize,
        frame_offset: usize,
        output: &mut [Frame],
        capture: &mut Option<&mut dyn CaptureSink>,
        check_preroll_stamps: bool,
    ) -> Result<(), SessionPlaybackError> {
        let Some(mut state) = self.aux_routers.multi_output_router.take() else {
            return Ok(());
        };
        let result = self.flush_multi_output_routes_inner(
            &mut state,
            count,
            frame_offset,
            output,
            capture,
            check_preroll_stamps,
        );
        self.aux_routers.multi_output_router = Some(state);
        result
    }

    fn flush_multi_output_routes_inner(
        &self,
        state: &mut MultiOutputState,
        count: usize,
        frame_offset: usize,
        output: &mut [Frame],
        capture: &mut Option<&mut dyn CaptureSink>,
        check_preroll_stamps: bool,
    ) -> Result<(), SessionPlaybackError> {
        if count == 0 || count > MAX_BLOCK_FRAMES || output.len() < count {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        let tracks = self.revision.arrangement().tracks();
        let return_buses = self.revision.arrangement().return_buses();
        let compensation = self.compensation.as_ref();

        let MultiOutputState {
            slots,
            dest_buf,
            send_buf,
            ..
        } = state;

        let mut delivery_error: Option<SessionPlaybackError> = None;

        for slot in slots.iter_mut() {
            let required = slot.router.required_bus_buffers();
            let preroll_muted = check_preroll_stamps
                && compensation.is_some_and(|comp| {
                    comp.delays
                        .stamp_at_delay(slot.generator_arrival_frames)
                        .is_none()
                });
            if preroll_muted {
                for buf in &mut slot.bus_scratch[..required] {
                    buf[..count].fill([0.0; 2]);
                }
            } else if slot.staged_frames < count {
                for buf in &mut slot.bus_scratch[..required] {
                    buf[slot.staged_frames..count].fill([0.0; 2]);
                }
            }

            let mut slices: [&mut [Frame]; MAX_MULTI_OUTPUT_BUSES] = Default::default();
            for (dst_slice, buf) in slices.iter_mut().zip(slot.bus_scratch.iter_mut()) {
                *dst_slice = &mut buf[..count];
            }

            let carried_bus0 = slot.bus0_carried_by_source_track;
            let resolved = &slot.resolved_destinations;
            let route_res = slot.router.route_block_indexed(
                &mut slices[..required],
                count,
                |bus_index, _destination, pcm| {
                    if delivery_error.is_some() {
                        return;
                    }
                    if bus_index == 0 && carried_bus0 {
                        return;
                    }
                    let Some(target) = resolved.get(usize::from(bus_index)).copied().flatten()
                    else {
                        return;
                    };
                    match target {
                        ResolvedDestination::Main => {
                            add_frames(&mut output[..count], pcm);
                        }
                        ResolvedDestination::Return {
                            return_index,
                            return_id,
                        } => {
                            let Some(bus) = return_buses.get(return_index) else {
                                return;
                            };
                            let buf = &mut dest_buf[..count];
                            buf.copy_from_slice(pcm);
                            apply_static_return_mix(buf, bus);
                            if let Some(sink) = capture.as_mut()
                                && let Err(err) =
                                    sink.add(OutputCaptureId::Return(return_id), frame_offset, buf)
                            {
                                delivery_error = Some(err);
                                return;
                            }
                            add_frames(&mut output[..count], buf);
                        }
                        ResolvedDestination::Track {
                            track_index,
                            track_id,
                        } => {
                            let Some(track) = tracks.get(track_index) else {
                                return;
                            };
                            let Some(fader) = self.scratch.track_faders.get(track_index) else {
                                return;
                            };
                            let buf = &mut dest_buf[..count];
                            buf.copy_from_slice(pcm);
                            track
                                .mix()
                                .with_channel_gain(fader.current())
                                .apply_block(buf);
                            if let Some(sink) = capture.as_mut()
                                && let Err(err) =
                                    sink.add(OutputCaptureId::Track(track_id), frame_offset, buf)
                            {
                                delivery_error = Some(err);
                                return;
                            }
                            if let Some(comp) = compensation
                                && let Some(plan_track) = comp.graph.tracks.get(track_index)
                            {
                                for send in &plan_track.sends {
                                    let Some(bus) = return_buses.get(send.target) else {
                                        continue;
                                    };
                                    let sbuf = &mut send_buf[..count];
                                    for (dst, &src) in sbuf.iter_mut().zip(buf.iter()) {
                                        *dst = [src[0] * send.gain, src[1] * send.gain];
                                    }
                                    apply_static_return_mix(sbuf, bus);
                                    if let Some(sink) = capture.as_mut()
                                        && let Err(err) = sink.add(
                                            OutputCaptureId::Return(bus.id),
                                            frame_offset,
                                            sbuf,
                                        )
                                    {
                                        delivery_error = Some(err);
                                        return;
                                    }
                                    add_frames(&mut output[..count], sbuf);
                                }
                                let mut current_idx = track_index;
                                for _ in 0..=MAX_TRACKS {
                                    let Some(cur_plan) = comp.graph.tracks.get(current_idx) else {
                                        break;
                                    };
                                    match cur_plan.output {
                                        TrackOutput::Main { .. } => {
                                            add_frames(&mut output[..count], buf);
                                            break;
                                        }
                                        TrackOutput::SendsOnly => break,
                                        TrackOutput::Return { target, .. } => {
                                            if let Some(bus) = return_buses.get(target) {
                                                apply_static_return_mix(buf, bus);
                                                if let Some(sink) = capture.as_mut()
                                                    && let Err(err) = sink.add(
                                                        OutputCaptureId::Return(bus.id),
                                                        frame_offset,
                                                        buf,
                                                    )
                                                {
                                                    delivery_error = Some(err);
                                                }
                                                add_frames(&mut output[..count], buf);
                                            }
                                            break;
                                        }
                                        TrackOutput::Group { target, .. }
                                        | TrackOutput::Track { target, .. } => {
                                            let Some(parent_track) = tracks.get(target) else {
                                                break;
                                            };
                                            let Some(parent_fader) =
                                                self.scratch.track_faders.get(target)
                                            else {
                                                break;
                                            };
                                            parent_track
                                                .mix()
                                                .with_channel_gain(parent_fader.current())
                                                .apply_block(buf);
                                            if let Some(parent_id) =
                                                parent_track.canonical_track_id()
                                                && let Some(sink) = capture.as_mut()
                                                && let Err(err) = sink.add(
                                                    OutputCaptureId::Track(parent_id),
                                                    frame_offset,
                                                    buf,
                                                )
                                            {
                                                delivery_error = Some(err);
                                                return;
                                            }
                                            current_idx = target;
                                        }
                                    }
                                }
                            } else {
                                add_frames(&mut output[..count], buf);
                            }
                        }
                    }
                },
            );
            slot.staged_frames = 0;
            if let Err(err) = route_res {
                return Err(SessionPlaybackError::MultiOutputRouting(err));
            }
            if let Some(err) = delivery_error {
                return Err(err);
            }
        }
        Ok(())
    }
}
