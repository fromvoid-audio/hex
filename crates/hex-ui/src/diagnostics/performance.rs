//! Bounded UI-side history. Only numeric timing fields enter clipboard reports.
//! Poll gaps can include idle time or sleep and are not frame render durations.
use super::{App, SessionDiagnostics};
use hex_audio::audio_diagnostics::{AudioDiagnosticEvent, AudioDiagnosticKind};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct History {
    last_poll: Option<Instant>,
    gaps: VecDeque<(Instant, Duration)>,
    late: VecDeque<AudioDiagnosticEvent>,
}

impl History {
    pub(super) fn poll(&mut self, now: Instant) {
        if let Some(last) = self.last_poll.replace(now) {
            let gap = now.saturating_duration_since(last);
            if gap >= Duration::from_millis(150) {
                if self.gaps.len() == 8 {
                    self.gaps.pop_front();
                }
                self.gaps.push_back((now, gap));
            }
        }
    }

    pub(super) fn observe(&mut self, event: AudioDiagnosticEvent) {
        if matches!(event.kind, AudioDiagnosticKind::CallbackTiming {elapsed_ns, deadline_ns, ..}
            if deadline_ns > 0 && elapsed_ns > deadline_ns)
        {
            if self.late.len() == 16 {
                self.late.pop_front();
            }
            self.late.push_back(event);
        }
    }

    fn summary(&self, output: Option<u64>, now: Instant) -> String {
        let age = |time| now.saturating_duration_since(time).as_millis();
        let mut text = String::from("editor poll gaps >=150 ms (session, includes sleep)\n");
        for &(end, gap) in self.gaps.iter().rev() {
            let _ = writeln!(text, "age_ms={} gap_ms={}", age(end), gap.as_millis());
        }
        let _ = writeln!(
            text,
            "late callback wall times (this output, independent of meter reset, newest first)"
        );
        let mut found = false;
        for event in self.late.iter().rev().filter(|e| Some(e.output) == output) {
            let AudioDiagnosticKind::CallbackTiming {
                elapsed_ns,
                deadline_ns,
                start_interval_ns,
                phases,
            } = event.kind
            else {
                continue;
            };
            found = true;
            let entry = event
                .host_callback_entry
                .map_or_else(|| "unknown".into(), |t| age(t).to_string());
            let _ = write!(
                text,
                "seq={} entry_age_ms={entry} rev={} command={} pending={} frame={} performance_frame={} frames={} hz={} elapsed_ns={elapsed_ns} deadline_ns={deadline_ns} start_interval_ns={start_interval_ns:?}",
                event.sequence,
                event.applied_revision,
                event.consumed_command,
                event.commands_pending,
                event.arrangement_frame,
                event.performance_frame,
                event.frames,
                event.rate
            );
            if let Some(p) = phases {
                let _ = write!(
                    text,
                    " playing={}->{} begin_block_ns={:?} render_ns={:?} post_render_ns={:?}",
                    p.playing_at_entry,
                    p.playing_at_exit,
                    p.begin_block_ns,
                    p.render_ns,
                    p.post_render_ns
                );
                if let Some(workers) = p.workers {
                    let _ = write!(
                        text,
                        " parallel_waves={} inline_waves={} worker_join_ns={:?}",
                        workers.parallel_waves, workers.inline_waves, workers.join_ns
                    );
                } else {
                    text.push_str(" worker_pool=unavailable");
                }
            }
            text.push('\n');
        }
        if !found {
            text.push_str("no late callback trace available\n");
        }
        text
    }
}

pub(crate) fn performance_summary(cx: &App, output: Option<u64>, now: Instant) -> String {
    cx.try_global::<SessionDiagnostics>().map_or_else(
        || "session diagnostics unavailable\n".into(),
        |session| session.performance.summary(output, now),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_audio::audio_diagnostics::CallbackPhases;

    #[test]
    fn report_keeps_only_recent_late_callbacks_on_the_selected_output() {
        let now = Instant::now();
        let mut history = History::default();
        history.poll(now - Duration::from_millis(300));
        history.poll(now);
        let mut event = AudioDiagnosticEvent {
            sequence: 0,
            host_callback_entry: Some(now - Duration::from_millis(20)),
            output: 1,
            revision: 3,
            context: None,
            applied_revision: 3,
            consumed_command: 4,
            performance_frame: 5,
            arrangement_frame: 6,
            rate: 44100,
            frames: 128,
            commands_pending: 0,
            retirement_slots: 10,
            kind: AudioDiagnosticKind::CallbackTiming {
                elapsed_ns: 4100000,
                deadline_ns: 2902494,
                start_interval_ns: Some(3500000),
                phases: Some(CallbackPhases {
                    playing_at_entry: false,
                    playing_at_exit: true,
                    begin_block_ns: Some(200000),
                    render_ns: Some(2700000),
                    post_render_ns: Some(1100000),
                    workers: None,
                }),
            },
        };
        for sequence in 0..=16 {
            event.sequence = sequence;
            if sequence == 16
                && let AudioDiagnosticKind::CallbackTiming {
                    phases: Some(ref mut phases),
                    ..
                } = event.kind
            {
                phases.workers = Some(hex_audio::audio_diagnostics::WorkerTiming {
                    parallel_waves: 3,
                    inline_waves: 1,
                    join_ns: Some(850000),
                });
            }
            history.observe(event);
        }
        event.kind = AudioDiagnosticKind::CallbackTiming {
            elapsed_ns: 10,
            deadline_ns: 20,
            start_interval_ns: None,
            phases: None,
        };
        history.observe(event);
        let text = history.summary(Some(1), now);
        assert_eq!(text.matches("entry_age_ms=20").count(), 16);
        assert!(!text.contains("seq=0 "));
        assert!(text.contains("seq=16 "));
        assert_eq!(text.matches("worker_pool=unavailable").count(), 15);
        assert!(text.contains("parallel_waves=3 inline_waves=1 worker_join_ns=Some(850000)"));
        assert!(text.contains("render_ns=Some(2700000)"));
        assert!(text.contains("post_render_ns=Some(1100000)"));
        assert!(text.contains("start_interval_ns=Some(3500000)"));
        assert!(text.contains("gap_ms=300"));
        assert!(!history.summary(Some(2), now).contains("seq="));
        assert!(!history.summary(None, now).contains("seq="));
    }
}
