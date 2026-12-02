//! Musical tempo estimation, bar length resolution, and beat conversion helpers.

use hex_project::{BeatTime, Project};

/// Chord onset clustering window for rhythmic tempo analysis (35 ms).
const CHORD_CLUSTER_SEC: f64 = 0.035;

/// Returns true when the project has no audio or MIDI clips on any track or session slot
/// (necessary but insufficient for automatic tempo and loop initialization).
pub fn project_is_empty(project: &Project) -> bool {
    project
        .tracks()
        .iter()
        .all(|t| t.clips().is_empty() && t.midi_clips().is_empty())
        && project.session_cells().is_empty()
}

/// Estimate musical tempo in BPM (`60.0..=180.0`) from raw note onset timestamps in seconds.
/// Clusters simultaneous chord notes (`<= 35 ms`), scores beat-grid alignment plus
/// adjacent IOI periodicity, and breaks exact octave ties gently toward `85..=145 BPM`.
pub fn estimate_tempo_bpm(onsets_sec: &[f64]) -> Option<f64> {
    estimate_from_onsets(onsets_sec.iter().copied())
}

pub(super) fn estimate_from_onsets(onsets_sec: impl Iterator<Item = f64>) -> Option<f64> {
    let mut sorted: Vec<f64> = onsets_sec.filter(|t| t.is_finite()).collect();
    if sorted.len() < 2 {
        return None;
    }
    sorted.sort_unstable_by(f64::total_cmp);

    // Cluster simultaneous chord notes within 35 ms into weighted rhythmic onsets.
    let mut clusters: Vec<(f64, f64)> = Vec::new();
    let mut i = 0;
    while i < sorted.len() {
        let anchor = sorted[i];
        let mut sum = anchor;
        let mut count = 1_usize;
        let mut j = i + 1;
        while j < sorted.len() && sorted[j] - anchor <= CHORD_CLUSTER_SEC {
            sum += sorted[j];
            count += 1;
            j += 1;
        }
        let mean_t = sum / count as f64;
        let weight = 1.0 + 0.25 * (count.saturating_sub(1).min(4) as f64);
        clusters.push((mean_t, weight));
        i = j;
    }
    if clusters.len() < 2 {
        return None;
    }
    let span = clusters.last()?.0 - clusters.first()?.0;
    if span < 0.25 {
        return None;
    }

    let t0 = clusters[0].0;
    let total_weight: f64 = clusters.iter().map(|&(_, w)| w).sum();
    let mut best_bpm = 120.0_f64;
    let mut best_score = f64::NEG_INFINITY;

    // Evaluate 60.0..=180.0 BPM in 0.5 BPM increments (241 candidates).
    // A common tempo supplies a useful lower bound before scanning the
    // remaining candidates. Equal scores still favor the lower BPM.
    for step in std::iter::once(120).chain((0..=240).filter(|&step| step != 120)) {
        let bpm = 60.0 + 0.5 * f64::from(step);
        let beat_sec = 60.0 / bpm;

        // 1. Beat-grid alignment anchored at the phrase's first clustered onset.
        let mut grid_score = 0.0_f64;
        for &(t, w) in &clusters {
            let rel = (t - t0) / beat_sec;
            grid_score += w * beat_grid_score(rel);
        }
        let norm_grid = grid_score / total_weight;

        // Gentle musical octave-preference prior centered at 115 BPM.
        let prior = 0.07 * (-((bpm - 115.0) / 42.0).powi(2)).exp();

        // Every interval score is at most one. Skip the pass only
        // when even perfect timing loses.
        if 0.60 * norm_grid + 0.40 + prior < best_score {
            continue;
        }

        // 2. Adjacent inter-onset interval periodicity score.
        let mut ioi_score = 0.0_f64;
        let mut ioi_count = 0.0_f64;
        for pair in clusters.windows(2) {
            let dt = pair[1].0 - pair[0].0;
            if !(0.12..=2.5).contains(&dt) {
                continue;
            }
            let ratio = dt / beat_sec;
            ioi_score += interval_score(ratio);
            ioi_count += 1.0;
        }
        let norm_ioi = if ioi_count > 0.0 {
            ioi_score / ioi_count
        } else {
            0.0
        };

        let score = 0.60 * norm_grid + 0.40 * norm_ioi + prior;
        if score > best_score || (score == best_score && bpm < best_bpm) {
            best_score = score;
            best_bpm = bpm;
        }
    }

    Some(best_bpm)
}

fn beat_grid_score(rel: f64) -> f64 {
    let d = (rel - rel.round()).abs();
    let whole = || (-(d / 0.085).powi(2)).exp();
    let eighth = || 0.62 * (-((0.5 - d) / 0.060).powi(2)).exp();
    // On each side of 0.25, one competing score rises as the other
    // falls. Bracket each crossing and compare both only inside it.
    if d <= 0.17 {
        return whole();
    }
    if d >= 0.355 {
        return eighth();
    }
    let sixteenth = 0.30 * (-((d - 0.25) / 0.045).powi(2)).exp();
    if d < 0.175 {
        whole().max(sixteenth)
    } else if d > 0.35 {
        eighth().max(sixteenth)
    } else {
        sixteenth
    }
}

