//! View-only Arrangement insertion position and scoped canonical split dispatch.
//! Selection normalization stays with time_selection; project/session own cuts and history.
//! Empty Arrangement space places a project-level point. Track, clip and Main
//! selections stay intact, and the previous time range is cleared. The point
//! has no track edit target and supplies Play's start until the next selection.

use crate::theme;
use hex_project::TrackId;
use std::time::{Duration, Instant};

mod hover;
mod locked_play_start;
mod markers;
mod placement;
mod split;

pub(super) use hover::{TimelineCursorHover, TimelineHoverSurface};
pub(super) use locked_play_start::LockedPlayStartDrag;

const PULSE_PERIOD: Duration = Duration::from_millis(1_200);
// Quantize both cursor pulses to 100 ms steps (10 Hz) matching `IDLE_INTERVAL`
// so idle pulsing advances smoothly without 60 Hz wakeups or full-window renders.
const PULSE_STEP_MS: u128 = 100;
const LOCK_PULSE_PERIOD_MS: u128 = 2_400;
const LOCK_PULSE_STEP_MS: u128 = 100;
pub(super) const POINT_CLICK_SLOP_PX: f64 = 2.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EditCursorTick {
    pub(super) structural_changed: bool,
    pub(super) pulse_changed: bool,
}

#[derive(Clone, Copy)]
pub(super) struct EditCursor {
    pub(super) track: Option<TrackId>,
    pub(super) frame: u64,
    pub(super) generation: u64,
    pub(super) pulse_color: u32,
    pub(super) pulse_started: Instant,
}

pub(super) struct DropCursor {
    pub(super) track: TrackId,
    pub(super) frame: u64,
    pub(super) generation: u64,
    pub(super) epoch: u64,
}

impl EditCursor {
    fn new(track: Option<TrackId>, frame: u64, generation: u64) -> Self {
        Self {
            track,
            frame,
            generation,
            pulse_color: theme::color(theme::PaletteRole::Text),
            pulse_started: Instant::now(),
        }
    }

    fn is_current(self, generation: u64, project: &hex_project::Project) -> bool {
        self.generation == generation
            && self
                .track
                .is_none_or(|track| project.track(track).is_some())
    }

    fn pulse(&mut self, now: Instant) -> bool {
        let elapsed = now
            .saturating_duration_since(self.pulse_started)
            .as_millis();
        let step = (elapsed % PULSE_PERIOD.as_millis()) / PULSE_STEP_MS;
        let phase = (step * PULSE_STEP_MS) as f64 / PULSE_PERIOD.as_millis() as f64;
        let blend = (1.0 - (phase * std::f64::consts::TAU).cos()) * 0.5;
        let mut color = 0;
        for shift in [16, 8, 0] {
            let white = f64::from((theme::color(theme::PaletteRole::Text) >> shift) & 0xff);
            let cyan = f64::from((theme::color(theme::PaletteRole::Secondary) >> shift) & 0xff);
            let channel = (white + (cyan - white) * blend).round() as u32;
            color |= channel << shift;
        }
        if color == self.pulse_color {
            return false;
        }
        self.pulse_color = color;
        true
    }

    pub(super) fn color(&self) -> u32 {
        self.pulse_color
    }

    fn pulse_locked_marker(&mut self, now: Instant) -> bool {
        let elapsed = now
            .saturating_duration_since(self.pulse_started)
            .as_millis();
        let step = (elapsed % LOCK_PULSE_PERIOD_MS) / LOCK_PULSE_STEP_MS;
        let phase = (step * LOCK_PULSE_STEP_MS) as f32 / LOCK_PULSE_PERIOD_MS as f32;
        let blend = (1.0 - (phase * std::f32::consts::TAU).cos()) * 0.5;
        let color = theme::locked_time_position_marker_color(blend);
        let changed = self.pulse_color != color;
        self.pulse_color = color;
        changed
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;
    use hex_project::Command;

    #[test]
    fn cursor_pulse_interpolates_smoothly_and_uses_elapsed_time_without_drift() {
        let now = Instant::now();
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).expect("project"), 4)
                .expect("editor");
        let hex_project::Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            }))
            .expect("track")
        else {
            panic!("track");
        };
        let mut cursor = EditCursor {
            track: Some(track),
            frame: 0,
            generation: 0,
            pulse_color: theme::color(theme::PaletteRole::Text),
            pulse_started: now,
        };
        assert!(!cursor.pulse(now));
        assert_eq!(cursor.color(), theme::color(theme::PaletteRole::Text));
        assert!(cursor.pulse(now + Duration::from_millis(300)));
        let midpoint = cursor.color();
        assert_ne!(midpoint, theme::color(theme::PaletteRole::Text));
        assert_ne!(midpoint, theme::color(theme::PaletteRole::Secondary));
        assert!(cursor.pulse(now + Duration::from_millis(600)));
        assert_eq!(cursor.color(), theme::color(theme::PaletteRole::Secondary));
        assert!(cursor.pulse(now + Duration::from_millis(900)));
        assert_eq!(cursor.color(), midpoint);
        assert!(cursor.pulse(now + Duration::from_millis(1_200)));
        assert_eq!(cursor.color(), theme::color(theme::PaletteRole::Text));
        // A skipped timer tick resumes the same phase, rather than toggling once.
        assert!(cursor.pulse(now + Duration::from_millis(3_000)));
        assert_eq!(cursor.color(), theme::color(theme::PaletteRole::Secondary));
        assert!(!cursor.pulse(now + Duration::from_millis(3_000)));
    }
}
