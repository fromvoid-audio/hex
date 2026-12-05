//! Private Copy-only logical boundaries and shared chosen-grid boundary stream.
//! Logical boundaries schedule preserve segments and decay; they do not become physical attacks.
use super::*;
use synthesis::BoundaryView;
#[cfg(test)]
use synthesis::{Span, reflected_in_view};

#[derive(Clone, Copy, Debug)]
pub(crate) struct ChosenStream {
    pub(crate) next_cycle: i128,
    pub(crate) next_item: usize,
    pub(crate) emitted_first: bool,
    pub(crate) emitted_last: bool,
    pub(crate) last_output: u64,
    pub(crate) last_source: f64,
}

pub(crate) struct ChosenStreamConfig<'a> {
    pub(crate) map: &'a TimeMap,
    pub(crate) attacks: &'a [u64],
    pub(crate) division_frames: Option<u64>,
    pub(crate) region_length: u64,
    pub(crate) looping: bool,
    pub(crate) first_source_q32: i128,
    pub(crate) end_source_q32: i128,
    pub(crate) last_cycle: i128,
    pub(crate) total_output: u64,
    pub(crate) max_boundaries: Option<usize>,
}

impl ChosenStream {
    pub(crate) fn new(first_cycle: i128, first_source_q32: i128) -> Self {
        Self {
            next_cycle: first_cycle,
            next_item: 0,
            emitted_first: false,
            emitted_last: false,
            last_output: 0,
            last_source: first_source_q32 as f64 / Q32 as f64,
        }
    }

    /// Emit logical chosen boundaries into `out` until `out.len() > needed_index`
    /// or the end boundary has been emitted.
    pub(crate) fn ensure_through<B: BeatsBudget>(
        &mut self,
        cfg: &ChosenStreamConfig<'_>,
        out: &mut Vec<Boundary>,
        needed_index: usize,
        budget: &mut B,
        mut on_boundary: impl FnMut(Boundary) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if !self.emitted_first {
            let first = Boundary {
                source: cfg.first_source_q32 as f64 / Q32 as f64,
                output: 0,
            };
            out.try_reserve(1).map_err(|_| Error::Allocation)?;
            out.push(first);
            on_boundary(first)?;
            self.emitted_first = true;
            self.last_output = 0;
            self.last_source = first.source;
        }
        let region = i128::from(cfg.region_length);
        let step_division = if cfg.attacks.is_empty() {
            Some(
                cfg.division_frames
                    .ok_or(Error::Invalid("preserve division missing"))?,
            )
        } else {
            None
        };
        let count_per_cycle = if let Some(division) = step_division {
            usize::try_from((cfg.region_length - 1) / division + 1)
                .map_err(|_| Error::Invalid("beat divisions exceed bounded source plan"))?
        } else {
            cfg.attacks.len()
        };
        while out.len() <= needed_index && !self.emitted_last {
            if self.next_cycle > cfg.last_cycle || (self.next_cycle > 0 && !cfg.looping) {
                let end_b = Boundary {
                    source: cfg.end_source_q32 as f64 / Q32 as f64,
                    output: cfg.total_output,
                };
                out.try_reserve(1).map_err(|_| Error::Allocation)?;
                out.push(end_b);
                on_boundary(end_b)?;
                self.emitted_last = true;
                break;
            }
            let cycle = self.next_cycle;
            let i = self.next_item;
            if i == 0 {
                budget.charge(count_per_cycle as u64 * 16)?;
            }
            if i >= count_per_cycle {
                self.next_cycle += 1;
                self.next_item = 0;
                continue;
            }
            self.next_item += 1;
            let at = if let Some(division) = step_division {
                i as u64 * division
            } else {
                cfg.attacks[i]
            };
            let src = cycle * region + i128::from(at);
            if let Some(output) = cfg.map.output_for_source(src * Q32)
                && output < cfg.total_output
                && output >= self.last_output
                && (src as f64) > self.last_source
            {
                if cfg.max_boundaries.is_some_and(|cap| out.len() == cap) {
                    return Err(Error::Invalid(
                        "logical preserve schedule exceeds bounded plan",
                    ));
                }
                let b = Boundary {
                    source: src as f64,
                    output,
                };
                out.try_reserve(1).map_err(|_| Error::Allocation)?;
                out.push(b);
                on_boundary(b)?;
                self.last_output = output;
                self.last_source = b.source;
            }
        }
        Ok(())
    }
}

pub(super) enum Schedule<'a> {
    Physical(&'a [Anchor]),
    Chosen(Vec<Boundary>),
}

