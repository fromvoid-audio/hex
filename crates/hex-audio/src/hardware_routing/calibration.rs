//! Deterministic impulse loopback latency calibration for hardware routes.

use super::admission::{HardwareLatencyAccounting, HardwareRouteAdmission};
use super::control::HardwareLoopbackControl;
use super::types::{
    DEFAULT_CALIBRATION_AMBIGUITY_RATIO, DEFAULT_CALIBRATION_CLIP_THRESHOLD,
    DEFAULT_CALIBRATION_IMPULSE_AMPLITUDE, DEFAULT_CALIBRATION_THRESHOLD,
    HardwareEndpointDescriptor, HardwareRouteError, HardwareRouteMode, HardwareRouteStatus,
    sanitize_finite,
};
use hex_lattice_contract::{
    HardwareAudioPortRef, MAX_HARDWARE_LATENCY_MS, hardware_latency_frames, hardware_ports_alias,
    is_supported_device_sample_rate,
};

/// Configuration for [`HardwareLoopbackCalibrator`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoopbackCalibrationConfig {
    pub sample_rate: u32,
    pub emit_frame: usize,
    pub max_window_frames: usize,
    pub impulse_amplitude: f32,
    pub detection_threshold: f32,
    pub clip_threshold: f32,
    pub ambiguity_ratio: f32,
    pub dual_polarity: bool,
}

impl LoopbackCalibrationConfig {
    /// Construct a validated default calibration configuration for `sample_rate`.
    pub fn for_sample_rate(
        sample_rate: u32,
        max_window_frames: usize,
    ) -> Result<Self, HardwareRouteError> {
        let cfg = Self {
            sample_rate,
            emit_frame: 0,
            max_window_frames,
            impulse_amplitude: DEFAULT_CALIBRATION_IMPULSE_AMPLITUDE,
            detection_threshold: DEFAULT_CALIBRATION_THRESHOLD,
            clip_threshold: DEFAULT_CALIBRATION_CLIP_THRESHOLD,
            ambiguity_ratio: DEFAULT_CALIBRATION_AMBIGUITY_RATIO,
            dual_polarity: true,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validate all calibration bounds and numerical invariants.
    pub fn validate(&self) -> Result<(), HardwareRouteError> {
        if !is_supported_device_sample_rate(self.sample_rate) {
            return Err(HardwareRouteError::InvalidSampleRate(self.sample_rate));
        }
        let max_supported = hardware_latency_frames(MAX_HARDWARE_LATENCY_MS, self.sample_rate)
            .map_err(|_| HardwareRouteError::InvalidSampleRate(self.sample_rate))?
            as usize;
        if self.max_window_frames == 0 || self.max_window_frames > max_supported {
            return Err(HardwareRouteError::InvalidCalibrationConfig(
                "max window frames must be within 1..=max hardware latency frames",
            ));
        }
        if self.emit_frame > max_supported {
            return Err(HardwareRouteError::InvalidCalibrationConfig(
                "emit frame exceeds supported latency window",
            ));
        }
        if !self.impulse_amplitude.is_finite()
            || self.impulse_amplitude <= 0.0
            || self.impulse_amplitude >= 1.0
        {
            return Err(HardwareRouteError::InvalidCalibrationConfig(
                "impulse amplitude must be finite and strictly inside (0.0, 1.0)",
            ));
        }
        if !self.detection_threshold.is_finite()
            || self.detection_threshold <= 0.0
            || self.detection_threshold >= self.impulse_amplitude
        {
            return Err(HardwareRouteError::InvalidCalibrationConfig(
                "detection threshold must be positive and below impulse amplitude",
            ));
        }
        if !self.clip_threshold.is_finite()
            || self.clip_threshold <= self.impulse_amplitude
            || self.clip_threshold > 1.0
        {
            return Err(HardwareRouteError::InvalidCalibrationConfig(
                "clip threshold must lie in (impulse_amplitude, 1.0]",
            ));
        }
        if !self.ambiguity_ratio.is_finite()
            || self.ambiguity_ratio <= 0.0
            || self.ambiguity_ratio > 1.0
        {
            return Err(HardwareRouteError::InvalidCalibrationConfig(
                "ambiguity ratio must lie in (0.0, 1.0]",
            ));
        }
        Ok(())
    }

    const fn pulse_len(&self) -> usize {
        if self.dual_polarity { 2 } else { 1 }
    }
}

/// Measured round-trip loopback calibration result.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoopbackCalibrationResult {
    pub measured_round_trip_frames: u32,
    pub measured_round_trip_ms: f32,
    pub peak_amplitude: f32,
    pub residual_frames: i32,
}

impl LoopbackCalibrationResult {
    /// Compute signed residual timing error (`measured - compensation`) after applying
    /// `compensation_frames`.
    pub fn residual_with_compensation(&self, compensation_frames: u32) -> i32 {
        (i64::from(self.measured_round_trip_frames) - i64::from(compensation_frames))
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    }

