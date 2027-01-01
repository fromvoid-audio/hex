//! Same pitch, across all channels. Keep the union of all later authored
//! gates, including destructive cuts made by an author later erased itself.
//! Each pitch has a Fenwick tree of maximum ends in capture order. Within a
//! pass onsets are monotone, so two partitions and a range query determine
//! the first cut. Closing a held gate can decrease the maximum, so rebuild
//! its ancestors from their immediate children, never by scanning a pass.
use super::*;

struct Span {
    start: u64,
    end: u64,
    maximum: u64,
    edge: u64,
}

pub(in crate::midi_capture::replay) struct Coverage {
    by_pitch: Vec<u16>,
    offsets: [usize; 129],
    spans: Vec<Span>,
}

impl Coverage {
    pub fn prepare() -> Result<Self, Invalid> {
        let mut by_pitch = Vec::new();
        let mut spans = Vec::new();
        by_pitch
            .try_reserve_exact(MAX_GATES)
            .map_err(|_| CAPACITY)?;
        spans.try_reserve_exact(MAX_GATES).map_err(|_| CAPACITY)?;
        Ok(Self {
            by_pitch,
            offsets: [0; 129],
            spans,
        })
    }

    fn pitch(&self, pitch: u8) -> &[u16] {
        let p = usize::from(pitch);
        &self.by_pitch[self.offsets[p]..self.offsets[p + 1]]
    }

    pub fn append(&mut self, pitch: u8, start: u64, end: u64, edge: u64) {
        let after = usize::from(pitch) + 1;
        let index = self.spans.len();
        self.by_pitch.insert(self.offsets[after], index as u16);
        for offset in &mut self.offsets[after..] {
            *offset += 1;
        }
        self.spans.push(Span {
            start,
            end,
            maximum: end,
            edge,
        });
        self.rebuild(pitch, self.pitch(pitch).len());
    }

    pub fn close(&mut self, pitch: u8, index: usize, end: u64) {
        self.spans[index].end = end;
        let ids = self.pitch(pitch);
        let mut rank = ids.partition_point(|&id| usize::from(id) < index) + 1;
        let length = ids.len();
        while rank <= length {
            self.rebuild(pitch, rank);
            rank += rank & rank.wrapping_neg();
        }
    }

    fn rebuild(&mut self, pitch: u8, rank: usize) {
        let ids = self.pitch(pitch);
        let id = usize::from(ids[rank - 1]);
        let own = self.spans[id].end;
        let first = rank & (rank - 1);
        self.spans[id].maximum = own.max(self.furthest(ids, first, rank - 1));
    }

    fn furthest(&self, ids: &[u16], first: usize, mut last: usize) -> u64 {
        let mut end = 0;
        while last > first {
            let node = &self.spans[usize::from(ids[last - 1])];
            let left = last & (last - 1);
            if left >= first {
                end = end.max(node.maximum);
                last = left;
            } else {
                end = end.max(node.end);
                last -= 1;
            }
        }
        end
    }

    pub fn recorded_end(&self, pitch: u8, id: usize, edge: u64, shadow: &mut u16) -> Option<u64> {
        let note = self.spans.get(id)?;
        if note.edge > edge {
            return None;
        }
        if let Some(later) = shadow.checked_sub(1).map(usize::from)
            && id < later
            && self.spans[later].end > note.start
        {
            return None;
        }
        self.cut(pitch, id + 1, edge, note.start, note.end, shadow)
    }

    pub fn cut(
        &self,
        pitch: u8,
        after: usize,
        edge: u64,
        start: u64,
        mut end: u64,
        shadow: &mut u16,
    ) -> Option<u64> {
        if pitch > 127 || end <= start {
            return None;
        }
        let ids = self.pitch(pitch);
        let span = |id: u16| &self.spans[usize::from(id)];
        let mut at = ids.partition_point(|&id| usize::from(id) < after);
        while at < ids.len() {
            let pass = span(ids[at]).edge;
            if pass > edge {
                break;
            }
            let last = at + ids[at..].partition_point(|&id| span(id).edge == pass);
            let split = at + ids[at..last].partition_point(|&id| span(id).start <= start);
            // Remember a later interval while walking ordered onsets.
            // Further older starts under that interval need no tree walk.
            if split > at && span(ids[split - 1]).end > start {
                *shadow = ids[split - 1] + 1;
                return None;
            }
            if self.furthest(ids, at, split) > start {
                return None;
            }
            // A compensated gate collapsed to zero is never authored.
            if let Some(next) = ids[split..last]
                .iter()
                .map(|&id| span(id))
                .find(|n| n.end > n.start)
            {
                end = end.min(next.start);
            }
            at = last;
        }
        Some(end)
    }
}
