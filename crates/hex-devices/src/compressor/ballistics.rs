//! Configurable dB-domain attack and release ballistics curves for `hex.compressor`.
//!
//! ## Timing semantics
//! For all fixed-response curves in this module, the displayed attack/release
//! time `T` is calibrated to reach **90%** of a stationary gain transition:
//! - **Exponential**: `f(t) = 1 - exp(-t / tau)` with `tau = T / ln(10)`.
//! - **Linear**: constant dB-domain slew rate calibrated against a **12 dB**
//!   reference excursion (`rate = 12 dB / T`), clamped against overshoot.
//! - **Fast Start**: `f(u) = ln(1 + 24 * u) / ln(25)` normalized by
//!   `u90 = (25^0.9 - 1) / 24` (`total_duration = T / u90`).
//! - **Slow Start**: `f(u) = u^3` normalized by `u90 = 0.9^(1/3)`.
//! - **S-Curve**: `f(u) = 3 * u^2 - 2 * u^3` normalized by the exact root
//!   `u90` where `3 * u90^2 - 2 * u90^3 = 0.9`.
//! - **Adaptive**: continuous dual-time-constant program-dependent envelope
//!   follower whose nominal timing scales with `T` while adapting continuously
//!   to excursion magnitude (attack) and sustained gain-reduction history
//!   (release).
//!
//! ## Legacy compatibility exception
//!
//! Saved v1–v4 projects (and instances with both Attack Curve and Release Curve
//! set to `Exponential`) preserve the original bit-exact v1–v4 detector-envelope
//! and 5 ms gain-smoothing path in [`super::CompressorRuntime`] so existing
//! projects render identically. Switching either curve away from `Exponential`
//! hands off continuously from the applied gain reduction into this dB-domain
//! ballistics stage with zero gain discontinuity.

use hex_lattice_contract::DeviceContractError;

/// Reference excursion in dB used to calibrate Linear slew-rate timing.
pub const LINEAR_REFERENCE_EXCURSION_DB: f64 = 12.0;

/// Maximum positive gain reduction tracked by the ballistics stage (dB).
const MAX_GR_DB: f64 = 120.0;

/// Exact normalized time `u90` where `ln(1 + 24 * u90) / ln(25) = 0.9`.
/// Computed as `(25^0.9 - 1) / 24`.
const U90_FAST_START: f64 = 0.713_312_149_606_610_4;

/// Exact normalized time `u90` where `u90^3 = 0.9` (`0.9^(1/3)`).
const U90_SLOW_START: f64 = 0.965_489_384_605_629_8;

/// Exact normalized time `u90` where `3 * u90^2 - 2 * u90^3 = 0.9`.
const U90_S_CURVE: f64 = 0.804_200_073_399_757_4;

/// Precomputed `1.0 / ln(25.0)` for `FastStart`.
const INV_LN_25: f64 = 0.310_667_467_279_806;

/// Independent attack/release ballistics curve shape.
///
/// Serialized using explicit stable IDs via [`Self::to_stable_id`] /
/// [`Self::from_stable_id`] so persistence never depends on UI dropdown order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum BallisticsCurve {
    #[default]
    Exponential = 0,
    Linear = 1,
    FastStart = 2,
    SlowStart = 3,
    SCurve = 4,
    Adaptive = 5,
}

impl BallisticsCurve {
    pub const ALL: [Self; 6] = [
        Self::Exponential,
        Self::Linear,
        Self::FastStart,
        Self::SlowStart,
        Self::SCurve,
        Self::Adaptive,
    ];

