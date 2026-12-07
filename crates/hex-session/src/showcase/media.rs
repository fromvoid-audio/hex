//! Deterministic synthesized WAV stems and MIDI note patterns for the release
//! screenshot showcase project.

use hex_project::{BeatTime, MidiNoteSnapshot};
use std::{f32::consts::TAU, fs::OpenOptions, io::Write, path::Path};

pub(super) const SAMPLE_RATE: u32 = 48_000;
/// 120 BPM yields exactly 24,000 frames per beat and 96,000 frames per 4/4 bar.
pub(super) const FRAMES_PER_BEAT: u64 = 24_000;
pub(super) const FRAMES_PER_BAR: u64 = FRAMES_PER_BEAT * 4;

pub(super) struct IdAlloc(u64);

impl IdAlloc {
    pub(super) fn new() -> Self {
        Self(1)
    }

    pub(super) fn next(&mut self) -> u64 {
        let id = self.0;
        self.0 += 1;
        id
    }
}

pub(super) fn beat(numerator: u64, denominator: u64) -> Result<BeatTime, String> {
    BeatTime::from_ratio(numerator, denominator).map_err(|error| error.0.to_owned())
}

fn note(
    ids: &mut IdAlloc,
    start_sixteenths: u64,
    duration_sixteenths: u64,
    pitch: u8,
    velocity: u8,
) -> Result<MidiNoteSnapshot, String> {
    Ok(MidiNoteSnapshot {
        id: ids.next(),
        active: true,
        start_raw: beat(start_sixteenths, 4)?.raw(),
        duration_raw: beat(duration_sixteenths, 4)?.raw(),
        pitch,
        channel: 0,
        velocity,
        expression: Default::default(),
        expression_points: Vec::new(),
    })
}

pub(super) fn bass_pattern(
    ids: &mut IdAlloc,
    variant: u8,
) -> Result<Vec<MidiNoteSnapshot>, String> {
    let steps: &[(u64, u64, u8, u8)] = match variant {
        0 => &[
            (0, 3, 36, 112),
            (3, 2, 36, 94),
            (6, 2, 39, 102),
            (8, 3, 41, 110),
            (11, 2, 39, 92),
            (14, 2, 43, 104),
            (16, 3, 36, 114),
            (19, 2, 36, 96),
            (22, 2, 43, 100),
            (24, 4, 41, 108),
            (28, 2, 39, 96),
            (30, 2, 34, 98),
        ],
        _ => &[
            (0, 3, 41, 114),
            (3, 2, 41, 96),
            (6, 2, 43, 104),
            (8, 3, 44, 110),
            (11, 2, 43, 95),
            (14, 2, 41, 102),
            (16, 3, 39, 112),
            (19, 2, 39, 94),
            (22, 2, 41, 100),
            (24, 3, 36, 116),
            (28, 2, 39, 98),
            (30, 2, 43, 104),
        ],
    };
    steps
        .iter()
        .map(|&(start, dur, pitch, vel)| note(ids, start, dur, pitch, vel))
        .collect()
}

pub(super) fn lead_pattern(
    ids: &mut IdAlloc,
    variant: u8,
) -> Result<Vec<MidiNoteSnapshot>, String> {
    let steps: &[(u64, u64, u8, u8)] = match variant {
        0 => &[
            (0, 2, 60, 102),
            (2, 2, 63, 96),
            (4, 2, 67, 108),
            (6, 2, 70, 98),
            (8, 3, 72, 112),
            (11, 1, 70, 92),
            (12, 2, 67, 104),
            (14, 2, 63, 94),
            (16, 2, 65, 106),
            (18, 2, 67, 100),
            (20, 3, 70, 110),
            (24, 2, 72, 114),
            (26, 2, 75, 108),
            (28, 4, 74, 104),
        ],
        _ => &[
            (0, 2, 72, 112),
            (2, 2, 70, 100),
            (4, 2, 67, 104),
            (6, 2, 72, 110),
            (8, 3, 75, 116),
            (11, 1, 74, 98),
            (12, 2, 72, 106),
            (14, 2, 70, 96),
            (16, 2, 67, 108),
            (18, 2, 70, 102),
            (20, 2, 72, 112),
            (22, 2, 75, 110),
            (24, 4, 79, 118),
            (28, 4, 75, 104),
        ],
    };
    steps
        .iter()
        .map(|&(start, dur, pitch, vel)| note(ids, start, dur, pitch, vel))
        .collect()
}

pub(super) fn chord_pattern(
    ids: &mut IdAlloc,
    variant: u8,
) -> Result<Vec<MidiNoteSnapshot>, String> {
    let chords: &[(&[u8], u64, u64)] = match variant {
        0 => &[
            (&[48, 55, 60, 63, 67], 0, 15),
            (&[53, 56, 60, 65, 68], 16, 15),
        ],
        _ => &[
            (&[51, 55, 58, 63, 67], 0, 15),
            (&[46, 53, 58, 62, 65], 16, 15),
        ],
    };
    let mut notes = Vec::new();
    for &(pitches, start, dur) in chords {
        for &pitch in pitches {
            notes.push(note(ids, start, dur, pitch, 86)?);
        }
    }
    Ok(notes)
}

