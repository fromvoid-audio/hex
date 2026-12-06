//! Real-time effect, instrument, and stereo frame exchange processing for [`HardwareLoopbackCallback`].

use super::*;

impl HardwareLoopbackCallback {
    /// Process one External Audio Effect block:
    /// - When active, pushes `in * send_gain` to `to_hardware`, pops a current-generation
    ///   return block from `from_hardware` (fencing stale blocks to `retire_to_control`),
    ///   scales return by `return_gain`, and mixes `dry * (1 - dry_wet) + wet * dry_wet`.
    /// - Across connect, disconnect, stop, underrun, rate-mismatch, and feedback-guard
    ///   transitions, applies a bounded linear de-click fade (`DECLICK_FRAMES = 32`).
    pub fn process_effect_block(
        &mut self,
        in_left: &[f32],
        in_right: &[f32],
        out_left: &mut [f32],
        out_right: &mut [f32],
    ) -> HardwareBlockOutcome {
        let _rt_guard = hex_lattice_contract::enter_realtime_callback();
        let frames = in_left
            .len()
            .min(in_right.len())
            .min(out_left.len())
            .min(out_right.len())
            .min(self.max_block_frames);

        self.reclaim_recycled_return_blocks();
        let priority_stop_handled = self.sync_control_state();

        let mut sent_to_hardware = false;
        if self.status == HardwareRouteStatus::Active && frames > 0 {
            if let Ok(mut send_block) = self.free_send.pop() {
                send_block.generation = self.generation;
                send_block.sequence = self.next_sequence;
                self.next_sequence = self.next_sequence.wrapping_add(1);
                send_block.sample_rate = self.sample_rate;
                send_block.frame_count = frames;
                send_block.midi.clear();
                for i in 0..frames {
                    let sl = sanitize_finite(in_left[i]) * self.send_gain;
                    let sr = sanitize_finite(in_right[i]) * self.send_gain;
                    send_block.left[i] = sanitize_finite(sl);
                    send_block.right[i] = sanitize_finite(sr);
                }
                match self.to_hardware.push(send_block) {
                    Ok(()) => {
                        sent_to_hardware = true;
                        self.shared.blocks_sent.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(PushError::Full(block)) => {
                        let _ = self.retire_to_control.push(block);
                        self.shared.send_overruns.fetch_add(1, Ordering::Relaxed);
                    }
                }
            } else {
                self.shared.send_overruns.fetch_add(1, Ordering::Relaxed);
            }
        }

        let (fresh_return, stale_discarded_in_block) = self.pop_fresh_return_block();
        let wet_mix = self.dry_wet;
        let dry_mix = 1.0 - wet_mix;
        let mut received_from_hardware = false;
        let mut declick_active = false;

        if self.status == HardwareRouteStatus::Active {
            if let Some(return_block) = fresh_return {
                received_from_hardware = true;
                self.shared.blocks_received.fetch_add(1, Ordering::Relaxed);
                if !self.wet_signal_engaged {
                    self.start_fade_in();
                    self.wet_signal_engaged = true;
                }
                let ret_frames = return_block.frame_count.min(frames);
                for i in 0..frames {
                    let dry_l = sanitize_finite(in_left[i]);
                    let dry_r = sanitize_finite(in_right[i]);
                    let raw_wet = if i < ret_frames {
                        [
                            sanitize_finite(
                                self.sanitize_return(return_block.left[i]) * self.return_gain,
                            ),
                            sanitize_finite(
                                self.sanitize_return(return_block.right[i]) * self.return_gain,
                            ),
                        ]
                    } else {
                        [0.0, 0.0]
                    };
                    if self.fade_in_step < DECLICK_FRAMES {
                        declick_active = true;
                    }
                    let wet = self.apply_fade_in(raw_wet);
                    out_left[i] = sanitize_finite(dry_l * dry_mix + wet[0] * wet_mix);
                    out_right[i] = sanitize_finite(dry_r * dry_mix + wet[1] * wet_mix);
                }
                if let Err(PushError::Full(block)) = self.free_return.push(return_block) {
                    let _ = self.retire_to_control.push(block);
                }
            } else {
                self.shared.return_underruns.fetch_add(1, Ordering::Relaxed);
                if self.wet_signal_engaged {
                    self.wet_signal_engaged = false;
                    self.start_fade_out();
                }
                for i in 0..frames {
                    let dry_l = sanitize_finite(in_left[i]);
                    let dry_r = sanitize_finite(in_right[i]);
                    if self.declick_remaining > 0 {
                        declick_active = true;
                    }
                    let wet = self.next_fade_out_wet_frame();
                    out_left[i] = sanitize_finite(dry_l * dry_mix + wet[0] * wet_mix);
                    out_right[i] = sanitize_finite(dry_r * dry_mix + wet[1] * wet_mix);
                }
            }
        } else {
            if self.wet_signal_engaged {
                self.wet_signal_engaged = false;
                self.start_fade_out();
            }
            for i in 0..frames {
                let dry_l = sanitize_finite(in_left[i]);
                let dry_r = sanitize_finite(in_right[i]);
                if self.declick_remaining > 0 {
                    declick_active = true;
                }
                let wet = self.next_fade_out_wet_frame();
                out_left[i] = sanitize_finite(dry_l * dry_mix + wet[0] * wet_mix);
                out_right[i] = sanitize_finite(dry_r * dry_mix + wet[1] * wet_mix);
            }
        }

        HardwareBlockOutcome {
            generation: self.generation,
            status: self.status,
            frame_count: frames,
            sent_to_hardware,
            received_from_hardware,
            declick_active,
            stale_discarded_in_block,
            priority_stop_handled,
            note_offs_emitted: 0,
            remaining_pending_note_offs: self.pending_note_off_count(),
        }
    }

    fn validate_midi_message(&self, msg: HardwareMidiMessage) -> bool {
        let valid = match msg {
            HardwareMidiMessage::NoteOn {
                channel,
                pitch,
                velocity,
                ..
            }
            | HardwareMidiMessage::NoteOff {
                channel,
                pitch,
                velocity,
                ..
            } => (1..=16).contains(&channel) && pitch <= 127 && velocity <= 127,
            HardwareMidiMessage::ControlChange {
                channel,
                controller,
                value,
                ..
            } => (1..=16).contains(&channel) && controller <= 127 && value <= 127,
            HardwareMidiMessage::ProgramChange {
                channel, program, ..
            } => (1..=16).contains(&channel) && program <= 127,
        };
        if !valid {
            self.shared
                .malformed_midi_ignored
                .fetch_add(1, Ordering::Relaxed);
        }
        valid
    }

    fn apply_delivered_midi_tracking(&mut self, msg: HardwareMidiMessage) {
        match msg {
            HardwareMidiMessage::NoteOn {
                channel,
                pitch,
                velocity,
                ..
            } => {
                let ch = (channel - 1) as usize;
                let bit = 1u128 << pitch;
                if velocity == 0 {
                    self.active_notes[ch] &= !bit;
                } else {
                    self.active_notes[ch] |= bit;
                    self.pending_note_offs[ch] &= !bit;
                }
            }
            HardwareMidiMessage::NoteOff { channel, pitch, .. } => {
                let ch = (channel - 1) as usize;
                self.active_notes[ch] &= !(1u128 << pitch);
            }
            HardwareMidiMessage::ControlChange { .. }
            | HardwareMidiMessage::ProgramChange { .. } => {}
        }
    }

    fn apply_dropped_midi_tracking(&mut self, msg: HardwareMidiMessage) {
        let off = match msg {
            HardwareMidiMessage::NoteOff { channel, pitch, .. } => Some((channel, pitch)),
            HardwareMidiMessage::NoteOn {
                channel,
                pitch,
                velocity: 0,
                ..
            } => Some((channel, pitch)),
            _ => None,
        };
        if let Some((channel, pitch)) = off {
            let ch = (channel - 1) as usize;
            let bit = 1u128 << pitch;
            if (self.active_notes[ch] & bit) != 0 {
                self.active_notes[ch] &= !bit;
                self.pending_note_offs[ch] |= bit;
            }
        }
    }

    /// Process one External Instrument block:
    /// - Tracks every sounding note in `[u128; 16]` (16 channels × 128 notes).
    /// - On `Stop` or disconnect (even when `to_hardware` is full), latches every active
    ///   note into `pending_note_offs` and drains deterministic terminal Note-Offs into
    ///   `out_midi_cleanup`.
    /// - Renders scaled hardware audio return (`return_gain`) or de-clicked silence when
    ///   unavailable/underrun.
    pub fn process_instrument_block(
        &mut self,
        in_midi: &[HardwareMidiMessage],
        out_left: &mut [f32],
        out_right: &mut [f32],
        out_midi_cleanup: &mut [HardwareMidiMessage],
    ) -> HardwareBlockOutcome {
        let _rt_guard = hex_lattice_contract::enter_realtime_callback();
        let frames = out_left
            .len()
            .min(out_right.len())
            .min(self.max_block_frames);

        self.reclaim_recycled_return_blocks();
        let priority_stop_handled = self.sync_control_state();

        let mut sent_to_hardware = false;
        if self.status == HardwareRouteStatus::Active {
            let mut maybe_send_block = self.free_send.pop().ok();
            if let Some(send_block) = maybe_send_block.as_mut() {
                send_block.generation = self.generation;
                send_block.sequence = self.next_sequence;
                self.next_sequence = self.next_sequence.wrapping_add(1);
                send_block.sample_rate = self.sample_rate;
                send_block.frame_count = frames;
                send_block.midi.clear();
                send_block.left[..frames].fill(0.0);
                send_block.right[..frames].fill(0.0);
            }

            let prev_active_notes = self.active_notes;
            let prev_pending_note_offs = self.pending_note_offs;
            for &msg in in_midi {
                if !self.validate_midi_message(msg) {
                    continue;
                }
                let pushed = maybe_send_block
                    .as_mut()
                    .is_some_and(|send_block| send_block.midi.push(msg));
                if pushed {
                    self.apply_delivered_midi_tracking(msg);
                } else {
                    self.apply_dropped_midi_tracking(msg);
                }
            }

            if let Some(send_block) = maybe_send_block {
                match self.to_hardware.push(send_block) {
                    Ok(()) => {
                        sent_to_hardware = true;
                        self.shared.blocks_sent.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(PushError::Full(block)) => {
                        // Roll back tracking for messages in this undelivered block
                        // and latch NoteOffs for previously sounding notes into
                        // pending_note_offs so hardware never gets stuck notes.
                        self.active_notes = prev_active_notes;
                        self.pending_note_offs = prev_pending_note_offs;
                        for &msg in in_midi {
                            if matches!(
                                msg,
                                HardwareMidiMessage::NoteOff { channel, pitch, velocity, .. }
                                    if (1..=16).contains(&channel) && pitch <= 127 && velocity <= 127
                            ) || matches!(
                                msg,
                                HardwareMidiMessage::NoteOn { channel, pitch, velocity: 0, .. }
                                    if (1..=16).contains(&channel) && pitch <= 127
                            ) {
                                self.apply_dropped_midi_tracking(msg);
                            }
                        }
                        let _ = self.retire_to_control.push(block);
                        self.shared.send_overruns.fetch_add(1, Ordering::Relaxed);
                    }
                }
            } else {
                self.shared.send_overruns.fetch_add(1, Ordering::Relaxed);
            }
        }

        let note_offs_emitted = self.drain_pending_note_offs(out_midi_cleanup);
        let (fresh_return, stale_discarded_in_block) = self.pop_fresh_return_block();
        let mut received_from_hardware = false;
        let mut declick_active = false;

        if self.status == HardwareRouteStatus::Active {
            if let Some(return_block) = fresh_return {
                received_from_hardware = true;
                self.shared.blocks_received.fetch_add(1, Ordering::Relaxed);
                if !self.wet_signal_engaged {
                    self.start_fade_in();
                    self.wet_signal_engaged = true;
                }
                let ret_frames = return_block.frame_count.min(frames);
                for i in 0..frames {
                    let raw_wet = if i < ret_frames {
                        [
                            sanitize_finite(
                                self.sanitize_return(return_block.left[i]) * self.return_gain,
                            ),
                            sanitize_finite(
                                self.sanitize_return(return_block.right[i]) * self.return_gain,
                            ),
                        ]
                    } else {
                        [0.0, 0.0]
                    };
                    if self.fade_in_step < DECLICK_FRAMES {
                        declick_active = true;
                    }
                    let wet = self.apply_fade_in(raw_wet);
                    out_left[i] = sanitize_finite(wet[0]);
                    out_right[i] = sanitize_finite(wet[1]);
                }
                if let Err(PushError::Full(block)) = self.free_return.push(return_block) {
                    let _ = self.retire_to_control.push(block);
                }
            } else {
                self.shared.return_underruns.fetch_add(1, Ordering::Relaxed);
                if self.wet_signal_engaged {
                    self.wet_signal_engaged = false;
                    self.start_fade_out();
                }
                for i in 0..frames {
                    if self.declick_remaining > 0 {
                        declick_active = true;
                    }
                    let wet = self.next_fade_out_wet_frame();
                    out_left[i] = sanitize_finite(wet[0]);
                    out_right[i] = sanitize_finite(wet[1]);
                }
            }
        } else {
            if self.wet_signal_engaged {
                self.wet_signal_engaged = false;
                self.start_fade_out();
            }
            for i in 0..frames {
                if self.declick_remaining > 0 {
                    declick_active = true;
                }
                let wet = self.next_fade_out_wet_frame();
                out_left[i] = sanitize_finite(wet[0]);
                out_right[i] = sanitize_finite(wet[1]);
            }
        }

        HardwareBlockOutcome {
            generation: self.generation,
            status: self.status,
            frame_count: frames,
            sent_to_hardware,
            received_from_hardware,
            declick_active,
            stale_discarded_in_block,
            priority_stop_handled,
            note_offs_emitted,
            remaining_pending_note_offs: self.pending_note_off_count(),
        }
    }

    /// Exchange pre-scaled stereo frames (`[f32; 2]`) with the loopback bridge without
    /// duplicating gain/mix math — designed for zero-allocation composition with
    /// `hex_devices::external_audio_effect::ExternalAudioEffectRuntime` and
    /// `hex_devices::external_instrument::ExternalInstrumentRuntime`.
    pub fn exchange_stereo_frames(
        &mut self,
        send_frames: &[[f32; 2]],
        return_out: &mut [[f32; 2]],
    ) -> HardwareBlockOutcome {
        let frames = send_frames
            .len()
            .min(return_out.len())
            .min(self.max_block_frames);

        self.reclaim_recycled_return_blocks();
        let priority_stop_handled = self.sync_control_state();

        let mut sent_to_hardware = false;
        if self.status == HardwareRouteStatus::Active
            && self.mode == HardwareRouteMode::ExternalAudioEffect
            && frames > 0
        {
            if let Ok(mut send_block) = self.free_send.pop() {
                send_block.generation = self.generation;
                send_block.sequence = self.next_sequence;
                self.next_sequence = self.next_sequence.wrapping_add(1);
                send_block.sample_rate = self.sample_rate;
                send_block.frame_count = frames;
                send_block.midi.clear();
                for (i, frame) in send_frames.iter().take(frames).enumerate() {
                    send_block.left[i] = sanitize_finite(frame[0]);
                    send_block.right[i] = sanitize_finite(frame[1]);
                }
                match self.to_hardware.push(send_block) {
                    Ok(()) => {
                        sent_to_hardware = true;
                        self.shared.blocks_sent.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(PushError::Full(block)) => {
                        let _ = self.retire_to_control.push(block);
                        self.shared.send_overruns.fetch_add(1, Ordering::Relaxed);
                    }
                }
            } else {
                self.shared.send_overruns.fetch_add(1, Ordering::Relaxed);
            }
        }

        let (fresh_return, stale_discarded_in_block) = self.pop_fresh_return_block();
        let mut received_from_hardware = false;
        let mut declick_active = false;

        if self.status == HardwareRouteStatus::Active {
            if let Some(return_block) = fresh_return {
                received_from_hardware = true;
                self.shared.blocks_received.fetch_add(1, Ordering::Relaxed);
                if !self.wet_signal_engaged {
                    self.start_fade_in();
                    self.wet_signal_engaged = true;
                }
                let ret_frames = return_block.frame_count.min(frames);
                for (i, out) in return_out.iter_mut().take(frames).enumerate() {
                    let raw = if i < ret_frames {
                        [
                            self.sanitize_return(return_block.left[i]),
                            self.sanitize_return(return_block.right[i]),
                        ]
                    } else {
                        [0.0, 0.0]
                    };
                    if self.fade_in_step < DECLICK_FRAMES {
                        declick_active = true;
                    }
                    *out = self.apply_fade_in(raw);
                }
                if let Err(PushError::Full(block)) = self.free_return.push(return_block) {
                    let _ = self.retire_to_control.push(block);
                }
            } else {
                self.shared.return_underruns.fetch_add(1, Ordering::Relaxed);
                if self.wet_signal_engaged {
                    self.wet_signal_engaged = false;
                    self.start_fade_out();
                }
                for out in return_out.iter_mut().take(frames) {
                    if self.declick_remaining > 0 {
                        declick_active = true;
                    }
                    *out = self.next_fade_out_wet_frame();
                }
            }
        } else {
            if self.wet_signal_engaged {
                self.wet_signal_engaged = false;
                self.start_fade_out();
            }
            for out in return_out.iter_mut().take(frames) {
                if self.declick_remaining > 0 {
                    declick_active = true;
                }
                *out = self.next_fade_out_wet_frame();
            }
        }

        HardwareBlockOutcome {
            generation: self.generation,
            status: self.status,
            frame_count: frames,
            sent_to_hardware,
            received_from_hardware,
            declick_active,
            stale_discarded_in_block,
            priority_stop_handled,
            note_offs_emitted: 0,
            remaining_pending_note_offs: self.pending_note_off_count(),
        }
    }
}
