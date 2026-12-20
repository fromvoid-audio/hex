//! Original-frame onset analysis shared by clip conversion and loaded sampler edits.
//! The service worker borrows only the selected source interval. No PCM enters the UI.
use crate::SessionError;
use hex_devices::sampler::MAX_SLICES;

/// Score an onset candidate by its local peak jump so >128 transient clips keep
/// the strongest musical hits instead of failing.
fn onset_strength(samples: &[[f32; 2]], rel: usize, window: usize) -> f32 {
    let end = (rel + window).min(samples.len());
    let pre_start = rel.saturating_sub(window / 2);
    let mut attack_peak = 0.0_f32;
    for &[l, r] in &samples[rel..end] {
        attack_peak = attack_peak.max(l.abs().max(r.abs()));
    }
    let mut pre_peak = 0.0_f32;
    for &[l, r] in &samples[pre_start..rel] {
        pre_peak = pre_peak.max(l.abs().max(r.abs()));
    }
    (attack_peak - pre_peak * 0.5).max(attack_peak * 0.25)
}

/// Return ordered original-frame starts, including the trim start.
pub(super) fn starts(
    samples: &[[f32; 2]],
    source_rate: u32,
    first: usize,
    stopped: &mut dyn FnMut() -> bool,
) -> Result<Vec<usize>, SessionError> {
    let end = first
        .checked_add(samples.len())
        .ok_or(SessionError::Invalid("invalid slice extent"))?;
    let hits = hex_engine::detect_transients(samples, source_rate, stopped).map_err(|_| {
        SessionError::Invalid("slice detection cancelled or unavailable · try a shorter clip")
    })?;
    // Pull slightly ahead of each spectral peak so attacks belong to their key.
    let lead = (source_rate / 400) as usize;
    let mut candidates = Vec::new();
    for hit in hits {
        let at = first + (hit as usize).saturating_sub(lead);
        if at < end
            && at.saturating_sub(first) > lead
            && candidates.last().is_none_or(|&last| last < at)
        {
            candidates.push(at);
        }
    }
    if candidates.is_empty() {
        return Err(SessionError::Invalid("no additional transients found"));
    }
    if candidates.len() > MAX_SLICES - 1 {
        let attack_window = ((source_rate / 100) as usize).max(16);
        let mut ranked: Vec<(usize, f32)> = candidates
            .into_iter()
            .map(|at| (at, onset_strength(samples, at - first, attack_window)))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(MAX_SLICES - 1);
        ranked.sort_by_key(|&(at, _)| at);
        candidates = ranked.into_iter().map(|(at, _)| at).collect();
    }
    let mut starts = Vec::with_capacity(candidates.len() + 1);
    starts.push(first);
    starts.extend(candidates);

    Ok(starts)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trims_keep_original_offsets_at_each_source_rate() {
        for rate in [44_100, 48_000] {
            let beat = rate as usize / 4;
            let mut pcm = vec![[0.; 2]; 4 * beat];
            for chunk in pcm.chunks_mut(beat) {
                for (i, pair) in chunk.iter_mut().take(64).enumerate() {
                    *pair = [1. - i as f32 / 64.; 2];
                }
            }
            let region = &pcm[beat..3 * beat];
            let chops = starts(region, rate, beat, &mut || false).unwrap();
            assert_eq!(chops.len(), 2);
            assert_eq!(chops[0], beat);
            assert!(chops[1].abs_diff(2 * beat) < 600);
            assert!(starts(region, rate, beat, &mut || true).is_err());
            assert!(starts(&pcm[64..beat], rate, 64, &mut || false).is_err());
        }
    }
}
