//! Native modulator configuration codecs. Runtime phase and route ownership
//! belong to the prepared graph.
pub mod adsr;
pub mod ahd_release;
pub mod audio_rate;
pub mod button;
pub mod buttons;
pub mod curve;
pub mod envelope_follower;
pub mod lfo;
pub mod macro_four;
pub mod macro_value;
pub mod math;
pub mod mix;
pub mod note_counter;
pub mod note_snapshots;
pub mod ramp;
pub mod random_hold;
pub mod registry;
pub mod steps;

#[cfg(test)]
mod tests {
    use super::{lfo, random_hold};
    use hex_lattice::ModulationSourceId;
    use hex_lattice_contract::NativeDeviceState;

    #[test]
    fn saved_voice_oscillators_keep_shared_payloads_and_require_a_note_trigger() {
        let id = ModulationSourceId::new(1).unwrap();
        let change_version = |state: NativeDeviceState, version| {
            NativeDeviceState::new(state.type_id(), version, state.payload().to_vec()).unwrap()
        };
        for trigger in [
            lfo::Trigger::Note,
            lfo::Trigger::RandomNote,
            lfo::Trigger::Song,
        ] {
            let settings = lfo::Settings {
                trigger,
                ..Default::default()
            };
            let shared = settings.encode().unwrap();
            assert_eq!(shared.state_version(), 4);
            assert_eq!(lfo::Settings::decode(&shared).unwrap(), settings);
            assert!(
                !settings
                    .prepare(id, 48000, 120., 120.)
                    .unwrap()
                    .is_per_voice()
            );
            let saved = change_version(shared, 5);
            let restored = lfo::Settings::decode(&saved);
            if trigger == lfo::Trigger::Song {
                assert!(restored.is_err());
            } else {
                let restored = restored.expect("saved per-voice LFO");
                assert_eq!(restored.encode().unwrap(), saved);
                assert!(
                    restored
                        .prepare(id, 48000, 120., 120.)
                        .unwrap()
                        .is_per_voice()
                );
            }
        }
        for trigger in [
            random_hold::Trigger::Note,
            random_hold::Trigger::Song,
            random_hold::Trigger::Free,
        ] {
            let settings = random_hold::Settings {
                trigger,
                slew: 0.25,
                ..Default::default()
            };
            let shared = settings.encode().unwrap();
            assert_eq!(shared.state_version(), 2);
            assert_eq!(random_hold::Settings::decode(&shared).unwrap(), settings);
            assert!(!settings.prepare(id, 48000).unwrap().is_per_voice());
            let saved = change_version(shared, 3);
            let restored = random_hold::Settings::decode(&saved);
            if trigger != random_hold::Trigger::Note {
                assert!(restored.is_err());
            } else {
                let restored = restored.expect("saved per-voice Random");
                assert_eq!(restored.encode().unwrap(), saved);
                assert!(restored.prepare(id, 48000).unwrap().is_per_voice());
            }
        }
    }
}
