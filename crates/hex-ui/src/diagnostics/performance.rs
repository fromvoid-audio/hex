//! Bounded UI-side history. Only numeric timing fields enter clipboard reports.
//! Poll gaps can include idle time or sleep and are not frame render durations.
use super::{App, SessionDiagnostics};
use gpui::DrawStats;
use hex_audio::audio_diagnostics::{
    AudioDiagnosticEvent, AudioDiagnosticKind, CallbackPhases, process_page_ins_on_control,
};
use hex_audio::cpu_meter::DeadlineMiss;
use hex_diagnostics::{Category, Level};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct History {
    last_poll: Option<Instant>,
    gaps: VecDeque<(Instant, Duration)>,
    /// Late callbacks with the pages read back from disk around each one.
    late: VecDeque<(AudioDiagnosticEvent, Option<u32>)>,
    page_ins: VecDeque<(Instant, u32)>,
}

/// Page-in samples kept, and the shortest time between two of them. They reach
/// back further than a callback event takes to arrive.
const PAGE_IN_SAMPLES: usize = 32;
const PAGE_IN_PERIOD: Duration = Duration::from_millis(20);

/// Shortest time that one redraw summary covers.
const REDRAW_SUMMARY_PERIOD: Duration = Duration::from_secs(5);

/// Summarizes how the editor window was redrawn, while it is being redrawn.
#[derive(Default)]
pub(super) struct RedrawSummary {
    /// Start of the period and the window's totals at that time.
    since: Option<(Instant, DrawStats)>,
}

impl RedrawSummary {
    /// Returns a summary once a period in which frames were drawn has ended.
    /// Time before the first frame of a period does not count.
    fn observe(&mut self, stats: DrawStats, now: Instant) -> Option<String> {
        let (start, before) = *self.since.get_or_insert((now, stats));
        if stats.frames == before.frames {
            self.since = Some((now, stats));
            return None;
        }
        let period = now.saturating_duration_since(start);
        if period < REDRAW_SUMMARY_PERIOD {
            return None;
        }
        self.since = Some((now, stats));
        let count = |total: fn(&DrawStats) -> u64| total(&stats).saturating_sub(total(&before));
        let frames = count(|stats| stats.frames);
        let redraws = count(|stats| stats.picture_redraws);
        let redrawn = count(|stats| stats.redrawn_pixels) as f64
            / redraws.max(1) as f64
            / stats.window_pixels.max(1) as f64;
        Some(format!(
            "draw_diag v=1 stage=redraw_summary period_ms={} frames={frames} scenes={} pointer_moves={} repaints={} uncached={} picture_draws={} picture_stores={} picture_redraws={redraws} picture_reuses={} redrawn_percent={:.1} primitives_per_frame={} path_passes={} packed_path_passes={} window_pixels={}",
            period.as_millis(),
            count(|stats| stats.scenes),
            count(|stats| stats.pointer_moves),
            count(|stats| stats.repaints),
            count(|stats| stats.uncached),
            count(|stats| stats.picture_draws),
            count(|stats| stats.picture_stores),
            count(|stats| stats.picture_reuses),
            redrawn * 100.0,
            count(|stats| stats.primitives) / frames.max(1),
            count(|stats| stats.path_passes),
            count(|stats| stats.packed_path_passes),
            stats.window_pixels,
        ))
    }
}

/// Part of the opt-in action diagnostics. Called on every editor poll.
pub(crate) fn record_redraws(cx: &mut App, stats: DrawStats, now: Instant) {
    if cx
        .try_global::<SessionDiagnostics>()
        .is_none_or(|session| session.action_observer.is_none())
    {
        return;
    }
    let session = cx.global_mut::<SessionDiagnostics>();
    if let Some(summary) = session.redraws.observe(stats, now)
        && let Ok(handle) = &session.handle
    {
        let _ = handle.record_typed(Level::Debug, Category::Ui, &summary);
    }
}

