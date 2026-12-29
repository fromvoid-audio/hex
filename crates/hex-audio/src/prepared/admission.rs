//! One admission word for publication, native epoch, recording and native input actors.
//! Callback completion clears only its publication bit. No wait or lock exists.
use std::sync::atomic::{AtomicU8, Ordering};
const PUBLICATION: u8 = 1;
const GAIN: u8 = 2;
const MIDI: u8 = 4;
const NATIVE_EPOCH: u8 = 8;
const NATIVE_INPUT: u8 = 16;
const VST3_INPUT: u8 = 32;
/// The callback holds the running take, so a compatible graph can carry it on.
const MIDI_RUNNING: u8 = 64;
const PARAMETER_INPUT: u8 = NATIVE_INPUT | VST3_INPUT;

/// Native latches and VST3 points have independent callback channels. An
/// exclusive editor capture reserves both until its original reader retires.
#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum ParameterInputOwner {
    Native = NATIVE_INPUT,
    Vst3 = VST3_INPUT,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Editor = PARAMETER_INPUT,
}

const RUNNING_TAKE: u8 = MIDI | MIDI_RUNNING;

#[derive(Default)]
pub(super) struct PublicationAdmission(AtomicU8);
impl PublicationAdmission {
    pub(super) fn load(&self, order: Ordering) -> bool {
        self.0.load(order) & PUBLICATION != 0
    }
    pub(super) fn store(&self, value: bool, order: Ordering) {
        if value {
            self.0.fetch_or(PUBLICATION, order);
        } else {
            self.0.fetch_and(!PUBLICATION, order);
        }
    }
    pub(super) fn reserve_exclusive_publication(&self) -> bool {
        self.0
            .compare_exchange(0, PUBLICATION, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
    pub(super) fn reserve_publication(&self) -> bool {
        self.reserve_playback(false)
    }
    pub(super) fn reserve_playback(&self, recording_loop: bool) -> bool {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                let exclusive = if recording_loop {
                    current & !(GAIN | NATIVE_INPUT)
                } else {
                    current
                };
                matches!(exclusive, 0 | RUNNING_TAKE).then_some(current | PUBLICATION)
            })
            .is_ok()
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn reserve_native_epoch(&self) -> bool {
        self.0
            .compare_exchange(0, NATIVE_EPOCH, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
    pub(super) fn release_native_epoch(&self) {
        self.0.fetch_and(!NATIVE_EPOCH, Ordering::Release);
    }
    pub(super) fn reserve_native_epoch_publication(&self) -> bool {
        self.0
            .compare_exchange(
                NATIVE_EPOCH,
                NATIVE_EPOCH | PUBLICATION,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
    pub(super) fn reserve_gain(&self) -> bool {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current & (PUBLICATION | NATIVE_EPOCH | GAIN) == 0).then_some(current | GAIN)
            })
            .is_ok()
    }
    pub(super) fn reserve_legacy_gain(&self) -> bool {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current & (GAIN | NATIVE_EPOCH) == 0).then_some(current | GAIN)
            })
            .is_ok()
    }
    pub(super) fn recording_active(&self) -> bool {
        self.0.load(Ordering::Acquire) & (GAIN | MIDI | PARAMETER_INPUT) != 0
    }
    pub(super) fn reserve_parameter_input(&self, owner: ParameterInputOwner) -> bool {
        let mask = owner as u8;
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current & (PUBLICATION | NATIVE_EPOCH | mask) == 0).then_some(current | mask)
            })
            .is_ok()
    }
    pub(super) fn parameter_input_finished(&self, owner: ParameterInputOwner) {
        self.0.fetch_and(!(owner as u8), Ordering::Release);
    }
    pub(super) fn reserve_midi(&self) -> bool {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current & (PUBLICATION | NATIVE_EPOCH | MIDI) == 0).then_some(current | MIDI)
            })
            .is_ok()
    }
    /// Callback only, before the take's terminal receipt can reach control.
    pub(super) fn midi_running(&self) {
        self.0.fetch_or(MIDI_RUNNING, Ordering::Release);
    }
    /// A running MIDI take can follow a compatible replacement. Mixer and
    /// built-in device automation can follow only a proven switch of the saved loop.
    pub(super) fn recording_blocks_publication(&self, recording_loop: bool) -> bool {
        let current = self.0.load(Ordering::Acquire);
        (!recording_loop && current & (GAIN | NATIVE_INPUT) != 0)
            || current & VST3_INPUT != 0
            || current & RUNNING_TAKE == MIDI
    }
    pub(super) fn midi_finished(&self) {
        self.0.fetch_and(!RUNNING_TAKE, Ordering::Release);
    }
    pub(super) fn legacy_gain_started(&self) {
        self.0.fetch_or(GAIN, Ordering::Release);
    }
    pub(super) fn gain_finished(&self) {
        self.0.fetch_and(!GAIN, Ordering::Release);
    }
}

#[cfg(test)]
mod midi_tests {
    use super::*;
    #[test]
    fn a_running_take_admits_publications_and_a_pending_one_does_not() {
        let gate = PublicationAdmission::default();
        assert!(gate.reserve_midi());
        assert!(gate.recording_blocks_publication(false));
        assert!(!gate.reserve_publication());
        assert!(!gate.reserve_playback(true));
        gate.midi_running();
        assert!(gate.recording_active());
        assert!(!gate.reserve_exclusive_publication());
        assert!(!gate.recording_blocks_publication(false));
        assert!(gate.reserve_publication());
        assert!(!gate.reserve_publication());
        gate.midi_finished();
        gate.store(false, Ordering::Release);
        assert!(!gate.recording_active());
        assert!(gate.reserve_gain());
        assert!(gate.reserve_midi());
        gate.midi_running();
        assert!(gate.recording_blocks_publication(false));
        assert!(!gate.reserve_publication());
        assert!(!gate.recording_blocks_publication(true));
        assert!(gate.reserve_playback(true));
        assert!(!gate.reserve_playback(true));
        gate.store(false, Ordering::Release);
        assert!(gate.recording_active());
        gate.midi_finished();
        assert!(!gate.reserve_publication());
        gate.gain_finished();
        assert!(!gate.recording_active());
    }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod tests {
    use super::*;
    #[test]
    fn exclusive_editor_prevents_other_recorders_and_epoch_renewal() {
        use ParameterInputOwner::{Editor, Native, Vst3};
        let gate = PublicationAdmission::default();
        for owner in [Native, Vst3] {
            assert!(gate.reserve_parameter_input(owner));
            assert!(gate.recording_active());
            assert!(!gate.reserve_parameter_input(Editor));
            assert!(!gate.reserve_parameter_input(owner));
            assert!(!gate.reserve_native_epoch());
            gate.parameter_input_finished(owner);
            assert!(gate.reserve_parameter_input(Editor));
            assert!(!gate.reserve_parameter_input(owner));
            assert!(!gate.reserve_publication());
            assert!(!gate.reserve_playback(true));
            gate.parameter_input_finished(Editor);
            assert!(!gate.recording_active());
        }
    }
}