const INTERVALS: &[(f64, f64)] = &[
    (1.0_f64, 1.0_f64),
    (2.0, 0.85),
    (0.5, 0.72),
    (4.0, 0.50),
    (1.5, 0.40),
    (0.25, 0.35),
];

fn interval_score(ratio: f64) -> f64 {
    // Weights descend, so a candidate with no smaller timing
    // error cannot beat an earlier one. Avoid its exponential.
    let mut best_mult = 0.0_f64;
    let mut least_error = f64::INFINITY;
    for &(target, mult_w) in INTERVALS {
        let err = (ratio - target).abs() / target.max(0.5);
        if err >= least_error || mult_w <= best_mult {
            continue;
        }
        least_error = err;
        let s = mult_w * (-(err / 0.10).powi(2)).exp();
        best_mult = best_mult.max(s);
    }
    best_mult
}

pub(super) fn bar_length_beats(project: &Project, beat: BeatTime) -> BeatTime {
    let meter = project.meter_map().meter_at(beat);
    let num = u64::from(meter.numerator());
    let den = u64::from(meter.denominator());
    // Quarter-note beats per bar = num * (4 / den) = (num * 4) / den.
    BeatTime::from_ratio(num.saturating_mul(4), den.max(1))
        .unwrap_or_else(|_| BeatTime::from_quarters(4).unwrap_or(BeatTime::ONE))
}

pub(super) const MAX_CAPTURE_BARS: u64 = 64;

/// Round a phrase to complete bars. A short release tail can spill into
/// the next bar, but a new onset there must always get its own bar.
pub(super) fn capture_length(
    project: &Project,
    start: BeatTime,
    arrangement: bool,
    last_required_tick: u64,
    last_release: u64,
) -> Result<(u64, u64), &'static str> {
    let fixed = bar_length_beats(project, start).raw();
    let mut length = 0u64;
    for bars in 1..=MAX_CAPTURE_BARS + 1 {
        let bar = if arrangement && project.meter_map().points().len() > 1 {
            let at = BeatTime::from_raw(
                start
                    .raw()
                    .checked_add(length)
                    .ok_or("captured midi clip end overflow")?,
            );
            let pos = project.meter_map().position(at).map_err(|e| e.0)?;
            pos.bar_end().map_or_else(
                || bar_length_beats(project, at).raw(),
                |end| end.raw() - at.raw(),
            )
        } else {
            fixed
        };
        if last_required_tick < length
            && u128::from(last_release.saturating_sub(length)) * 100 <= u128::from(bar) * 18
        {
            return Ok((bars - 1, length));
        }
        if bars > MAX_CAPTURE_BARS {
            break;
        }
        length = length
            .checked_add(bar)
            .ok_or("captured midi clip length overflow")?;
        if last_required_tick < length && last_release <= length {
            return Ok((bars, length));
        }
    }
    Err("captured midi notes exceed the 64-bar clip limit")
}

pub(super) fn seconds_to_beat_raw(seconds: f64, bpm: f64) -> u64 {
    let beats = (seconds.max(0.0) * bpm / 60.0).max(0.0);
    let raw = (beats * (BeatTime::ONE.raw() as f64)).round();
    if !raw.is_finite() || raw <= 0.0 {
        0
    } else {
        raw.min(u64::MAX as f64) as u64
    }
}

#[cfg(test)]
#[test]
fn interval_pruning_matches_exhaustive_scores() {
    assert!(
        INTERVALS
            .iter()
            .all(|(_, weight)| (0.0..=1.0).contains(weight))
    );
    assert!(INTERVALS.windows(2).all(|p| p[0].1 >= p[1].1));
    for step in 0..=7500 {
        let ratio = f64::from(step) / 1000.0;
        let exhaustive = INTERVALS
            .iter()
            .map(|&(target, w)| {
                let err = (ratio - target).abs() / target.max(0.5);
                w * (-(err / 0.10).powi(2)).exp()
            })
            .fold(0.0, f64::max);
        assert_eq!(interval_score(ratio), exhaustive);
    }
}

#[test]
fn beat_grid_pruning_matches_exhaustive_subdivisions() {
    for at in (0..=8192)
        .map(|step| f64::from(step) / 1024.0)
        .chain([0.17, 0.175, 0.35, 0.355])
    {
        for rel in [at.next_down(), at, at.next_up()] {
            let exhaustive = {
                let d_whole = (rel - rel.round()).abs();
                let d_eighth = (rel * 2.0 - (rel * 2.0).round()).abs() * 0.5;
                let d_sixteenth = (rel * 4.0 - (rel * 4.0).round()).abs() * 0.25;
                let s_whole = (-(d_whole / 0.085).powi(2)).exp();
                let s_eighth = 0.62 * (-(d_eighth / 0.060).powi(2)).exp();
                let s_sixteenth = 0.30 * (-(d_sixteenth / 0.045).powi(2)).exp();
                s_whole.max(s_eighth).max(s_sixteenth)
            };
            assert_eq!(beat_grid_score(rel), exhaustive, "beat {rel}");
        }
    }
}
