//! Explicit division/attack chosen-boundary scheduling phase for [`SequentialBeats`].
//! All boundary generation, group planning, first-pass synthesis, and sustain bed DSP
//! live canonically in `crate::beats::{plan, groups, synthesis}`.
use super::*;

impl SequentialBeats {
    /// Generate the next logical boundary in `self.chosen_boundaries` (for `division_frames`
    /// or explicit `attacks`). Pure metadata math, O(1) work per boundary.
    pub(super) fn ensure_chosen_boundary(&mut self, needed_index: usize) -> Result<(), Error> {
        let cfg = ChosenStreamConfig {
            map: &self.config.map,
            attacks: &self.config.attacks,
            division_frames: self.division_frames,
            region_length: self.config.region_length,
            looping: self.config.looping,
            first_source_q32: self.first_source_q32,
            end_source_q32: self.end_source_q32,
            last_cycle: self.last_cycle,
            total_output: self.total,
            max_boundaries: None,
        };
        let mut never_cancel = || false;
        let env_boundaries = &mut self.env_boundaries;
        let decay = self.decay;
        self.chosen_stream.ensure_through(
            &cfg,
            &mut self.chosen_boundaries,
            needed_index,
            &mut CancelBudget(&mut never_cancel),
            |boundary| {
                if decay == 100 {
                    return Ok(());
                }
                if let Some(last) = env_boundaries.last()
                    && last.output >= boundary.output
                {
                    return Ok(());
                }
                env_boundaries
                    .try_reserve(1)
                    .map_err(|_| Error::Allocation)?;
                env_boundaries.push(boundary);
                Ok(())
            },
        )
    }

