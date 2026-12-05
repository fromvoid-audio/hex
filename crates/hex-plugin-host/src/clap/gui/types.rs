//! CLAP GUI extension configuration, handle/generation tokens, callbacks,
//! and error types (`#2534`).
use crate::clap::{
    CLAP_GUI_MAX_DIMENSION, CLAP_GUI_MAX_SCALE, CLAP_GUI_MIN_DIMENSION, CLAP_GUI_MIN_SCALE,
    ClapThreadRole,
};
use std::fmt;
use std::num::NonZeroU64;

/// Platform GUI APIs defined by the CLAP GUI extension (`#2534`).
/// Only `Cocoa` is supported for the macOS arm64 profile; other APIs are explicitly refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClapGuiApi {
    Cocoa,
    Win32,
    X11,
    Wayland,
}

impl ClapGuiApi {
    pub const fn is_supported(self) -> bool {
        matches!(self, Self::Cocoa)
    }

    pub const fn clap_api_id(self) -> &'static str {
        match self {
            Self::Cocoa => "cocoa",
            Self::Win32 => "win32",
            Self::X11 => "x11",
            Self::Wayland => "wayland",
        }
    }
}

/// State machine phases for one hosted CLAP native editor view (`#2534`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapGuiPhase {
    Closed,
    Created,
    Visible,
    Hidden,
    Destroyed,
    Failed,
}

/// Explicit host or system trigger that tears down an active CLAP GUI view (`#2534`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapGuiTeardownReason {
    UserClose,
    ParentDetached,
    HostWindowClosed,
    TrackOrDeviceRemoved,
    ProjectReplaced,
    ProcessExit,
    HelperCrash,
}

/// Opaque non-zero host parent handle token bound to an embedded CLAP GUI view (`#2534`).
/// No foreign or OS window pointer ever crosses the safe-Rust supervisor boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClapParentHandleToken(NonZeroU64);

impl ClapParentHandleToken {
    pub fn new(raw: u64) -> Result<Self, ClapGuiError> {
        NonZeroU64::new(raw)
            .map(Self)
            .ok_or(ClapGuiError::InvalidParentHandle)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Monotonic generation token identifying one live CLAP GUI instance (`#2534`).
/// Callbacks carrying a stale or post-destroy generation are strictly refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClapGuiGeneration(NonZeroU64);

impl ClapGuiGeneration {
    pub(super) const fn from_non_zero(raw: NonZeroU64) -> Self {
        Self(raw)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Bounded pixel dimensions for a hosted CLAP editor view (`#2534`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClapGuiSize {
    pub width: u32,
    pub height: u32,
}

impl ClapGuiSize {
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    pub fn validate(self) -> Result<Self, ClapGuiError> {
        if !(CLAP_GUI_MIN_DIMENSION..=CLAP_GUI_MAX_DIMENSION).contains(&self.width)
            || !(CLAP_GUI_MIN_DIMENSION..=CLAP_GUI_MAX_DIMENSION).contains(&self.height)
        {
            return Err(ClapGuiError::InvalidSize {
                width: self.width,
                height: self.height,
            });
        }
        Ok(self)
    }
}

/// Validate a bounded finite GUI scale factor (`0.5..=4.0`).
pub fn validate_gui_scale(scale: f64) -> Result<f64, ClapGuiError> {
    if !scale.is_finite() || !(CLAP_GUI_MIN_SCALE..=CLAP_GUI_MAX_SCALE).contains(&scale) {
        return Err(ClapGuiError::InvalidScale);
    }
    Ok(scale)
}

/// Negotiated CLAP GUI extension configuration for one embedded editor view (`#2534`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClapGuiConfig {
    pub api: ClapGuiApi,
    pub is_floating: bool,
    pub can_resize: bool,
    pub initial_size: ClapGuiSize,
    pub scale_factor: f64,
}

impl ClapGuiConfig {
    pub fn validate(&self) -> Result<(), ClapGuiError> {
        if !self.api.is_supported() {
            return Err(ClapGuiError::UnsupportedApi(self.api));
        }
        if self.is_floating {
            return Err(ClapGuiError::FloatingUnsupported);
        }
        self.initial_size.validate()?;
        validate_gui_scale(self.scale_factor)?;
        Ok(())
    }
}

/// Callback initiated by the hosted CLAP GUI toward the supervisor (`#2534`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapGuiHostCallback {
    RequestResize(ClapGuiSize),
    RequestShow,
    RequestHide,
    Closed { was_destroyed: bool },
    ResizeHintsChanged,
}

/// Effect committed by the supervisor in response to a validated plugin GUI callback (`#2534`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapGuiCallbackEffect {
    Resized(ClapGuiSize),
    Shown,
    Hidden,
    CloseRequested,
    Destroyed,
    ResizeHintsUpdated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapGuiError {
    WrongThread {
        expected: ClapThreadRole,
        actual: ClapThreadRole,
    },
    WrongPhase {
        expected: &'static str,
        actual: ClapGuiPhase,
    },
    UnsupportedApi(ClapGuiApi),
    FloatingUnsupported,
    InvalidScale,
    InvalidSize {
        width: u32,
        height: u32,
    },
    NotResizable,
    InvalidParentHandle,
    MissingParentHandle,
    ParentAlreadyBound,
    CallbackAfterDestroy,
    StaleGeneration {
        expected: ClapGuiGeneration,
        actual: ClapGuiGeneration,
    },
    RestartRequired,
    GenerationExhausted,
}

impl fmt::Display for ClapGuiError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{self:?}")
    }
}

impl std::error::Error for ClapGuiError {}
