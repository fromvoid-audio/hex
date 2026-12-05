//! Safe-Rust native editor window lifecycle & generation-fenced GUI callback
//! controller (`#2534`).
use super::ClapThreadRole;
use std::num::NonZeroU64;

mod types;
pub use types::{
    ClapGuiApi, ClapGuiCallbackEffect, ClapGuiConfig, ClapGuiError, ClapGuiGeneration,
    ClapGuiHostCallback, ClapGuiPhase, ClapGuiSize, ClapGuiTeardownReason, ClapParentHandleToken,
    validate_gui_scale,
};

/// Safe-Rust CLAP native editor window lifecycle controller (`#2534`).
///
/// Enforces main-thread-only access, supported platform GUI API and embedded-view
/// bounds, opaque parent handle binding, explicit host teardown triggers, restart
/// recovery after helper crashes, and generation-fenced refusal of post-destroy
/// or stale callbacks without exposing any raw OS or foreign pointers.
#[derive(Clone, Debug)]
pub struct ClapGuiWindowSession {
    phase: ClapGuiPhase,
    next_generation: u64,
    active_generation: Option<ClapGuiGeneration>,
    api: Option<ClapGuiApi>,
    can_resize: bool,
    size: Option<ClapGuiSize>,
    scale_factor: Option<f64>,
    parent: Option<ClapParentHandleToken>,
    focused: bool,
    close_requested: bool,
    last_teardown: Option<ClapGuiTeardownReason>,
}

impl ClapGuiWindowSession {
    pub fn new(thread: ClapThreadRole) -> Result<Self, ClapGuiError> {
        Self::require_main_thread(thread)?;
        Ok(Self {
            phase: ClapGuiPhase::Closed,
            next_generation: 1,
            active_generation: None,
            api: None,
            can_resize: false,
            size: None,
            scale_factor: None,
            parent: None,
            focused: false,
            close_requested: false,
            last_teardown: None,
        })
    }

    pub const fn phase(&self) -> ClapGuiPhase {
        self.phase
    }

    pub const fn active_generation(&self) -> Option<ClapGuiGeneration> {
        self.active_generation
    }

    pub const fn api(&self) -> Option<ClapGuiApi> {
        self.api
    }

    pub const fn can_resize(&self) -> bool {
        self.can_resize
    }

    pub const fn size(&self) -> Option<ClapGuiSize> {
        self.size
    }

    pub const fn scale_factor(&self) -> Option<f64> {
        self.scale_factor
    }

    pub const fn parent_handle(&self) -> Option<ClapParentHandleToken> {
        self.parent
    }

    pub const fn is_focused(&self) -> bool {
        self.focused
    }

    pub const fn close_requested(&self) -> bool {
        self.close_requested
    }

    pub const fn last_teardown(&self) -> Option<ClapGuiTeardownReason> {
        self.last_teardown
    }

    fn require_main_thread(thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapGuiError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        Ok(())
    }

    fn require_live(&self) -> Result<(), ClapGuiError> {
        if !matches!(
            self.phase,
            ClapGuiPhase::Created | ClapGuiPhase::Visible | ClapGuiPhase::Hidden
        ) {
            return Err(ClapGuiError::WrongPhase {
                expected: "Created | Visible | Hidden",
                actual: self.phase,
            });
        }
        Ok(())
    }

    fn clear_live_instance(&mut self, next_phase: ClapGuiPhase, reason: ClapGuiTeardownReason) {
        self.active_generation = None;
        self.api = None;
        self.can_resize = false;
        self.size = None;
        self.scale_factor = None;
        self.parent = None;
        self.focused = false;
        self.close_requested = false;
        self.last_teardown = Some(reason);
        self.phase = next_phase;
    }

