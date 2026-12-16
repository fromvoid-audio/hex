//! Prepared output types, plugin bridge quantum, and hardware buffer plan negotiation.
use super::{bridge_callback_request, open_prepared};
use crate::spectrum_worker::SpectrumReader;
use crate::{lifecycle, prepared};

pub struct PreparedOutput {
    pub(super) _stream: lifecycle::StreamOwner,
    pub control: prepared::Control,
    pub sample_rate: u32,
    pub label: String,
    pub spectrum: Option<SpectrumReader>,
    pub spectrum_error: Option<String>,
}
impl PreparedOutput {
    /// Opens the current default device with an empty, paused arrangement.
    /// Prepare and publish rate-matching graphs before sending Play.
    pub fn open() -> Result<Self, String> {
        let lease = lifecycle::Lease::acquire()?;
        Self::open_with_lease(None, lease)
    }

    pub(crate) fn open_with_lease(
        expected_sample_rate: Option<u32>,
        lease: lifecycle::Lease,
    ) -> Result<Self, String> {
        open_prepared(expected_sample_rate, lease, PreparedOutputKind::Legacy)?.into_legacy()
    }
}
/// Supported plugin bridge quantum sizes in project frames.
/// Lower quanta reduce the 2-quantum out-of-process bridge round-trip latency
/// (128 frames at 64-frame quantum, 256 at 128, 512 at 256).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PluginBridgeQuantum {
    Frames64 = 64,
    Frames128 = 128,
    #[default]
    Frames256 = 256,
}
impl PluginBridgeQuantum {
    pub const fn frames(self) -> u16 {
        self as u16
    }
    pub const fn from_frames(frames: u16) -> Option<Self> {
        match frames {
            64 => Some(Self::Frames64),
            128 => Some(Self::Frames128),
            256 => Some(Self::Frames256),
            _ => None,
        }
    }
}

