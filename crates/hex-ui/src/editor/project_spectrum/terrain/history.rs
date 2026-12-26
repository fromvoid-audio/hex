//! An overlap buffer for centered live measurements and a sliding reference cache.
use super::analysis::{Analyzer, Column, Frame};
use std::time::Instant;

pub(super) struct Stream {
    pub analyzer: Analyzer,
    pub highlights: super::highlights::History,
    pcm: Vec<Frame>,
    pub incoming: Vec<Frame>,
    center: usize,
}

impl Stream {
    pub fn new(rate: u32) -> Self {
        Self {
            analyzer: Analyzer::new(rate),
            highlights: Default::default(),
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

/// Presentation time in analysis hops. A background picture can be several
/// whole hops behind the stream, even after the history has reached capacity.
#[derive(Default)]
pub(super) struct Scroll {
    pub end: u64,
    phase: f32,
    limit: f32,
    motion: Option<(Instant, f32)>,
}

impl Scroll {
    const HOPS_PER_SECOND: f32 = 50.;
    // Cover a late refresh, but never run more than 40 ms ahead of the audio.
    const MAX_LEAD: f32 = 2.;

    fn phase_at(&self, now: Instant) -> f32 {
        let Some((at, speed)) = self.motion else {
            return self.phase;
        };
        let elapsed = now.saturating_duration_since(at).as_secs_f32();
        (self.phase + elapsed * speed).min(self.limit)
    }

    pub fn advance(&mut self, added: usize, phase: f32, at: Instant) {
        self.end += added as u64;
        // Bring the previous display position into the new column coordinates.
        // Correct small packet timing errors through speed, never a backward step.
        let predicted = self.phase_at(at) - added as f32;
        let error = phase - predicted;
        self.limit = phase + Self::MAX_LEAD;
        let speed = if self.motion.is_some() && error < Self::MAX_LEAD {
            self.phase = predicted;
            // Correct over 100 ms, limited to a 10% change in scroll speed.
            Self::HOPS_PER_SECOND + (error * 10.).clamp(-5., 5.)
        } else {
            self.phase = phase;
            Self::HOPS_PER_SECOND
        };
        self.motion = Some((at, speed));
    }

    pub fn pause(&mut self, now: Instant) {
        self.phase = self.phase_at(now);
        self.motion = None;
    }

    pub fn animating(&self, now: Instant) -> bool {
        self.motion.is_some() && self.phase_at(now) < self.limit
    }

    pub fn offset(&self, picture_end: u64, now: Instant) -> f32 {
        self.end.saturating_sub(picture_end) as f32 + self.phase_at(now)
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
    use std::time::Duration;

    #[test]
    fn delayed_picture_keeps_scrolling_across_hops_and_swaps_without_a_jump() {
        let mut scroll = Scroll::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        scroll.advance(510, 0.75, start);
        let old = scroll.end;
        assert_eq!(scroll.offset(old, start), 0.75);
        scroll.advance(1, 0.25, at(10));
        assert_eq!(scroll.offset(old, at(10)), 1.25);
        let next = scroll.end;
        scroll.advance(2, 0., at(45));
        for ms in [45, 50, 60] {
            let previous = scroll.offset(old, at(ms));
            assert!((previous - (0.75 + ms as f32 / 20.)).abs() < 0.0001);
            assert_eq!(previous, 1. + scroll.offset(next, at(ms)));
            assert_eq!(previous, 3. + scroll.offset(scroll.end, at(ms)));
        }
    }

    #[test]
    fn uneven_packets_change_speed_gently_and_a_pause_or_stall_stops_motion() {
        let mut scroll = Scroll::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        scroll.advance(2, 0., start);
        let image = scroll.end;
        let mut last = 0.;
        for ms in 1..=60 {
            match ms {
                14 => scroll.advance(1, 0., at(ms)),
                44 => scroll.advance(1, 0., at(ms)),
                _ => {}
            }
            let current = scroll.offset(image, at(ms));
            assert!((0.044..=0.056).contains(&(current - last)));
            last = current;
        }
        assert!(scroll.animating(at(60)));
        assert!(!scroll.animating(at(90)));
        assert_eq!(scroll.offset(image, at(90)), scroll.offset(image, at(500)));
        scroll.pause(at(60));
        assert!(!scroll.animating(at(61)));
        assert_eq!(scroll.offset(image, at(500)), last);
    }

    #[test]
    fn late_partial_packets_cannot_run_the_display_ahead_of_the_music() {
        let mut scroll = Scroll::default();
        let start = Instant::now();
        scroll.advance(2, 0., start);
        for i in 1..=4 {
            let now = start + Duration::from_millis(i * 50);
            let phase = i as f32 * 0.1;
            scroll.advance(0, phase, now);
            assert!(scroll.offset(scroll.end, now) <= phase + 2.);
        }
    }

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