    /// Create a new embedded editor instance and issue a fresh monotonic generation token.
    pub fn create(
        &mut self,
        thread: ClapThreadRole,
        config: ClapGuiConfig,
    ) -> Result<ClapGuiGeneration, ClapGuiError> {
        Self::require_main_thread(thread)?;
        if self.phase == ClapGuiPhase::Failed {
            return Err(ClapGuiError::RestartRequired);
        }
        if !matches!(self.phase, ClapGuiPhase::Closed | ClapGuiPhase::Destroyed) {
            return Err(ClapGuiError::WrongPhase {
                expected: "Closed | Destroyed",
                actual: self.phase,
            });
        }
        config.validate()?;
        let generation = NonZeroU64::new(self.next_generation)
            .map(ClapGuiGeneration::from_non_zero)
            .ok_or(ClapGuiError::GenerationExhausted)?;
        let next_gen = self
            .next_generation
            .checked_add(1)
            .ok_or(ClapGuiError::GenerationExhausted)?;

        self.next_generation = next_gen;
        self.active_generation = Some(generation);
        self.api = Some(config.api);
        self.can_resize = config.can_resize;
        self.size = Some(config.initial_size);
        self.scale_factor = Some(config.scale_factor);
        self.parent = None;
        self.focused = false;
        self.close_requested = false;
        self.last_teardown = None;
        self.phase = ClapGuiPhase::Created;
        Ok(generation)
    }

