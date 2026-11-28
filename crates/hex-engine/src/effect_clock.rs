//! Borrowed Arrangement content clock before downstream alignment.
//! Tempo maps and transport origins stay host-owned; no callback allocation.
use crate::PreparedTempoMap;
use hex_lattice::NativeInstrumentClock;

pub(crate) struct ArrangementEffectClock<'a> {
    canonical: Option<&'a hex_project::TempoMap>,
    prepared: Option<&'a PreparedTempoMap>,
    start: u64,
    performance_start: Option<u64>,
    pass: Option<u64>,
    running: bool,
}

impl<'a> ArrangementEffectClock<'a> {
    pub(crate) fn canonical(tempo: Option<&'a hex_project::TempoMap>, start: u64) -> Self {
        Self {
            canonical: tempo,
            prepared: None,
            start,
            performance_start: Some(start),
            pass: Some(0),
            running: true,
        }
    }

    pub(crate) fn session(
        tempo: &'a PreparedTempoMap,
        start: u64,
        performance_start: u64,
        pass: u64,
        running: bool,
    ) -> Self {
        Self {
            canonical: None,
            prepared: Some(tempo),
            start,
            performance_start: Some(performance_start),
            pass: Some(pass),
            running,
        }
    }

    fn frame(&self, start: u64, offset: usize) -> Option<u64> {
        start.checked_add(if self.running {
            u64::try_from(offset).ok()?
        } else {
            0
        })
    }
}

impl NativeInstrumentClock for ArrangementEffectClock<'_> {
    fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
        let frame = self.frame(self.start, offset)?;
        if let Some(map) = self.canonical {
            Some(map.tempo_at(map.frame_to_beat(frame).ok()?).micro_bpm())
        } else {
            crate::MidiTiming::tempo_micro_bpm_at_frame(self.prepared?, frame)
        }
    }
    // This control-only view deliberately does not synthesize performance beats.
    fn beat_at_offset(&self, _offset: usize) -> Option<u64> {
        None
    }
    fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
        let frame = self.frame(self.start, offset)?;
        if let Some(tempo) = self.canonical {
            tempo.frame_to_beat(frame).ok().map(|beat| beat.raw())
        } else {
            self.prepared?
                .frame_to_beat(frame)
                .ok()
                .map(|beat| beat.raw())
        }
    }
    fn arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        self.frame(self.start, offset)
    }
    fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
        self.running.then_some(())?;
        self.frame(self.performance_start?, offset)
    }
    fn authored_arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        self.running.then_some(())?;
        self.frame(self.start, offset)
    }
    fn loop_pass_at_offset(&self, _offset: usize) -> Option<u64> {
        self.pass
    }
    fn transport_is_running(&self) -> Option<bool> {
        Some(self.running)
    }
    fn contiguous_running_frames(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
        if !self.running || len == 0 {
            return None;
        }
        let arr0 = self.frame(self.start, first_offset)?;
        let perf0 = self.frame(self.performance_start?, first_offset)?;
        arr0.checked_add((len - 1) as u64)?;
        perf0.checked_add((len - 1) as u64)?;
        Some((arr0, perf0))
    }
    fn arrangement_beat_range(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
        if len == 0 {
            return None;
        }
        let first = self.arrangement_beat_at_offset(first_offset)?;
        if !self.running || len == 1 {
            return Some((first, first));
        }
        let last_offset = first_offset.checked_add(len - 1)?;
        let last = self.arrangement_beat_at_offset(last_offset)?;
        (first <= last).then_some((first, last))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrangement_effect_clock_beat_range_covers_running_stopped_and_empty() {
        let project = hex_project::Project::new(48_000).unwrap();
        let tempo = PreparedTempoMap::prepare(project.tempo_map().clone(), 48_000).unwrap();

        let running = ArrangementEffectClock::session(&tempo, 100, 100, 0, true);
        assert_eq!(running.arrangement_beat_range(0, 0), None);
        let (first, last) = running.arrangement_beat_range(4, 64).unwrap();
        assert_eq!(Some(first), running.arrangement_beat_at_offset(4));
        assert_eq!(Some(last), running.arrangement_beat_at_offset(67));
        assert!(first < last);

        let stopped = ArrangementEffectClock::session(&tempo, 100, 100, 0, false);
        let (s_first, s_last) = stopped.arrangement_beat_range(4, 64).unwrap();
        assert_eq!(s_first, s_last);
        assert_eq!(Some(s_first), stopped.arrangement_beat_at_offset(4));
    }
}
