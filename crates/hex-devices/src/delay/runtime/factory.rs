//! Prepared runtime factory and bounded tiered ring sizing for Delay.
use super::*;

const MAX_SECONDS: usize = 16;

/// Minimum assumed host tempo (BPM) when sizing static sync delay ring tiers.
const MIN_SYNC_TIER_BPM: f64 = 20.0;

pub struct Factory {
    pub(in crate::delay) settings: Settings,
    pub(in crate::delay) rate: u32,
    pub(in crate::delay) minimum_tempo_micro_bpm: u32,
    pub(in crate::delay) admitted: [bool; automation::COUNT],
}

impl Factory {
    /// Keep static tiers for short settings. Dynamic timing covers the
    /// entire live control range at every tempo in the prepared map.
    pub(in crate::delay) fn ring_seconds(&self) -> usize {
        let dynamic_timing = [
            TIME,
            RIGHT_TIME,
            LEFT_SYNC,
            RIGHT_SYNC,
            LEFT_DIVISION,
            RIGHT_DIVISION,
            LEFT_OFFSET,
            RIGHT_OFFSET,
            LINK,
            LFO_DELAY,
        ]
        .into_iter()
        .any(|id| automation::slot(id).is_some_and(|i| self.admitted[i]));
        if dynamic_timing {
            // At 64 BPM or above the longest sync tap (four beats with
            // +33.3% offset) fits within the five-second free-time maximum.
            // Full LFO depth can double either tap. Keep the original bound
            // for slower maps and clocks whose range is unknown.
            return if self.minimum_tempo_micro_bpm >= 64_000_000 {
                10
            } else {
                MAX_SECONDS
            };
        }
        if self.settings.flag(FREEZE) {
            return MAX_SECONDS;
        }
        let timing = automation::TimingControls::new(self.settings);
        let lfo_scale = 1.0 + f64::from(self.settings.value(LFO_DELAY)).abs();
        let divisions = [1.0_f64, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 16.0];
        let mut needed = 0.0_f64;
        for lane in 0..2 {
            let sync = if timing.link {
                timing.sync[0]
            } else {
                timing.sync[lane]
            };
            let base = if sync {
                let div_idx = if timing.link {
                    timing.division[0]
                } else {
                    timing.division[lane]
                } as usize;
                let offset = f64::from(timing.offset[lane]);
                (60.0 / MIN_SYNC_TIER_BPM)
                    * (divisions[div_idx.min(divisions.len() - 1)] / 4.0)
                    * (1.0 + offset.max(0.0) / 100.0)
            } else {
                let time_ms = if timing.link {
                    timing.time[0]
                } else {
                    timing.time[lane]
                };
                f64::from(time_ms) / 1000.0
            };
            needed = needed.max(base * lfo_scale);
        }
        match needed {
            s if s <= 1.0 => 1,
            s if s <= 2.0 => 2,
            s if s <= 4.0 => 4,
            s if s <= 8.0 => 8,
            _ => MAX_SECONDS,
        }
    }

    pub(in crate::delay) fn ring_len(&self) -> usize {
        self.rate as usize * self.ring_seconds() + 4
    }
}

impl PreparedOwnedProcessorRuntime for Factory {
    fn set_minimum_tempo_micro_bpm(&mut self, minimum: u32) {
        self.minimum_tempo_micro_bpm = minimum;
    }

    fn supports_parameter_automation(&self, id: hex_lattice_contract::ParameterId) -> bool {
        automation::slot(id).is_some_and(|i| self.admitted[i])
    }
    fn parameter_automation_descriptor(
        &self,
        id: hex_lattice_contract::ParameterId,
    ) -> Option<hex_lattice_contract::ParameterDescriptor> {
        self.supports_parameter_automation(id)
            .then(|| automation::descriptor(id))
            .flatten()
    }

    fn parameter_modulation_semantics(
        &self,
        id: hex_lattice_contract::ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        self.supports_parameter_automation(id)
            .then(|| automation::semantics(id))
            .flatten()
            .filter(|semantics| {
                semantics.modulation == hex_lattice_contract::ParameterModulation::SampleRate
            })
    }

    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn runtime_version(&self) -> u32 {
        2
    }
    fn declared_pair_bytes(&self) -> usize {
        std::mem::size_of::<Runtime>() + self.ring_len() * 2 * std::mem::size_of::<StereoFrame>()
    }
    fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
        let length = self.ring_len();
        let max_delay_frames = length.saturating_sub(4) as f64;
        let scalar = Scalar::new(self.settings, self.rate, self.admitted, max_delay_frames);
        let runtime = Runtime {
            settings: self.settings,
            rate: self.rate,
            ring: crate::transactional_ring::UndoTransactionalRing::try_new(length, [0.0; 2])?,
            primary: scalar,
            speculative: scalar,
            open: false,
            releasing: false,
            pristine: true,
            direct_commit: false,
        };
        if runtime.fixed_storage_pair_bytes() != Some(self.declared_pair_bytes()) {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }
        Ok(Box::new(runtime))
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Unbounded
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
}
