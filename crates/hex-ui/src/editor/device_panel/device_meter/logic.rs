//! Pure post-device meter peak/dynamics tracking and readout formatting.
use std::time::Instant;

/// Live bar falloff rate in dB/s.
const LIVE_DECAY_DB_PER_SEC: f32 = 12.0;
/// Brief hold before the realtime tooltip peak begins decaying so transients
/// remain legible.
const TOOLTIP_PEAK_HOLD_SECONDS: f32 = 0.5;
/// Slow falloff rate in dB/s for the realtime tooltip peak readout.
const TOOLTIP_DECAY_DB_PER_SEC: f32 = 6.0;
/// -70 dBFS floor below which a decaying tooltip peak snaps to silence.
const TOOLTIP_FLOOR_AMPLITUDE: f32 = 0.000_316_227_76;
/// -100 dBFS floor below which decaying live levels snap to exact zero so
/// sustained silence settles cleanly without subnormal decay.
const LIVE_FLOOR_AMPLITUDE: f32 = 1.0e-5;

pub(crate) struct MeterState {
    pub(in crate::editor::device_panel) device_type: Option<hex_lattice_contract::DeviceTypeId>,
    pub(super) input_level: f32,
    pub(in crate::editor::device_panel) levels: [f32; 2],
    pub(super) held: [f32; 2],
    pub(super) tooltip_peaks: [f32; 2],
    tooltip_hold_remaining: [f32; 2],
    pub(super) updated: Instant,
    dynamics: hex_engine::DynamicsMeter,
    dynamics_routing: Option<u32>,
    pub(super) dynamics_updated: Instant,
    pub(super) last_source: Option<usize>,
}
impl Default for MeterState {
    fn default() -> Self {
        Self {
            device_type: None,
            input_level: 0.0,
            levels: [0.0; 2],
            held: [0.0; 2],
            tooltip_peaks: [0.0; 2],
            tooltip_hold_remaining: [0.0; 2],
            updated: Instant::now(),
            dynamics: Default::default(),
            dynamics_routing: None,
            dynamics_updated: Instant::now(),
            last_source: None,
        }
    }
}

impl MeterState {
    pub(super) fn attach(
        &mut self,
        device_type: hex_lattice_contract::DeviceTypeId,
        has_source: bool,
    ) {
        if self.device_type != Some(device_type) || !has_source {
            self.input_level = 0.0;
            self.levels = [0.0; 2];
            self.held = [0.0; 2];
            self.tooltip_peaks = [0.0; 2];
            self.tooltip_hold_remaining = [0.0; 2];
            self.dynamics = Default::default();
            self.dynamics_routing = None;
            self.last_source = None;
        }
        self.device_type = Some(device_type);
    }

    /// Fold one drained callback input peak into the live input meter using
    /// the same -12 dB/s falloff as the stereo output bars.
    pub(super) fn record_input(&mut self, peak: f32, playing: bool, elapsed: f32) {
        let elapsed = if elapsed.is_finite() && elapsed > 0.0 {
            elapsed
        } else {
            0.0
        };
        let peak = if peak.is_finite() && peak > 0.0 {
            peak
        } else {
            0.0
        };
        let live_decay = 10.0_f32.powf(-LIVE_DECAY_DB_PER_SEC * elapsed / 20.0);
        self.input_level = if playing {
            let next = peak.max(self.input_level * live_decay);
            if peak == 0.0 && next < LIVE_FLOOR_AMPLITUDE {
                0.0
            } else {
                next
            }
        } else {
            0.0
        };
    }

    /// Fold one drained callback reading into the display. Live bar levels
    /// decay at -12 dB/s while playing; realtime tooltip peaks hold briefly
    /// then decay slowly at -6 dB/s so changing levels stay legible; held peaks
    /// keep the loudest observed value until acknowledged.
    pub(super) fn record(&mut self, peaks: [f32; 2], playing: bool, healthy: bool, elapsed: f32) {
        let elapsed = if elapsed.is_finite() && elapsed > 0.0 {
            elapsed
        } else {
            0.0
        };
        let live_decay = 10.0_f32.powf(-LIVE_DECAY_DB_PER_SEC * elapsed / 20.0);
        for (index, peak) in peaks.into_iter().enumerate() {
            let valid_peak = if peak.is_finite() && peak > 0.0 {
                peak
            } else {
                0.0
            };
            self.levels[index] = if playing {
                let next = valid_peak.max(self.levels[index] * live_decay);
                if valid_peak == 0.0 && next < LIVE_FLOOR_AMPLITUDE {
                    0.0
                } else {
                    next
                }
            } else {
                0.0
            };
            // Drain the final valid transient even when Pause/Stop wins before
            // the next UI refresh; only the live fills depend on transport state.
            if healthy {
                self.held[index] = self.held[index].max(peak);
                update_tooltip_peak(
                    &mut self.tooltip_peaks[index],
                    &mut self.tooltip_hold_remaining[index],
                    peak,
                    elapsed,
                );
            } else {
                self.tooltip_peaks[index] = 0.0;
                self.tooltip_hold_remaining[index] = 0.0;
            }
        }
    }