impl History {
    pub(super) fn poll(&mut self, now: Instant) {
        if self
            .page_ins
            .back()
            .is_none_or(|(last, _)| now.saturating_duration_since(*last) >= PAGE_IN_PERIOD)
            && let Some(total) = process_page_ins_on_control()
        {
            self.sample_page_ins(now, total);
        }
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

    fn sample_page_ins(&mut self, now: Instant, total: u32) {
        if self.page_ins.len() == PAGE_IN_SAMPLES {
            self.page_ins.pop_front();
        }
        self.page_ins.push_back((now, total));
    }

    /// Pages read back since the last sample before the callback began.
    fn page_ins_since(&self, entry: Option<Instant>, total: Option<u32>) -> Option<u32> {
        let entry = entry?;
        let (_, before) = self.page_ins.iter().rev().find(|(at, _)| *at <= entry)?;
        Some(total?.wrapping_sub(*before))
    }

    pub(super) fn observe(&mut self, event: AudioDiagnosticEvent) {
        if matches!(event.kind, AudioDiagnosticKind::CallbackTiming {elapsed_ns, deadline_ns, ..}
            if deadline_ns > 0 && elapsed_ns > deadline_ns)
        {
            if self.late.len() == 16 {
                self.late.pop_front();
            }
            let page_ins =
                self.page_ins_since(event.host_callback_entry, process_page_ins_on_control());
            self.late.push_back((event, page_ins));
        }
    }

    // The trace sequence counts all event types. It is independent of the
    // meter's miss number, and either history may lose a record.
    fn miss_timing(
        &self,
        output: u64,
        miss: &DeadlineMiss,
    ) -> Option<(CallbackPhases, Option<u32>)> {
        let mut matches = self.late.iter().filter_map(|(event, page_ins)| {
            let AudioDiagnosticKind::CallbackTiming {
                elapsed_ns,
                deadline_ns,
                phases: Some(phases),
                ..
            } = event.kind
            else {
                return None;
            };
            (event.output == output
                && event.applied_revision == miss.revision
                && event.arrangement_frame == miss.arrangement_frame
                && event.performance_frame == miss.performance_frame
                && event.rate == miss.rate
                && event.frames == miss.frames
                && elapsed_ns == miss.elapsed_ns
                && deadline_ns == miss.deadline_ns
                && phases.playing_at_exit == miss.playing)
                .then_some((phases, *page_ins))
        });
        let timing = matches.next()?;
        matches.next().is_none().then_some(timing)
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
        for (event, page_ins) in self
            .late
            .iter()
            .rev()
            .filter(|(e, _)| Some(e.output) == output)
        {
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
                "seq={} entry_age_ms={entry} rev={} command={} pending={} frame={} performance_frame={} frames={} hz={} elapsed_ns={elapsed_ns} deadline_ns={deadline_ns} start_interval_ns={start_interval_ns:?} page_ins={page_ins:?}",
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
                    " playing={}->{} cpu_ns={:?} begin_block_ns={:?} render_ns={:?} post_render_ns={:?}",
                    p.playing_at_entry,
                    p.playing_at_exit,
                    p.cpu_ns,
                    p.begin_block_ns,
                    p.render_ns,
                    p.post_render_ns
                );
                if let Some(workers) = p.workers {
                    let _ = write!(
                        text,
                        " parallel_waves={} inline_waves={} worker_join_ns={:?} worker_paused_ns={:?}",
                        workers.parallel_waves,
                        workers.inline_waves,
                        workers.join_ns,
                        workers.worker_paused_ns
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

pub(crate) fn miss_timing(
    cx: &App,
    output: u64,
    miss: &DeadlineMiss,
) -> Option<(CallbackPhases, Option<u32>)> {
    cx.try_global::<SessionDiagnostics>()?
        .performance
        .miss_timing(output, miss)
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

    #[test]
    fn redraw_summary_covers_only_periods_with_frames() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let idle = DrawStats {
            scenes: 90,
            frames: 100,
            window_pixels: 1_000,
            ..DrawStats::default()
        };
        let busy = DrawStats {
            scenes: 290,
            pointer_moves: 60,
            frames: 400,
            repaints: 50,
            uncached: 3,
            picture_draws: 10,
            picture_stores: 5,
            picture_redraws: 40,
            picture_reuses: 245,
            redrawn_pixels: 10_000,
            primitives: 600_000,
            path_passes: 70,
            packed_path_passes: 80,
            ..idle
        };
        let mut summary = RedrawSummary::default();
        for seconds in [0, 5, 60] {
            assert_eq!(summary.observe(idle, at(seconds)), None);
        }
        assert_eq!(summary.observe(busy, at(64)), None);
        assert_eq!(
            summary.observe(busy, at(65)).as_deref(),
            Some(
                "draw_diag v=1 stage=redraw_summary period_ms=5000 frames=300 scenes=200 \
                 pointer_moves=60 repaints=50 uncached=3 picture_draws=10 picture_stores=5 \
                 picture_redraws=40 picture_reuses=245 redrawn_percent=25.0 \
                 primitives_per_frame=2000 path_passes=70 packed_path_passes=80 window_pixels=1000"
            )
        );
        assert_eq!(summary.observe(busy, at(70)), None);
        assert_eq!(summary.observe(busy, at(80)), None);
    }

    #[test]
    fn page_ins_count_from_the_last_sample_before_the_callback() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut history = History::default();
        assert_eq!(history.page_ins_since(Some(at(5)), Some(9)), None);
        history.sample_page_ins(at(0), 100);
        history.sample_page_ins(at(20), 104);
        history.sample_page_ins(at(40), 150);
        assert_eq!(history.page_ins_since(Some(at(30)), Some(151)), Some(47));
        assert_eq!(history.page_ins_since(Some(at(45)), Some(151)), Some(1));
        assert_eq!(history.page_ins_since(None, Some(151)), None);
        for index in 0..100 {
            history.sample_page_ins(at(60 + index), 0);
        }
        assert_eq!(history.page_ins.len(), PAGE_IN_SAMPLES);
    }

    fn late_callback(now: Instant) -> AudioDiagnosticEvent {
        AudioDiagnosticEvent {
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
                    cpu_ns: Some(3900000),
                    begin_block_ns: Some(200000),
                    render_ns: Some(2700000),
                    post_render_ns: Some(1100000),
                    workers: None,
                }),
            },
        }
    }

