//! On-demand clipboard projection. Include only build metadata and numeric
//! measurements, never project or device labels, paths, or raw log lines.
use super::*;
use std::fmt::Write as _;
use std::time::SystemTime;

impl EditorView {
    pub(in crate::editor) fn copy_performance_report(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut text = self.miss_report_text(None).unwrap_or_else(|| {
            format!("{}\naudio status unavailable", miss_report::build_header())
        });
        text.push('\n');
        if let Ok(elapsed) = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH) {
            let _ = writeln!(text, "captured_unix_ms={}", elapsed.as_millis());
        }
        if let Some(state) = &self.state {
            let _ = writeln!(
                text,
                "project_hz={} tracks={} returns={}",
                state.project.sample_rate(),
                state.project.tracks().len(),
                state.project.return_tracks().len()
            );
        }
        let output = self
            .audio
            .as_ref()
            .and_then(|a| a.control.output_identity());
        let requested = self
            .settings
            .audio_device
            .preferences
            .buffer_size_frames
            .map_or_else(|| "default".into(), |frames| frames.to_string());
        let _ = writeln!(text, "output={output:?} requested_frames={requested}");
        if let Some(status) = self.audio_status() {
            let total = status.output_xrun_count();
            write_device_overloads(&mut text, total, status.recent_output_xruns(total));
            let _ = writeln!(
                text,
                "trace_dropped={} stream_buffering={} readiness_refused={}",
                status.audio_diagnostics_dropped(),
                status.stream_buffering.load(Acquire),
                status.stream_readiness_refused.load(Acquire)
            );
        }
        self.write_console_diagnostics(&mut text);
        let meter = &self.diagnostics.cpu_meter;
        if let Some(avg) = meter.average_percent() {
            let _ = writeln!(
                text,
                "average_pct={avg:.2} peak_pct={:.2}",
                meter.peak_percent()
            );
        }
        let _ = writeln!(
            text,
            "callback load windows (oldest first, nominal 100 ms) avg_pct/spike_pct/misses"
        );
        for point in meter.history().samples() {
            let _ = write!(
                text,
                "{:.1}/{:.1}/{} ",
                point.average_pct, point.spike_pct, point.missed_callbacks
            );
        }
        text.push('\n');
        text.push_str(&crate::diagnostics::performance_summary(cx, output, now));
        let profiler = &self.diagnostics.cpu_profiler;
        let tracks = profiler.tracks.ranked(now, MAX_TRACK_ROWS);
        let devices = profiler.devices.ranked(now, MAX_DEVICE_ROWS);
        if tracks.is_empty() && devices.is_empty() {
            text.push_str("live impact unavailable (sample during playback with profiler open)\n");
        } else {
            text.push_str("live impact while profiler open (% of buffer budget)\n");
        }
        for row in &tracks {
            let (kind, id) = match row.key {
                TrackOwnerKey::Track(id) => ("track", id),
                TrackOwnerKey::Return(id) => ("return", id),
            };
            let _ = writeln!(
                text,
                "{kind}={id} current_pct={:.2} peak_pct={:.2}",
                row.current_pct, row.peak_pct
            );
        }
        for row in devices {
            let _ = writeln!(
                text,
                "device={} current_pct={:.2} peak_pct={:.2} degraded={}",
                row.key,
                row.current_pct,
                row.peak_pct,
                self.device_panel.degraded_plugins.contains(row.key)
            );
        }
        let mut wrote_header = false;
        for row in tracks {
            if let TrackOwnerKey::Track(id) = row.key
                && let Some(detail) = profiler.breakdowns.get(&id)
            {
                if !wrote_header {
                    text.push_str("same-buffer track detail (% of budget before smoothing, inline work only, vst3 host cost excludes worker dsp)\n");
                    wrote_header = true;
                }
                detail.write_report(id, &mut text);
            }
        }
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.diagnostics.cpu_profiler.copied_at = Some(now);
        cx.notify();
    }
}

fn write_device_overloads(
    text: &mut String,
    total: u64,
    recent: impl Iterator<Item = (u64, Option<Duration>)>,
) {
    let _ = writeln!(
        text,
        "device overloads · output total {total} (independent of meter reset)"
    );
    for (number, age) in recent {
        let age_ms = age.map_or_else(|| "unknown".into(), |d| d.as_millis().to_string());
        let _ = writeln!(
            text,
            "device_overload={number} notification_age_ms={age_ms}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_distinguishes_recent_overloads_from_unavailable_times() {
        let mut text = String::new();
        let recent = [(10, Some(Duration::from_micros(2_501_900))), (9, None)];
        write_device_overloads(&mut text, 10, recent.into_iter());
        assert!(text.contains("device overloads · output total 10"));
        assert!(text.ends_with(concat!(
            "device_overload=10 notification_age_ms=2501\n",
            "device_overload=9 notification_age_ms=unknown\n"
        )));
    }
}