    pub const LABELS: &'static [&'static str] = &[
        "exponential",
        "linear",
        "fast start",
        "slow start",
        "s-curve",
        "adaptive",
    ];

    /// Stable serialized identifier (independent of UI ordering).
    #[inline]
    pub const fn to_stable_id(self) -> u32 {
        match self {
            Self::Exponential => 0,
            Self::Linear => 1,
            Self::FastStart => 2,
            Self::SlowStart => 3,
            Self::SCurve => 4,
            Self::Adaptive => 5,
        }
    }

    #[inline]
    pub const fn from_stable_id(id: u32) -> Result<Self, DeviceContractError> {
        match id {
            0 => Ok(Self::Exponential),
            1 => Ok(Self::Linear),
            2 => Ok(Self::FastStart),
            3 => Ok(Self::SlowStart),
            4 => Ok(Self::SCurve),
            5 => Ok(Self::Adaptive),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }

    #[inline]
    pub const fn from_choice(choice: u32) -> Result<Self, DeviceContractError> {
        Self::from_stable_id(choice)
    }

    #[inline]
    pub const fn to_choice(self) -> u32 {
        self.to_stable_id()
    }

    /// Lowercase Hex tooltip copy matching the specification.
    pub const fn tooltip(self) -> &'static str {
        match self {
            Self::Exponential => {
                "natural response. moves quickly at first and gradually settles toward the target."
            }
            Self::Linear => "changes gain at a constant db rate. predictable and mechanical.",
            Self::FastStart => "concentrates gain movement at the beginning of the response.",
            Self::SlowStart => {
                "starts gently and accelerates. preserves more of the initial transient during attack."
            }
            Self::SCurve => {
                "smooth acceleration and deceleration for gentle, organic gain movement."
            }
            Self::Adaptive => {
                "adjusts its response according to the dynamics and history of the input signal."
            }
        }
    }
}

/// Evaluate the mathematical normalized step response `f(u) in [0, 1]` for
/// `u in [0, 1]`. Shared by both the DSP ballistics stage and UI curve previews.
#[inline]
pub fn reference_step_response(curve: BallisticsCurve, u: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    match curve {
        // Scaled so `u = 0.7` reaches ~90% in preview space (matching finite curves'
        // visual pacing) while showing classic asymptotic settling.
        BallisticsCurve::Exponential => 1.0 - (-std::f64::consts::LN_10 * (u / 0.7)).exp(),
        BallisticsCurve::Linear => u,
        BallisticsCurve::FastStart => (1.0 + 24.0 * u).ln() * INV_LN_25,
        BallisticsCurve::SlowStart => u * u * u,
        BallisticsCurve::SCurve => u * u * (3.0 - 2.0 * u),
        // Illustrative dual-time-constant response: fast initial transient reaction
        // transitioning smoothly into a gentler program-dependent tail.
        BallisticsCurve::Adaptive => {
            let fast = 1.0 - (-4.5 * u).exp();
            let slow = 1.0 - (-1.4 * u).exp();
            let blend = u * u * (3.0 - 2.0 * u);
            (fast * (1.0 - 0.55 * blend) + slow * (0.55 * blend)).clamp(0.0, 1.0)
        }
    }
}

/// Exact inverse `u = f^-1(p)` for the three finite nonlinear shaping curves.
/// Guarantees exact C0 continuity (zero gain jump) when a target moves mid-curve
/// or when switching curves during active compression.
#[inline]
fn inverse_nonlinear(curve: BallisticsCurve, p: f64) -> f64 {
    let p = p.clamp(0.0, 1.0);
    match curve {
        BallisticsCurve::FastStart => ((25.0_f64.powf(p) - 1.0) / 24.0).clamp(0.0, 1.0),
        BallisticsCurve::SlowStart => p.cbrt().clamp(0.0, 1.0),
        BallisticsCurve::SCurve => {
            // Exact trigonometric root of 3u^2 - 2u^3 = p:
            // u = 0.5 - sin(asin(1 - 2p) / 3).
            let arg = (1.0 - 2.0 * p).clamp(-1.0, 1.0);
            (0.5 - (arg.asin() / 3.0).sin()).clamp(0.0, 1.0)
        }
        _ => p,
    }
}

