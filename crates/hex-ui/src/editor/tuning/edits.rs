//! Tuning gesture submission, lifecycle barriers, numeric field edits, scale
//! actions, background variation/analysis updates, and pitch snapping helpers.

use super::*;

impl EditorView {
    pub(in crate::editor) fn finalize_tuning_gesture(&mut self) -> Result<(), &'static str> {
        self.settings.tuning.drag = None;
        if self.settings.tuning.client.has_pending_terminal() {
            return Ok(());
        }
        if let Some(snapshot) = self.settings.tuning.client.snapshot() {
            self.settings.tuning.client.finish(snapshot.tuning)?;
        }
        Ok(())
    }

    pub(in crate::editor) fn refuse_tuning_barriers(&mut self) {
        let effects = crate::editor::device_gesture::retire_failed_finalize_barriers(
            &mut self.pending_requests,
        );
        if effects.save_refused {
            self.persistence.saving_project = false;
            self.cancel_open_after_save();
        }
        if effects.export_refused {
            self.persistence.export_pending = false;
            if let Some(control) = self.persistence.export_control.take() {
                control.cancel();
            }
            self.persistence.export_window = None;
        }
        if effects.tuning_library_refused {
            self.settings.tuning.library_pending = None;
            self.settings.tuning.library_terminal = None;
        }
        self.refuse_deferred_tuning_writes();
    }

    pub(in crate::editor) fn refuse_deferred_tuning_writes(&mut self) {
        use hex_session::tuning_gesture::TuningLibraryOperation as Operation;
        if matches!(
            self.settings.tuning.deferred_library.as_ref(),
            Some((Operation::Save { .. } | Operation::Export { .. }, _))
        ) {
            self.settings.tuning.deferred_library = None;
        }
        if self.settings.tuning.deferred_dialog == Some(true) {
            self.settings.tuning.deferred_dialog = None;
        }
    }

    pub(in crate::editor) fn pump_tuning_gesture(&mut self) -> bool {
        let Some(request) = self.settings.tuning.client.next_request() else {
            return false;
        };
        if self.holds_stopped_vst3_requests()
            && matches!(
                request,
                hex_session::tuning_gesture::TuningGestureRequest::Begin { .. }
            )
        {
            self.wake_poll();
            return false;
        }
        match self.service.submit(Request::TuningGesture(request)) {
            Ok(()) => {
                self.settings.tuning.client.mark_submitted();
                self.worker_submitted();
                true
            }
            Err(SubmitError::Full(_)) => false,
            Err(_) => {
                self.refuse_tuning_barriers();
                self.settings.tuning.client.reset();
                self.error = Some("project worker cannot accept tuning edit".into());
                self.settings.tuning.error =
                    Some("project worker cannot accept tuning edit".into());
                true
            }
        }
    }

    pub(super) fn tuning_change(&mut self, next: ProjectTuning, phase: NumericEventPhase) {
        if phase == NumericEventPhase::Cancel {
            let _ = self.settings.tuning.client.cancel();
            self.settings.tuning.drag = None;
            return;
        }
        if self.settings.tuning.client.snapshot().is_none() {
            if self.edit_pending() {
                self.settings.tuning.error = Some("wait for pending project changes".into());
                return;
            }
            if let Err(reason) = self
                .settings
                .tuning
                .client
                .begin(self.project_generation, self.settings.tuning.value)
            {
                self.settings.tuning.error = Some(reason.into());
                return;
            }
        }
        let result = match phase {
            NumericEventPhase::Begin => Ok(0),
            NumericEventPhase::Change => self.settings.tuning.client.change(next),
            NumericEventPhase::Commit => self.settings.tuning.client.finish(next),
            NumericEventPhase::Cancel => Ok(0),
        };
        if let Err(reason) = result {
            self.settings.tuning.error = Some(reason.into());
        } else {
            self.settings.tuning.value = next;
            self.settings.tuning.selected =
                self.settings.tuning.selected.min(next.scale().count() - 1);
            self.settings.tuning.pair = self.settings.tuning.pair.min(next.scale().count() - 1);
            self.settings.tuning.error = None;
        }
    }

    pub(super) fn tuning_numeric(
        &mut self,
        field: Field,
        event: NumericControlEvent,
        cx: &mut Context<Self>,
    ) {
        if field == Field::Reach {
            self.settings.tuning.reach = event.value as f32;
            self.refresh_tuning_variations(cx);
            cx.notify();
            return;
        }
        if event.phase == NumericEventPhase::Begin {
            self.settings.tuning.numeric_begin_refused = false;
            if self.settings.tuning.client.is_recovery_pending() {
                self.settings.tuning.numeric_begin_refused = true;
                self.settings.tuning.error = self
                    .settings
                    .tuning
                    .client
                    .begin(self.project_generation, self.settings.tuning.value)
                    .err()
                    .map(str::to_owned);
                cx.notify();
                return;
            }
        } else if self.settings.tuning.numeric_begin_refused {
            return;
        }
        if event.phase == NumericEventPhase::Cancel {
            self.tuning_change(self.settings.tuning.value, event.phase);
            cx.notify();
            return;
        }
        let current = self.settings.tuning.value;
        let mut scale = current.scale();
        let a = current.audition();
        let mut audition = a;
        if matches!(field, Field::Count | Field::RootKey | Field::RootDegree)
            && event.value.fract() != 0.0
        {
            self.settings.tuning.error = Some("enter a whole number".into());
            cx.notify();
            return;
        }
        let edited = match field {
            Field::Count => {
                scale.set_count(event.value as usize);
                Ok(())
            }
            Field::RootHz => {
                scale.set_reference(scale.root_key(), event.value, scale.root_degree())
            }
            Field::RootKey => {
                scale.set_reference(event.value as u8, scale.root_hz(), scale.root_degree())
            }
            Field::RootDegree => scale.set_reference(
                scale.root_key(),
                scale.root_hz(),
                (event.value as usize).saturating_sub(1),
            ),
            Field::Period => {
                let cents = if self.settings.tuning.shift {
                    snap_period(event.value as f32)
                } else {
                    event.value as f32
                };
                scale.set_period(cents);
                if scale.period_cents() == cents {
                    Ok(())
                } else {
                    Err(hex_tuning::Invalid(
                        "repeat period cannot preserve valid node spacing",
                    ))
                }
            }
            Field::Hz(i) => {
                if i == scale.root_degree() && !(10.0..=20_000.0).contains(&event.value) {
                    Err(hex_tuning::Invalid("root frequency must be 10 to 20000 hz"))
                } else {
                    scale.set_degree_frequency(i, event.value);
                    if self.settings.tuning.snap {
                        let cents =
                            snap_node_cents(scale.cents()[i], scale.cents()[scale.root_degree()]);
                        scale.move_degree(i, cents);
                    }
                    self.settings.tuning.selected = i;
                    Ok(())
                }
            }
            Field::Cents(i) => {
                let cents = if self.settings.tuning.snap {
                    snap_node_cents(event.value as f32, scale.cents()[scale.root_degree()])
                } else {
                    event.value as f32
                };
                scale.move_degree(i, cents);
                self.settings.tuning.selected = i;
                Ok(())
            }
            Field::Level | Field::Attack | Field::Release => Audition::new(
                a.waveform(),
                if field == Field::Level {
                    event.value as f32
                } else {
                    a.level()
                },
                if field == Field::Attack {
                    event.value as f32
                } else {
                    a.attack_ms()
                },
                if field == Field::Release {
                    event.value as f32
                } else {
                    a.release_ms()
                },
            )
            .map(|v| audition = v),
            Field::Reach => Ok(()),
        };
        match edited.and_then(|()| ProjectTuning::new(current.enabled(), scale, audition)) {
            Ok(next) => {
                self.tuning_change(next, event.phase);
                if event.phase == NumericEventPhase::Commit {
                    self.refresh_tuning_variations(cx);
                }
            }
            Err(reason) => self.settings.tuning.error = Some(reason.to_string()),
        }
        cx.notify();
    }

    pub(super) fn tuning_scale_action(&mut self, action: usize, cx: &mut Context<Self>) {
        let mut s = self.settings.tuning.value.scale();
        match action {
            0 => s.set_equal(s.count()),
            1 => s.set_just_major(),
            2 => {
                let i = self.settings.tuning.selected;
                let cents = snap_node_cents(s.cents()[i], s.cents()[s.root_degree()]);
                s.move_degree(i, cents);
            }
            3 => {
                if let Some(i) = s.insert_degree_after(self.settings.tuning.selected) {
                    self.settings.tuning.selected = i;
                } else {
                    self.settings.tuning.error = Some("no room for another node".into());
                    return;
                }
            }
            4 => {
                if !s.remove_degree(self.settings.tuning.selected) {
                    self.settings.tuning.error =
                        Some("keep the root and at least three nodes".into());
                    return;
                }
                self.settings.tuning.selected = self.settings.tuning.selected.min(s.count() - 1);
            }
            _ => return,
        }
        if let Ok(next) = ProjectTuning::new(
            self.settings.tuning.value.enabled(),
            s,
            self.settings.tuning.value.audition(),
        ) {
            self.tuning_change(next, NumericEventPhase::Commit);
            self.refresh_tuning_variations(cx);
        }
        self.settings.tuning.context = None;
        cx.notify();
    }

    pub(super) fn regenerate_tuning_variations(&mut self, cx: &mut Context<Self>) {
        self.settings.tuning.variation_seed = self.settings.tuning.variation_seed.wrapping_add(1);
        self.refresh_tuning_variations(cx);
    }

    pub(super) fn refresh_tuning_variations(&mut self, cx: &mut Context<Self>) {
        self.settings.tuning.palette_hover = None;
        self.settings.tuning.analysis_serial =
            self.settings.tuning.analysis_serial.saturating_add(1);
        self.settings.tuning.analysis_queued = Some((
            self.settings.tuning.analysis_serial,
            self.settings.tuning.value.scale(),
            self.settings.tuning.reach,
            self.settings.tuning.variation_seed,
        ));
        self.settings.tuning.last_variations = Instant::now();
        self.start_tuning_analysis(cx);
    }

    fn start_tuning_analysis(&mut self, cx: &mut Context<Self>) {
        if self.settings.tuning.analysis_pending {
            return;
        }
        let Some((serial, scale, reach, seed)) = self.settings.tuning.analysis_queued.take() else {
            return;
        };
        self.settings.tuning.analysis_pending = true;
        let generation = self.project_generation;
        let task = cx.background_executor().spawn(async move {
            let choices = plots::variations(scale, reach, seed);
            let positions = plots::positions(&choices);
            let analysis = hex_tuning::analysis::Analysis::new(scale);
            let root_shapes = analysis.root_shapes(scale);
            (choices, positions, analysis, root_shapes)
        });
        cx.spawn(async move |this, cx| {
            let (choices, positions, analysis, root_shapes) = task.await;
            let _ = this.update(cx, |view, cx| {
                view.settings.tuning.analysis_pending = false;
                if view.settings.tuning.open
                    && view.project_generation == generation
                    && view.settings.tuning.analysis_serial == serial
                {
                    view.settings.tuning.choices = choices.into();
                    view.settings.tuning.positions = positions.into();
                    view.settings.tuning.palette_hover = None;
                    view.settings.tuning.analysis = analysis;
                    view.settings.tuning.root_shapes = root_shapes;
                }
                view.start_tuning_analysis(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

fn snap_period(cents: f32) -> f32 {
    [
        1200.0 * (3.0_f32 / 2.0).log2(),
        1200.0,
        1200.0 * (5.0_f32 / 2.0).log2(),
        1200.0 * 3.0_f32.log2(),
        2400.0,
    ]
    .into_iter()
    .min_by(|a, b| (a - cents).abs().total_cmp(&(b - cents).abs()))
    .unwrap_or(cents)
}

pub(super) fn snap_node_cents(cents: f32, root: f32) -> f32 {
    let (_, error) = nearest_lattice(cents - root);
    cents - error
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod snap_tests {
    use super::*;

    #[test]
    fn node_snap_keeps_root_and_octave_position_and_period_has_its_own_landmarks() {
        let fifth = 1200.0 * (3.0_f32 / 2.0).log2();
        assert!((snap_node_cents(1900.0, 0.0) - (1200.0 + fifth)).abs() < 0.01);
        assert!((snap_node_cents(1000.0, 300.0) - (300.0 + fifth)).abs() < 0.01);
        assert_eq!(snap_node_cents(300.0, 300.0), 300.0);
        assert_eq!(snap_period(1180.0), 1200.0);
        assert_eq!(snap_period(2390.0), 2400.0);
    }
}