fn write_stereo_wav(
    path: &Path,
    frames: u64,
    mut synth: impl FnMut(u64) -> (f32, f32),
) -> Result<(), String> {
    let byte_count = u32::try_from(frames.saturating_mul(4))
        .map_err(|_| "showcase wav exceeds 32-bit riff size".to_owned())?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(path)
        .map_err(|error| format!("create showcase wav {}: {error}", path.display()))?;
    let mut write = |bytes: &[u8]| -> Result<(), String> {
        file.write_all(bytes)
            .map_err(|error| format!("write showcase wav {}: {error}", path.display()))
    };
    write(b"RIFF")?;
    write(&(36 + byte_count).to_le_bytes())?;
    write(b"WAVEfmt ")?;
    write(&16_u32.to_le_bytes())?;
    write(&1_u16.to_le_bytes())?;
    write(&2_u16.to_le_bytes())?;
    write(&SAMPLE_RATE.to_le_bytes())?;
    write(&(SAMPLE_RATE * 4).to_le_bytes())?;
    write(&4_u16.to_le_bytes())?;
    write(&16_u16.to_le_bytes())?;
    write(b"data")?;
    write(&byte_count.to_le_bytes())?;

    let mut buffer = Vec::with_capacity(16_384);
    for frame in 0..frames {
        let (left, right) = synth(frame);
        let l = (left.clamp(-0.98, 0.98) * 32_767.0) as i16;
        let r = (right.clamp(-0.98, 0.98) * 32_767.0) as i16;
        buffer.extend_from_slice(&l.to_le_bytes());
        buffer.extend_from_slice(&r.to_le_bytes());
        if buffer.len() >= 16_384 {
            write(&buffer)?;
            buffer.clear();
        }
    }
    if !buffer.is_empty() {
        write(&buffer)?;
    }
    file.sync_all()
        .map_err(|error| format!("sync showcase wav {}: {error}", path.display()))
}

fn deterministic_noise(seed: u64) -> f32 {
    let mixed = seed
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    let bits = ((mixed >> 33) as u32) as f32 / (u32::MAX as f32);
    bits * 2.0 - 1.0
}

pub(super) fn synth_drums_wav(path: &Path) -> Result<u64, String> {
    let frames = FRAMES_PER_BAR * 2;
    let sr = SAMPLE_RATE as f32;
    write_stereo_wav(path, frames, |frame| {
        let beat_pos = frame % FRAMES_PER_BEAT;
        let t_beat = beat_pos as f32 / sr;
        let kick_env = (-t_beat * 14.0).exp();
        let kick_phase = TAU * (48.0 * t_beat + 95.0 * (1.0 - (-t_beat * 32.0).exp()) / 32.0);
        let kick = (kick_phase.sin() * 0.85 + (kick_phase * 2.0).sin() * 0.12) * kick_env;

        let eighth = FRAMES_PER_BEAT / 2;
        let hat_pos = (frame + eighth) % FRAMES_PER_BEAT;
        let t_hat = hat_pos as f32 / sr;
        let hat_env = if hat_pos < eighth / 2 {
            (-t_hat * 45.0).exp()
        } else {
            0.0
        };
        let noise = deterministic_noise(frame);
        let hat = noise * hat_env * 0.34;

        let beat_index = (frame / FRAMES_PER_BEAT) % 4;
        let snare = if beat_index == 1 || beat_index == 3 {
            let snare_env = (-t_beat * 20.0).exp();
            (noise * 0.42 + (TAU * 195.0 * t_beat).sin() * 0.28) * snare_env
        } else {
            0.0
        };

        let left = kick + snare * 0.92 + hat * 0.85;
        let right = kick + snare * 1.05 + hat * 1.10;
        (left * 0.78, right * 0.78)
    })?;
    Ok(frames)
}

pub(super) fn synth_perc_wav(path: &Path) -> Result<u64, String> {
    let frames = FRAMES_PER_BAR * 2;
    let sr = SAMPLE_RATE as f32;
    let step = FRAMES_PER_BEAT / 4;
    let accents: [f32; 16] = [
        0.0, 0.28, 0.55, 0.20, 0.0, 0.32, 0.72, 0.18, 0.0, 0.25, 0.60, 0.42, 0.0, 0.35, 0.80, 0.24,
    ];
    write_stereo_wav(path, frames, |frame| {
        let step_index = ((frame / step) % 16) as usize;
        let pos = frame % step;
        let t = pos as f32 / sr;
        let accent = accents[step_index];
        let env = (-t * 52.0).exp() * accent;
        let tone = (TAU * (620.0 + (step_index as f32) * 35.0) * t).sin() * 0.55
            + deterministic_noise(frame.wrapping_add(77)) * 0.45;
        let pan = if step_index.is_multiple_of(2) {
            (0.95, 0.55)
        } else {
            (0.55, 0.95)
        };
        (tone * env * pan.0, tone * env * pan.1)
    })?;
    Ok(frames)
}

pub(super) fn synth_texture_wav(path: &Path) -> Result<u64, String> {
    let frames = FRAMES_PER_BAR * 4;
    let sr = SAMPLE_RATE as f32;
    let total_sec = frames as f32 / sr;
    write_stereo_wav(path, frames, |frame| {
        let t = frame as f32 / sr;
        let swell = 0.25 + 0.55 * (0.5 - 0.5 * (TAU * t / total_sec).cos());
        let shimmer = 0.75 + 0.25 * (TAU * 1.5 * t).sin();
        let base_l = (TAU * 261.63 * t).sin() * 0.36
            + (TAU * 311.13 * t).sin() * 0.28
            + (TAU * 392.00 * t).sin() * 0.22
            + (TAU * 523.25 * t).sin() * 0.14 * shimmer;
        let base_r = (TAU * 262.10 * t).sin() * 0.36
            + (TAU * 310.70 * t).sin() * 0.28
            + (TAU * 392.60 * t).sin() * 0.22
            + (TAU * 587.33 * t).sin() * 0.14 * shimmer;
        (base_l * swell * 0.72, base_r * swell * 0.72)
    })?;
    Ok(frames)
}
