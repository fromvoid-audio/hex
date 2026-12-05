//! Global Ableton Live-style MIDI input activity indicator state and passive port sync.
use super::*;
use std::time::{Duration, Instant};

pub(super) const MIDI_ACTIVITY_HOLD: Duration = Duration::from_millis(150);

#[derive(Default)]
pub(super) struct MidiActivityIndicator {
    last_count: u64,
    lit_until: Option<Instant>,
    lit: bool,
    monitored_ports: Vec<hex_midi::Port>,
}

impl MidiActivityIndicator {
    /// Observe the latest wait-free MIDI activity counter from [`hex_midi::Handle`].
    /// Returns `true` only when the visible lit state transitions.
    pub(super) fn observe(&mut self, count: u64, now: Instant) -> bool {
        if count != self.last_count {
            self.last_count = count;
            self.lit_until = Some(now + MIDI_ACTIVITY_HOLD);
        }
        let next_lit = self.lit_until.is_some_and(|until| now < until);
        if !next_lit {
            self.lit_until = None;
        }
        let changed = next_lit != self.lit;
        self.lit = next_lit;
        changed
    }

    pub(super) fn is_lit(&self) -> bool {
        self.lit
    }

    pub(super) fn clear_monitored_ports(&mut self) {
        self.monitored_ports.clear();
    }
}

impl EditorView {
    /// Poll wait-free hardware MIDI activity and maintain passive monitoring on selected
    /// ports when no instrument connection is active. Returns `true` when the indicator
    /// visually changes state so the toolbar repaints promptly.
    pub(in crate::editor) fn tick_midi_activity(&mut self) -> bool {
        self.sync_midi_activity_monitor();
        let Some(count) = self
            .recording
            .controller_input
            .handle
            .as_ref()
            .map(hex_midi::Handle::activity_count)
        else {
            return self.recording.controller_input.activity.observe(
                self.recording.controller_input.activity.last_count,
                Instant::now(),
            );
        };
        self.recording
            .controller_input
            .activity
            .observe(count, Instant::now())
    }

    fn sync_midi_activity_monitor(&mut self) {
        if self.recording.controller_input.connected || self.recording.controller_input.connecting {
            self.recording
                .controller_input
                .activity
                .clear_monitored_ports();
            return;
        }
        let desired = if self.recording.controller_input.has_selected_ports()
            && self.audio_pub.document_audio_mode
                != hex_session::DocumentAudioMode::VerifiedStreaming
        {
            self.recording.controller_input.active_ports()
        } else {
            Vec::new()
        };
        if desired == self.recording.controller_input.activity.monitored_ports {
            return;
        }
        let Some(handle) = &self.recording.controller_input.handle else {
            self.recording
                .controller_input
                .activity
                .clear_monitored_ports();
            return;
        };
        if handle
            .send(hex_midi::Command::MonitorPorts {
                ports: desired.clone(),
            })
            .is_ok()
        {
            self.recording.controller_input.activity.monitored_ports = desired;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midi_activity_indicator_lights_on_new_packets_and_decays_after_hold() {
        let mut indicator = MidiActivityIndicator::default();
        let t0 = Instant::now();
        assert!(!indicator.is_lit());
        assert!(!indicator.observe(0, t0));
        assert!(!indicator.is_lit());

        // New packet transitions dark -> lit and holds across intermediate ticks.
        assert!(indicator.observe(1, t0));
        assert!(indicator.is_lit());
        assert!(!indicator.observe(1, t0 + Duration::from_millis(50)));
        assert!(indicator.is_lit());

        // Another packet extends the hold window without spurious transitions.
        let t1 = t0 + Duration::from_millis(100);
        assert!(!indicator.observe(2, t1));
        assert!(indicator.is_lit());
        assert!(!indicator.observe(2, t0 + MIDI_ACTIVITY_HOLD));
        assert!(indicator.is_lit());

        // Decays back to dark once the extended hold window expires.
        assert!(indicator.observe(2, t1 + MIDI_ACTIVITY_HOLD));
        assert!(!indicator.is_lit());
        assert!(!indicator.observe(2, t1 + MIDI_ACTIVITY_HOLD + Duration::from_millis(50)));
        assert!(!indicator.is_lit());
    }
}
