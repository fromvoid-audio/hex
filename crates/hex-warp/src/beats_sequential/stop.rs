//! `Tail::Off` stop-at-segment-end scheduling phase for [`SequentialBeats`].
//! All segment planning and per-sample DSP lives canonically in `crate::beats::stop`.
use super::*;

impl SequentialBeats {
    pub(super) fn step_stop<S: GranularSource>(
        &mut self,
        phase: StopPhase,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<(), S::Error> {
        match phase {
            StopPhase::NeedSegment {
                mut seg_index,
                previous_gap,
                prev_seg_source,
            } => {
                if !self.physical_stream.emitted_first {
                    let first_src = self.first_source_q32.div_euclid(Q32);
                    if !self.ensure_physical_through(first_src, source, scratch, cancel)? {
                        return Ok(());
                    }
                }
                let dropped = self.prune_physical_anchors(seg_index);
                seg_index -= dropped;
                while self.physical_anchors.len() <= seg_index + 2
                    && !self.physical_stream.emitted_last
                {
                    let frontier = if self.physical_stream.next_cycle > self.last_cycle {
                        self.end_source_q32.div_euclid(Q32)
                    } else {
                        self.physical_stream.next_cycle * i128::from(self.config.region_length)
                            + i128::from(self.physical_stream.next_onset_local)
                    };
                    let target = (frontier + 16_384).min(self.end_source_q32.div_euclid(Q32));
                    if !self.ensure_physical_through(target, source, scratch, cancel)? {
                        self.phase = EnginePhase::Stop(StopPhase::NeedSegment {
                            seg_index,
                            previous_gap,
                            prev_seg_source,
                        });
                        return Ok(());
                    }
                }
                if seg_index + 1 >= self.physical_anchors.len() {
                    self.ready_end = self.total;
                    self.phase = EnginePhase::Stop(StopPhase::Done);
                    return Ok(());
                }
                let a = Boundary {
                    source: self.physical_anchors[seg_index].source,
                    output: self.physical_anchors[seg_index].output,
                };
                let b = Boundary {
                    source: self.physical_anchors[seg_index + 1].source,
                    output: self.physical_anchors[seg_index + 1].output,
                };
                if self
                    .ensure_next_physical_attack(seg_index + 1, source, scratch, cancel)?
                    .is_none()
                {
                    self.phase = EnginePhase::Stop(StopPhase::NeedSegment {
                        seg_index,
                        previous_gap,
                        prev_seg_source,
                    });
                    return Ok(());
                }
                let has_more_segments = seg_index + 2 < self.physical_anchors.len()
                    || !self.physical_stream.emitted_last;
                let Some(bank) = self.bank.as_ref() else {
                    return Err(Error::Invalid("beats filter bank missing").into());
                };
                let plan = plan_stop_segment(
                    &StopSegmentConfig {
                        a,
                        b,
                        prev_seg_source,
                        previous_gap,
                        has_more_segments,
                        sample_rate: self.config.sample_rate,
                        decay: self.decay,
                        pitch: self.pitch,
                    },
                    bank,
                    &mut StreamSource(source),
                    &mut CancelBudget(cancel),
                )?;
                let native_bounds = AttackBounds::new_at(&self.physical_anchors, a.source);
                self.phase = EnginePhase::Stop(StopPhase::Sounding {
                    seg_index,
                    a,
                    b,
                    plan,
                    age: 0,
                    native_bounds,
                    join_bounds: native_bounds,
                });
                Ok(())
            }
            StopPhase::Sounding {
                seg_index,
                a,
                b,
                plan,
                age,
                mut native_bounds,
                mut join_bounds,
            } => {
                let Some(bank) = self.bank.as_ref() else {
                    return Err(Error::Invalid("beats filter bank missing").into());
                };
                let last = self.physical_anchors.len() - 1;
                let chunk_end = (age + FIRST_PASS_CHUNK_FRAMES).min(plan.sounding);
                let has_join = plan.join > 0
                    && age < chunk_end
                    && plan.duration - (chunk_end - 1) <= plan.join;
                let (main_scratch, join_scratch) = if has_join {
                    scratch.split_at_mut(scratch.len() / 2)
                } else {
                    (scratch, &mut [][..])
                };
                let main_window = if age < chunk_end {
                    let pos_start = a.source + age as f64 * self.pitch;
                    if pos_start < b.source {
                        let min_bound =
                            self.physical_anchors[native_bounds.prev].source.floor() as i128;
                        let max_bound =
                            (self.physical_anchors[last].source.ceil() as i128 - 1).max(min_bound);
                        ScratchWindow::load_tap_window(
                            source,
                            main_scratch,
                            pos_start,
                            (a.source + (chunk_end - 1) as f64 * self.pitch).min(b.source),
                            min_bound,
                            max_bound,
                        )?
                    } else {
                        None
                    }
                } else {
                    None
                };
                let join_window = if has_join {
                    let first_join_age = age.max(plan.duration.saturating_sub(plan.join));
                    let min_bound = self.physical_anchors[join_bounds.prev].source.floor() as i128;
                    let max_bound =
                        (self.physical_anchors[last].source.ceil() as i128 - 1).max(min_bound);
                    ScratchWindow::load_tap_window(
                        source,
                        join_scratch,
                        b.source - (plan.duration - first_join_age) as f64 * self.pitch,
                        b.source - (plan.duration - (chunk_end - 1)) as f64 * self.pitch,
                        min_bound,
                        max_bound,
                    )?
                } else {
                    None
                };
                let overlap = &mut self.overlap;
                step_stop_chunk(
                    &StopChunk {
                        a,
                        b,
                        plan,
                        pitch: self.pitch,
                        age_start: age,
                        age_end: chunk_end,
                    },
                    &self.physical_anchors,
                    &mut native_bounds,
                    &mut join_bounds,
                    |is_join, pos, lower, upper| {
                        let win = if is_join { &join_window } else { &main_window };
                        bank.try_sample_segment(pos, lower, upper, |at| match win {
                            Some(w) => w.frame(at, source),
                            None => source.frame(at),
                        })
                    },
                    |at, sample| {
                        overlap
                            .add(i128::from(at), sample.unwrap_or([0.0; 2]), 1.0)
                            .map_err(S::Error::from)
                    },
                    &mut CancelBudget(cancel),
                )?;
                self.ready_end = a.output + chunk_end;
                if chunk_end >= plan.sounding {
                    if plan.sounding < plan.duration {
                        self.phase = EnginePhase::Stop(StopPhase::Silence {
                            seg_index,
                            a,
                            b,
                            at: a.output + plan.sounding,
                            gap: plan.gap,
                        });
                    } else {
                        self.phase = EnginePhase::Stop(StopPhase::NeedSegment {
                            seg_index: seg_index + 1,
                            previous_gap: plan.gap,
                            prev_seg_source: a.source,
                        });
                    }
                } else {
                    self.phase = EnginePhase::Stop(StopPhase::Sounding {
                        seg_index,
                        a,
                        b,
                        plan,
                        age: chunk_end,
                        native_bounds,
                        join_bounds,
                    });
                }
                Ok(())
            }
            StopPhase::Silence {
                seg_index,
                a,
                b,
                mut at,
                gap,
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
                    self.phase = EnginePhase::Stop(StopPhase::NeedSegment {
                        seg_index: seg_index + 1,
                        previous_gap: gap,
                        prev_seg_source: a.source,
                    });
                } else {
                    self.phase = EnginePhase::Stop(StopPhase::Silence {
                        seg_index,
                        a,
                        b,
                        at,
                        gap,
                    });
                }
                Ok(())
            }
            StopPhase::Done => Ok(()),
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
                ((index as f64) * 0.1).sin() * 0.5
            };
            Ok([v, v])
        }
    }

    #[test]
    fn stop_phase_renders_tail_off_to_exact_output_extent() {
        let map = TimeMap::new(
            vec![crate::MapSegment {
                output_start: 0,
                output_end: 2_048,
                source_start_q32: 0,
                source_end_q32: i128::from(1_024_u64) * Q32,
            }],
            2_048,
        )
        .unwrap();
        let mut cancel = || false;
        let mut beats = SequentialBeats::new(
            SequentialBeatsConfig {
                map,
                sample_rate: 48_000,
                mode: Mode::Beats {
                    tail: Tail::Off,
                    decay: 100,
                    division_frames: None,
                },
                region_length: 1_024,
                looping: false,
                attacks: vec![0, 512],
                pitch_cents: 0,
                resampler: Resampler::V2,
            },
            &mut cancel,
        )
        .unwrap();
        let mut source = ToneSource { len: 1_024 };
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
        assert_eq!(total, 2_048);
    }
}