    #[test]
    fn miss_timing_requires_one_exact_callback_on_the_same_output() {
        let mut history = History::default();
        let miss = DeadlineMiss {
            number: 22,
            elapsed_ns: 4_100_000,
            deadline_ns: 2_902_494,
            frames: 128,
            rate: 44_100,
            arrangement_frame: 6,
            performance_frame: 5,
            revision: 3,
            playing: true,
        };
        let mut event = late_callback(Instant::now());
        history.late.push_back((event, Some(23)));
        let (phases, page_ins) = history
            .miss_timing(1, &miss)
            .expect("matched late callback");
        assert_eq!(phases.cpu_ns, Some(3_900_000));
        assert_eq!(page_ins, Some(23));
        assert!(history.miss_timing(2, &miss).is_none());
        for other in [
            DeadlineMiss {
                revision: 4,
                ..miss
            },
            DeadlineMiss {
                performance_frame: 7,
                ..miss
            },
            DeadlineMiss {
                elapsed_ns: 4_100_001,
                ..miss
            },
            DeadlineMiss {
                playing: false,
                ..miss
            },
        ] {
            assert!(history.miss_timing(1, &other).is_none());
        }
        event.sequence += 1;
        history.late.push_back((event, None));
        assert!(history.miss_timing(1, &miss).is_none());
    }

    #[test]
    fn report_keeps_only_recent_late_callbacks_on_the_selected_output() {
        let now = Instant::now();
        let mut history = History::default();
        history.poll(now - Duration::from_millis(300));
        history.poll(now);
        let mut event = late_callback(now);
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
                    worker_paused_ns: Some(700000),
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
        assert!(text.contains("parallel_waves=3 inline_waves=1 worker_join_ns=Some(850000) worker_paused_ns=Some(700000)"));
        assert!(text.contains("cpu_ns=Some(3900000)"));
        assert!(text.contains("render_ns=Some(2700000)"));
        assert!(text.contains("post_render_ns=Some(1100000)"));
        assert!(text.contains("start_interval_ns=Some(3500000)"));
        assert!(text.contains("gap_ms=300"));
        assert!(!history.summary(Some(2), now).contains("seq="));
        assert!(!history.summary(None, now).contains("seq="));
    }
}
