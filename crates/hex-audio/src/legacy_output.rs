//! Legacy direct-`LiveEngine` demo audio output.
//!
//! New playback and session paths use `PreparedOutput` / `WorkerPreparedOutput`
//! through `prepared` and `lifecycle`. This module isolates the original demo
//! output so the crate root remains wiring, docs, and shared primitives.

use crate::lifecycle;
use cpal::{
    FromSample, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use hex_engine::live::{Command, LiveEngine, Telemetry};
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Instant,
};

const LEGACY_NO_DEFAULT_OUTPUT_DEVICE: &str = "no default audio output device";
const LEGACY_OUTPUT_HAS_NO_CHANNELS: &str = "output device has no channels";

fn legacy_unsupported_output_format(format: cpal::SampleFormat) -> String {
    format!(
        "unsupported output format: {}",
        format!("{format:?}").to_lowercase()
    )
}

fn legacy_coreaudio_label(sample_rate: u32, channels: u16) -> String {
    format!("coreaudio · {sample_rate} hz · {channels} channels")
}

pub struct AudioOutput {
    _stream: lifecycle::StreamOwner,
    pub commands: Producer<Command>,
    pub telemetry: Arc<Telemetry>,
    stop: Arc<AtomicBool>,
    pub label: String,
}

impl AudioOutput {
    pub fn open() -> Result<Self, String> {
        let lease = lifecycle::Lease::acquire()?;
        let device = cpal::default_host()
            .default_output_device()
            .ok_or(LEGACY_NO_DEFAULT_OUTPUT_DEVICE)?;
        let supported = device.default_output_config().map_err(|e| e.to_string())?;
        let config = supported.config();
        if config.channels == 0 {
            return Err(LEGACY_OUTPUT_HAS_NO_CHANNELS.into());
        }
        let telemetry = Arc::new(Telemetry::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (commands, consumer) = RingBuffer::new(32);
        let engine = LiveEngine::demo(config.sample_rate).map_err(|e| e.to_string())?;
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(
                &device,
                &config,
                engine,
                consumer,
                telemetry.clone(),
                stop.clone(),
            ),
            cpal::SampleFormat::I16 => build::<i16>(
                &device,
                &config,
                engine,
                consumer,
                telemetry.clone(),
                stop.clone(),
            ),
            cpal::SampleFormat::U16 => build::<u16>(
                &device,
                &config,
                engine,
                consumer,
                telemetry.clone(),
                stop.clone(),
            ),
            other => return Err(legacy_unsupported_output_format(other)),
        }
        .map_err(|e| e.to_string())?;
        if let Err(error) = stream.play() {
            drop(lifecycle::StreamOwner::new(stream, lease));
            return Err(error.to_string());
        }
        Ok(Self {
            _stream: lifecycle::StreamOwner::new(stream, lease),
            commands,
            telemetry,
            stop,
            label: legacy_coreaudio_label(config.sample_rate, config.channels),
        })
    }