pub(super) fn scratch(request: &Request<'_>) -> usize {
    if request.attacks.is_empty()
        && matches!(
            request.mode,
            Mode::Beats {
                division_frames: None,
                ..
            }
        )
    {
        0
    } else {
        (MAX_MAP_SEGMENTS + 2) * std::mem::size_of::<Boundary>()
    }
}

impl<'a> Schedule<'a> {
    pub(super) fn prepare(
        request: &Request<'_>,
        physical: &'a [Anchor],
        work: &mut Work<'_>,
    ) -> Result<Self, Error> {
        let Mode::Beats {
            division_frames, ..
        } = request.mode
        else {
            return Err(Error::Invalid("logical preserve mode mismatch"));
        };
        if request.attacks.is_empty() && division_frames.is_none() {
            return Ok(Self::Physical(physical));
        }
        let mut points = Vec::new();
        points
            .try_reserve_exact(MAX_MAP_SEGMENTS + 2)
            .map_err(|_| Error::Allocation)?;
        let Some((first_segment, rest_segments)) = request.map.segments().split_first() else {
            return Err(Error::Invalid("time map requires at least one segment"));
        };
        let last_segment = rest_segments.last().unwrap_or(first_segment);
        let region = i128::from(request.input.region_length);
        let first = first_segment
            .source_start_q32
            .div_euclid(Q32)
            .div_euclid(region);
        let first = if request.input.looping {
            first
        } else {
            first.max(0)
        };
        let end = last_segment.source_end_q32;
        let last = end.div_euclid(Q32).div_euclid(region);
        if last - first > MAX_MAP_SEGMENTS as i128 {
            return Err(Error::Invalid(
                "logical preserve cycle count exceeds bounded plan",
            ));
        }
        let mut stream = ChosenStream::new(first, first_segment.source_start_q32);
        let cfg = ChosenStreamConfig {
            map: request.map,
            attacks: request.attacks,
            division_frames,
            region_length: request.input.region_length,
            looping: request.input.looping,
            first_source_q32: first_segment.source_start_q32,
            end_source_q32: end,
            last_cycle: last,
            total_output: request.output_frames as u64,
            max_boundaries: Some(MAX_MAP_SEGMENTS),
        };
        stream.ensure_through(
            &cfg,
            &mut points,
            usize::MAX - 1,
            &mut WorkBudget(work),
            |_| Ok(()),
        )?;
        Ok(Self::Chosen(points))
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Physical(x) => x.len(),
            Self::Chosen(x) => x.len(),
        }
    }

    pub(super) fn point(&self, index: usize) -> Boundary {
        match self {
            Self::Physical(x) => Boundary {
                source: x[index].source,
                output: x[index].output,
            },
            Self::Chosen(x) => x[index],
        }
    }

    pub(super) fn view(&self) -> BoundaryView<'_> {
        match self {
            Self::Physical(x) => BoundaryView::Anchors(x),
            Self::Chosen(x) => BoundaryView::Boundaries(x),
        }
    }

    #[cfg(test)]
    fn reflected(&self, span: Span, output: i128, pitch: f64) -> Option<(f64, f64)> {
        reflected_in_view(self.view(), span, output, pitch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflected_schedule_finishes_native_pass_excludes_guard_and_has_no_compression_reverse() {
        let points = [
            Anchor {
                source: 0.0,
                output: 0,
                before: 0,
                after: 0,
                attack: false,
            },
            Anchor {
                source: 64.0,
                output: 256,
                before: 0,
                after: 0,
                attack: false,
            },
        ];
        let schedule = Schedule::Physical(&points);
        let span = Span {
            start: 0,
            end: 256,
            source_start: 0.0,
            source_end: 64.0,
            locked_end: false,
        };
        for at in 0..64 {
            assert_eq!(schedule.reflected(span, at, 1.0), Some((at as f64, 1.0)));
        }
        for (at, expected) in [
            (64, (62.0, -1.0)),
            (125, (1.0, -1.0)),
            (126, (0.0, 1.0)),
            (127, (1.0, 1.0)),
        ] {
            assert_eq!(schedule.reflected(span, at, 1.0), Some(expected));
        }
        let protected = Span {
            start: 8,
            source_start: 8.0,
            ..span
        };
        for at in 8..256 {
            assert!(schedule.reflected(protected, at, 1.0).unwrap().0 >= 8.0);
        }
        let compressed = Span { end: 32, ..span };
        for at in 0..32 {
            assert!(schedule.reflected(compressed, at, 1.0).is_none());
        }
    }
}
