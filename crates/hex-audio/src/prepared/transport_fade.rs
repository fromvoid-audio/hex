//! Host effects of a declicked queued or streamed Pause/Stop (Pulse #4151)
//! and queued resident Seek/PlayFrom actions.
//!
//! `hex_engine::Playback` owns the fade itself: a Pause/Stop/Seek admitted
//! while playing is reported Applied when consumed and takes effect F frames
//! later; a Seek then ramps in at its target. Streamed seeks while playing
//! share the same F-frame ramp law through `candidate_custody`'s bounded
//! fade-out, silent target-page wait, post-fade target commit, and ramp-in.
//! This module owns only the callback effects that must follow the audible
//! end rather than the command: the output transport revocation and transport
//! epoch advance, the sampler keyboard revocation for Stop, and, for streamed
//! transports, the active page roles, which stay requested through the fade.
//! MIDI and gain takes and native parameter gestures are still aborted when
//! the command is consumed.
//!
//! Priority Stop resets the graph immediately. A user Stop through sounding
//! Arrangement audio uses a short output-only bridge from the last emitted
//! sample. Fault, handoff and closing Stops retain their immediate cut. A pending fade
//! settles before the next command or priority Stop applies, after the render
//! that completes it, and is dropped when the fault Stop or a replacement graph
//! takes over its transport transitions.
use super::*;

/// Bridge the exact last output sample to the stopped output. The priority
/// marker still resets the graph and revokes voices on the same callback.
#[derive(Default)]
pub(super) struct AuditionStop {
    last: Option<(u64, Frame)>,
    bridge: Option<StopBridge>,
}

struct StopBridge {
    from: Frame,
    total: u32,
    left: u32,
}

impl Callback {
    pub(super) fn prepare_priority_stop_output(&mut self, through_ticket: u64) {
        if self
            .transport
            .status()
            .audition_stop_marker
            .compare_exchange(through_ticket.saturating_add(1), 0, AcqRel, Acquire)
            .is_err()
        {
            self.audition_stop.bridge = None;
            return;
        }
        let Some((revision, from)) = self.audition_stop.last else {
            return;
        };
        if from == [0.0; 2] {
            return;
        }
        let Some(active) = self.custody.active().and_then(ActivePublication::current) else {
            return;
        };
        let total = active.playback.priority_stop_fade_frames();
        if total > 0 && revision == active.revision {
            self.audition_stop.bridge = Some(StopBridge {
                from,
                total,
                left: total,
            });
        }
    }

    pub(super) fn smooth_audition_stop(&mut self, output: &mut [Frame], rendered: bool) {
        if !rendered {
            self.audition_stop = AuditionStop::default();
            return;
        }
        let status = self.transport.status();
        let revision = status.applied_revision.load(Relaxed);
        if self.audition_stop.bridge.is_some()
            && (self
                .audition_stop
                .last
                .is_none_or(|(last, _)| last != revision)
                || status.closing.load(Acquire)
                || status.device_fault.load(Acquire)
                || status.render_fault.load(Acquire)
                || self
                    .scheduled_transport()
                    .is_some_and(|(_, _, playing)| playing))
        {
            self.audition_stop.bridge = None;
        }
        if let Some(bridge) = &mut self.audition_stop.bridge {
            for frame in output.iter_mut().take(bridge.left as usize) {
                bridge.left -= 1;
                let weight = bridge.left as f32 / bridge.total as f32;
                for (sample, from) in frame.iter_mut().zip(bridge.from) {
                    *sample = *sample * (1.0 - weight) + from * weight;
                }
            }
            if bridge.left == 0 {
                self.audition_stop.bridge = None;
            }
        }
        if let Some(&last) = output.last() {
            self.audition_stop.last = Some((revision, last));
        }
    }
}

/// A consumed Pause/Stop whose fade is still rendering.
pub(super) struct PendingFade {
    ticket: u64,
    revision: u64,
    action: PlaybackAction,
    stream: bool,
}

impl Callback {
    pub(super) fn begin_transport_fade(
        &mut self,
        ticket: u64,
        action: PlaybackAction,
        stream: bool,
    ) {
        self.custody.set_transport_fade(Some(PendingFade {
            ticket,
            revision: self.transport.status().applied_revision.load(Relaxed),
            action,
            stream,
        }));
    }