    /// Stop wins over every command queued before the next callback; never queue-dependent.
    pub fn stop(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
    }
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut engine: LiveEngine,
    mut commands: Consumer<Command>,
    telemetry: Arc<Telemetry>,
    stop: Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::Error> {
    let channels = usize::from(config.channels);
    let rate = config.sample_rate;
    let errors = telemetry.clone();
    device.build_output_stream(
        *config,
        move |data: &mut [T], _| {
            let _rt_guard = hex_lattice_contract::enter_realtime_callback();
            let start = Instant::now();
            apply_controls_with_stop(&mut engine, &mut commands, &stop);
            engine.begin_block();
            let frames = data.len() / channels;
            for frame in data.chunks_mut(channels) {
                let stereo = engine.next_frame();
                for (channel, sample) in frame.iter_mut().enumerate() {
                    let value = if channels == 1 {
                        (stereo[0] + stereo[1]) * 0.5
                    } else if channel < 2 {
                        stereo[channel]
                    } else {
                        0.0
                    };
                    *sample = T::from_sample(value);
                }
            }
            engine.publish(&telemetry);
            let elapsed = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
            telemetry.callback_max_ns.fetch_max(elapsed, Relaxed);
            let deadline = frames as u64 * 1_000_000_000 / u64::from(rate);
            if elapsed > deadline {
                telemetry.deadline_misses.fetch_add(1, Relaxed);
            }
        },
        move |error: cpal::Error| {
            if error.kind() != cpal::ErrorKind::Xrun {
                errors
                    .device_fault
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        },
        None,
    )
}

fn apply_controls_with_stop(
    engine: &mut LiveEngine,
    commands: &mut Consumer<Command>,
    stop: &AtomicBool,
) {
    let mut stopping = stop.swap(false, std::sync::atomic::Ordering::AcqRel);
    for _ in 0..32 {
        let Ok(command) = commands.pop() else {
            break;
        };
        if !stopping
            || !matches!(
                command,
                Command::Play | Command::Pause | Command::Stop | Command::SeekStart
            )
        {
            engine.apply(command);
        }
    }
    // Re-check with Acquire/Release AFTER draining commands so a concurrent
    // stop() stored after Play was pushed always wins on weakly-ordered CPUs.
    stopping |= stop.swap(false, std::sync::atomic::Ordering::AcqRel);
    if stopping {
        engine.apply(Command::Stop);
    }
}

#[cfg(test)]
fn apply_controls(engine: &mut LiveEngine, commands: &mut Consumer<Command>, stopping: bool) {
    let stop = AtomicBool::new(stopping);
    apply_controls_with_stop(engine, commands, &stop);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_wins_when_command_queue_is_full() {
        let (mut producer, mut consumer) = RingBuffer::new(32);
        for _ in 0..32 {
            producer.push(Command::Play).unwrap();
        }
        assert!(producer.push(Command::Play).is_err());
        let mut engine = LiveEngine::demo(hex_lattice_contract::MIN_DEVICE_SAMPLE_RATE).unwrap();
        apply_controls(&mut engine, &mut consumer, true);
        let telemetry = Telemetry::default();
        engine.publish(&telemetry);
        assert!(!telemetry.playing.load(Relaxed));
        assert_eq!(telemetry.beat(), 0.0);
        assert!(consumer.pop().is_err());
        producer.push(Command::Play).unwrap();
        apply_controls(&mut engine, &mut consumer, false);
        engine.publish(&telemetry);
        assert!(telemetry.playing.load(Relaxed));

        // Stop stored with Release after Play is pushed always wins via AcqRel post-drain check.
        producer.push(Command::Play).unwrap();
        let stop = AtomicBool::new(false);
        stop.store(true, std::sync::atomic::Ordering::Release);
        apply_controls_with_stop(&mut engine, &mut consumer, &stop);
        engine.publish(&telemetry);
        assert!(!telemetry.playing.load(Relaxed));
        assert!(!stop.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn legacy_audio_output_strings_are_lowercase() {
        let label = legacy_coreaudio_label(48_000, 2);
        let unsupported = legacy_unsupported_output_format(cpal::SampleFormat::F64);
        assert_eq!(
            LEGACY_NO_DEFAULT_OUTPUT_DEVICE,
            "no default audio output device"
        );
        assert_eq!(
            LEGACY_OUTPUT_HAS_NO_CHANNELS,
            "output device has no channels"
        );
        assert_eq!(unsupported, "unsupported output format: f64");
        assert_eq!(label, "coreaudio · 48000 hz · 2 channels");
        for text in [
            LEGACY_NO_DEFAULT_OUTPUT_DEVICE,
            LEGACY_OUTPUT_HAS_NO_CHANNELS,
            unsupported.as_str(),
            label.as_str(),
        ] {
            assert!(
                !text.chars().any(char::is_uppercase),
                "app-owned audio string must be lowercase: {text:?}"
            );
        }
    }
}
