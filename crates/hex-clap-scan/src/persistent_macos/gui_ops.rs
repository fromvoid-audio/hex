//! Generation-fenced macOS Cocoa GUI lifecycle and host-event operations for
//! `PersistentClapSession`.

use super::wire::{
    ParsedResponse, WireWriter, decode_gui_host_events, parse_response_payload,
    validate_gui_create_target, validate_gui_dimensions, validate_gui_query_api,
    validate_gui_scale,
};
use super::*;
use std::num::NonZeroU64;

impl PersistentClapSession {
    pub(super) fn clear_gui_state(&mut self) {
        self.gui_gen = None;
        self.gui_phase = PersistentGuiPhase::Closed;
        self.gui_parent_attached = false;
    }

    fn verify_gui_ready_session(&self, operation: &'static str) -> Result<(), PersistentError> {
        self.verify_alive()?;
        if !matches!(
            self.phase,
            SessionPhase::Initialized | SessionPhase::Active | SessionPhase::Processing
        ) {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation,
            });
        }
        Ok(())
    }

    fn require_live_gui(&self, operation: &'static str) -> Result<NonZeroU64, PersistentError> {
        self.verify_gui_ready_session(operation)?;
        self.gui_gen.ok_or(PersistentError::InvalidPhase {
            phase: self.phase,
            operation,
        })
    }

    /// Probe the plugin's `CLAP_EXT_GUI` capabilities for `api` and `is_floating`.
    pub fn gui_query(
        &mut self,
        api: &str,
        is_floating: bool,
    ) -> Result<PersistentGuiCapabilities, PersistentError> {
        self.verify_gui_ready_session("gui_query")?;
        validate_gui_query_api(api)?;
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_QUERY);
        w.push_blob(api.as_bytes())?;
        w.push_u8(u8::from(is_floating));
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_QUERY)? {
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
                let has_extension = r.u8()? != 0;
                let api_supported = r.u8()? != 0;
                let has_preferred = r.u8()? != 0;
                let preferred_raw = r.text(32)?;
                let preferred_is_floating = r.u8()? != 0;
                r.finish()?;
                Ok(PersistentGuiCapabilities {
                    has_extension,
                    api_supported,
                    preferred_api: if has_preferred {
                        Some(preferred_raw)
                    } else {
                        None
                    },
                    preferred_is_floating,
                })
            }
        }
    }

    /// Create an embedded Cocoa CLAP GUI instance with a fresh monotonic `gui_gen`.
    pub fn gui_create(
        &mut self,
        api: &str,
        is_floating: bool,
    ) -> Result<PersistentGuiState, PersistentError> {
        self.verify_gui_ready_session("gui_create")?;
        if self.gui_gen.is_some() {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "gui_create",
            });
        }
        validate_gui_create_target(api, is_floating)?;
        let gui_gen = NonZeroU64::new(self.next_gui_gen)
            .ok_or_else(|| PersistentError::Protocol("gui_gen exhausted".into()))?;
        let next_gen = self
            .next_gui_gen
            .checked_add(1)
            .ok_or_else(|| PersistentError::Protocol("gui_gen overflow".into()))?;

        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_CREATE);
        w.push_u64(gui_gen.get());
        w.push_blob(api.as_bytes())?;
        w.push_u8(u8::from(is_floating));
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_CREATE)? {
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
                let ack_gen = r.u64()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                let ack_api = r.text(32)?;
                let width = r.u32()?;
                let height = r.u32()?;
                let can_resize = r.u8()? != 0;
                let scale = r.f64()?;
                let can_resize_horizontally = r.u8()? != 0;
                let can_resize_vertically = r.u8()? != 0;
                let preserve_aspect_ratio = r.u8()? != 0;
                let aspect_ratio_width = r.u32()?;
                let aspect_ratio_height = r.u32()?;
                r.finish()?;
                validate_gui_dimensions(width, height).map_err(|_| {
                    PersistentError::Protocol("helper returned out-of-bounds GUI size".into())
                })?;
                validate_gui_scale(scale).map_err(|_| {
                    PersistentError::Protocol("helper returned invalid GUI scale".into())
                })?;
                self.next_gui_gen = next_gen;
                self.gui_gen = Some(gui_gen);
                self.gui_phase = PersistentGuiPhase::Created;
                self.gui_parent_attached = false;
                Ok(PersistentGuiState {
                    gui_gen,
                    api: ack_api,
                    width,
                    height,
                    can_resize,
                    scale,
                    can_resize_horizontally,
                    can_resize_vertically,
                    preserve_aspect_ratio,
                    aspect_ratio_width,
                    aspect_ratio_height,
                })
            }
        }
    }

    /// Set a validated finite GUI display scale factor within `0.5..=4.0`.
    pub fn gui_set_scale(&mut self, scale: f64) -> Result<(), PersistentError> {
        let gui_gen = self.require_live_gui("gui_set_scale")?;
        validate_gui_scale(scale)?;
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_SET_SCALE);
        w.push_u64(gui_gen.get());
        w.push_f64(scale);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_SET_SCALE)? {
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
                let ack_gen = r.u64()?;
                let ack_scale = r.f64()?;
                r.finish()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                validate_gui_scale(ack_scale).map_err(|_| {
                    PersistentError::Protocol("helper acknowledged invalid GUI scale".into())
                })?;
                Ok(())
            }
        }
    }

    /// Resize the live GUI within `64..=8192` and return the committed `(width, height)`.
    pub fn gui_set_size(&mut self, width: u32, height: u32) -> Result<(u32, u32), PersistentError> {
        let gui_gen = self.require_live_gui("gui_set_size")?;
        validate_gui_dimensions(width, height)?;
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_SET_SIZE);
        w.push_u64(gui_gen.get());
        w.push_u32(width);
        w.push_u32(height);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_SET_SIZE)? {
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
                let ack_gen = r.u64()?;
                let final_w = r.u32()?;
                let final_h = r.u32()?;
                r.finish()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                validate_gui_dimensions(final_w, final_h).map_err(|_| {
                    PersistentError::Protocol("helper acknowledged out-of-bounds GUI size".into())
                })?;
                Ok((final_w, final_h))
            }
        }
    }

    /// Bind an opaque non-zero host parent handle token to the embedded Cocoa GUI.
    pub fn gui_set_parent(&mut self, parent_token: NonZeroU64) -> Result<(), PersistentError> {
        let gui_gen = self.require_live_gui("gui_set_parent")?;
        if self.gui_phase == PersistentGuiPhase::Visible {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "gui_set_parent",
            });
        }
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_SET_PARENT);
        w.push_u64(gui_gen.get());
        w.push_u64(parent_token.get());
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_SET_PARENT)? {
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
                let ack_gen = r.u64()?;
                r.finish()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                self.gui_parent_attached = true;
                Ok(())
            }
        }
    }

    /// Show the embedded CLAP GUI after binding an opaque parent handle token.
    pub fn gui_show(&mut self) -> Result<(), PersistentError> {
        let gui_gen = self.require_live_gui("gui_show")?;
        if !self.gui_parent_attached {
            return Err(PersistentError::Validation(
                "CLAP GUI parent handle must be bound before show".into(),
            ));
        }
        if !matches!(
            self.gui_phase,
            PersistentGuiPhase::Created | PersistentGuiPhase::Hidden
        ) {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "gui_show",
            });
        }
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_SHOW);
        w.push_u64(gui_gen.get());
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_SHOW)? {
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
                let ack_gen = r.u64()?;
                r.finish()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                self.gui_phase = PersistentGuiPhase::Visible;
                Ok(())
            }
        }
    }

    /// Hide a currently visible CLAP GUI without destroying its resources.
    pub fn gui_hide(&mut self) -> Result<(), PersistentError> {
        let gui_gen = self.require_live_gui("gui_hide")?;
        if self.gui_phase != PersistentGuiPhase::Visible {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "gui_hide",
            });
        }
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_HIDE);
        w.push_u64(gui_gen.get());
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_HIDE)? {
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
                let ack_gen = r.u64()?;
                r.finish()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                self.gui_phase = PersistentGuiPhase::Hidden;
                Ok(())
            }
        }
    }

    /// Destroy the live CLAP GUI, fence post-destroy callbacks, and report refused counts.
    pub fn gui_destroy(&mut self) -> Result<PersistentGuiDestroyReport, PersistentError> {
        self.verify_alive()?;
        let Some(gui_gen) = self.gui_gen else {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "gui_destroy",
            });
        };
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_DESTROY);
        w.push_u64(gui_gen.get());
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_DESTROY)? {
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
                let ack_gen = r.u64()?;
                let refused_callbacks_after_destroy = r.u32()?;
                r.finish()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                self.clear_gui_state();
                Ok(PersistentGuiDestroyReport {
                    destroyed_gui_gen: gui_gen,
                    refused_callbacks_after_destroy,
                })
            }
        }
    }

    /// Drain generation-fenced `clap_host_gui_t` events queued by the live GUI.
    pub fn gui_drain_events(&mut self) -> Result<Vec<PersistentGuiHostEvent>, PersistentError> {
        self.verify_gui_ready_session("gui_drain_events")?;
        let expected = self.gui_gen;
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_DRAIN_EVENTS);
        w.push_u64(expected.map(NonZeroU64::get).unwrap_or(0));
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_DRAIN_EVENTS)? {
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
                let events = decode_gui_host_events(&mut r, expected)?;
                r.finish()?;
                Ok(events)
            }
        }
    }
}
