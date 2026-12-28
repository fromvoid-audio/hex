//! Offline evaluation on local reference recordings. Pass alternating BPM and
//! WAV path arguments. Reference labels are used only after detection.
use hex_media::{VerifiedWavReaderLimits, WavFrameReader, WavReaderLimits};
use hex_session::{AudioSourceBinding, VerifiedAudioFile, beat_detection::detect};
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.is_empty() || !args.len().is_multiple_of(2) {
        return Err("supply one or more pairs of expected BPM and WAV path".into());
    }
    let mut reliable = 0;
    let mut correct = 0;
    for (i, pair) in args.chunks_exact(2).enumerate() {
        let expected = pair[0].to_str().ok_or("invalid tempo")?.parse::<f64>()?;
        if !expected.is_finite() || !(1.0..=999.0).contains(&expected) {
            return Err("invalid reference tempo".into());
        }
        let limits = WavReaderLimits::new(
            hex_session::MAX_STREAMED_FILE_BYTES,
            hex_session::MAX_STREAMED_SOURCE_FRAMES,
            1024,
            16384,
        );
        let reader = WavFrameReader::open(&pair[1], limits)?;
        let rate = reader.sample_rate();
        let duration = reader.source_frames() as f64 / f64::from(rate);
        drop(reader);
        let file = VerifiedAudioFile::inspect(
            (&pair[1]).into(),
            rate,
            VerifiedWavReaderLimits::new(limits, 32 << 20),
            || false,
        )?;
        let n = i + 1;
        let grid = match detect(&AudioSourceBinding::VerifiedFile(file), || false) {
            Ok(grid) => grid,
            Err(error) => {
                println!("{n} no estimate ({error})");
                continue;
            }
        };
        let delta = grid.bpm - expected;
        let drift_ms = duration * 1000.0 * (expected / grid.bpm - 1.0);
        let octave =
            (grid.bpm - 2.0 * expected).abs() < 0.1 || (grid.bpm * 2.0 - expected).abs() < 0.1;
        if grid.steady {
            reliable += 1;
            correct += usize::from(delta.abs() <= 0.05 && !octave);
        }
        println!(
            "{n} reference {expected} estimate {:.5} error {delta:+.5} bpm drift {drift_ms:+.1} ms octave {octave} steady {} phase {:.4} s support {:.2?}",
            grid.bpm,
            grid.steady,
            grid.first_beat_seconds,
            grid.checks.map(|s| s.support)
        );
    }
    println!(
        "{reliable}/{} steady, {correct}/{reliable} steady within 0.05 bpm",
        args.len() / 2
    );
    Ok(())
}