/// Bounded preview curve derived directly from [`reference_step_response`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BallisticsCurvePreview {
    /// Normalized `[time_x, gain_y]` points in `[0, 1]^2`.
    /// - Attack moves from high gain (`y = 1`) down toward compressed gain (`y = 0`).
    /// - Release moves from compressed gain (`y = 0`) up toward unity gain (`y = 1`).
    pub points: [[f32; 2]; 33],
    /// Secondary illustrative trace for `Adaptive` (e.g. sustained vs transient).
    pub secondary: Option<[[f32; 2]; 33]>,
    /// True when the preview is illustrative because runtime response depends on signal history.
    pub illustrative: bool,
}

/// Sample a normalized attack or release response curve for UI display.
pub fn ballistics_curve_preview(
    curve: BallisticsCurve,
    is_release: bool,
) -> BallisticsCurvePreview {
    let map_y = |progress: f64| -> f32 {
        let p = progress.clamp(0.0, 1.0);
        if is_release {
            p as f32
        } else {
            (1.0 - p) as f32
        }
    };
    let points = std::array::from_fn(|index| {
        let u = index as f64 / 32.0;
        let progress = reference_step_response(curve, u);
        [u as f32, map_y(progress)]
    });
    if curve == BallisticsCurve::Adaptive {
        let secondary = std::array::from_fn(|index| {
            let u = index as f64 / 32.0;
            // Slower sustained-history curve alongside the quicker transient curve.
            let slow_progress = 1.0 - (-1.45 * u).exp();
            [u as f32, map_y(slow_progress)]
        });
        BallisticsCurvePreview {
            points,
            secondary: Some(secondary),
            illustrative: true,
        }
    } else {
        BallisticsCurvePreview {
            points,
            secondary: None,
            illustrative: false,
        }
    }
}

/// Sample-rate-independent one-pole coefficient reaching 90% in `time_ms`.
/// `tau = time / ln(10)`, `alpha = exp(-1 / (sample_rate * tau))`.
#[inline]
pub(super) fn exp_90_pole(sample_rate: u32, time_ms: f64) -> f64 {
    let sr = f64::from(sample_rate.max(1));
    let time_s = (time_ms * 0.001).max(1e-6);
    (-std::f64::consts::LN_10 / (sr * time_s))
        .exp()
        .clamp(0.0, 1.0 - 1e-12)
}

/// Precomputed per-sample coefficients for all 6 ballistics curve modes.
/// Recalculated only when `attack_ms`, `release_ms`, or `sample_rate` changes —
/// zero `exp()` or `ln()` calls inside the hot audio loop.
#[derive(Clone, Copy, Debug)]
pub struct BallisticsCoeffs {
    pub(super) exp_attack_alpha: f64,
    pub(super) exp_release_alpha: f64,
    pub(super) linear_attack_step_db: f64,
    pub(super) linear_release_step_db: f64,
    pub(super) fast_start_attack_du: f64,
    pub(super) fast_start_release_du: f64,
    pub(super) slow_start_attack_du: f64,
    pub(super) slow_start_release_du: f64,
    pub(super) s_curve_attack_du: f64,
    pub(super) s_curve_release_du: f64,
    pub(super) adaptive_attack_fast_alpha: f64,
    pub(super) adaptive_attack_slow_alpha: f64,
    pub(super) adaptive_release_fast_alpha: f64,
    pub(super) adaptive_release_slow_alpha: f64,
    pub(super) adaptive_slow_charge_alpha: f64,
    pub(super) adaptive_slow_decay_alpha: f64,
}

impl BallisticsCoeffs {
    pub fn new(sample_rate: u32, attack_ms: f32, release_ms: f32) -> Self {
        let mut coeffs = Self {
            exp_attack_alpha: 0.0,
            exp_release_alpha: 0.0,
            linear_attack_step_db: 0.0,
            linear_release_step_db: 0.0,
            fast_start_attack_du: 0.0,
            fast_start_release_du: 0.0,
            slow_start_attack_du: 0.0,
            slow_start_release_du: 0.0,
            s_curve_attack_du: 0.0,
            s_curve_release_du: 0.0,
            adaptive_attack_fast_alpha: 0.0,
            adaptive_attack_slow_alpha: 0.0,
            adaptive_release_fast_alpha: 0.0,
            adaptive_release_slow_alpha: 0.0,
            adaptive_slow_charge_alpha: 0.0,
            adaptive_slow_decay_alpha: 0.0,
        };
        coeffs.update_attack(sample_rate, attack_ms);
        coeffs.update_release(sample_rate, release_ms);
        coeffs
    }