    /// Build a [`HardwareLatencyAccounting`] record applying this measured round-trip.
    pub fn to_latency_accounting(
        &self,
        sample_rate: u32,
        algorithmic_pdc_frames: u32,
        live_monitoring_latency_frames: u32,
        compensation_enabled: bool,
    ) -> Result<HardwareLatencyAccounting, HardwareRouteError> {
        HardwareLatencyAccounting::new(
            sample_rate,
            algorithmic_pdc_frames,
            self.measured_round_trip_frames,
            live_monitoring_latency_frames,
            compensation_enabled,
            false,
        )
    }
}

/// Deterministic zero-allocation-on-callback round-trip impulse loopback calibrator.
///
/// Preallocates its fixed capture buffers strictly on construction (control thread).
/// Emits a bounded single-sample or signed dual-polarity `[+A, -A]` pulse at exact
/// `emit_frame`, records incoming stereo return frames without allocating, and analyzes
/// correlation peaks while rejecting absent/silent, clipped, ambiguous, or out-of-window
/// returns.
pub struct HardwareLoopbackCalibrator {
    config: LoopbackCalibrationConfig,
    capture_left: Vec<f32>,
    capture_right: Vec<f32>,
    emitted_frames: usize,
    captured_frames: usize,
    max_return_abs: f32,
    overshoot_frames: usize,
}

impl HardwareLoopbackCalibrator {
    /// Prepare a calibrator after verifying route admission, feedback-guard safety, and
    /// active endpoint sample rate.
    pub fn new_for_route(
        config: LoopbackCalibrationConfig,
        send: &HardwareAudioPortRef,
        return_port: &HardwareAudioPortRef,
        feedback_guard_enabled: bool,
        discovered: &[HardwareEndpointDescriptor],
    ) -> Result<Self, HardwareRouteError> {
        config.validate()?;
        let _admission = HardwareRouteAdmission::admit_effect(
            send,
            return_port,
            config.sample_rate,
            feedback_guard_enabled,
            discovered,
        )?;
        Ok(Self::allocate_unchecked(config))
    }

    /// Prepare a calibrator gated on an active [`HardwareLoopbackControl`] route.
    ///
    /// Refuses calibration whenever the route is not `Active`, sample rate mismatches, or
    /// feedback guard blocks aliased ports.
    pub fn from_control(
        config: LoopbackCalibrationConfig,
        control: &HardwareLoopbackControl,
    ) -> Result<Self, HardwareRouteError> {
        config.validate()?;
        let id = control.identity();
        if id.mode == HardwareRouteMode::ExternalAudioEffect
            && id.feedback_guard_enabled
            && hardware_ports_alias(&id.send, &id.return_port)
        {
            return Err(HardwareRouteError::FeedbackGuardBlocked {
                port_id: id.send.port_id.clone(),
                channel_pair: id.send.channel_pair,
            });
        }
        let status = control.desired_status();
        if status != HardwareRouteStatus::Active {
            return Err(HardwareRouteError::CalibrationRouteUnavailable(status));
        }
        if control.expected_sample_rate() != config.sample_rate {
            return Err(HardwareRouteError::SampleRateMismatch {
                role: "calibration",
                expected_hz: config.sample_rate,
                actual_hz: control.expected_sample_rate(),
            });
        }
        Ok(Self::allocate_unchecked(config))
    }