    /// Bind an opaque non-zero parent window handle token while created or hidden.
    pub fn set_parent(
        &mut self,
        thread: ClapThreadRole,
        parent: ClapParentHandleToken,
    ) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        if !matches!(self.phase, ClapGuiPhase::Created | ClapGuiPhase::Hidden) {
            return Err(ClapGuiError::WrongPhase {
                expected: "Created | Hidden",
                actual: self.phase,
            });
        }
        if self.parent.is_some() {
            return Err(ClapGuiError::ParentAlreadyBound);
        }
        self.parent = Some(parent);
        Ok(())
    }

    /// Detach the host parent window handle; hides and blurs the view if currently visible.
    pub fn detach_parent(&mut self, thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        self.require_live()?;
        if self.parent.is_none() {
            return Err(ClapGuiError::MissingParentHandle);
        }
        self.parent = None;
        if self.phase == ClapGuiPhase::Visible {
            self.focused = false;
            self.phase = ClapGuiPhase::Hidden;
        }
        Ok(())
    }

    /// Show the embedded editor view after a valid parent handle has been bound.
    pub fn show(&mut self, thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        if !matches!(self.phase, ClapGuiPhase::Created | ClapGuiPhase::Hidden) {
            return Err(ClapGuiError::WrongPhase {
                expected: "Created | Hidden",
                actual: self.phase,
            });
        }
        if self.parent.is_none() {
            return Err(ClapGuiError::MissingParentHandle);
        }
        self.close_requested = false;
        self.phase = ClapGuiPhase::Visible;
        Ok(())
    }

    /// Hide a visible editor view and release keyboard focus.
    pub fn hide(&mut self, thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        if self.phase != ClapGuiPhase::Visible {
            return Err(ClapGuiError::WrongPhase {
                expected: "Visible",
                actual: self.phase,
            });
        }
        self.focused = false;
        self.phase = ClapGuiPhase::Hidden;
        Ok(())
    }

    /// Update editor focus; acquiring focus is legal only while visible.
    pub fn set_focus(&mut self, thread: ClapThreadRole, focused: bool) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        if focused {
            if self.phase != ClapGuiPhase::Visible {
                return Err(ClapGuiError::WrongPhase {
                    expected: "Visible",
                    actual: self.phase,
                });
            }
        } else {
            self.require_live()?;
        }
        self.focused = focused;
        Ok(())
    }

    /// Update display scale factor on a live editor view within `0.5..=4.0`.
    pub fn set_scale(&mut self, thread: ClapThreadRole, scale: f64) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        self.require_live()?;
        let scale = validate_gui_scale(scale)?;
        self.scale_factor = Some(scale);
        Ok(())
    }

    /// Validate a proposed host resize against `can_resize` and dimension bounds.
    pub fn adjust_size(
        &self,
        thread: ClapThreadRole,
        proposed: ClapGuiSize,
    ) -> Result<ClapGuiSize, ClapGuiError> {
        Self::require_main_thread(thread)?;
        self.require_live()?;
        if !self.can_resize {
            return Err(ClapGuiError::NotResizable);
        }
        proposed.validate()
    }

    /// Commit a validated host resize on a live resizable editor view.
    pub fn set_size(
        &mut self,
        thread: ClapThreadRole,
        size: ClapGuiSize,
    ) -> Result<(), ClapGuiError> {
        let validated = self.adjust_size(thread, size)?;
        self.size = Some(validated);
        Ok(())
    }

    /// Explicitly destroy a live editor view and invalidate its generation token.
    pub fn destroy(&mut self, thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        self.require_live()?;
        self.clear_live_instance(ClapGuiPhase::Destroyed, ClapGuiTeardownReason::UserClose);
        Ok(())
    }

    /// Handle a host lifecycle teardown trigger (window close, parent detach, track/device
    /// removal, project replacement, process exit, or helper crash).
    pub fn teardown(
        &mut self,
        thread: ClapThreadRole,
        reason: ClapGuiTeardownReason,
    ) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        if reason == ClapGuiTeardownReason::HelperCrash {
            self.clear_live_instance(ClapGuiPhase::Failed, ClapGuiTeardownReason::HelperCrash);
            return Ok(());
        }
        if self.phase == ClapGuiPhase::Failed {
            return Err(ClapGuiError::RestartRequired);
        }
        if matches!(
            self.phase,
            ClapGuiPhase::Created | ClapGuiPhase::Visible | ClapGuiPhase::Hidden
        ) {
            self.clear_live_instance(ClapGuiPhase::Destroyed, reason);
        } else {
            self.last_teardown = Some(reason);
        }
        Ok(())
    }

    /// Transition into `Failed` when the isolated plugin helper crashes or disconnects.
    pub fn notify_helper_crash(&mut self, thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        self.teardown(thread, ClapGuiTeardownReason::HelperCrash)
    }

    /// Explicitly reset a crashed or destroyed session back to `Closed` while preserving the
    /// monotonic generation counter so any reopened editor receives a strictly fresh token.
    pub fn recover_restart(&mut self, thread: ClapThreadRole) -> Result<(), ClapGuiError> {
        Self::require_main_thread(thread)?;
        if !matches!(self.phase, ClapGuiPhase::Failed | ClapGuiPhase::Destroyed) {
            return Err(ClapGuiError::WrongPhase {
                expected: "Failed | Destroyed",
                actual: self.phase,
            });
        }
        self.active_generation = None;
        self.api = None;
        self.can_resize = false;
        self.size = None;
        self.scale_factor = None;
        self.parent = None;
        self.focused = false;
        self.close_requested = false;
        self.phase = ClapGuiPhase::Closed;
        Ok(())
    }

    /// Admit a main-thread plugin-to-host GUI callback, strictly refusing callbacks after
    /// destroy/failure or carrying a stale generation token.
    pub fn handle_plugin_callback(
        &mut self,
        thread: ClapThreadRole,
        generation: ClapGuiGeneration,
        callback: ClapGuiHostCallback,
    ) -> Result<ClapGuiCallbackEffect, ClapGuiError> {
        Self::require_main_thread(thread)?;
        let Some(expected) = self.active_generation else {
            return Err(ClapGuiError::CallbackAfterDestroy);
        };
        if expected != generation {
            return Err(ClapGuiError::StaleGeneration {
                expected,
                actual: generation,
            });
        }
        match callback {
            ClapGuiHostCallback::RequestResize(size) => {
                if !self.can_resize {
                    return Err(ClapGuiError::NotResizable);
                }
                let validated = size.validate()?;
                self.size = Some(validated);
                Ok(ClapGuiCallbackEffect::Resized(validated))
            }
            ClapGuiHostCallback::RequestShow => {
                if self.parent.is_none() {
                    return Err(ClapGuiError::MissingParentHandle);
                }
                self.close_requested = false;
                self.phase = ClapGuiPhase::Visible;
                Ok(ClapGuiCallbackEffect::Shown)
            }
            ClapGuiHostCallback::RequestHide => {
                self.focused = false;
                if self.phase == ClapGuiPhase::Visible {
                    self.phase = ClapGuiPhase::Hidden;
                }
                Ok(ClapGuiCallbackEffect::Hidden)
            }
            ClapGuiHostCallback::Closed { was_destroyed } => {
                if was_destroyed {
                    self.clear_live_instance(
                        ClapGuiPhase::Destroyed,
                        ClapGuiTeardownReason::UserClose,
                    );
                    Ok(ClapGuiCallbackEffect::Destroyed)
                } else {
                    self.close_requested = true;
                    self.focused = false;
                    if self.phase == ClapGuiPhase::Visible {
                        self.phase = ClapGuiPhase::Hidden;
                    }
                    Ok(ClapGuiCallbackEffect::CloseRequested)
                }
            }
            ClapGuiHostCallback::ResizeHintsChanged => {
                Ok(ClapGuiCallbackEffect::ResizeHintsUpdated)
            }
        }
    }
}