    #[inline]
    pub fn update_attack(&mut self, sample_rate: u32, attack_ms: f32) {
        let ms = f64::from(attack_ms).clamp(0.1, 1_000.0);
        let samples = (f64::from(sample_rate.max(1)) * ms * 0.001).max(1e-6);
        self.exp_attack_alpha = exp_90_pole(sample_rate, ms);
        self.linear_attack_step_db = LINEAR_REFERENCE_EXCURSION_DB / samples;
        self.fast_start_attack_du = U90_FAST_START / samples;
        self.slow_start_attack_du = U90_SLOW_START / samples;
        self.s_curve_attack_du = U90_S_CURVE / samples;
        self.adaptive_attack_fast_alpha = exp_90_pole(sample_rate, (ms * 0.35).max(0.05));
        self.adaptive_attack_slow_alpha = exp_90_pole(sample_rate, ms * 1.75);
    }

    #[inline]
    pub fn update_release(&mut self, sample_rate: u32, release_ms: f32) {
        let ms = f64::from(release_ms).clamp(1.0, 2_000.0);
        let samples = (f64::from(sample_rate.max(1)) * ms * 0.001).max(1e-6);
        self.exp_release_alpha = exp_90_pole(sample_rate, ms);
        self.linear_release_step_db = LINEAR_REFERENCE_EXCURSION_DB / samples;
        self.fast_start_release_du = U90_FAST_START / samples;
        self.slow_start_release_du = U90_SLOW_START / samples;
        self.s_curve_release_du = U90_S_CURVE / samples;
        self.adaptive_release_fast_alpha = exp_90_pole(sample_rate, (ms * 0.35).max(5.0));
        self.adaptive_release_slow_alpha = exp_90_pole(sample_rate, (ms * 2.5).min(3_000.0));
        self.adaptive_slow_charge_alpha = exp_90_pole(sample_rate, (ms * 1.5).max(120.0));
        self.adaptive_slow_decay_alpha = exp_90_pole(sample_rate, (ms * 3.5).max(400.0));
    }
}

/// Stateful, continuously retargetable dB-domain gain-reduction ballistics stage.
///
/// Tracks positive gain reduction (`applied_gr_db >= 0.0`). Zero heap allocation,
/// `Copy`, real-time safe, monotonic for stationary targets, never overshoots,
/// and remains continuous across rapidly changing targets and live curve switches.
#[derive(Clone, Copy, Debug)]
pub struct GainBallistics {
    applied_gr_db: f64,
    anchor_gr_db: f64,
    phase_u: f64,
    direction: i8,
    last_target_gr_db: f64,
    last_curve: BallisticsCurve,
    adaptive_slow_gr_db: f64,
}

impl Default for GainBallistics {
    fn default() -> Self {
        Self::new()
    }
}