    fn allocate_unchecked(config: LoopbackCalibrationConfig) -> Self {
        let overshoot_frames = config.max_window_frames.min(1_024);
        let total_capacity = config
            .emit_frame
            .saturating_add(config.max_window_frames)
            .saturating_add(overshoot_frames)
            .saturating_add(config.pulse_len());
        Self {
            config,
            capture_left: vec![0.0; total_capacity],
            capture_right: vec![0.0; total_capacity],
            emitted_frames: 0,
            captured_frames: 0,
            max_return_abs: 0.0,
            overshoot_frames,
        }
    }

    /// Minimum return frames required to cover `emit_frame + max_window_frames + pulse_len`.
    pub const fn required_capture_frames(&self) -> usize {
        self.config.emit_frame + self.config.max_window_frames + self.config.pulse_len()
    }

    /// Total preallocated capture buffer capacity (including out-of-window overshoot margin).
    pub fn total_capture_capacity(&self) -> usize {
        self.capture_left.len()
    }

    /// True once at least [`Self::required_capture_frames`] have been recorded.
    pub const fn is_capture_complete(&self) -> bool {
        self.captured_frames >= self.required_capture_frames()
    }

    /// Reset emission and capture cursors in-place with zero heap allocations.
    pub fn reset(&mut self) {
        self.capture_left.fill(0.0);
        self.capture_right.fill(0.0);
        self.emitted_frames = 0;
        self.captured_frames = 0;
        self.max_return_abs = 0.0;
    }

    /// Render the next send block on callback (zero heap allocations).
    ///
    /// Emits `[+A, -A]` at `emit_frame..=emit_frame + 1` when `dual_polarity` is enabled,
    /// or `[+A]` at `emit_frame` otherwise.
    pub fn render_send_block(&mut self, out_left: &mut [f32], out_right: &mut [f32]) {
        let frames = out_left.len().min(out_right.len());
        out_left[..frames].fill(0.0);
        out_right[..frames].fill(0.0);

        let block_start = self.emitted_frames;
        let emit_pos = self.config.emit_frame;
        let amp = self.config.impulse_amplitude;

        if emit_pos >= block_start && emit_pos < block_start + frames {
            let local = emit_pos - block_start;
            out_left[local] = amp;
            out_right[local] = amp;
        }
        if self.config.dual_polarity {
            let neg_pos = emit_pos + 1;
            if neg_pos >= block_start && neg_pos < block_start + frames {
                let local = neg_pos - block_start;
                out_left[local] = -amp;
                out_right[local] = -amp;
            }
        }
        self.emitted_frames = self.emitted_frames.saturating_add(frames);
    }

    /// Record the next hardware return block on callback into preallocated storage
    /// (zero heap allocations).
    pub fn record_return_block(&mut self, in_left: &[f32], in_right: &[f32]) {
        let frames = in_left.len().min(in_right.len());
        let capacity = self.capture_left.len();
        for i in 0..frames {
            if self.captured_frames >= capacity {
                break;
            }
            let l = sanitize_finite(in_left[i]);
            let r = sanitize_finite(in_right[i]);
            let peak = l.abs().max(r.abs());
            if peak > self.max_return_abs {
                self.max_return_abs = peak;
            }
            self.capture_left[self.captured_frames] = l;
            self.capture_right[self.captured_frames] = r;
            self.captured_frames += 1;
        }
    }