    pub(super) fn transport_fade_pending(&mut self) -> bool {
        self.custody
            .active_mut()
            .and_then(ActivePublication::current_mut)
            .is_some_and(|active| active.playback.pending_transport_fade().is_some())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn transport_fade_is_pause(&self) -> bool {
        self.custody
            .transport_fade()
            .is_some_and(|fade| is_pause_action(fade.action))
    }

    /// Complete a pending fade now, then apply its deferred effects. A refusal
    /// at the fade end is published under the command's ticket.
    pub(super) fn settle_transport_fade(&mut self) {
        let Some(fade) = self.custody.take_transport_fade() else {
            return;
        };
        if fade.revision != self.transport.status().applied_revision.load(Relaxed) {
            // A replacement graph owns its own transport transitions.
            return;
        }
        let failure = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut)
            .and_then(|mut active| {
                active.playback.finish_transport_fade();
                active.playback.take_transport_fade_failure()
            });
        if let Some(reason) = failure {
            self.transport
                .status()
                .publish_rejected_action(fade.ticket, reason);
        }
        if matches!(
            fade.action,
            PlaybackAction::Transport(PlaybackCommand::Stop)
        ) {
            self.revoke_current_sampler_keyboard();
        }
        if fade.stream {
            self.clear_active_stream_roles();
        }
        if failure.is_some() {
            self.invalidate_gain_recording(crate::gain_recording::AbortReason::TransportChanged);
        } else {
            self.invalidate_for_transport_change(fade.action);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::prepared::{self, Control};
    use hex_engine::{
        Audio, Clip, Frame, Project, Track,
        playback::{Playback, PlaybackCommand},
    };
    use std::sync::atomic::Ordering::Acquire;

    const F: u64 = 128;
    const AUDITION: usize = 48;

    fn dc_callback() -> (Control, prepared::Callback) {
        let audio = Audio::new(48_000, vec![[1.0, -1.0]; 8192]).unwrap();
        let clip = Clip::new(audio, 0, 8192, false).unwrap();
        let track = Track::new(vec![clip], 1.0, false).unwrap();
        let (mut control, callback) = prepared::channel(48_000).unwrap();
        control
            .publish(Playback::new(Project::new(48_000, vec![track]).unwrap()))
            .unwrap();
        (control, callback)
    }

    fn session_dc_callback() -> (Control, prepared::Callback) {
        use hex_devices::SineTable;
        use hex_engine::PreparedRevision;
        use hex_project::{Command, Created, Editor, Project};
        use std::{collections::BTreeMap, sync::Arc};

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "dc".into(),
                path: "dc.wav".into(),
                sample_rate: 48_000,
                frames: 8192,
            }))
            .unwrap()
        else {
            panic!("expected audio asset")
        };
        let audio = Audio::new(48_000, vec![[1.0, -1.0]; 8192]).unwrap();
        let revision = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &BTreeMap::from([(asset, audio)]),
                Arc::new(SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let playback = Playback::try_from_prepared_with_session(revision).unwrap();
        let (mut control, callback) = prepared::channel(48_000).unwrap();
        control.publish(playback).unwrap();
        (control, callback)
    }

    fn render(callback: &mut prepared::Callback, frames: usize, block: usize) -> Vec<Frame> {
        let mut output = Vec::with_capacity(frames);
        let mut chunk = vec![[0.0; 2]; block];
        while output.len() < frames {
            let len = block.min(frames - output.len());
            callback.begin_block();
            callback.render(&mut chunk[..len]).unwrap();
            output.extend_from_slice(&chunk[..len]);
        }
        output
    }

