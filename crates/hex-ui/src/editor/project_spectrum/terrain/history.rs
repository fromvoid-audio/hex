//! An overlap buffer for centered live measurements and a sliding reference cache.
use super::analysis::{Analyzer, Column, Frame};

pub(super) struct Stream {
    pub analyzer: Analyzer,
    pcm: Vec<Frame>,
    pub incoming: Vec<Frame>,
    center: usize,
}

impl Stream {
    pub fn new(rate: u32) -> Self {
        Self {
            analyzer: Analyzer::new(rate),
            pcm: Vec::new(),
            incoming: Vec::new(),
            center: 0,
        }
    }

    pub fn advance(&mut self, reset: bool) -> Vec<Column> {
        if reset {
            self.pcm.clear();
            self.center = 0;
        }
        self.pcm.append(&mut self.incoming);
        let mut columns = Vec::new();
        while self.center + self.analyzer.margin < self.pcm.len() {
            columns.push(self.analyzer.measure(&self.pcm, self.center));
            self.center += self.analyzer.hop;
        }
        let expired = self.center.saturating_sub(self.analyzer.margin);
        self.pcm.drain(..expired);
        self.center -= expired;
        columns
    }

    /// Fraction of a hop received since the last complete centered window.
    /// This offsets the painted image only. Keep the samples on their grid.
    pub fn phase(&self) -> f32 {
        let next = self.center + self.analyzer.margin + 1;
        1. - ((next - self.pcm.len()) as f32 / self.analyzer.hop as f32).min(1.)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Excerpt {
    pub start: usize,
    pub count: usize,
}

impl Excerpt {
    pub fn new(anchor: usize, total: usize, count: usize, hop: usize, follow: bool) -> Self {
        if follow {
            let end = anchor.min(total) / hop;
            return Self {
                start: end.saturating_sub(count) * hop,
                count: count.min(end),
            };
        }
        Self {
            start: anchor.min(total.saturating_sub(count * hop)),
            count: count.min(total.div_ceil(hop)),
        }
    }
    pub fn overlap(self, old: Option<Self>, hop: usize) -> usize {
        let Some(old) = old else {
            return 0;
        };
        let Some(skip) = self.start.checked_sub(old.start) else {
            return 0;
        };
        if !skip.is_multiple_of(hop) {
            return 0;
        }
        let available = old.count.saturating_sub(skip / hop);
        if available > self.count { 0 } else { available }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rolling_pcm_equals_the_same_file_window_across_variable_packet_sizes_and_gaps() {
        let mut stream = Stream::new(44_100);
        let mut reference = Analyzer::new(44_100);
        let mut pcm = vec![[0.; 2]; 20_000];
        pcm[960] = [1., -0.7];
        pcm[1202] = [-0.5, 0.3];
        let mut columns = Vec::new();
        for (i, packet) in pcm.chunks(257).enumerate() {
            stream.incoming.extend_from_slice(packet);
            columns.extend(stream.advance(i == 0));
        }
        assert_eq!(
            columns.len(),
            (pcm.len() - reference.margin).div_ceil(reference.hop)
        );
        for (i, c) in columns.iter().enumerate() {
            assert_eq!(c, &reference.measure(&pcm, i * reference.hop));
        }
        stream.incoming.resize(reference.margin + 1, [0.; 2]);
        assert_eq!(stream.advance(true)[0].bands, [[-140.; 2]; 30]);
    }

    #[test]
    fn excerpt_reuses_only_contiguous_measurements_and_clamps_ends() {
        let held = Excerpt::new(54_000, 100_000, 340, 20, false);
        assert_eq!(held.start, 54_000);
        let next = Excerpt::new(60_821, 100_000, 340, 20, true);
        assert_eq!(next.overlap(Some(held), 20), 339);
        assert_eq!(held.overlap(Some(next), 20), 0);
        let short = Excerpt::new(600, 601, 340, 20, false);
        assert_eq!((short.start, short.count), (0, 31));
    }

    #[test]
    fn following_from_a_loop_start_never_paints_future_columns() {
        let initial = Excerpt::new(120, 100_000, 340, 20, true);
        assert_eq!((initial.start, initial.count), (0, 6));
        let next = Excerpt::new(140, 100_000, 340, 20, true);
        assert_eq!(next.overlap(Some(initial), 20), 6);
        let wrapped = Excerpt::new(20, 100_000, 340, 20, true);
        assert_eq!(wrapped.overlap(Some(next), 20), 0);
    }

    #[test]
    fn live_scroll_phase_tracks_samples_without_rewriting_band_energy() {
        let mut stream = Stream::new(48_000);
        let hop = stream.analyzer.hop;
        stream.incoming.resize(stream.analyzer.margin + 1, [0.; 2]);
        let first = stream.advance(true);
        assert_eq!(first.len(), 1);
        assert_eq!(stream.phase(), 0.);
        stream.incoming.resize(hop / 2, [0.; 2]);
        assert!(stream.advance(false).is_empty());
        assert_eq!(stream.phase(), 0.5);
        stream.incoming.resize(hop / 2, [0.; 2]);
        assert_eq!(stream.advance(false), first);
        assert_eq!(stream.phase(), 0.);
    }
}