    /// Analyze captured return samples and report exact round-trip frames, milliseconds,
    /// peak correlation amplitude, and residual relative to `applied_compensation_frames`.
    pub fn analyze(
        &self,
        applied_compensation_frames: u32,
    ) -> Result<LoopbackCalibrationResult, HardwareRouteError> {
        let required = self.required_capture_frames();
        if self.captured_frames < required {
            return Err(HardwareRouteError::CalibrationIncomplete {
                captured_frames: self.captured_frames,
                required_frames: required,
            });
        }
        if self.max_return_abs >= self.config.clip_threshold {
            return Err(HardwareRouteError::CalibrationClippedReturn {
                peak: self.max_return_abs,
            });
        }

        let pulse_len = self.config.pulse_len();
        let search_start = self.config.emit_frame;
        let max_searchable = self
            .captured_frames
            .saturating_sub(pulse_len)
            .min(search_start + self.config.max_window_frames + self.overshoot_frames);

        if max_searchable < search_start {
            return Err(HardwareRouteError::CalibrationIncomplete {
                captured_frames: self.captured_frames,
                required_frames: required,
            });
        }

        let mut primary_idx = search_start;
        let mut primary_val = 0.0f32;
        for idx in search_start..=max_searchable {
            let score = self.correlation_score(idx);
            if score > primary_val {
                primary_val = score;
                primary_idx = idx;
            }
        }

        if primary_val < self.config.detection_threshold {
            return Err(HardwareRouteError::CalibrationNoReturnSignal {
                peak: primary_val,
                threshold: self.config.detection_threshold,
            });
        }

        // Reject ambiguous secondary peaks outside the immediate pulse correlation lobe.
        let exclusion_radius = if self.config.dual_polarity {
            2usize
        } else {
            1usize
        };
        let ambiguity_floor =
            (primary_val * self.config.ambiguity_ratio).max(self.config.detection_threshold);
        let mut secondary_idx: Option<usize> = None;
        let mut secondary_val = 0.0f32;
        for idx in search_start..=max_searchable {
            if idx.abs_diff(primary_idx) < exclusion_radius {
                continue;
            }
            let score = self.correlation_score(idx);
            if score >= ambiguity_floor && score > secondary_val {
                secondary_val = score;
                secondary_idx = Some(idx);
            }
        }
        if let Some(sec_idx) = secondary_idx {
            return Err(HardwareRouteError::CalibrationAmbiguousPeak {
                primary_frame: (primary_idx - search_start) as u32,
                secondary_frame: (sec_idx - search_start) as u32,
            });
        }

        let measured_round_trip_frames = (primary_idx - search_start) as u32;
        if measured_round_trip_frames > self.config.max_window_frames as u32 {
            return Err(HardwareRouteError::CalibrationOutOfRange {
                measured_frames: measured_round_trip_frames,
                max_frames: self.config.max_window_frames as u32,
            });
        }

        let measured_round_trip_ms = (f64::from(measured_round_trip_frames) * 1_000.0
            / f64::from(self.config.sample_rate)) as f32;
        let residual_frames = (i64::from(measured_round_trip_frames)
            - i64::from(applied_compensation_frames))
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;

        Ok(LoopbackCalibrationResult {
            measured_round_trip_frames,
            measured_round_trip_ms,
            peak_amplitude: primary_val,
            residual_frames,
        })
    }

    #[inline]
    fn correlation_score(&self, idx: usize) -> f32 {
        if self.config.dual_polarity {
            let l = 0.5 * (self.capture_left[idx] - self.capture_left[idx + 1]);
            let r = 0.5 * (self.capture_right[idx] - self.capture_right[idx + 1]);
            l.abs().max(r.abs())
        } else {
            self.capture_left[idx]
                .abs()
                .max(self.capture_right[idx].abs())
        }
    }
}
