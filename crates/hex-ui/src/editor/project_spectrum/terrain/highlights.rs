//! Measured selection activity on the same hop grid as the mix surface.
use super::analysis::BANDS;
use hex_audio::spectrum::{SPECTRUM_BANDS, SpectrumFrame, band_center_hz};
use std::{collections::VecDeque, sync::Arc};

type Levels = [u8; BANDS];

struct Track {
    id: u64,
    pending: VecDeque<(u64, Levels)>,
}

#[derive(Default)]
pub(super) struct History {
    next: u64,
    tracks: Vec<Track>,
    bins: Option<[Option<usize>; SPECTRUM_BANDS]>,
}

impl History {
    pub fn prepare(&mut self, ids: &[u64], reset: bool) {
        if reset {
            self.next = 0;
        }
        if reset || !self.tracks.iter().map(|t| t.id).eq(ids.iter().copied()) {
            self.tracks = ids
                .iter()
                .map(|&id| Track {
                    id,
                    pending: VecDeque::new(),
                })
                .collect();
        }
    }

    pub fn measure(&mut self, id: u64, at: u64, frame: &SpectrumFrame, upper: f32, hop: usize) {
        let Ok(index) = self.tracks.binary_search_by_key(&id, |t| t.id) else {
            return;
        };
        let center = at.saturating_add(hop as u64 / 2) / hop as u64;
        // Bound in-flight measurements even for a pathological route delay.
        if center < self.next || center - self.next > super::geometry::LIMIT as u64 {
            return;
        }
        let bins = self.bins.get_or_insert_with(|| {
            std::array::from_fn(|i| {
                let hz = band_center_hz(frame.sample_rate_hz, i)?;
                (25.0..=upper).contains(&hz).then(|| {
                    (((hz / 25.).ln() / (upper / 25.).ln() * BANDS as f32) as usize).min(BANDS - 1)
                })
            })
        });
        let mut levels = [0; BANDS];
        for (&bin, &db) in bins.iter().zip(&frame.bins_dbfs) {
            if let Some(k) = bin {
                levels[k] = levels[k].max((db + 76.).clamp(0., 96.) as u8);
            }
        }
        let queue = &mut self.tracks[index].pending;
        // A shorter route can overtake observations still in flight.
        while queue.back().is_some_and(|(at, _)| *at >= center) {
            queue.pop_back();
        }
        queue.push_back((center, levels));
    }

    pub fn advance(&mut self) -> Activity {
        let now = self.next;
        self.next = self.next.saturating_add(1);
        // Only bridge the normal spacing of the worker's analysis frames.
        let radius = match self.tracks.len() {
            0..=8 => 1,
            9..=32 => 2,
            33..=128 => 3,
            _ => 5,
        };
        let mut active = Vec::new();
        let mut strongest = [0; BANDS];
        let mut peaks = [0; BANDS];
        for track in &mut self.tracks {
            let queue = &mut track.pending;
            while queue.len() > 1 && queue[1].0.abs_diff(now) <= queue[0].0.abs_diff(now) {
                queue.pop_front();
            }
            if let Some(&(center, levels)) = queue.front()
                && center.abs_diff(now) <= radius
                && levels != [0; BANDS]
            {
                for (band, &level) in levels.iter().enumerate() {
                    if level > peaks[band] {
                        peaks[band] = level;
                        strongest[band] = active.len();
                    }
                }
                active.push((track.id, levels));
            }
        }
        Activity((!active.is_empty()).then(|| Arc::new(Layers { active, strongest })))
    }
}

// Share history between the visible picture and the next raster job.
#[derive(Clone, Default)]
pub(super) struct Activity(Option<Arc<Layers>>);

struct Layers {
    active: Vec<(u64, Levels)>,
    strongest: [usize; BANDS],
}

impl Activity {
    pub fn at(&self, band: usize, spotlight: Option<u64>) -> Option<(u64, u8)> {
        let layers = self.0.as_ref()?;
        let index = match spotlight {
            Some(id) => layers
                .active
                .binary_search_by_key(&id, |(key, _)| *key)
                .ok()?,
            None => layers.strongest[band],
        };
        let (id, levels) = &layers.active[index];
        (levels[band] > 0).then_some((*id, levels[band]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(band: usize, db: f32) -> SpectrumFrame {
        let mut frame = SpectrumFrame::silent(48_000);
        frame.bins_dbfs[band] = db;
        frame
    }

    #[test]
    fn highlight_waits_for_arrival_and_keeps_overlapping_tracks_identifiable() {
        let upper = 16_000.;
        let hz = band_center_hz(48_000, 110).unwrap();
        let k = ((hz / 25.).ln() / 640_f32.ln() * BANDS as f32) as usize;
        let mut history = History::default();
        history.prepare(&[2, 8], true);
        history.measure(2, 4_800, &tone(110, -22.), upper, 960);
        history.measure(8, 4_800, &tone(110, -12.), upper, 960);
        assert!(history.advance().at(k, None).is_none());
        for _ in 1..5 {
            history.advance();
        }
        let visible = history.advance();
        assert_eq!(visible.at(k, None).unwrap().0, 8);
        assert_eq!(visible.at(k, Some(2)).unwrap().0, 2);
        assert_eq!(visible.at(0, None), None);
        history.prepare(&[5], false);
        history.measure(8, 5_760, &tone(110, -12.), upper, 960);
        assert!(history.advance().at(k, None).is_none());
        history.measure(5, 6_720, &tone(110, -12.), upper, 960);
        assert_eq!(history.advance().at(k, None).unwrap().0, 5);
        history.prepare(&[5], true);
        assert!(history.advance().at(k, None).is_none());
    }
}
