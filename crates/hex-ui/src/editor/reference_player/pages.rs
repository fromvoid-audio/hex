//! Read a bounded window of decoded stereo samples away from the output callback.

use std::ops::Range;

pub(super) fn visit_playback(
    frames: &[[f32; 2]],
    position: u64,
    horizon: u64,
    region: Option<Range<u64>>,
    mut touch: impl FnMut([f32; 2]),
) {
    let len = frames.len() as u64;
    // Match the player: zero means EOF and playback before a loop runs
    // through its end. At most one extra span covers even a one-frame loop.
    let region = region
        .map(|r| r.start..if r.end == 0 { len } else { r.end.min(len) })
        .filter(|r| !r.is_empty());
    let end = region.as_ref().map_or(len, |r| r.end);
    let start = position.min(end);
    let first = horizon.min(end - start);
    visit(
        &frames[start as usize..(start + first) as usize],
        &mut touch,
    );
    if let Some(region) = region {
        let count = (horizon - first).min(end - region.start);
        visit(
            &frames[region.start as usize..(region.start + count) as usize],
            touch,
        );
    }
}

fn visit(frames: &[[f32; 2]], mut touch: impl FnMut([f32; 2])) {
    // A 4 KiB stride also covers larger pages. Touch the final sample
    // separately because neither the buffer nor a seek is page aligned.
    const STRIDE: usize = 4096 / size_of::<[f32; 2]>();
    if let Some((last, rest)) = frames.split_last() {
        for &frame in rest.iter().step_by(STRIDE) {
            touch(frame);
        }
        touch(*last);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_unaligned_playback_through_the_last_partial_page() {
        let frames: Vec<_> = (0..50_000).map(|i| [i as f32; 2]).collect();
        let mut reads = Vec::new();
        visit_playback(&frames, 1_023, 22_050, None, |sample| {
            reads.push(sample[0] as usize)
        });
        assert_eq!(reads.first(), Some(&1_023));
        assert_eq!(reads.last(), Some(&23_072));
        assert!(reads.windows(2).all(|p| (1..=512).contains(&(p[1] - p[0]))));
        assert!(reads.len() <= 45);
    }

    #[test]
    fn follows_seeks_and_wraps_without_scanning_repeated_loops() {
        let frames: Vec<_> = (0..100).map(|i| [i as f32; 2]).collect();
        let reads = |pos, region| {
            let mut visits = Vec::new();
            visit_playback(&frames, pos, 20, region, |sample| {
                visits.push(sample[0] as usize)
            });
            visits
        };
        assert_eq!(reads(90, None), [90, 99]);
        let to_eof = Range { start: 40, end: 0 };
        assert_eq!(reads(90, Some(to_eof)), [90, 99, 40, 49]);
        assert_eq!(reads(20, Some(25..30)), [20, 29, 25, 29]);
        assert_eq!(reads(100, Some(14..15)), [14]);
        assert_eq!(reads(50, Some(100..200)), [50, 69]);
        assert!(reads(100, None).is_empty());
    }
}
