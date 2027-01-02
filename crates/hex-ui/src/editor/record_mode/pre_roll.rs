//! A stopped count uses the output's audition clock so it never advances the
//! song. A rolling punch uses the running metronome and performance clock.
use super::{EditorMode, EditorView};
use hex_audio::sample_preview::Phase;
use hex_project::{BeatTime, Meter, Tempo};
use std::sync::atomic::Ordering::Acquire;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) enum AfterCount {
    Cell,
    Play(u64),
    Punch,
}

#[derive(Clone, Copy)]
enum Clock {
    Preview(u64),
    Rolling(u64),
}

#[derive(Clone, Copy)]
pub(super) struct CountIn {
    project: u64,
    output: u64,
    target: AfterCount,
    clock: Clock,
    beats: u8,
    frames: u64,
    remaining: u8,
}

fn bar_frames(rate: u32, tempo: Tempo, meter: Meter) -> u64 {
    let beats = u64::from(meter.numerator());
    let divisor = u64::from(tempo.micro_bpm()) * u64::from(meter.denominator());
    (u64::from(rate) * 240_000_000 * beats + divisor / 2) / divisor
}

// Prepare an accented tick on control, outside recording taps. Bound temporary
// stereo storage even for an extreme combination of slow tempo and long meter.
fn clicks(rate: u32, frames: u64, beats: u8, gain: f32) -> Result<hex_engine::Audio, &'static str> {
    if frames > 8 * 1024 * 1024 || frames < u64::from(beats) {
        return Err("pre-roll exceeds the output preview limit");
    }
    let mut pcm = Vec::new();
    pcm.try_reserve_exact(frames as usize)
        .map_err(|_| "not enough memory for pre-roll")?;
    pcm.resize(frames as usize, [0.0; 2]);
    for beat in 0..u64::from(beats) {
        let start = (frames * beat / u64::from(beats)) as usize;
        let length = (rate / 50).min((frames / u64::from(beats)) as u32) as usize;
        let (pitch, level) = if beat == 0 {
            (1500., 0.16)
        } else {
            (1000., 0.10)
        };
        let step = std::f32::consts::TAU * pitch / rate as f32;
        for (i, sample) in pcm[start..start + length].iter_mut().enumerate() {
            let tail = 1.0 - i as f32 / length as f32;
            *sample = [level * gain * tail.powi(3) * (step * i as f32).cos(); 2];
        }
    }
    hex_engine::Audio::new(rate, pcm).map_err(|_| "could not prepare pre-roll")
}

impl EditorView {
    pub(in crate::editor) fn pre_roll_enabled(&self) -> bool {
        self.recording.mode.pre_roll
    }

    pub(in crate::editor) fn toggle_pre_roll(&mut self) {
        self.recording.mode.pre_roll = !self.pre_roll_enabled();
    }

    pub(in crate::editor) fn count_remaining(&self) -> Option<u8> {
        self.recording.mode.count_in.map(|c| c.remaining)
    }

    pub(in crate::editor) fn arrangement_punch(&self) -> Option<u64> {
        let count = self.recording.mode.count_in?;
        match (count.target, count.clock) {
            (AfterCount::Punch, Clock::Rolling(start)) => start.checked_add(count.frames),
            _ => None,
        }
    }

    pub(in crate::editor) fn counting_on_transport(&self) -> bool {
        self.recording
            .mode
            .count_in
            .is_some_and(|c| matches!(c.clock, Clock::Rolling(_)))
    }

    pub(in crate::editor) fn counting_cell(&self) -> bool {
        self.recording
            .mode
            .count_in
            .is_some_and(|c| c.target == AfterCount::Cell)
    }

    pub(in crate::editor) fn console_recording_start(
        &self,
    ) -> hex_engine::session_playback::recording_clock::Start {
        let earliest = match self.recording.mode.count_in {
            Some(CountIn {
                target: AfterCount::Cell,
                clock: Clock::Rolling(start),
                frames,
                ..
            }) => start.saturating_add(frames),
            _ => 0,
        };
        hex_engine::session_playback::recording_clock::Start {
            grid: self.session_grid.quantization,
            earliest,
        }
    }

    pub(in crate::editor) fn count_before_play(&mut self, cursor: Option<u64>) -> bool {
        if !self.pre_roll_enabled()
            || !self.recording.mode.normal_record_enabled()
            || self.session_grid.cell_recording.is_some()
            || !(self.has_any_armed_track()
                || self.automation_record_enabled()
                || self.mode == EditorMode::Session)
        {
            return false;
        }
        self.begin_count(AfterCount::Play(
            self.playback_start_frame_with_cursor(None, cursor),
        ))
    }

    /// True if the normal start was deferred or refused.
    pub(in crate::editor) fn begin_count(&mut self, target: AfterCount) -> bool {
        if !self.pre_roll_enabled() {
            return false;
        }
        if self.recording.mode.count_in.is_some() {
            return true;
        }
        match self.prepare_count(target) {
            Ok(count) => {
                self.recording.mode.count_in = Some(count);
                if matches!(count.clock, Clock::Rolling(_)) {
                    self.tick_desired_metronome();
                }
                self.wake_poll();
            }
            Err(error) => {
                if target == AfterCount::Cell {
                    self.cancel_cell_launch();
                } else {
                    self.disarm_normal_record();
                }
                self.error = Some(error.into());
            }
        }
        true
    }