/// Explicit output construction policy. Ordinary outputs preserve the device
/// default; only a plugin-capable open requests the bridge's finite buffer
/// profile. This is an off-callback request, never proof of actual delivery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkerOutputProfile {
    #[default]
    DeviceDefault,
    PluginBridge,
    /// Fix the worker quantum independently of the hardware buffer. Smaller
    /// callbacks accumulate into a quantum and larger callbacks are split.
    PluginBridgeQuantum(PluginBridgeQuantum),
}
impl WorkerOutputProfile {
    pub const fn bridge_quantum(self) -> Option<u16> {
        match self {
            Self::DeviceDefault => None,
            Self::PluginBridge => Some(hex_plugin_host::transport::MAX_FRAMES as u16),
            Self::PluginBridgeQuantum(quantum) => Some(quantum.frames()),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreparedOutputKind {
    Legacy,
    Worker(WorkerOutputProfile),
    WorkerReliable(WorkerOutputProfile),
}
/// Device frames configure CoreAudio when a hardware buffer within the plugin
/// quantum is available; otherwise the stream keeps the device default buffer
/// and sub-slices each callback into bounded `<= project_quantum` quanta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BridgeStreamPlan {
    pub(super) device_frames: Option<u16>,
    pub(super) project_quantum: u16,
    pub(super) converting_device_rate: Option<u32>,
}

impl PreparedOutputKind {
    fn same_rate_quantum(self, callback_frames: u16) -> u16 {
        match self {
            Self::Worker(WorkerOutputProfile::PluginBridgeQuantum(q))
            | Self::WorkerReliable(WorkerOutputProfile::PluginBridgeQuantum(q)) => q.frames(),
            _ => callback_frames,
        }
    }

    fn bridge_quantum(self) -> Option<u16> {
        match self {
            Self::Legacy => None,
            Self::Worker(profile) | Self::WorkerReliable(profile) => profile.bridge_quantum(),
        }
    }

    pub(super) fn bridge_stream_plan(
        self,
        supported: cpal::SupportedBufferSize,
        device_rate: u32,
        project_rate: u32,
    ) -> Result<Option<BridgeStreamPlan>, String> {
        let Some(quantum) = self.bridge_quantum() else {
            return Ok(None);
        };
        if device_rate == project_rate {
            let device_frames = bridge_callback_request(supported, u32::from(quantum), false)?;
            return Ok(Some(BridgeStreamPlan {
                device_frames,
                project_quantum: self.same_rate_quantum(device_frames.unwrap_or(quantum)),
                converting_device_rate: None,
            }));
        }
        // Choose a hardware buffer whose corresponding client duration fits Q
        // when supported; otherwise open the ordinary converting stream and
        // sub-slice physical callbacks into <= quantum frames.
        let cap = u64::from(quantum) * u64::from(device_rate) / u64::from(project_rate);
        let cap = cap.min(u64::from(quantum)) as u32;
        let device_frames = if cap == 0 {
            None
        } else {
            bridge_callback_request(supported, cap, true)?
        };
        Ok(Some(BridgeStreamPlan {
            device_frames,
            project_quantum: quantum,
            converting_device_rate: device_frames.map(|_| device_rate),
        }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NegotiatedBufferPlan {
    pub(super) hardware_buffer: Option<u32>,
    pub(super) bridge: Option<BridgeStreamPlan>,
}

pub(super) fn negotiate_output_buffer_plan(
    supported: cpal::SupportedBufferSize,
    requested_buffer: Option<u32>,
    kind: PreparedOutputKind,
    device_rate: u32,
    project_rate: u32,
) -> Result<NegotiatedBufferPlan, String> {
    let Some(req) = requested_buffer else {
        let bridge = kind.bridge_stream_plan(supported, device_rate, project_rate)?;
        let hardware_buffer = bridge.and_then(|plan| plan.device_frames.map(u32::from));
        return Ok(NegotiatedBufferPlan {
            hardware_buffer,
            bridge,
        });
    };
    let cpal::SupportedBufferSize::Range { min, max } = supported else {
        return Err("output device does not expose configurable buffer sizes".into());
    };
    if min == 0 || min > max {
        return Err("output device reported an invalid buffer size range".into());
    }
    if req < min || req > max {
        return Err(format!(
            "output device does not support {req} frame buffer (supported {min}..={max})"
        ));
    }
    let Some(quantum) = kind.bridge_quantum() else {
        return Ok(NegotiatedBufferPlan {
            hardware_buffer: Some(req),
            bridge: None,
        });
    };
    if device_rate == project_rate {
        if req <= u32::from(quantum) {
            let frames = u16::try_from(req)
                .map_err(|_| "plugin callback size exceeds its supported range".to_owned())?;
            return Ok(NegotiatedBufferPlan {
                hardware_buffer: Some(req),
                bridge: Some(BridgeStreamPlan {
                    device_frames: Some(frames),
                    project_quantum: kind.same_rate_quantum(frames),
                    converting_device_rate: None,
                }),
            });
        }
        // Larger user-requested buffer (e.g. 512 or 1024): open hardware at `req`
        // and sub-slice each physical callback into `<= quantum` plugin quanta.
        return Ok(NegotiatedBufferPlan {
            hardware_buffer: Some(req),
            bridge: Some(BridgeStreamPlan {
                device_frames: None,
                project_quantum: quantum,
                converting_device_rate: None,
            }),
        });
    }
    let cap = (u64::from(quantum) * u64::from(device_rate) / u64::from(project_rate))
        .min(u64::from(quantum));
    let fits_single_quantum = cap > 0 && u64::from(req) <= cap;
    let device_frames = if fits_single_quantum {
        Some(
            u16::try_from(req)
                .map_err(|_| "plugin callback size exceeds its supported range".to_owned())?,
        )
    } else {
        None
    };
    Ok(NegotiatedBufferPlan {
        hardware_buffer: Some(req),
        bridge: Some(BridgeStreamPlan {
            device_frames,
            project_quantum: quantum,
            converting_device_rate: device_frames.map(|_| device_rate),
        }),
    })
}

/// Worker-owned native output. Only take_client() may deliver its UI endpoint;
/// configure the virgin publication Root before that one-way boundary.
pub struct WorkerPreparedOutput {
    pub(super) _stream: lifecycle::StreamOwner,
    pub publication: prepared::WorkerControl,
    pub(super) client: Option<prepared::Client>,
    pub(super) action_outcomes: Option<prepared::ActionOutcomeReader>,
    pub sample_rate: u32,
    /// Explicitly configured hardware buffer size in frames, if fixed at open.
    pub buffer_size_frames: Option<u32>,
    pub label: String,
    pub spectrum_error: Option<String>,
    /// Default route this output opened on, when the backend reported it.
    /// Compare with [`crate::OutputRouteWatch`] to follow route changes.
    pub route: Option<crate::OutputRoute>,
}
impl WorkerPreparedOutput {
    /// Blocking device setup, intended only for the existing lifecycle worker.
    pub fn open() -> Result<Self, String> {
        Self::open_with_profile(WorkerOutputProfile::DeviceDefault)
    }
    /// Select before opening/exposing the actual backend. Never call this as a
    /// hidden device reconfiguration during insertion or Play.
    pub fn open_with_profile(profile: WorkerOutputProfile) -> Result<Self, String> {
        open_prepared(
            None,
            lifecycle::Lease::acquire()?,
            PreparedOutputKind::Worker(profile),
        )?
        .into_worker()
    }
    /// Open an output with bounded action outcomes selected before native
    /// callback exposure, including streamed playback.
    pub fn open_with_reliable_action_outcomes(
        profile: WorkerOutputProfile,
    ) -> Result<Self, String> {
        open_prepared(
            None,
            lifecycle::Lease::acquire()?,
            PreparedOutputKind::WorkerReliable(profile),
        )?
        .into_worker()
    }
    /// Take the unique observer; it can outlive this output and its client.
    pub fn take_action_outcomes(&mut self) -> Option<prepared::ActionOutcomeReader> {
        self.action_outcomes.take()
    }
    pub fn take_client(&mut self) -> Option<prepared::Client> {
        let mut client = self.client.take()?;
        if !client.activate() {
            self.client = Some(client);
            return None;
        }
        Some(client)
    }
}