    /// A click acknowledges the meter: held peaks (including an overload line
    /// at the top) and any decaying tooltip readout clear immediately. Live
    /// bar levels remain driven by the signal.
    pub(super) fn acknowledge(&mut self) -> bool {
        let changed = self.held != [0.0; 2]
            || self.tooltip_peaks != [0.0; 2]
            || self.tooltip_hold_remaining != [0.0; 2];
        self.held = [0.0; 2];
        self.tooltip_peaks = [0.0; 2];
        self.tooltip_hold_remaining = [0.0; 2];
        changed
    }

    pub(super) fn is_decaying(&self) -> bool {
        self.tooltip_peaks[0] > 0.0 || self.tooltip_peaks[1] > 0.0
    }

    pub(super) fn update_dynamics(
        &mut self,
        routing: Option<u32>,
        reading: Option<hex_engine::DynamicsMeter>,
        playing: bool,
        elapsed_seconds: f32,
    ) -> Option<hex_engine::DynamicsMeter> {
        if self.dynamics_routing != routing {
            self.dynamics.reduction_db = [0.0; 2];
            self.dynamics.clipped = false;
            self.dynamics.post_input_peak = 0.0;
            self.dynamics_routing = routing;
        }
        let elapsed_seconds = if elapsed_seconds.is_finite() && elapsed_seconds > 0.0 {
            elapsed_seconds
        } else {
            0.0
        };
        let decay = 24.0 * elapsed_seconds;
        let peak = reading.unwrap_or_default().post_input_peak;
        let peak = if peak.is_finite() && peak > 0.0 {
            peak
        } else {
            0.0
        };
        self.dynamics.post_input_peak = if playing {
            let next = peak
                .max(self.dynamics.post_input_peak * 10.0_f32.powf(-12.0 * elapsed_seconds / 20.0));
            if peak == 0.0 && next < LIVE_FLOOR_AMPLITUDE {
                0.0
            } else {
                next
            }
        } else {
            0.0
        };
        for (held, peak) in self
            .dynamics
            .reduction_db
            .iter_mut()
            .zip(reading.unwrap_or_default().reduction_db)
        {
            let peak = if peak.is_finite() && peak > 0.0 {
                peak
            } else {
                0.0
            };
            *held = if playing {
                peak.max((*held - decay).max(0.0))
            } else {
                0.0
            };
        }
        self.dynamics.clipped = reading.is_some_and(|value| value.clipped);
        routing.map(|_| self.dynamics)
    }
}

fn update_tooltip_peak(current: &mut f32, hold_remaining: &mut f32, peak: f32, elapsed: f32) {
    let valid_peak = if peak.is_nan() || peak < 0.0 {
        0.0
    } else {
        peak
    };
    if valid_peak > 0.0 && valid_peak >= *current {
        *current = valid_peak;
        *hold_remaining = TOOLTIP_PEAK_HOLD_SECONDS;
        return;
    }
    let decay_elapsed = if *hold_remaining > elapsed {
        *hold_remaining -= elapsed;
        0.0
    } else {
        let leftover = elapsed - *hold_remaining;
        *hold_remaining = 0.0;
        leftover
    };
    let decayed = if decay_elapsed > 0.0 {
        if current.is_infinite() {
            0.0
        } else {
            let next = *current * 10.0_f32.powf(-TOOLTIP_DECAY_DB_PER_SEC * decay_elapsed / 20.0);
            if next < TOOLTIP_FLOOR_AMPLITUDE {
                0.0
            } else {
                next
            }
        }
    } else {
        *current
    };
    if valid_peak > decayed {
        *current = valid_peak;
        *hold_remaining = TOOLTIP_PEAK_HOLD_SECONDS;
    } else {
        *current = decayed;
    }
}