    fn prepare_count(&mut self, target: AfterCount) -> Result<CountIn, &'static str> {
        let audio = self
            .audio
            .as_ref()
            .ok_or("pre-roll requires an audio output")?;
        let output = audio
            .control
            .output_identity()
            .ok_or("pre-roll needs a live output")?;
        let rate = audio.sample_rate;
        let status = self.audio_status().ok_or("pre-roll needs a live output")?;
        let rolling = status.playing.load(Acquire);
        let frame = if rolling {
            status.position.load(Acquire)
        } else if let AfterCount::Play(frame) = target {
            frame
        } else {
            self.playback_start_frame()
        };
        let project = &self
            .state
            .as_ref()
            .ok_or("pre-roll needs a project")?
            .project;
        let beat = project
            .tempo_map()
            .frame_to_beat(frame)
            .map_err(|_| "invalid pre-roll position")?;
        let meter = project.meter_map().meter_at(beat);
        let beats = meter.numerator();
        let frames = bar_frames(rate, project.tempo_map().tempo_at(beat), meter);
        let clock = if rolling {
            // The first click is the next denominator beat, even when Record
            // was pressed off the grid. A transport loop cannot rewind this clock.
            let fraction = project
                .meter_map()
                .position(beat)
                .map_err(|_| "invalid pre-roll meter")?
                .beat_fraction()
                .raw();
            let step = 4 * BeatTime::ONE.raw() / u64::from(meter.denominator());
            let next = BeatTime::from_raw(beat.raw().saturating_sub(fraction).saturating_add(step));
            let wait = project
                .tempo_map()
                .beat_to_frame(next)
                .map_err(|_| "invalid pre-roll beat")?
                .saturating_sub(frame);
            let start = status.performance_frame.load(Acquire).saturating_add(wait);
            let enabled = self.metronome_enabled();
            self.audio_pub.desired_metronome.get_or_insert(enabled);
            Clock::Rolling(start)
        } else {
            let pcm = clicks(
                rate,
                frames,
                beats,
                self.audio_pub.metronome_settings.gain(),
            )?;
            self.cancel_browser_sample_playback();
            let control = &mut self.audio.as_mut().ok_or("audio unavailable")?.control;
            let token = control
                .preview_request()
                .map_err(|_| "pre-roll unavailable")?;
            if control.preview_set_gain(1.).is_err() || control.preview_publish(token, pcm).is_err()
            {
                control.preview_cancel();
                return Err("pre-roll output busy");
            }
            Clock::Preview(token)
        };
        Ok(CountIn {
            project: self.project_generation,
            output,
            target,
            clock,
            beats,
            frames,
            remaining: beats,
        })
    }

    pub(in crate::editor) fn cancel_pre_roll(&mut self) {
        if let Some(count) = self.recording.mode.count_in.take()
            && let Clock::Preview(token) = count.clock
            && let Some(audio) = self.audio.as_mut()
            && audio.control.output_identity() == Some(count.output)
            && audio
                .control
                .preview_snapshot()
                .is_some_and(|p| p.generation == token)
        {
            audio.control.preview_cancel();
        }
    }

    fn elapsed_count_frames(&self, count: CountIn) -> Option<u64> {
        let control = &self.audio.as_ref()?.control;
        if self.project_generation != count.project
            || control.output_identity()? != count.output
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.has_output_fault_requiring_recovery()
        {
            return None;
        }
        let status = self.audio_status()?;
        match count.clock {
            Clock::Preview(token) => {
                let snapshot = control.preview_snapshot()?;
                (snapshot.generation == token
                    && !matches!(snapshot.phase, Phase::Idle | Phase::Unavailable)
                    && !self.desired_playing(status.playing.load(Acquire)))
                .then_some(snapshot.frame)
            }
            Clock::Rolling(start) => {
                if !status.playing.load(Acquire) || !self.desired_playing(true) {
                    return None;
                }
                Some(status.performance_frame.load(Acquire).saturating_sub(start))
            }
        }
    }

    pub(super) fn tick_count(&mut self) -> bool {
        let Some(mut count) = self.recording.mode.count_in else {
            return false;
        };
        let Some(elapsed) = self.elapsed_count_frames(count) else {
            self.cancel_pre_roll();
            if count.target == AfterCount::Cell {
                self.cancel_cell_recording();
            } else {
                self.disarm_normal_record();
            }
            self.status = "pre-roll cancelled".into();
            return true;
        };
        if elapsed < count.frames {
            let remaining = count.beats - (elapsed * u64::from(count.beats) / count.frames) as u8;
            if count.remaining == remaining {
                return false;
            }
            count.remaining = remaining;
            self.recording.mode.count_in = Some(count);
        } else {
            self.recording.mode.count_in = None;
            if let AfterCount::Play(frame) = count.target {
                self.continue_play_toggle(Some(frame), false);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_bar_uses_denominator_beats_and_accents_only_the_first_click() {
        let tempo = Tempo::new(100_000_000).unwrap();
        let meter = Meter::new(7, 8).unwrap();
        let frames = bar_frames(44_100, tempo, meter);
        assert_eq!(frames, 7 * 13_230);
        let audio = clicks(44_100, frames, 7, 0.5).unwrap();
        assert_eq!(audio.frames().len(), 7 * 13_230);
        for (index, beat) in audio.frames().chunks_exact(13_230).enumerate() {
            assert_eq!(beat[0], [if index == 0 { 0.08 } else { 0.05 }; 2]);
            assert!(beat[882..].iter().all(|sample| *sample == [0.; 2]));
        }
        assert!(clicks(192_000, u64::MAX, 99, 1.).is_err());
    }
}
