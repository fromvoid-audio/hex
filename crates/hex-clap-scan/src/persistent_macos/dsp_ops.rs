//! Audio/DSP, parameter-flush, and opaque state operations for
//! `PersistentClapSession`.

use super::wire::{ParsedResponse, WireWriter, parse_response_payload, validate_process_request};
use super::*;

impl PersistentClapSession {
    pub fn query_ports(&mut self, token: SessionToken) -> Result<PortLayout, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if !matches!(
            self.phase,
            SessionPhase::Initialized | SessionPhase::Active | SessionPhase::Processing
        ) {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "query_ports",
            });
        }
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_QUERY_PORTS);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_QUERY_PORTS)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let plugin_id = r.text(512)?;
                let audio_in_count = r.u32()?;
                let audio_out_count = r.u32()?;
                let audio_in_channels = r.u32()?;
                let audio_out_channels = r.u32()?;
                let note_in_count = r.u32()?;
                let note_out_count = r.u32()?;
                let note_in_supported_dialects = r.u32()?;
                let note_in_preferred_dialect = r.u32()?;
                let pcount = r.u32()? as usize;
                if pcount > 64 {
                    return Err(PersistentError::Protocol(
                        "parameter descriptor count exceeds ceiling".into(),
                    ));
                }
                let mut params = Vec::with_capacity(pcount);
                for _ in 0..pcount {
                    params.push(ParamDescriptor {
                        id: r.u32()?,
                        flags: r.u32()?,
                        min_value: r.f64()?,
                        max_value: r.f64()?,
                        default_value: r.f64()?,
                        name: r.text(256)?,
                    });
                }
                let latency_known = r.u8()? != 0;
                let latency_frames = r.u32()?;
                let tail_frames = r.u32()?;
                r.finish()?;
                Ok(PortLayout {
                    plugin_id,
                    audio_in_count,
                    audio_out_count,
                    audio_in_channels,
                    audio_out_channels,
                    note_in_count,
                    note_out_count,
                    note_in_supported_dialects,
                    note_in_preferred_dialect,
                    params,
                    latency_known,
                    latency_frames,
                    tail_frames,
                })
            }
        }
    }

    pub fn activate(
        &mut self,
        token: SessionToken,
        sample_rate: u32,
        min_frames: u32,
        max_frames: u32,
    ) -> Result<ActivateResult, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Initialized {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "activate",
            });
        }
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_ACTIVATE);
        w.push_u32(sample_rate);
        w.push_u32(min_frames);
        w.push_u32(max_frames);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_ACTIVATE)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let latency_frames = r.u32()?;
                let tail_frames = r.u32()?;
                let admitted_gain = r.f64()?;
                r.finish()?;
                self.phase = SessionPhase::Active;
                Ok(ActivateResult {
                    latency_frames,
                    tail_frames,
                    admitted_gain,
                })
            }
        }
    }

    pub fn start_processing(&mut self, token: SessionToken) -> Result<(), PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Active {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "start_processing",
            });
        }
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_START_PROCESSING);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_START_PROCESSING)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(r) => {
                r.finish()?;
                self.phase = SessionPhase::Processing;
                Ok(())
            }
        }
    }

    pub fn process_block(
        &mut self,
        token: SessionToken,
        req: ProcessBlockRequest<'_>,
    ) -> Result<ProcessBlockOutput, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Processing {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "process_block",
            });
        }
        let frames = validate_process_request(&req)?;
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_PROCESS_BLOCK);
        w.push_u32(frames);
        w.push_u8(if req.is_drain { 1 } else { 0 });
        w.push_u32(req.events.len() as u32);
        for ev in req.events {
            match *ev {
                PersistentEvent::ParamValue {
                    offset,
                    param_id,
                    value,
                } => {
                    w.push_u8(0);
                    w.push_u32(offset);
                    w.push_u32(param_id);
                    w.push_f64(value);
                }
                PersistentEvent::Midi {
                    offset,
                    port_index,
                    data,
                } => {
                    w.push_u8(1);
                    w.push_u32(offset);
                    w.push_u16(port_index);
                    w.push_u8(data[0]);
                    w.push_u8(data[1]);
                    w.push_u8(data[2]);
                }
                PersistentEvent::NoteOn {
                    offset,
                    port_index,
                    channel,
                    key,
                    note_id,
                    velocity,
                } => {
                    w.push_u8(2);
                    w.push_u32(offset);
                    w.push_i16(port_index);
                    w.push_i16(channel);
                    w.push_i16(key);
                    w.push_i32(note_id);
                    w.push_f64(velocity);
                }
                PersistentEvent::NoteOff {
                    offset,
                    port_index,
                    channel,
                    key,
                    note_id,
                    velocity,
                } => {
                    w.push_u8(3);
                    w.push_u32(offset);
                    w.push_i16(port_index);
                    w.push_i16(channel);
                    w.push_i16(key);
                    w.push_i32(note_id);
                    w.push_f64(velocity);
                }
            }
        }
        for &s in req.left {
            w.push_f32(s);
        }
        for &s in req.right {
            w.push_f32(s);
        }

        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_PROCESS_BLOCK)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let start_frame = r.u64()?;
                let end_frame = r.u64()?;
                let status = r.u32()?;
                let latency_frames = r.u32()?;
                let tail_frames = r.u32()?;
                let max_tail_frames = r.u32()?;
                let drained_frames = r.u32()?;
                let out_frames = r.u32()?;
                if out_frames != frames
                    || end_frame != start_frame.saturating_add(u64::from(frames))
                {
                    return Err(PersistentError::Protocol(
                        "process_block output frame count or clock mismatch".into(),
                    ));
                }
                let n = out_frames as usize;
                let mut left = Vec::with_capacity(n);
                for _ in 0..n {
                    let v = r.f32()?;
                    if !v.is_finite() {
                        return Err(PersistentError::Protocol(
                            "non-finite left output PCM".into(),
                        ));
                    }
                    left.push(v);
                }
                let mut right = Vec::with_capacity(n);
                for _ in 0..n {
                    let v = r.f32()?;
                    if !v.is_finite() {
                        return Err(PersistentError::Protocol(
                            "non-finite right output PCM".into(),
                        ));
                    }
                    right.push(v);
                }
                let out_ev_count = r.u32()? as usize;
                if out_ev_count > MAX_BLOCK_EVENTS {
                    return Err(PersistentError::Protocol(
                        "output event count exceeds ceiling".into(),
                    ));
                }
                let mut out_events = Vec::with_capacity(out_ev_count);
                for _ in 0..out_ev_count {
                    out_events.push(OutputParamEvent {
                        offset: r.u32()?,
                        flags: r.u32()?,
                        param_id: r.u32()?,
                        frame: r.u64()?,
                        value: r.f64()?,
                    });
                }
                r.finish()?;
                Ok(ProcessBlockOutput {
                    start_frame,
                    end_frame,
                    status,
                    latency_frames,
                    tail_frames,
                    max_tail_frames,
                    drained_frames,
                    left,
                    right,
                    out_events,
                })
            }
        }
    }

    pub fn stop_processing(&mut self, token: SessionToken) -> Result<(), PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if !matches!(self.phase, SessionPhase::Processing | SessionPhase::Active) {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "stop_processing",
            });
        }
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_STOP_PROCESSING);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_STOP_PROCESSING)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(r) => {
                r.finish()?;
                self.phase = SessionPhase::Active;
                Ok(())
            }
        }
    }

    pub fn deactivate(&mut self, token: SessionToken) -> Result<(), PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Active {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "deactivate",
            });
        }
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_DEACTIVATE);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_DEACTIVATE)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(r) => {
                r.finish()?;
                self.phase = SessionPhase::Initialized;
                Ok(())
            }
        }
    }

    pub fn flush_params(
        &mut self,
        token: SessionToken,
        events: &[(u32, f64)],
    ) -> Result<f64, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Initialized {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "flush_params",
            });
        }
        if events.len() > MAX_BLOCK_EVENTS {
            return Err(PersistentError::Validation(
                "flush event count exceeds ceiling".into(),
            ));
        }
        for &(_, v) in events {
            if !v.is_finite() {
                return Err(PersistentError::Validation(
                    "non-finite flush parameter value".into(),
                ));
            }
        }
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_FLUSH_PARAMS);
        w.push_u32(events.len() as u32);
        for &(pid, val) in events {
            w.push_u32(pid);
            w.push_f64(val);
        }
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_FLUSH_PARAMS)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let admitted = r.f64()?;
                r.finish()?;
                Ok(admitted)
            }
        }
    }

    pub fn save_state(&mut self, token: SessionToken) -> Result<SavedState, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Initialized {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "save_state",
            });
        }
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_SAVE_STATE);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_SAVE_STATE)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let frame_clock = r.u64()?;
                let bytes = r.blob(MAX_STATE_BYTES)?;
                r.finish()?;
                Ok(SavedState { frame_clock, bytes })
            }
        }
    }

    pub fn load_state(
        &mut self,
        token: SessionToken,
        frame_clock: u64,
        bytes: &[u8],
    ) -> Result<LoadedState, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Initialized {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "load_state",
            });
        }
        if bytes.len() > MAX_STATE_BYTES || frame_clock > i64::MAX as u64 {
            return Err(PersistentError::Validation(
                "state blob size or restore clock exceeds ceiling".into(),
            ));
        }
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_LOAD_STATE);
        w.push_u64(frame_clock);
        w.push_blob(bytes)?;
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_LOAD_STATE)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let frame_clock = r.u64()?;
                let admitted_gain = r.f64()?;
                r.finish()?;
                Ok(LoadedState {
                    frame_clock,
                    admitted_gain,
                })
            }
        }
    }

    pub fn reset(&mut self, token: SessionToken) -> Result<(), PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if !matches!(self.phase, SessionPhase::Active | SessionPhase::Processing) {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "reset",
            });
        }
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_RESET);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_RESET)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(r) => {
                r.finish()?;
                Ok(())
            }
        }
    }
}