pub(super) fn tooltip_text(
    live: [f32; 2],
    held: [f32; 2],
    input_trim: f32,
    output_trim: f32,
) -> String {
    let mut tooltip = format!(
        "output peak l {} · r {} dbfs\nheld peak l {} · r {} dbfs",
        peak_db(live[0]),
        peak_db(live[1]),
        peak_db(held[0]),
        peak_db(held[1]),
    );
    if input_trim != 0.0 || output_trim != 0.0 {
        tooltip.push_str(&format!(
            "\ntrim in {input_trim:+.2} db · out {output_trim:+.2} db"
        ));
    }
    tooltip.push_str("\nclick to clear peaks");
    tooltip
}

fn peak_db(peak: f32) -> String {
    if peak == f32::INFINITY {
        "+∞".to_owned()
    } else if peak > 0.0 {
        let db = 20.0 * peak.log10();
        if db.abs() < 0.005 {
            "0.00".to_owned()
        } else {
            format!("{db:.2}")
        }
    } else {
        "−∞".to_owned()
    }
}

#[cfg(all(test, feature = "ui-unit-tier"))]
mod tests {
    use super::*;

    #[test]
    fn peak_labels_include_infinity_symbols() {
        assert_eq!(peak_db(f32::INFINITY), "+∞");
        for value in [f32::NEG_INFINITY, f32::NAN, 0.0, -1.0] {
            assert_eq!(peak_db(value), "−∞");
        }
        assert_eq!(peak_db(1.0), "0.00");
        assert_eq!(peak_db(0.9999), "0.00");
        assert_eq!(peak_db(0.1), "-20.00");
    }

    #[test]
    fn tooltip_peaks_attack_immediately_hold_briefly_and_decay_slowly_to_silence() {
        let mut state = MeterState::default();
        // Transient jumps immediately on both channels.
        state.record([1.0, 0.5], true, true, 0.0);
        assert_eq!(state.tooltip_peaks, [1.0, 0.5]);
        assert_eq!(state.held, [1.0, 0.5]);
        assert!(state.is_decaying());

        // During the hold window, quiet blocks keep the transient readable while
        // the live bar already falls faster.
        state.record([0.0, 0.0], true, true, 0.25);
        assert_eq!(state.tooltip_peaks, [1.0, 0.5]);
        assert!(state.levels[0] < 0.8);

        // Once hold expires (0.25s remaining + 1.0s decay), tooltip peaks decay
        // at -6 dB/s (half the bar's -12 dB/s rate).
        state.record([0.0, 0.0], true, true, 1.25);
        let expected_decay = 10.0_f32.powf(-TOOLTIP_DECAY_DB_PER_SEC / 20.0);
        assert!((state.tooltip_peaks[0] - expected_decay).abs() < 1e-5);
        assert!((state.tooltip_peaks[1] - 0.5 * expected_decay).abs() < 1e-5);
        assert_eq!(state.held, [1.0, 0.5], "held peak stays latched");

        // A louder transient mid-decay jumps immediately and restarts the hold.
        state.record([0.8, 0.0], true, true, 0.016);
        assert_eq!(state.tooltip_peaks[0], 0.8);
        state.record([0.0, 0.0], true, true, 0.4);
        assert_eq!(state.tooltip_peaks[0], 0.8);

        // Extended silence decays cleanly to zero below the -70 dBFS floor,
        // even after transport stops.
        state.record([0.0, 0.0], false, true, 20.0);
        assert_eq!(state.tooltip_peaks, [0.0, 0.0]);
        assert!(!state.is_decaying());
        assert_eq!(state.held, [1.0, 0.5]);
    }

    #[test]
    fn tooltip_peaks_handle_invalid_values_faults_and_acknowledgement() {
        let mut state = MeterState::default();
        state.record([f32::INFINITY, 0.5], true, true, 0.0);
        assert_eq!(state.tooltip_peaks, [f32::INFINITY, 0.5]);
        // NaN and negative samples must not poison the tracker; +∞ clears once hold expires.
        state.record(
            [f32::NAN, -1.0],
            true,
            true,
            TOOLTIP_PEAK_HOLD_SECONDS + 0.1,
        );
        assert_eq!(state.tooltip_peaks[0], 0.0);
        assert!(state.tooltip_peaks[1] > 0.0 && state.tooltip_peaks[1] < 0.5);

        // Render faults clear live tooltip peaks without inventing stale levels.
        state.record([0.0, 0.0], false, false, 0.016);
        assert_eq!(state.tooltip_peaks, [0.0, 0.0]);
        assert!(!state.is_decaying());

        // Acknowledgement clears both held and decaying tooltip peaks.
        state.record([0.5, 0.25], true, true, 0.0);
        assert!(state.acknowledge());
        assert_eq!(state.held, [0.0, 0.0]);
        assert_eq!(state.tooltip_peaks, [0.0, 0.0]);
        assert!(!state.acknowledge());
    }