    fn largest_step(output: &[Frame]) -> f32 {
        output
            .windows(2)
            .map(|pair| (pair[1][0] - pair[0][0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn queued_pause_and_stop_fade_a_dc_clip_for_every_block_size() {
        let position = |control: &Control| control.status.position.load(Acquire);
        for block in [1, 64, 100, 512] {
            let (mut control, mut callback) = dc_callback();
            control.command(PlaybackCommand::Play).unwrap();
            let mut output = render(&mut callback, 1000, block);
            control.command(PlaybackCommand::Pause).unwrap();
            output.extend(render(&mut callback, 1000, block));
            assert!(!control.status.playing.load(Acquire), "block {block}");
            assert_eq!(position(&control), 1000 + F, "block {block}: audible end");
            control.command(PlaybackCommand::Play).unwrap();
            output.extend(render(&mut callback, 1000, block));
            assert_eq!(position(&control), 2000 + F, "block {block}");
            control.command(PlaybackCommand::Stop).unwrap();
            output.extend(render(&mut callback, 1000, block));
            assert!(!control.status.playing.load(Acquire), "block {block}");
            assert_eq!(position(&control), 0, "block {block}: Stop still rewinds");

            // Frame zero keeps its transient; every later step is one ramp
            // step of a unit DC clip.
            assert_eq!(output[999], [1.0, -1.0], "block {block}");
            let step = largest_step(&output[1..]);
            assert!(
                step <= 1.0 / AUDITION as f32 + 1e-6,
                "block {block}: step {step}"
            );
            let fade_end = 1000 + F as usize;
            assert_eq!(output[fade_end - 1], [0.0; 2], "block {block}");
            assert!(output[fade_end..2000].iter().all(|f| *f == [0.0; 2]));
            assert_eq!(
                output[2000][0],
                1.0 / AUDITION as f32,
                "block {block}: ramp in"
            );
            assert!(output[3000 + F as usize..].iter().all(|f| *f == [0.0; 2]));
            control.request_shutdown();
            callback.begin_block();
        }
    }

    #[test]
    fn a_queued_seek_while_playing_fades_out_jumps_and_ramps_in() {
        let position = |control: &Control| control.status.position.load(Acquire);
        let mut reference = None;
        for block in [1, 64, 100, 512] {
            let (mut control, mut callback) = dc_callback();
            control.command(PlaybackCommand::Play).unwrap();
            let mut output = render(&mut callback, 1000, block);
            control.command(PlaybackCommand::Seek(5000)).unwrap();
            output.extend(render(&mut callback, 1000, block));
            assert!(control.status.playing.load(Acquire), "block {block}");
            assert_eq!(
                position(&control),
                5000 + 1000 - F,
                "block {block}: the seek target follows the fade"
            );
            let step = largest_step(&output[1..]);
            assert!(step <= 1.0 / F as f32 + 1e-6, "block {block}: step {step}");
            let fade_end = 1000 + F as usize;
            assert_eq!(output[fade_end - 1], [0.0; 2], "block {block}");
            assert_eq!(output[fade_end][0], 1.0 / F as f32, "block {block}");
            match &reference {
                None => reference = Some(output),
                Some(reference) => assert_eq!(&output, reference, "block {block}"),
            }
            control.request_shutdown();
            callback.begin_block();
        }
    }

    #[test]
    fn queued_session_seek_and_play_from_declick_across_blocks() {
        for action in [
            hex_engine::PlaybackAction::Session(hex_engine::SessionPlaybackCommand::Seek(5000)),
            hex_engine::PlaybackAction::Transport(PlaybackCommand::PlayFrom(5000)),
        ] {
            let mut reference = None;
            for block in [1, 64, 100, 512] {
                let (mut control, mut callback) = session_dc_callback();
                control.command(PlaybackCommand::Play).unwrap();
                let mut output = render(&mut callback, 1000, block);
                control.action_with_ticket(action).unwrap();
                output.extend(render(&mut callback, 1000, block));
                assert!(control.status.playing.load(Acquire));
                assert_eq!(control.status.position.load(Acquire), 5000 + 1000 - F);
                assert!(largest_step(&output[1..]) <= 1.0 / F as f32 + 1e-6);
                assert_eq!(output[1000 + F as usize - 1], [0.0; 2]);
                assert_eq!(output[1000 + F as usize][0], 1.0 / F as f32);
                match &reference {
                    None => reference = Some(output),
                    Some(reference) => assert_eq!(&output, reference, "{action:?}, block {block}"),
                }
                control.request_shutdown();
                callback.begin_block();
            }
        }
    }

    #[test]
    fn queued_play_from_inside_audio_ramps_in_and_frame_zero_keeps_transient() {
        for block in [1, 64, 512] {
            let (mut control, mut callback) = session_dc_callback();
            control.command(PlaybackCommand::PlayFrom(5000)).unwrap();
            let output = render(&mut callback, AUDITION + 16, block);
            assert_eq!(
                output[0][0],
                1.0 / AUDITION as f32,
                "block {block}: ramp in"
            );
            assert_eq!(output[AUDITION - 1], [1.0, -1.0], "block {block}");
            let mut with_silence = vec![[0.0; 2]];
            with_silence.extend_from_slice(&output);
            let step = largest_step(&with_silence);
            assert!(
                step <= 1.0 / AUDITION as f32 + 1e-6,
                "block {block}: step {step}"
            );
            control.request_shutdown();
            callback.begin_block();
        }

        let (mut control, mut callback) = session_dc_callback();
        control.command(PlaybackCommand::PlayFrom(0)).unwrap();
        let output = render(&mut callback, 4, 4);
        assert_eq!(output[0], [1.0, -1.0], "frame zero keeps its transient");
        control.request_shutdown();
        callback.begin_block();
    }

    #[test]
    fn a_full_queue_still_resets_at_once_and_bridges_the_priority_stop() {
        let (mut control, mut callback) = dc_callback();
        control.command(PlaybackCommand::Play).unwrap();
        render(&mut callback, 256, 256);
        let mut admitted = 0;
        while control.command(PlaybackCommand::Pause).is_ok() {
            admitted += 1;
            assert!(admitted <= super::super::COMMANDS, "the queue is bounded");
        }
        control.stop_with_declick();
        let mut output = render(&mut callback, 17, 7);
        assert!(!control.status.playing.load(Acquire));
        assert_eq!(control.status.position.load(Acquire), 0);
        // Repeated Stop leaves the already emitting bridge alone.
        control.stop_with_declick();
        output.extend(render(&mut callback, 64, 7));
        assert_eq!(output[0][0], 47.0 / 48.0);
        assert!(output[AUDITION - 1..].iter().all(|f| *f == [0.0; 2]));
        let mut joined = vec![[1.0, -1.0]];
        joined.extend(output);
        assert!(largest_step(&joined) <= 1.0 / AUDITION as f32 + 1e-6);
        control.request_shutdown();
        callback.begin_block();
    }
}
