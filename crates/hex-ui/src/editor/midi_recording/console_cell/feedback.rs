//! One transient view of the current capture. The audio endpoint supplies
//! start and end frames. An edit receipt alone never means that playback joined.
mod clock;

use super::*;
use clock::{Clock, Cue};
use hex_project::ClipId;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) struct CellFeedback {
    generation: u64,
    track: TrackId,
    scene: SceneId,
    cue: Cue,
    notice: Option<(Option<ClipId>, Instant)>,
}

impl CellFeedback {
    pub(in crate::editor) fn label(self) -> String {
        match self.cue {
            Cue::Count(n) => format!("in {n}"),
            Cue::Preparing => "setup".into(),
            Cue::Starting(0) => "ready".into(),
            Cue::Starting(n) => format!("in {}.{}s", n / 10, n % 10),
            Cue::Recording => "rec".into(),
            Cue::Queued => "queued".into(),
            Cue::Finishing(n) => format!("end {}.{}s", n / 10, n % 10),
            Cue::Playing(_) => "▶ saving".into(),
            Cue::Joining => "sync".into(),
            Cue::Stopping => "stop".into(),
            Cue::Saved => "saved".into(),
            Cue::Fault => "check".into(),
        }
    }

    pub(in crate::editor) fn selector(self) -> &'static str {
        match self.cue {
            Cue::Count(_) | Cue::Starting(_) => "console-cell-starting",
            Cue::Preparing => "console-cell-preparing",
            Cue::Recording => "console-cell-recording",
            Cue::Queued | Cue::Finishing(_) => "console-cell-finishing",
            Cue::Playing(_) => "console-cell-playing-saving",
            Cue::Joining => "console-cell-joining",
            Cue::Stopping => "console-cell-stopping",
            Cue::Saved => "console-cell-saved",
            Cue::Fault => "console-cell-fault",
        }
    }

    pub(in crate::editor) fn glyph(self) -> &'static str {
        match self.cue {
            Cue::Count(_) | Cue::Starting(_) | Cue::Preparing => "…",
            Cue::Recording => "●",
            Cue::Queued | Cue::Finishing(_) => "→",
            Cue::Playing(_) | Cue::Joining => "▶",
            Cue::Stopping => "■",
            Cue::Saved => "✓",
            Cue::Fault => "!",
        }
    }

    pub(in crate::editor) fn phase(self) -> Option<f32> {
        match self.cue {
            Cue::Playing(n) => Some(f32::from(n) / 100.0),
            _ => None,
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn cell_feedback(
        &self,
        track: TrackId,
        scene: SceneId,
    ) -> Option<CellFeedback> {
        self.session_grid.cell_feedback.filter(|f| {
            f.generation == self.project_generation && f.track == track && f.scene == scene
        })
    }

    // Only the settled badge expires by UI time. Playback and countdowns
    // are always recomputed from one device position, even after a long stall.
    pub(super) fn cell_result(&mut self, take: CellRecording, clip: Option<ClipId>, saved: bool) {
        self.session_grid.cell_feedback = Some(CellFeedback {
            track: take.track,
            scene: take.scene,
            generation: take.generation,
            cue: if saved { Cue::Saved } else { Cue::Fault },
            notice: Some((clip, Instant::now())),
        });
    }

    pub(in crate::editor) fn refresh_cell_feedback(&mut self) -> bool {
        let old = self.session_grid.cell_feedback;
        let new = if let Some((track, scene)) = self.recording_cell() {
            Some(CellFeedback {
                generation: self.project_generation,
                track,
                scene,
                cue: self.cell_cue(),
                notice: None,
            })
        } else {
            old.filter(|f| {
                let Some((clip, at)) = f.notice else {
                    return false;
                };
                f.generation == self.project_generation
                    && at.elapsed() < Duration::from_secs(2)
                    && self.state.as_ref().is_some_and(|s| {
                        s.project
                            .session_cell(f.track, f.scene)
                            .and_then(SessionCellContent::clip_id)
                            == clip
                    })
            })
        };
        self.session_grid.cell_feedback = new;
        old != new
    }

    fn cell_cue(&self) -> Cue {
        let step = self.session_grid.cell_recording.map(|t| t.step);
        if matches!(step, Some(Step::Begin { .. })) {
            return self.count_remaining().map_or(Cue::Preparing, Cue::Count);
        }
        let Some(audio) = self.audio.as_ref() else {
            return Cue::Fault;
        };
        let Some(status) = audio.control.status() else {
            return Cue::Fault;
        };
        let mut clock = Clock {
            frame: status.performance_frame.load(Acquire),
            rate: audio.sample_rate,
            beat: None,
        };
        let Some(cell) = step.and_then(Step::reservation) else {
            return if self.cell_take_prepares() {
                clock.start(audio.control.pending_console_punch())
            } else {
                Cue::Recording
            };
        };
        use hex_audio::sample_recording::ConsoleFinish;
        match audio.control.console_finish(cell) {
            ConsoleFinish::Stopping => Cue::Stopping,
            ConsoleFinish::Stopped => Cue::Joining,
            ConsoleFinish::Recording => Cue::Recording,
            ConsoleFinish::Queued => {
                let end = audio.control.console_boundary();
                if end.is_some_and(|(cut, _)| clock.frame >= cut)
                    && let Some(position) = self.performance_position()
                {
                    clock.frame = position.frame;
                    clock.beat = Some(position.beat.raw());
                }
                clock.finish(audio.control.console_punch(), end)
            }
        }
    }
}