    #[test]
    fn tooltip_text_reports_live_decaying_peak_held_peak_and_optional_trim() {
        assert_eq!(
            tooltip_text([0.1, 0.0], [1.0, 0.5], 0.0, 0.0),
            "output peak l -20.00 · r −∞ dbfs\nheld peak l 0.00 · r -6.02 dbfs\nclick to clear peaks"
        );
        assert_eq!(
            tooltip_text([0.5, 0.5], [1.0, 1.0], -3.0, 1.5),
            "output peak l -6.02 · r -6.02 dbfs\nheld peak l 0.00 · r 0.00 dbfs\ntrim in -3.00 db · out +1.50 db\nclick to clear peaks"
        );
    }

    #[test]
    fn compatible_handoff_preserves_peaks_and_replacement_or_missing_source_clears_them() {
        let mut state = MeterState::default();
        let kind = hex_lattice_contract::DeviceTypeId::from_static("hex.effect.utility");
        state.attach(kind, true);
        state.levels = [0.25, 0.5];
        state.held = [0.5, 1.0];
        state.tooltip_peaks = [0.4, 0.8];
        state.tooltip_hold_remaining = [0.3, 0.4];
        state.attach(kind, true);
        assert_eq!(state.levels, [0.25, 0.5]);
        assert_eq!(state.held, [0.5, 1.0]);
        assert_eq!(state.tooltip_peaks, [0.4, 0.8]);
        let replacement = hex_lattice_contract::DeviceTypeId::from_static("hex.effect.saturator");
        state.attach(replacement, true);
        assert_eq!(state.levels, [0.0; 2]);
        assert_eq!(state.held, [0.0; 2]);
        assert_eq!(state.tooltip_peaks, [0.0; 2]);
        assert_eq!(state.tooltip_hold_remaining, [0.0; 2]);
        state.levels = [0.25; 2];
        state.held = [0.5; 2];
        state.tooltip_peaks = [0.4; 2];
        state.attach(replacement, false);
        assert_eq!(state.levels, [0.0; 2]);
        assert_eq!(state.held, [0.0; 2]);
        assert_eq!(state.tooltip_peaks, [0.0; 2]);
    }

    #[test]
    fn dynamics_clear_and_reseed_when_audible_routing_changes_or_disappears() {
        let mut state = MeterState::default();
        let left_right = hex_engine::DynamicsMeter {
            reduction_db: [12.0, 8.0],
            clipped: true,
            post_input_peak: 0.75,
        };
        assert_eq!(
            state.update_dynamics(Some(0), Some(left_right), true, 0.0),
            Some(left_right)
        );

        assert_eq!(
            state.update_dynamics(Some(1), None, true, 0.0),
            Some(Default::default())
        );
        let mid_side = hex_engine::DynamicsMeter {
            reduction_db: [3.0, 5.0],
            clipped: false,
            post_input_peak: 0.0,
        };
        assert_eq!(
            state.update_dynamics(Some(1), Some(mid_side), true, 0.0),
            Some(mid_side)
        );

        assert_eq!(state.update_dynamics(None, None, true, 0.0), None);
        assert_eq!(
            state.update_dynamics(Some(0), None, true, 0.0),
            Some(Default::default())
        );
    }

    #[test]
    fn input_level_decays_smoothly_while_playing_and_resets_on_stop_or_disconnect() {
        let mut state = MeterState::default();
        let kind = hex_lattice_contract::DeviceTypeId::from_static("hex.compressor");
        state.attach(kind, true);
        state.last_source = Some(42);
        state.record_input(0.8, true, 0.0);
        assert_eq!(state.input_level, 0.8);

        // An empty 120 Hz frame decays smoothly rather than flashing to zero.
        state.record_input(0.0, true, 1.0 / 120.0);
        assert!(state.input_level > 0.78 && state.input_level < 0.8);

        // Invalid readings never poison the level, and sustained silence settles to zero.
        state.record_input(f32::NAN, true, 0.0);
        assert!(state.input_level > 0.78);
        state.record_input(0.0, true, 20.0);
        assert_eq!(state.input_level, 0.0);

        // Stop snaps immediately to zero.
        state.record_input(0.5, true, 0.0);
        assert_eq!(state.input_level, 0.5);
        state.record_input(0.0, false, 0.001);
        assert_eq!(state.input_level, 0.0);

        // Losing source or replacing device type clears input_level and last_source.
        state.record_input(0.5, true, 0.0);
        state.attach(kind, false);
        assert_eq!(state.input_level, 0.0);
        assert_eq!(state.last_source, None);
    }
}
