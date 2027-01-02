//! Control-thread view of the same counters used to admit, record and seal
//! Console clips. A snapshot never reserves resources or changes playback.
use super::{EditorMode, EditorView, record_mode, track_io};
use gpui::Context;
use hex_audio::{
    input_devices::InputDeviceId, prepared::input_monitor::MonitorStatus,
    sample_recording::console_file_bytes,
};
use std::{
    fmt::Write as _,
    path::PathBuf,
    sync::atomic::Ordering::Acquire,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Health {
    pending: bool,
    storage: Option<(Probe, Availability, Instant)>,
    sampled: Option<Instant>,
    logged: Option<Instant>,
    last: Option<Counters>,
    output_baseline: Option<Counters>,
    pub(super) badge: Option<Badge>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Badge {
    pub(super) label: String,
    pub(super) detail: String,
    pub(super) warning: bool,
    pub(super) overload: Option<OutputWarning>,
}

#[derive(Clone, PartialEq, Eq)]
struct Probe {
    generation: u64,
    document: Option<PathBuf>,
    rate: u32,
    physical: usize,
    scene: bool,
    input: Option<InputDeviceId>,
}

#[derive(Clone, Copy, Default)]
struct Availability {
    free: Option<u64>,
    input_ready: bool,
}

impl Probe {
    fn check(&self) -> Availability {
        let free = hex_session::service::sample_take_root(self.document.as_deref())
            .ok()
            .and_then(|root| hex_session::service::recording_space(&root).ok());
        #[cfg(not(test))]
        let input_ready = if self.physical == 0 {
            true
        } else if !self.scene {
            hex_audio::input_capture::check_selected_input(self.rate, self.input.as_ref()).is_ok()
        } else if self.physical <= hex_audio::input_capture::MAX_INPUT_PAIRS {
            let pairs: Vec<_> = (0..self.physical as u16).collect();
            hex_audio::input_capture::check_scene_input(self.rate, self.input.as_ref(), &pairs)
                .is_ok()
        } else {
            false
        };
        // Headless editor fixtures never enumerate a real interface.
        #[cfg(test)]
        let input_ready = self.physical == 0;
        Availability { free, input_ready }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Counters {
    output: Option<u64>,
    deadline: u64,
    xruns: u64,
    clock: u64,
    starved: u64,
    refused: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct OutputWarning {
    output: u64,
    deadline: u64,
    xruns: u64,
}

impl Health {
    // Fault deltas stay visible across samples until this particular output
    // and counter pair is acknowledged. Other diagnostics retain their cadence.
    fn observe(&mut self, r: &Readings) -> Badge {
        let c = r.counters;
        let old = self.last.replace(c);
        let baseline = self
            .output_baseline
            .filter(|b| b.output == c.output && b.deadline <= c.deadline && b.xruns <= c.xruns)
            .unwrap_or(c);
        self.output_baseline = Some(baseline);
        r.badge(old.map(|prev| Counters {
            deadline: baseline.deadline,
            xruns: baseline.xruns,
            ..prev
        }))
    }

    pub(super) fn acknowledge(&mut self, shown: Option<OutputWarning>) {
        if shown.is_some() && self.badge.as_ref().and_then(|b| b.overload) == shown {
            self.output_baseline = self.last;
            self.sampled = None;
        }
    }
}

#[derive(Default)]
struct Readings {
    arrangement: bool,
    capturing: bool,
    counters: Counters,
    rate: u32,
    audio: usize,
    midi: usize,
    physical: usize,
    scene_monitor_failed: bool,
    controller_missing: bool,
    unavailable_instrument: bool,
    degraded: bool,
    output_fault: bool,
    stale: bool,
    stream_fault: bool,
    waiting: bool,
    monitor: Option<MonitorStatus>,
    midi_fault: bool,
    notes_left: u64,
    room: Option<hex_audio::sample_recording::ConsoleCapacity>,
    inbox: Option<hex_audio::midi_recording::MidiBacklog>,
    space: Option<Availability>,
}

impl EditorView {
    fn console_readings(&mut self) -> (Readings, Option<Probe>) {
        let mut r = Readings {
            arrangement: self.mode == EditorMode::Arrangement
                && self.active_recording_cell().is_none(),
            capturing: self.recording.audio.capture_active_on_audio()
                || self.midi_editor.recorder.capture_active_on_audio(),
            ..Default::default()
        };
        if let Some(state) = self.state.as_ref() {
            let project = &state.project;
            r.rate = project.sample_rate();
            for track in self
                .recording
                .mode
                .armed_tracks_for(self.project_generation)
                .filter_map(|id| project.track(id))
            {
                if let Some(device) = track.instrument() {
                    if r.arrangement && !self.midi_record_enabled() {
                        continue;
                    }
                    r.midi += 1;
                    r.unavailable_instrument |= device.bypassed();
                } else if !track.is_group() {
                    r.audio += 1;
                    r.physical +=
                        usize::from(track_io::audio_inputs(project, track.id()).next().is_none());
                }
            }
            r.degraded = self.has_degraded_vst3_output()
                || !self.device_panel.degraded_plugins.entries().is_empty()
                || state.playback_requires_plugin_profile()
                    && self.audio_pub.stopped_playback_restore.is_some();
        }
        let probe = self
            .state
            .as_ref()
            .filter(|_| r.audio > 0)
            .map(|state| Probe {
                generation: self.project_generation,
                document: state.document_path.clone(),
                rate: r.rate,
                physical: r.physical,
                scene: !r.arrangement && r.audio + r.midi >= 2,
                input: self.recording.audio.selected_input_id(),
            });
        if let Some((key, available, _)) = &self.recording.health.storage
            && Some(key) == probe.as_ref()
        {
            r.space = Some(*available);
        }
        r.controller_missing = self.recording.controller_input.missing_record_input()
            && !self.recording.computer_keyboard.enabled;
        r.scene_monitor_failed = self.scene_monitor_failed();
        r.notes_left = self
            .midi_editor
            .recorder
            .remaining_take_notes(r.arrangement);
        if let Some(audio) = self.audio.as_mut() {
            r.counters.output = audio.control.output_identity();
            r.room = audio.control.console_capacity();
            r.inbox = audio.control.midi_backlog();
            r.monitor = audio.control.input_monitor().map(|m| m.status());
        }
        if let Some(status) = self.audio_status() {
            r.counters.deadline = status.deadline_misses.load(Acquire);
            r.counters.xruns = status.output_xrun_count();
            r.counters.clock = status.cpu_meter.snapshot().clock_unavailable;
            r.counters.starved = status.stream_starved_callbacks.load(Acquire);
            r.counters.refused = status.rejected_action().map(|(ticket, _)| ticket);
            r.output_fault = status.device_fault.load(Acquire)
                || status.render_fault.load(Acquire)
                || status.shutdown_complete.load(Acquire)
                || status
                    .interface_sample_rate()
                    .is_some_and(|hz| hz != r.rate);
            r.stale = status.playing.load(Acquire)
                && self.state.as_ref().is_none_or(|state| {
                    status.recording_source().is_none_or(|source| {
                        !record_mode::recording_source_is_current(
                            state,
                            self.project_generation,
                            source.context,
                        )
                    })
                });
            r.stream_fault = status.stream_read_failed.load(Acquire)
                || status.stream_source_changed.load(Acquire);
            r.waiting = status.stream_buffering.load(Acquire)
                || status.stream_readiness_refused.load(Acquire);
            r.midi_fault = status.midi_recording_fault.load(Acquire);
        } else {
            r.output_fault = true;
        }
        (r, probe)
    }

    /// Keep a numeric correlation point even if the status bar is hidden.
    pub(super) fn write_console_diagnostics(&mut self, text: &mut String) {
        let (r, _) = self.console_readings();
        r.write(text, self);
    }

    pub(super) fn tick_console_health(&mut self, cx: &mut Context<Self>) -> bool {
        let recording = self.recording.audio.capture_active_on_audio()
            || self.midi_editor.recorder.capture_active_on_audio()
            || self.active_recording_cell().is_some();
        if !matches!(self.mode, EditorMode::Session | EditorMode::Arrangement)
            || !(recording
                || self
                    .recording
                    .mode
                    .has_armed_tracks(self.project_generation))
        {
            let health = &mut self.recording.health;
            health.last = None;
            health.sampled = None;
            health.storage = None;
            return health.badge.take().is_some();
        }
        let now = Instant::now();
        if self
            .recording
            .health
            .sampled
            .is_some_and(|then| now.duration_since(then) < Duration::from_millis(250))
        {
            return false;
        }
        self.recording.health.sampled = Some(now);
        let (r, probe) = self.console_readings();
        let need_probe = r.space.is_none()
            || self
                .recording
                .health
                .storage
                .as_ref()
                .is_none_or(|(_, _, at)| now.duration_since(*at) >= Duration::from_secs(8));
        if let Some(key) = probe
            && need_probe
            && !self.recording.health.pending
            && !recording
        {
            self.recording.health.pending = true;
            let this = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let (key, available) = cx
                    .background_executor()
                    .spawn(async move {
                        let data = key.check();
                        (key, data)
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    let health = &mut view.recording.health;
                    health.pending = false;
                    if view.project_generation == key.generation {
                        health.storage = Some((key, available, Instant::now()));
                        health.sampled = None;
                        if view.tick_console_health(cx) {
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
        let old = self.recording.health.last;
        let badge = self.recording.health.observe(&r);
        let changed = self.recording.health.badge.as_ref() != Some(&badge);
        if old != Some(r.counters)
            || changed
            || recording
                && self
                    .recording
                    .health
                    .logged
                    .is_none_or(|then| now.duration_since(then) >= Duration::from_secs(1))
        {
            let mut line = String::new();
            r.write(&mut line, self);
            crate::diagnostics::record_console(cx, &line);
            self.recording.health.logged = Some(now);
        }
        let health = &mut self.recording.health;
        health.badge = Some(badge);
        changed
    }
}

impl Readings {
    fn required(&self) -> Option<u64> {
        if self.arrangement {
            return None;
        }
        console_file_bytes(self.rate)?.checked_mul(self.audio as u64)
    }

    fn problem(&self, previous: Option<Counters>) -> Option<(&'static str, &'static str)> {
        let c = self.counters;
        let old = previous.filter(|p| p.output == c.output).unwrap_or(c);
        if self.output_fault || c.output.is_none() {
            return Some((
                "check output",
                "select a working output at the project rate",
            ));
        }
        if self.stale || c.clock > old.clock {
            return Some((
                "check clock",
                "wait for the current playback route and audio clock",
            ));
        }
        if self.degraded || self.unavailable_instrument {
            return Some((
                "check devices",
                "restore unavailable devices or enable the armed instrument",
            ));
        }
        if self.stream_fault {
            return Some((
                "check media",
                "restore the missing or changed source and reload",
            ));
        }
        if self.waiting || c.starved > old.starved {
            return Some(("stream waiting", "let the source buffer before launching"));
        }
        if self.midi > 0 && (self.controller_missing || self.midi_fault) {
            return Some((
                "check midi",
                "reconnect the selected controller or enable computer keys",
            ));
        }
        if self.scene_monitor_failed {
            return Some((
                "check monitor",
                "an interface monitor stopped · recording continues",
            ));
        }
        if self.physical > 0
            && matches!(
                self.monitor,
                Some(
                    MonitorStatus::SourceChanged
                        | MonitorStatus::Unsupported
                        | MonitorStatus::InputEnded
                        | MonitorStatus::Underrun
                        | MonitorStatus::Overrun
                        | MonitorStatus::Discontinuity
                        | MonitorStatus::OutputFault
                )
            )
        {
            return Some((
                "check monitor",
                "check the selected input and restart monitoring",
            ));
        }
        if self.arrangement {
            if self.audio > 1 || self.midi > 1 {
                return Some(("check armed tracks", super::record_mode::ARRANGEMENT_INPUTS));
            }
            if self.midi > 0
                && (self.notes_left <= 512
                    || self
                        .inbox
                        .is_some_and(|q| q.pending >= q.capacity.saturating_mul(3) / 4))
            {
                return Some((
                    "midi nearly full",
                    "finish this take before the note buffer fills",
                ));
            }
            if c.refused != old.refused && c.refused.is_some() {
                return Some(("command refused", "check playback and retry recording"));
            }
            if self.capturing || self.audio == 0 {
                return None;
            }
            let Some(space) = self.space else {
                return Some((
                    "checking input",
                    "checking recording storage and the selected audio input",
                ));
            };
            if self.physical > 0 && !space.input_ready {
                return Some((
                    "check input",
                    "select an available input at the project rate",
                ));
            }
            return match self.wav_seconds() {
                None => Some(("check folder", "select an available recording folder")),
                Some(..60) => Some((
                    "low space",
                    "less than a minute of stereo recording space remains",
                )),
                _ => None,
            };
        }
        let Some(room) = self.room else {
            return Some(("no recorder", "connect an output with recording available"));
        };
        if let Some(writer) = room.writer {
            if writer.failed {
                return Some((
                    "write failed",
                    "keep the take files and check the recording folder",
                ));
            }
            if writer.captured_frames.saturating_sub(writer.written_frames)
                > u64::from(self.rate) / 4
            {
                return Some((
                    "slow writer",
                    "check the recording volume before the next take",
                ));
            }
        }
        if self.audio > 0 && room.current.is_none() {
            let Some(space) = self.space else {
                return Some((
                    "checking input",
                    "checking recording storage and the selected audio input",
                ));
            };
            if self.physical > 0 && !space.input_ready {
                return Some((
                    "check input",
                    if self.audio + self.midi >= 2 {
                        "select an interface with a stereo pair for each armed input at the project rate"
                    } else {
                        "select an available input at the project rate"
                    },
                ));
            }
            match (space.free, self.required()) {
                (Some(free), Some(need)) if free >= need => {}
                (Some(_), Some(_)) => {
                    return Some(("low space", "free space on the recording volume"));
                }
                _ => return Some(("check folder", "select an available recording folder")),
            }
        }
        if room.free_loops == 0
            || (room.current.is_none() && room.free_loops < self.audio + self.midi)
        {
            return Some((
                "loop bank full",
                "let pending clips finish saving before the next take",
            ));
        }
        if !room.multi_track && room.free_cells == 0 {
            return Some((
                "sequence full",
                "finish the current take before recording another cell",
            ));
        }
        if room.current.is_none() {
            if self.midi > 1 {
                return Some(("check scene", "arm one instrument for a scene recording"));
            }
            if self.audio.saturating_sub(self.physical) > 1 {
                return Some(("check scene", "arm one routed print for a scene recording"));
            }
            if self.physical > hex_audio::input_capture::MAX_INPUT_PAIRS {
                return Some(("check scene", "arm up to four stereo interface tracks"));
            }
        }
        if self.midi > 0
            && (self.notes_left <= 256
                || self
                    .inbox
                    .is_some_and(|q| q.pending >= q.capacity.saturating_mul(3) / 4))
        {
            return Some((
                "midi nearly full",
                "finish the current clip before the note buffer fills",
            ));
        }
        if c.refused != old.refused && c.refused.is_some() {
            return Some(("command refused", "check playback and retry the launch"));
        }
        None
    }

    fn wav_seconds(&self) -> Option<u64> {
        if !self.arrangement || self.audio == 0 {
            return None;
        }
        hex_audio::sample_recording::arrangement_file_frames(self.space?.free?)
            .checked_div(u64::from(self.rate))
    }

    fn badge(&self, previous: Option<Counters>) -> Badge {
        let c = self.counters;
        let overload = c
            .output
            .filter(|_| {
                previous.is_some_and(|old| {
                    old.output == c.output && (c.deadline > old.deadline || c.xruns > old.xruns)
                })
            })
            .map(|output| OutputWarning {
                output,
                deadline: c.deadline,
                xruns: c.xruns,
            });
        let problem = self.problem(previous);
        let room = self.room.filter(|_| !self.arrangement);
        let seconds = room
            .and_then(|r| r.remaining_audio_frames)
            .and_then(|frames| frames.checked_div(self.rate.into()));
        let loops = room.map_or(0, |r| r.free_loops);
        let label = if let Some((label, _)) = problem {
            if overload.is_some() {
                format!("output overload · {label}")
            } else {
                label.to_owned()
            }
        } else if overload.is_some() {
            "output overload".to_owned()
        } else if self.arrangement {
            if self.capturing && self.midi > 0 {
                format!("{} notes left", self.notes_left)
            } else if self.capturing {
                "recording audio".to_owned()
            } else if let Some(seconds) = self.wav_seconds() {
                format!("wav up to {} min", seconds / 60)
            } else if self.midi > 0 {
                format!("{} notes available", self.notes_left)
            } else {
                "midi record off".to_owned()
            }
        } else if let Some(seconds) = seconds {
            format!("{seconds}s left")
        } else if self.midi > 0 && room.is_some_and(|r| r.current.is_some()) {
            format!("{} notes left", self.notes_left)
        } else if self.audio > 0 && room.is_some_and(|r| r.current.is_none()) {
            format!(
                "{}s per take · {loops} loops free",
                hex_audio::sample_recording::AUDIO_LOOP_SECONDS
            )
        } else {
            format!("{loops} loops free")
        };
        let mut detail = problem
            .map(|(_, detail)| format!("{detail} · "))
            .unwrap_or_default();
        if overload.is_some() {
            detail.push_str("reduce processing or increase the audio buffer · ");
        }
        if self.arrangement {
            detail.push_str("arrangement · one audio and one midi track");
            if !self.capturing
                && let Some(seconds) = self.wav_seconds()
            {
                let _ = write!(
                    detail,
                    " · up to {} min per stereo file at {} Hz with current free space",
                    seconds / 60,
                    self.rate
                );
            }
        } else {
            let _ = write!(
                detail,
                "{loops} free loops · one instrument, one print and up to four input pairs"
            );
            if self.audio > 0 {
                let _ = write!(
                    detail,
                    " · {}s per audio take",
                    hex_audio::sample_recording::AUDIO_LOOP_SECONDS
                );
            }
        }
        if let Some(room) = room {
            if room.multi_track {
                detail.push_str(" · finish the scene before switching cells");
            } else {
                let _ = write!(detail, " · {} more cells", room.free_cells);
            }
        }
        if !self.arrangement && self.physical > 0 && self.audio + self.midi >= 2 {
            let _ = write!(
                detail,
                " · scene inputs 1–{} in track order",
                self.physical * 2
            );
        }
        if self.midi > 0 {
            let _ = write!(detail, " · {} notes left", self.notes_left);
        }
        if let Some(seconds) = seconds {
            let _ = write!(detail, " · {seconds}s left");
        }
        if let Some(free) = self.space.and_then(|s| s.free)
            && let Some(need) = self.required()
        {
            let _ = write!(
                detail,
                " · {} MiB available · {} MiB required",
                free >> 20,
                need.div_ceil(1 << 20)
            );
        }
        detail.push_str(if overload.is_some() {
            " · click to copy performance report and clear overload"
        } else {
            " · click to copy performance report"
        });
        Badge {
            label,
            detail,
            warning: overload.is_some() || problem.is_some() || seconds.is_some_and(|s| s <= 5),
            overload,
        }
    }

    fn write(&self, text: &mut String, view: &EditorView) {
        let c = self.counters;
        let _ = write!(
            text,
            "{} output={:?} armed_audio={} armed_midi={} physical={} input_ready={:?} midi_missing={} unavailable_device={} monitor={:?} output_fault={} stale_route={} clock_unavailable={} deadline_misses={} xruns={} stream_starved={} command_refused={:?}",
            if self.arrangement {
                "arrangement"
            } else {
                "console"
            },
            c.output,
            self.audio,
            self.midi,
            self.physical > 0,
            self.space.map(|s| s.input_ready),
            self.controller_missing,
            self.degraded || self.unavailable_instrument,
            self.monitor,
            self.output_fault,
            self.stale,
            c.clock,
            c.deadline,
            c.xruns,
            c.starved,
            c.refused
        );
        let _ = write!(
            text,
            " input_pairs={} scene_monitor_failed={}",
            self.physical, self.scene_monitor_failed
        );
        if let Some(status) = view.audio_status() {
            let _ = write!(
                text,
                " live_frame={} epoch={} audio_revision={} command={} callback_max_ns={} buffer_frames={:?} stream_read_failed={} stream_changed={} stream_committed_frames={} readiness_refused={} midi_fault={}",
                status.performance_frame.load(Acquire),
                status.transport_epoch.load(Acquire),
                status.applied_revision.load(Acquire),
                status.consumed_command.load(Acquire),
                status.callback_max_ns.load(Acquire),
                status.buffer_size_frames(),
                status.stream_read_failed.load(Acquire),
                status.stream_source_changed.load(Acquire),
                status.stream_committed_frames.load(Acquire),
                status.stream_readiness_refused.load(Acquire),
                self.midi_fault
            );
        }
        if let Some(q) = self.inbox {
            let _ = write!(
                text,
                " midi_pending={} midi_peak={} midi_capacity={} notes_left={}",
                q.pending, q.peak, q.capacity, self.notes_left
            );
        }
        if self.arrangement {
            let _ = write!(
                text,
                " max_wav_seconds={:?} capturing={}",
                self.wav_seconds().filter(|_| !self.capturing),
                self.capturing
            );
        } else if let Some(room) = self.room {
            let writer = room.writer;
            let _ = write!(
                text,
                " loops_free={} cells_free={} confirmed={} queued={} frames_left={:?} captured_frames={:?} written_frames={:?} writer_peak_frames={:?} writer_failed={:?}",
                room.free_loops,
                room.free_cells,
                room.confirmed_cells,
                room.queued,
                room.remaining_audio_frames,
                writer.map(|w| w.captured_frames),
                writer.map(|w| w.written_frames),
                writer.map(|w| w.peak_backlog_frames),
                writer.map(|w| w.failed)
            );
        }
        let _ = writeln!(
            text,
            " free_bytes={:?} required_bytes={:?}",
            self.space.and_then(|s| s.free),
            self.required()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn armed_keys_show_the_right_note_budget_in_both_editors(cx: &mut gpui::TestAppContext) {
        use gpui::VisualTestContext;
        let keys = hex_project::TrackCommand::InsertTrackWithDevice {
            name: "keys".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_project::test_instrument_state().unwrap(),
        };
        let f = crate::editor::worker_ui_fixture::open_with_section_support(
            cx,
            vec![hex_project::Command::from(keys)],
            false,
            true,
        );
        let mut visual = VisualTestContext::from_window(f.handle, cx);
        f.editor.update(&mut visual, |view, _| {
            view.mode = EditorMode::Arrangement;
            view.recording.mode.set_midi_record(true);
            let id = view.state.as_ref().unwrap().project.tracks()[0].id();
            view.toggle_track_arm(id, view.project_generation, false);
        });
        for (mode, budget) in [
            (EditorMode::Arrangement, "65535 notes"),
            (EditorMode::Session, "16384 notes"),
        ] {
            f.editor.update(&mut visual, |view, cx| {
                view.mode = mode;
                view.recording.health.sampled = None;
                view.tick_console_health(cx);
                let badge = view
                    .recording
                    .health
                    .badge
                    .as_ref()
                    .expect("armed recording budget");
                assert!(badge.detail.contains(budget), "{}", badge.detail);
                cx.notify();
            });
            visual.run_until_parked();
            assert!(visual.debug_bounds("console-recording-headroom").is_some());
        }
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn report_click_acknowledges_only_the_rendered_deadline_count(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, VisualTestContext};
        let track = hex_project::TrackCommand::InsertTrackWithDevice {
            name: "keys".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_project::test_instrument_state().unwrap(),
        };
        let fixture = crate::editor::worker_ui_fixture::open_with_section_support(
            cx,
            vec![hex_project::Command::from(track)],
            false,
            true,
        );
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let editor = &fixture.editor;
        editor.update(&mut visual, |view, cx| {
            view.mode = EditorMode::Session;
            let track = view.state.as_ref().unwrap().project.tracks()[0].id();
            view.toggle_track_arm(track, view.project_generation, false);
            view.tick_console_health(cx);
            let status = view.audio_status().unwrap();
            status
                .deadline_misses
                .fetch_add(1, std::sync::atomic::Ordering::Release);
            view.recording.health.sampled = None;
            view.tick_console_health(cx);
            assert!(
                view.recording
                    .health
                    .badge
                    .as_ref()
                    .unwrap()
                    .overload
                    .is_some()
            );
            cx.notify();
        });
        visual.run_until_parked();
        for again in [true, false] {
            if again {
                editor.read_with(&visual, |view, _| {
                    view.audio_status()
                        .unwrap()
                        .deadline_misses
                        .fetch_add(1, std::sync::atomic::Ordering::Release);
                });
            }
            let at = visual.debug_bounds("console-recording-headroom").unwrap();
            visual.simulate_click(at.center(), Modifiers::default());
            visual.run_until_parked();
            editor.read_with(&visual, |view, _| {
                assert_eq!(
                    view.recording
                        .health
                        .badge
                        .as_ref()
                        .unwrap()
                        .overload
                        .is_some(),
                    again
                );
            });
        }
    }
    fn ready() -> Readings {
        Readings {
            rate: 48000,
            counters: Counters {
                output: Some(1),
                ..Default::default()
            },
            room: Some(hex_audio::sample_recording::ConsoleCapacity {
                free_loops: 12,
                current: None,
                confirmed_cells: 0,
                queued: false,
                multi_track: false,
                free_cells: 16,
                remaining_audio_frames: None,
                writer: None,
            }),
            notes_left: hex_audio::midi_recording::MAX_TAKE_NOTES,
            ..Default::default()
        }
    }

    #[test]
    fn multi_track_without_a_successor_is_not_a_full_bank() {
        let mut r = ready();
        r.audio = 1;
        r.midi = 1;
        let room = r.room.as_mut().unwrap();
        room.current = Some(hex_engine::session_playback::RecordedCell {
            serial: 1,
            track: 1,
            scene: 1,
        });
        room.confirmed_cells = 1;
        room.multi_track = true;
        room.free_cells = 0;
        room.free_loops = 14;
        let badge = r.badge(None);
        assert!(!badge.warning, "{}", badge.label);
        assert!(badge.detail.contains("14 free loops"));
        assert!(!badge.detail.contains("0 more cells"));
        r.room.as_mut().unwrap().free_loops = 0;
        assert_eq!(r.badge(None).label, "loop bank full");
    }

    #[test]
    fn unsupported_combinations_have_scene_specific_advice() {
        for (midi, audio, physical, advice) in [
            (2, 0, 0, "one instrument"),
            (0, 2, 0, "one routed print"),
            (0, 5, 5, "four stereo"),
        ] {
            let mut r = ready();
            r.midi = midi;
            r.audio = audio;
            r.physical = physical;
            r.space = Some(Availability {
                free: r.required(),
                input_ready: true,
            });
            let badge = r.badge(None);
            assert_eq!(badge.label, "check scene");
            assert!(badge.detail.contains(advice));
        }
    }

    #[test]
    fn a_missed_deadline_remains_visible_alongside_a_capacity_warning() {
        let mut r = ready();
        let old = r.counters;
        r.counters.deadline += 1;
        r.room.as_mut().unwrap().free_loops = 0;
        let badge = r.badge(Some(old));
        assert!(badge.label.contains("loop bank full"));
        assert!(badge.label.contains("output overload"));
        assert!(badge.detail.contains("increase the audio buffer"));
    }

    #[test]
    fn only_a_current_report_click_or_a_new_output_resets_overload() {
        let mut r = ready();
        let mut health = Health::default();
        assert!(!health.observe(&r).warning);
        r.room.as_mut().unwrap().free_loops = 0;
        r.counters.deadline += 1;
        let first = health.observe(&r);
        assert!(first.label.contains("output overload"));
        r.room.as_mut().unwrap().free_loops = 3;
        assert_eq!(health.observe(&r).label, "output overload");
        r.counters.xruns += 1;
        let next = health.observe(&r);
        let shown = next.overload;
        health.badge = Some(next);
        health.acknowledge(first.overload);
        assert!(health.observe(&r).warning);
        health.acknowledge(shown);
        assert!(!health.observe(&r).warning);
        r.counters.xruns += 1;
        assert!(health.observe(&r).warning);
        r.counters.output = Some(2);
        assert!(!health.observe(&r).warning);
    }

    #[test]
    fn console_shows_the_loop_limit_before_reserving_audio() {
        let mut r = ready();
        r.audio = 1;
        r.midi = 1;
        r.space = Some(Availability {
            free: r.required(),
            input_ready: true,
        });
        let badge = r.badge(None);
        assert!(badge.label.contains("60s"), "{}", badge.label);
        assert!(badge.detail.contains("16384 notes"), "{}", badge.detail);
    }

    #[test]
    fn linear_budget_follows_disk_and_armed_sources_independently_of_the_loop_bank() {
        let mut r = ready();
        r.arrangement = true;
        r.room.as_mut().unwrap().free_loops = 0;
        r.audio = 1;
        r.midi = 1;
        r.notes_left = hex_engine::midi_capture::MAX_ARRANGEMENT_NOTES as u64;
        r.space = Some(Availability {
            free: Some(44 + 160 + 48000 * 8 * 90 * 60),
            input_ready: true,
        });
        let badge = r.badge(None);
        assert_eq!(badge.label, "wav up to 90 min");
        assert!(badge.detail.contains("65535 notes left"));
        assert!(!badge.detail.contains("loops"));
        r.audio += 1;
        assert_eq!(r.badge(None).label, "check armed tracks");
        r.audio -= 1;
        r.space.as_mut().unwrap().free = Some(1024);
        assert_eq!(r.badge(None).label, "low space");
        r.capturing = true;
        r.notes_left = 512;
        assert_eq!(r.badge(None).label, "midi nearly full");
    }

    #[test]
    fn preflight_counts_all_scene_reservations_before_the_punch() {
        let mut r = ready();
        r.audio = 5;
        r.midi = 1;
        r.space = Some(Availability {
            free: r.required(),
            input_ready: true,
        });
        r.room.as_mut().unwrap().free_loops = 5;
        assert_eq!(r.badge(None).label, "loop bank full");
        r.room.as_mut().unwrap().free_loops = 6;
        r.physical = 4;
        assert!(!r.badge(None).warning);
        assert!(r.badge(None).detail.contains("1–8 in track order"));
        r.scene_monitor_failed = true;
        assert_eq!(r.badge(None).label, "check monitor");
    }

    #[test]
    fn preflight_counts_real_destinations_and_keeps_midi_independent_of_storage() {
        let mut r = ready();
        r.midi = 1;
        assert!(!r.badge(None).warning);
        r.controller_missing = true;
        assert_eq!(r.badge(None).label, "check midi");
        r.controller_missing = false;
        r.audio = 2;
        r.physical = 1;
        r.space = Some(Availability {
            free: Some(console_file_bytes(r.rate).unwrap() * 2 - 1),
            input_ready: false,
        });
        assert_eq!(r.badge(None).label, "check input");
        r.physical = 0;
        assert_eq!(r.badge(None).label, "low space");
        r.space.as_mut().unwrap().free = r.required();
        assert_eq!(r.badge(None).label, "check scene");
        r.physical = 1;
        r.space.as_mut().unwrap().input_ready = true;
        assert!(!r.badge(None).warning);
        r.space.as_mut().unwrap().free = None;
        assert_eq!(r.badge(None).label, "check folder");
        r.degraded = true;
        assert_eq!(r.badge(None).label, "check devices");
    }

    #[test]
    fn partial_failures_identify_the_owner_and_retired_counters_do_not_latch() {
        let mut r = ready();
        r.physical = 1;
        let old = r.counters;
        r.counters.deadline = 2;
        assert_eq!(r.badge(Some(old)).label, "output overload");
        assert!(!r.badge(Some(r.counters)).warning);
        r.monitor = Some(MonitorStatus::InputEnded);
        assert_eq!(r.badge(None).label, "check monitor");
        r.monitor = Some(MonitorStatus::Running);
        r.stream_fault = true;
        assert_eq!(r.badge(None).label, "check media");
        r.stream_fault = false;
        r.room.as_mut().unwrap().remaining_audio_frames = Some(48000 * 3);
        assert_eq!(r.badge(None).label, "3s left");
        assert!(r.badge(None).warning);
        r.room.as_mut().unwrap().free_loops = 0;
        assert_eq!(r.badge(None).label, "loop bank full");
        r.output_fault = true;
        assert_eq!(r.badge(None).label, "check output");
    }
}
