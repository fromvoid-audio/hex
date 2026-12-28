//! Read a bounded window of decoded stereo samples away from the output callback.

use std::ops::Range;

pub(super) fn samples(
    frames: &[[f32; 2]],
    position: u64,
    horizon: u64,
    region: Option<Range<u64>>,
) -> impl Iterator<Item = [f32; 2]> {
    spans(frames.len() as u64, position, horizon, region)
        .into_iter()
        .flat_map(move |span| page_samples(frames, span))
}

pub(super) fn spans(
    len: u64,
    position: u64,
    horizon: u64,
    region: Option<Range<u64>>,
) -> [Range<u64>; 2] {
    // Match the player: zero means EOF and playback before a loop runs
    // through its end. At most one extra span covers even a one-frame loop.
    let region = region
        .map(|r| r.start..if r.end == 0 { len } else { r.end.min(len) })
        .filter(|r| !r.is_empty());
    let end = region.as_ref().map_or(len, |r| r.end);
    let start = position.min(end);
    let first = horizon.min(end - start);
    let restart = region.map_or(end, |r| r.start);
    let second = (horizon - first).min(end - restart);
    [start..start + first, restart..restart + second]
}

pub(super) fn page_samples(
    frames: &[[f32; 2]],
    span: Range<u64>,
) -> impl Iterator<Item = [f32; 2]> {
    // A 4 KiB stride also covers larger pages. Touch the final sample
    // separately because neither the buffer nor a seek is page aligned.
    const STRIDE: usize = 4096 / size_of::<[f32; 2]>();
    let slice = frames
        .get(span.start as usize..span.end as usize)
        .unwrap_or_default();
    let rest = &slice[..slice.len().saturating_sub(1)];
    rest.iter().step_by(STRIDE).chain(slice.last()).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_unaligned_playback_through_the_last_partial_page() {
        let frames: Vec<_> = (0..50_000).map(|i| [i as f32; 2]).collect();
        let reads: Vec<_> = samples(&frames, 1_023, 22_050, None)
            .map(|sample| sample[0] as usize)
            .collect();
        assert_eq!(reads.first(), Some(&1_023));
        assert_eq!(reads.last(), Some(&23_072));
        assert!(reads.windows(2).all(|p| (1..=512).contains(&(p[1] - p[0]))));
        assert!(reads.len() <= 45);
    }

    #[test]
    fn follows_seeks_and_wraps_without_scanning_repeated_loops() {
        let frames: Vec<_> = (0..100).map(|i| [i as f32; 2]).collect();
        let reads = |pos, region| {
            samples(&frames, pos, 20, region)
                .map(|sample| sample[0] as usize)
                .collect::<Vec<_>>()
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