    pub(super) fn step_chosen<S: GranularSource>(
        &mut self,
        phase: ChosenPhase,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<(), S::Error> {
        match phase {
            ChosenPhase::NeedGroup {
                mut group_index,
                history,
                mut cursor,
            } => {
                // Prune old chosen boundaries strictly before group_index.
                if group_index > 8 {
                    let drop = group_index - 1;
                    self.chosen_boundaries.drain(..drop);
                    group_index -= drop;
                }
                // Prune old physical anchors strictly before all active indices and any
                // pending previous_source_cut lookup window so long streams stay bounded.
                let mut keep_from = cursor
                    .bounds
                    .prev
                    .min(cursor.bounds.next)
                    .min(cursor.future_idx)
                    .min(cursor.last_attack.unwrap_or(cursor.future_idx));
                if let Some(cut) = history.source_cut {
                    let cut_idx = self.physical_anchors.partition_point(|x| x.source < cut);
                    keep_from = keep_from.min(cut_idx);
                }
                let dropped = self.prune_physical_anchors(keep_from);
                cursor.bounds.prev -= dropped;
                cursor.bounds.next -= dropped;
                cursor.future_idx -= dropped;
                if let Some(idx) = cursor.last_attack.as_mut() {
                    *idx -= dropped;
                }
                self.ensure_chosen_boundary(group_index + 2)
                    .map_err(S::Error::from)?;
                if group_index + 1 >= self.chosen_boundaries.len() {
                    self.ready_end = self.total;
                    self.phase = EnginePhase::Chosen(ChosenPhase::Done);
                    return Ok(());
                }
                let a = self.chosen_boundaries[group_index];
                let b = self.chosen_boundaries[group_index + 1];
                let has_more_groups = group_index + 2 < self.chosen_boundaries.len()
                    || !self.chosen_stream.emitted_last;
                // Ensure physical anchors exist up through `b.source` AND the next physical
                // attack after `b.source` (within horizon).
                let target_src = b.source.ceil() as i128 + 1;
                if !self.ensure_physical_through(target_src, source, scratch, cancel)? {
                    self.phase = EnginePhase::Chosen(ChosenPhase::NeedGroup {
                        group_index,
                        history,
                        cursor,
                    });
                    return Ok(());
                }
                let after_b_idx = self
                    .physical_anchors
                    .iter()
                    .position(|x| x.attack && x.source >= b.source);
                if after_b_idx.is_none() && !self.physical_stream.emitted_last {
                    let tail_idx = self.physical_anchors.len().saturating_sub(1);
                    if self
                        .ensure_next_physical_attack(tail_idx, source, scratch, cancel)?
                        .is_none()
                    {
                        self.phase = EnginePhase::Chosen(ChosenPhase::NeedGroup {
                            group_index,
                            history,
                            cursor,
                        });
                        return Ok(());
                    }
                }
                let Some(bank) = self.bank.as_ref() else {
                    return Err(Error::Invalid("beats filter bank missing").into());
                };
                let drained = &self.history;
                let sample_rate = self.config.sample_rate;
                let plan = plan_group(
                    &GroupPlanInput {
                        a,
                        b,
                        is_after_first: a.output > 0 || group_index > 0,
                        has_more_groups,
                        first_physical_source: self.first_source_q32 as f64 / Q32 as f64,
                        physical_end: self.end_source_q32 as f64 / Q32 as f64,
                        sample_rate,
                        pitch: self.pitch,
                        tail: self.tail,
                        history,
                        physical: &self.physical_anchors,
                        bank,
                    },
                    &mut cursor,
                    &mut StreamSource(source),
                    |_| Ok(drained.output_background(sample_rate)),
                    &mut CancelBudget(cancel),
                )?;
                cursor.bounds.next = cursor
                    .bounds
                    .next
                    .min(self.physical_anchors.len().saturating_sub(1));
                self.phase = EnginePhase::Chosen(ChosenPhase::FirstPass {
                    group_index,
                    a,
                    b,
                    plan,
                    age: 0,
                    prior_history: history,
                    cursor,
                });
                Ok(())
            }
            ChosenPhase::FirstPass {
                group_index,
                a,
                b,
                plan,
                age,
                prior_history,
                mut cursor,
            } => {
                let Some(bank) = self.bank.as_ref() else {
                    return Err(Error::Invalid("beats filter bank missing").into());
                };
                let chunk_end = (age + FIRST_PASS_CHUNK_FRAMES).min(plan.sounding);
                let last_phys = self.physical_anchors.len().saturating_sub(1);
                let window = if age < chunk_end {
                    let min_bound =
                        self.physical_anchors[cursor.bounds.prev].source.floor() as i128;
                    let max_bound =
                        (self.physical_anchors[last_phys].source.ceil() as i128 - 1).max(min_bound);
                    ScratchWindow::load_tap_window(
                        source,
                        scratch,
                        a.source + age as f64 * self.pitch,
                        a.source + (chunk_end - 1) as f64 * self.pitch,
                        min_bound,
                        max_bound,
                    )?
                } else {
                    None
                };
                let chunk = GroupPassChunk {
                    a,
                    b,
                    plan,
                    sample_rate: self.config.sample_rate,
                    pitch: self.pitch,
                    excluded_before: prior_history.source_cut,
                    age_start: age,
                    age_end: chunk_end,
                    physical: &self.physical_anchors,
                    bank,
                };
                let last_ready = {
                    let mut windowed = WindowedSource { source, window };
                    let mut sink = SequentialOverlap {
                        overlap: &mut self.overlap,
                        history: &self.history,
                    };
                    step_group_first_pass(
                        &chunk,
                        &mut cursor.bounds,
                        &mut windowed,
                        &mut sink,
                        &mut CancelBudget(cancel),
                    )?
                };
                if let Some(ready) = last_ready {
                    self.ready_end = ready;
                }
                if chunk_end < plan.sounding {
                    self.phase = EnginePhase::Chosen(ChosenPhase::FirstPass {
                        group_index,
                        a,
                        b,
                        plan,
                        age: chunk_end,
                        prior_history,
                        cursor,
                    });
                    return Ok(());
                }
                let next_history = next_group_history(&chunk, &cursor.bounds, prior_history);
                if plan.sustain {
                    self.ready_end = plan.blend_start;
                    let span = Span {
                        start: plan.blend_start,
                        end: b.output,
                        source_start: plan.safe_start,
                        source_end: plan.safe_end,
                        locked_end: plan.align_end,
                    };
                    let continuation = Some(Continuation {
                        source: a.source + (plan.blend_start - a.output) as f64 * self.pitch,
                        target: b.source,
                        native_end: plan.native_end,
                        fade: plan.overlap_len as usize,
                    });
                    if let Some(bed) = self
                        .init_bed_state(span, continuation)
                        .map_err(S::Error::from)?
                    {
                        self.phase = EnginePhase::Chosen(ChosenPhase::SustainBed {
                            group_index,
                            history: next_history,
                            cursor,
                            bed,
                        });
                    } else {
                        self.ready_end = b.output;
                        self.phase = EnginePhase::Chosen(ChosenPhase::NeedGroup {
                            group_index: group_index + 1,
                            history: next_history,
                            cursor,
                        });
                    }
                } else {
                    self.ready_end = plan.native_end;
                    if plan.native_end < b.output {
                        self.phase = EnginePhase::Chosen(ChosenPhase::Silence {
                            group_index,
                            b,
                            at: plan.native_end,
                            history: next_history,
                            cursor,
                        });
                    } else {
                        self.phase = EnginePhase::Chosen(ChosenPhase::NeedGroup {
                            group_index: group_index + 1,
                            history: next_history,
                            cursor,
                        });
                    }
                }
                Ok(())
            }
            ChosenPhase::SustainBed {
                group_index,
                history,
                cursor,
                mut bed,
            } => {
                let finished = self.step_bed_state(&mut bed, true, source, scratch, cancel)?;
                if finished {
                    self.phase = EnginePhase::Chosen(ChosenPhase::NeedGroup {
                        group_index: group_index + 1,
                        history,
                        cursor,
                    });
                } else {
                    self.phase = EnginePhase::Chosen(ChosenPhase::SustainBed {
                        group_index,
                        history,
                        cursor,
                        bed,
                    });
                }
                Ok(())
            }
            ChosenPhase::Silence {
                group_index,
                b,
                mut at,
                history,
                cursor,
            } => {
                let chunk_end = (at + COPY_CHUNK_FRAMES).min(b.output);
                while at < chunk_end {
                    self.overlap
                        .add(i128::from(at), [0.0; 2], 1.0)
                        .map_err(S::Error::from)?;
                    at += 1;
                }
                self.ready_end = at;
                if at >= b.output {
                    self.phase = EnginePhase::Chosen(ChosenPhase::NeedGroup {
                        group_index: group_index + 1,
                        history,
                        cursor,
                    });
                } else {
                    self.phase = EnginePhase::Chosen(ChosenPhase::Silence {
                        group_index,
                        b,
                        at,
                        history,
                        cursor,
                    });
                }
                Ok(())
            }
            ChosenPhase::Done => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ToneSource {
        len: usize,
    }

    impl GranularSource for ToneSource {
        type Error = Error;

        fn window(&mut self, start: i128, output: &mut [[f64; 2]]) -> Result<(), Self::Error> {
            for (offset, slot) in output.iter_mut().enumerate() {
                *slot = self.frame(start + offset as i128)?;
            }
            Ok(())
        }

        fn frame(&mut self, index: i128) -> Result<[f64; 2], Self::Error> {
            let v = if index < 0 || index >= self.len as i128 {
                0.0
            } else {
                ((index as f64) * 0.08).sin() * 0.4
            };
            Ok([v, v])
        }
    }

    #[test]
    fn chosen_phase_renders_division_grid_alternating_tail() {
        let map = TimeMap::new(
            vec![crate::MapSegment {
                output_start: 0,
                output_end: 3_072,
                source_start_q32: 0,
                source_end_q32: i128::from(2_048_u64) * Q32,
            }],
            3_072,
        )
        .unwrap();
        let mut cancel = || false;
        let mut beats = SequentialBeats::new(
            SequentialBeatsConfig {
                map,
                sample_rate: 48_000,
                mode: Mode::Beats {
                    tail: Tail::Alternating,
                    decay: 75,
                    division_frames: Some(512),
                },
                region_length: 2_048,
                looping: false,
                attacks: Vec::new(),
                pitch_cents: 0,
                resampler: Resampler::V2,
            },
            &mut cancel,
        )
        .unwrap();
        let mut source = ToneSource { len: 2_048 };
        let mut scratch = vec![[0.0; 2]; beats.max_source_frames()];
        let mut total = 0usize;
        let mut buf = vec![[0.0; 2]; 4_096];
        while !beats.is_complete() {
            let _ = beats
                .advance(&mut source, &mut scratch, &mut cancel)
                .unwrap();
            let avail = beats.available();
            if avail > 0 {
                beats.drain(&mut buf[..avail]).unwrap();
                total += avail;
            }
        }
        assert_eq!(total, 3_072);
    }

    struct PeriodicImpulseLoop {
        region: usize,
        period: usize,
    }

    impl GranularSource for PeriodicImpulseLoop {
        type Error = Error;

        fn window(&mut self, start: i128, output: &mut [[f64; 2]]) -> Result<(), Self::Error> {
            for (offset, slot) in output.iter_mut().enumerate() {
                *slot = self.frame(start + offset as i128)?;
            }
            Ok(())
        }

        fn frame(&mut self, index: i128) -> Result<[f64; 2], Self::Error> {
            let local = index.rem_euclid(self.region as i128) as usize;
            let phase = local % self.period;
            let v = if phase < 6 {
                0.85
            } else {
                0.02 * ((local as f64) * 0.07).sin()
            };
            Ok([v, v])
        }
    }

    #[test]
    fn chosen_phase_prunes_physical_anchors_over_long_stream() {
        let region = 2_048u64;
        let source_end = 40_960u64; // 20 cycles, ~80 detected attacks
        let output_end = 49_152u64;
        let map = TimeMap::new(
            vec![crate::MapSegment {
                output_start: 0,
                output_end,
                source_start_q32: 0,
                source_end_q32: i128::from(source_end) * Q32,
            }],
            output_end as usize,
        )
        .unwrap();
        let mut cancel = || false;
        let mut beats = SequentialBeats::new(
            SequentialBeatsConfig {
                map,
                sample_rate: 48_000,
                mode: Mode::Beats {
                    tail: Tail::Forward,
                    decay: 75,
                    division_frames: Some(512),
                },
                region_length: region,
                looping: true,
                attacks: Vec::new(),
                pitch_cents: 0,
                resampler: Resampler::V2,
            },
            &mut cancel,
        )
        .unwrap();
        let mut source = PeriodicImpulseLoop {
            region: region as usize,
            period: 512,
        };
        let mut scratch = vec![[0.0; 2]; beats.max_source_frames()];
        let mut buf = vec![[0.0; 2]; 8_192];
        let mut total = 0usize;
        let mut max_physical_anchors = 0usize;
        let mut max_chosen_boundaries = 0usize;
        let mut max_backing_bytes = 0usize;
        while !beats.is_complete() {
            beats
                .advance(&mut source, &mut scratch, &mut cancel)
                .unwrap();
            max_physical_anchors = max_physical_anchors.max(beats.physical_anchors.len());
            max_chosen_boundaries = max_chosen_boundaries.max(beats.chosen_boundaries.len());
            max_backing_bytes = max_backing_bytes.max(beats.backing_bytes().unwrap());
            let avail = beats.available();
            if avail > 0 {
                beats.drain(&mut buf[..avail]).unwrap();
                total += avail;
            }
        }
        assert_eq!(total, output_end as usize);
        assert!(max_backing_bytes <= MAX_SCRATCH_BYTES);
        // Without pruning, ~80 physical anchors would accumulate; pruning keeps the window tiny.
        assert!(
            max_physical_anchors <= 32,
            "expected pruned physical_anchors <= 32, got {max_physical_anchors}"
        );
        assert!(
            max_chosen_boundaries <= 24,
            "expected pruned chosen_boundaries <= 24, got {max_chosen_boundaries}"
        );
    }
}