impl GainBallistics {
    pub const fn new() -> Self {
        Self {
            applied_gr_db: 0.0,
            anchor_gr_db: 0.0,
            phase_u: 0.0,
            direction: 0,
            last_target_gr_db: 0.0,
            last_curve: BallisticsCurve::Exponential,
            adaptive_slow_gr_db: 0.0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Current positive gain reduction in dB (`>= 0.0`).
    #[inline]
    pub fn applied_gr_db(&self) -> f64 {
        self.applied_gr_db
    }

    /// True when all internal ballistics states sit at exact zero.
    #[inline]
    pub fn is_quiescent(&self) -> bool {
        self.applied_gr_db == 0.0
            && self.adaptive_slow_gr_db == 0.0
            && self.direction == 0
            && self.phase_u == 0.0
    }

    /// Seed the ballistics stage from an already-applied gain reduction so
    /// switching from the legacy `(Exponential, Exponential)` path to custom
    /// curves introduces zero gain discontinuity.
    #[inline]
    pub fn sync_from_applied_gr(&mut self, applied_gr_db: f64, slow_history_db: f64) {
        let applied = if applied_gr_db.is_finite() {
            applied_gr_db.clamp(0.0, MAX_GR_DB)
        } else {
            0.0
        };
        let slow = if slow_history_db.is_finite() {
            slow_history_db.clamp(0.0, MAX_GR_DB)
        } else {
            applied
        };
        self.applied_gr_db = hex_dsp::flush_quiet(applied);
        self.anchor_gr_db = self.applied_gr_db;
        self.phase_u = 0.0;
        self.direction = 0;
        self.last_target_gr_db = self.applied_gr_db;
        self.adaptive_slow_gr_db = hex_dsp::flush_quiet(slow);
    }

    /// Advance one sample toward `target_gr_db` (positive dB of gain reduction).
    /// Returns the new positive applied gain reduction in dB.
    #[inline]
    pub fn process_sample(
        &mut self,
        target_gr_db: f64,
        attack_curve: BallisticsCurve,
        release_curve: BallisticsCurve,
        coeffs: &BallisticsCoeffs,
    ) -> f64 {
        let target = if target_gr_db.is_finite() {
            target_gr_db.clamp(0.0, MAX_GR_DB)
        } else {
            0.0
        };
        let current = self.applied_gr_db;
        let diff = target - current;

        let new_dir = if diff > 1e-12 {
            1_i8
        } else if diff < -1e-12 {
            -1_i8
        } else {
            0_i8
        };

        let next = if new_dir == 0 {
            self.direction = 0;
            self.anchor_gr_db = target;
            self.phase_u = 0.0;
            self.last_target_gr_db = target;
            target
        } else {
            let is_attack = new_dir > 0;
            let curve = if is_attack {
                attack_curve
            } else {
                release_curve
            };
            let next = match curve {
                BallisticsCurve::Exponential => {
                    let alpha = if is_attack {
                        coeffs.exp_attack_alpha
                    } else {
                        coeffs.exp_release_alpha
                    };
                    self.direction = new_dir;
                    self.anchor_gr_db = current;
                    self.phase_u = 0.0;
                    self.last_target_gr_db = target;
                    self.last_curve = curve;
                    alpha * current + (1.0 - alpha) * target
                }
                BallisticsCurve::Linear => {
                    let step = if is_attack {
                        coeffs.linear_attack_step_db
                    } else {
                        coeffs.linear_release_step_db
                    };
                    self.direction = new_dir;
                    self.anchor_gr_db = current;
                    self.phase_u = 0.0;
                    self.last_target_gr_db = target;
                    self.last_curve = curve;
                    if is_attack {
                        (current + step).min(target)
                    } else {
                        (current - step).max(target)
                    }
                }
                BallisticsCurve::FastStart
                | BallisticsCurve::SlowStart
                | BallisticsCurve::SCurve => {
                    let du = match (curve, is_attack) {
                        (BallisticsCurve::FastStart, true) => coeffs.fast_start_attack_du,
                        (BallisticsCurve::FastStart, false) => coeffs.fast_start_release_du,
                        (BallisticsCurve::SlowStart, true) => coeffs.slow_start_attack_du,
                        (BallisticsCurve::SlowStart, false) => coeffs.slow_start_release_du,
                        (BallisticsCurve::SCurve, true) => coeffs.s_curve_attack_du,
                        (BallisticsCurve::SCurve, false) => coeffs.s_curve_release_du,
                        _ => 1.0,
                    };
                    self.step_nonlinear(current, target, new_dir, curve, du)
                }
                BallisticsCurve::Adaptive => {
                    self.direction = new_dir;
                    self.anchor_gr_db = current;
                    self.phase_u = 0.0;
                    self.last_target_gr_db = target;
                    self.last_curve = curve;
                    if is_attack {
                        // Continuous urgency from excursion size: large sudden jumps
                        // tighten attack smoothly; small gentle changes stay relaxed.
                        let delta = (target - current).max(0.0);
                        let urgency = (delta / (delta + 6.0)).clamp(0.0, 1.0);
                        let alpha = coeffs.adaptive_attack_slow_alpha
                            + urgency
                                * (coeffs.adaptive_attack_fast_alpha
                                    - coeffs.adaptive_attack_slow_alpha);
                        alpha * current + (1.0 - alpha) * target
                    } else {
                        // Continuous program-dependent release from sustained history:
                        // isolated transient -> low slow/current ratio -> fast recovery;
                        // sustained compression -> high slow/current ratio -> slow recovery.
                        let sustained = if current > 1e-6 {
                            (self.adaptive_slow_gr_db / current).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let alpha = coeffs.adaptive_release_fast_alpha
                            + sustained
                                * (coeffs.adaptive_release_slow_alpha
                                    - coeffs.adaptive_release_fast_alpha);
                        alpha * current + (1.0 - alpha) * target
                    }
                }
            };
            if is_attack {
                next.clamp(current, target)
            } else {
                next.clamp(target, current)
            }
        };

        let next = hex_dsp::flush_quiet(next.clamp(0.0, MAX_GR_DB));
        self.applied_gr_db = next;

        // Continuously update slow program-dependent history every sample so
        // Adaptive mode stays warm even across attack/release and curve switches.
        let slow_alpha = if next > self.adaptive_slow_gr_db {
            coeffs.adaptive_slow_charge_alpha
        } else {
            coeffs.adaptive_slow_decay_alpha
        };
        self.adaptive_slow_gr_db =
            hex_dsp::flush_quiet(slow_alpha * self.adaptive_slow_gr_db + (1.0 - slow_alpha) * next);

        next
    }

    #[inline]
    fn step_nonlinear(
        &mut self,
        current: f64,
        target: f64,
        new_dir: i8,
        curve: BallisticsCurve,
        du: f64,
    ) -> f64 {
        let is_attack = new_dir > 0;
        let direction_changed = self.direction != new_dir;
        let anchor_invalid = if is_attack {
            self.anchor_gr_db > current || target <= self.anchor_gr_db
        } else {
            self.anchor_gr_db < current || target >= self.anchor_gr_db
        };

        if direction_changed || anchor_invalid || self.phase_u >= 1.0 {
            // Re-anchor cleanly from the exact current gain reduction.
            self.direction = new_dir;
            self.anchor_gr_db = current;
            self.phase_u = 0.0;
            self.last_target_gr_db = target;
            self.last_curve = curve;
        } else if (target - self.last_target_gr_db).abs() > 1e-12 || self.last_curve != curve {
            // Continuously retarget without jumping or stalling: align phase_u to
            // the exact fractional progress of `current` along `[anchor, target]`.
            let span = target - self.anchor_gr_db;
            if span.abs() > 1e-12 {
                let p = ((current - self.anchor_gr_db) / span).clamp(0.0, 1.0);
                self.phase_u = inverse_nonlinear(curve, p);
            } else {
                self.anchor_gr_db = current;
                self.phase_u = 0.0;
            }
            self.last_target_gr_db = target;
            self.last_curve = curve;
        }

        let next_u = (self.phase_u + du).min(1.0);
        let progress = reference_step_response(curve, next_u);
        let desired = self.anchor_gr_db + (target - self.anchor_gr_db) * progress;

        self.phase_u = next_u;
        if next_u >= 1.0 || (target - desired).abs() <= 1e-12 {
            self.direction = 0;
            self.anchor_gr_db = target;
            self.phase_u = 0.0;
            self.last_target_gr_db = target;
            target
        } else {
            desired
        }
    }
}
