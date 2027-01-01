//! Dense takes use a pitch mask per time column. The scale expands in powers
//! of two like the cell. Released gates are appended once, independently of
//! how often the tile repaints. Held gates and editor notes remain exact.
use super::{MidiTakeBinding, RecordedMidiNote, Recorder};
use hex_engine::midi_capture::MidiCaptureRoute;

const COLUMNS: usize = 128;

pub(super) struct CellOverview {
    start: u64,
    width: u64,
    seen: usize,
    pitches: [u128; COLUMNS],
}

impl CellOverview {
    fn new(start: u64, span: u64) -> Self {
        Self {
            start,
            width: span.max(1).div_ceil(COLUMNS as u64),
            seen: 0,
            pitches: [0; COLUMNS],
        }
    }

    fn append(&mut self, notes: &[RecordedMidiNote], overdub: Option<&MidiTakeBinding>) {
        for note in &notes[self.seen..] {
            let frames = match overdub {
                Some(binding) => {
                    let Some((span, _)) = binding.overdub_preview(note.start_frame, note.end_frame)
                    else {
                        continue;
                    };
                    span
                }
                None if note.start_frame < self.start => continue,
                None => note.start_frame..note.end_frame,
            };
            let from = frames.start.saturating_sub(self.start);
            let last = frames
                .end
                .saturating_sub(self.start)
                .saturating_sub(1)
                .max(from);
            while last / self.width >= COLUMNS as u64 {
                for i in 0..COLUMNS / 2 {
                    self.pitches[i] = self.pitches[2 * i] | self.pitches[2 * i + 1];
                }
                self.pitches[COLUMNS / 2..].fill(0);
                self.width *= 2;
            }
            let mask = 1u128.checked_shl(u32::from(note.pitch)).unwrap_or(0);
            for column in
                &mut self.pitches[(from / self.width) as usize..=(last / self.width) as usize]
            {
                *column |= mask;
            }
        }
        self.seen = notes.len();
    }

    pub(super) fn spans(&self) -> impl Iterator<Item = (u64, u64, u8, bool)> + '_ {
        let frame = |column: usize| {
            self.start
                .saturating_add(self.width.saturating_mul(column as u64))
        };
        self.pitches
            .iter()
            .enumerate()
            .flat_map(move |(i, &pitches)| {
                let mut attacks = if i == 0 {
                    pitches
                } else {
                    pitches & !self.pitches[i - 1]
                };
                std::iter::from_fn(move || {
                    if attacks == 0 {
                        return None;
                    }
                    let pitch = attacks.trailing_zeros();
                    attacks &= attacks - 1;
                    let length = self.pitches[i..]
                        .iter()
                        .take_while(|&&mask| mask & (1u128 << pitch) != 0)
                        .count();
                    Some((frame(i), frame(i + length), pitch as u8, false))
                })
            })
    }
}

impl Recorder {
    pub(super) fn update_overview(&mut self) {
        let Some(binding) = self.binding.as_ref() else {
            return;
        };
        if matches!(binding.capture_route(), MidiCaptureRoute::Arrangement) {
            return;
        }
        let Some(notes) = self
            .notes
            .as_deref()
            .or_else(|| self.take.as_ref().map(|t| t.notes()))
        else {
            return;
        };
        if notes.len() <= COLUMNS * 2 {
            return;
        }
        let start = self
            .take
            .as_ref()
            .map_or_else(|| binding.first_frame(), |t| t.first_frame());
        let start = self.cell_start.unwrap_or(start);
        let span = if binding.is_open_ended() {
            u64::from(binding.sample_rate()) * 2
        } else {
            binding.end_frame().saturating_sub(start)
        };
        let (start, span, overdub) = match binding.overdub_preview(start, start) {
            Some((_, limit)) => (0, limit, Some(binding.as_ref())),
            None => (start, span, None),
        };
        let cache = self
            .overview
            .get_or_insert_with(|| Box::new(CellOverview::new(start, span)));
        cache.append(notes, overdub);
    }
}

#[cfg(test)]
mod tests {
    use super::super::LiveMidiRecordingPreview;
    use super::*;

    #[test]
    fn dense_cell_merges_visible_spans_without_changing_editable_notes() {
        let start = 48_000;
        let gate = RecordedMidiNote {
            start_frame: start,
            end_frame: start + 8,
            channel: 1,
            pitch: 0,
            velocity: 127,
        };
        let mut notes = vec![gate; 1024];
        let mut overview = CellOverview::new(start, 96_000);
        overview.append(&notes, None);
        let cursor = start + 1_000_000;
        fn view<'a>(
            notes: &'a [RecordedMidiNote],
            overview: &'a CellOverview,
            cursor: u64,
        ) -> LiveMidiRecordingPreview<'a> {
            LiveMidiRecordingPreview {
                start_frame: overview.start,
                cell_start: None,
                end_frame: cursor,
                cursor,
                performance: Some(cursor),
                clip: None,
                completed: notes,
                take: None,
                overview: Some(overview),
                overdub: None,
            }
        }
        let live = view(&notes, &overview, cursor);
        assert_eq!(live.notes().count(), 1024);
        assert_eq!(live.cell_notes().count(), 1);
        assert_eq!(live.cell_notes().next().unwrap().0, start);
        let last = RecordedMidiNote {
            start_frame: cursor - 15,
            end_frame: cursor,
            pitch: 127,
            ..gate
        };
        notes.push(last);
        overview.append(&notes, None);
        let live = view(&notes, &overview, cursor);
        let spans = live.cell_notes().collect::<Vec<_>>();
        assert_eq!(spans.len(), 2);
        assert_eq!((spans[0].0, spans[0].2), (start, 0));
        assert_eq!(spans[1].2, 127);
        assert!(spans[1].0 <= last.start_frame && spans[1].1 >= last.end_frame);
        assert_eq!(live.notes().last(), Some((cursor - 15, cursor, 127, false)));
    }
}
