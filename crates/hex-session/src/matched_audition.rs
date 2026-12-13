//! Control-side comparison of two aligned, short mix renders. Attenuation and
//! boundary fades belong to the audition only. Neither input is modified.
use hex_engine::Audio;
use hex_export::{ExportControl, measure_integrated_lufs};

pub struct MatchedPasses {
    /// Reference followed by current, both with 3 ms tapers at the boundaries.
    pub audio: Audio,
    /// Integrated loudness of the tapered passages before matching.
    pub lufs: [f64; 2],
    pub gain_db: [f64; 2],
}

/// Run off the audio and UI threads. Limit work to two four-second passes,
/// as in the private arrangement renderer. Keep 1 dB of sample-peak headroom
/// at unity audition gain and never raise a quieter passage.
pub fn compare(reference: &Audio, current: &Audio) -> Result<MatchedPasses, String> {
    let rate = reference.sample_rate();
    let n = reference.frames().len();
    if rate != current.sample_rate()
        || n != current.frames().len()
        || n > 768_000
        || n as u64 > u64::from(rate) * 4
        || n < rate as usize / 10
        || n < 4
    {
        return Err("comparison needs equal 0.1–4 second passes at one sample rate".into());
    }
    let mut pcm = Vec::new();
    pcm.try_reserve_exact(n * 2)
        .map_err(|_| "cannot reserve comparison audio")?;
    let taper = (rate as usize * 3 / 1000).max(1);
    let mut lufs = [0.; 2];
    let mut target = f64::INFINITY;
    for (i, input) in [reference, current].iter().enumerate() {
        let mut peak = 0.0f32;
        for (index, frame) in input.frames().iter().enumerate() {
            let gain = index.min(n - 1 - index).min(taper) as f32 / taper as f32;
            let sample = frame.map(|x| x * gain);
            peak = peak.max(sample[0].abs()).max(sample[1].abs());
            pcm.push(sample);
        }
        let measured = measure_integrated_lufs(&pcm[i * n..], rate, &ExportControl::default())
            .map_err(|e| e.to_string())?
            .filter(|m| m.is_finite() && peak > 0.)
            .ok_or("cannot match silence · choose an audible passage")?;
        lufs[i] = measured;
        target = target
            .min(measured)
            .min(measured - 1. - 20. * f64::from(peak).log10());
    }
    let gain_db = lufs.map(|m| target - m);
    for (chunk, db) in pcm.chunks_exact_mut(n).zip(gain_db) {
        let gain = 10f64.powf(db / 20.) as f32;
        for sample in chunk.iter_mut().flatten() {
            *sample *= gain;
        }
        // The absolute LUFS gate can change which blocks are counted after
        // attenuation. Refuse an inaudible or misleading match in that case.
        let matched = measure_integrated_lufs(chunk, rate, &ExportControl::default())
            .map_err(|e| e.to_string())?;
        if !matched.is_some_and(|level| (level - target).abs() <= 0.1) {
            return Err("cannot match this dynamic range · choose a louder passage".into());
        }
    }
    Ok(MatchedPasses {
        audio: Audio::new(rate, pcm).map_err(|e| e.to_string())?,
        lufs,
        gain_db,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tone(gain: f32) -> Audio {
        Audio::new(
            48000,
            (0..24000)
                .map(|i| {
                    let x = (i as f32 * std::f32::consts::TAU / 48.).sin() * gain;
                    [x, -x * 0.5]
                })
                .collect(),
        )
        .unwrap()
    }
    #[test]
    fn matches_stereo_without_boosting_or_touching_input() {
        let a = tone(0.125);
        let b = tone(0.5);
        let m = compare(&a, &b).unwrap();
        assert_eq!(m.gain_db[0], 0.);
        assert!((m.gain_db[1] + 12.0412).abs() < 0.01);
        let (left, right) = m.audio.frames().split_at(24000);
        for pass in [left, right] {
            let measured = measure_integrated_lufs(pass, 48000, &ExportControl::default())
                .unwrap()
                .unwrap();
            assert!((measured - m.lufs[0]).abs() < 0.001);
            assert_eq!(pass[0], [0.; 2]);
            assert_eq!(pass[23999], [0.; 2]);
        }
        assert!((b.frames()[12012][0] - 0.5).abs() < 0.00001);
    }
    #[test]
    fn limits_both_passes_and_refuses_silence_and_incompatible_sources() {
        let a = tone(3.);
        let b = tone(2.);
        let m = compare(&a, &b).unwrap();
        assert!(m.gain_db.iter().all(|db| *db < 0.));
        assert!(
            m.audio
                .frames()
                .iter()
                .flatten()
                .all(|v| v.abs() <= 0.89126)
        );
        assert!(compare(&a, &tone(0.)).is_err());
        assert!(compare(&a, &Audio::new(48000, vec![[1.; 2]; 1000]).unwrap()).is_err());
        assert!(compare(&a, &Audio::new(44100, b.frames().to_vec()).unwrap()).is_err());
    }
}
