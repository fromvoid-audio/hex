//! Audio tick polling, display option controls, peak hold, and cached layer building.
use super::*;

impl EditorView {
    pub(in crate::editor) fn spectrum_monitor_band(&self) -> Option<MonitorSelection> {
        self.audio
            .as_ref()?
            .control
            .reference_snapshot()
            .filter(|s| s.available)
            .map(|s| s.monitor)
    }

    pub(super) fn toggle_spectrum_band(
        &self,
        band: MonitorBand,
        combine: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(audio) = &self.audio {
            let Some(current) = self.spectrum_monitor_band() else {
                return;
            };
            // The controls reflect the accepted audio setting on the next paint.
            let single = MonitorSelection::from(band);
            let selection =
                if combine || current == single || (current.modified() && current.contains(band)) {
                    current.toggle(band)
                } else {
                    single
                };
            let _ = audio.control.set_monitor_selection(selection);
            cx.notify();
        }
    }

    pub(in crate::editor) fn clear_range_spectrum_source(&mut self) {
        self.device_panel.project_spectrum.range_source = None;
    }

    pub(in crate::editor) fn retain_range_spectrum_source(
        &mut self,
        gesture: &super::super::time_selection::TimeSelectionGesture,
    ) {
        self.device_panel.project_spectrum.range_source = Some(RangeSpectrumSource {
            generation: gesture.generation,
            revision: gesture.revision,
            ids: Rc::clone(&gesture.spectrum_ids),
        });
    }

    fn monitored_spectrum_ids(&self) -> Option<&Rc<[u64]>> {
        if let Some(gesture) = self.time_selection_monitor() {
            return Some(&gesture.spectrum_ids);
        }
        if let Some(source) = &self.device_panel.project_spectrum.range_source
            && source.generation == self.project_generation
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.revision == source.revision)
            && self.interaction.time_selection.is_some()
        {
            return Some(&source.ids);
        }
        None
    }

    pub(in crate::editor) fn project_spectrum_ids(&self) -> Vec<u64> {
        if let Some(ids) = self.monitored_spectrum_ids() {
            return ids.to_vec();
        }
        self.selected_spectrum_ids()
    }

    fn selected_spectrum_ids(&self) -> Vec<u64> {
        let mut ids: Vec<_> = self
            .selected_track_ids()
            .iter()
            .map(|id| id.value())
            .collect();
        ids.sort_unstable();
        ids
    }

    pub(super) fn display_spectrum_ids(&mut self) -> Rc<[u64]> {
        if let Some(ids) = self.monitored_spectrum_ids() {
            return Rc::clone(ids);
        }
        self.track_spectrum_ids()
    }

    fn track_spectrum_ids(&mut self) -> Rc<[u64]> {
        let Some(state) = &self.state else {
            return Rc::default();
        };
        if let Some(cache) = &self.device_panel.project_spectrum.selection_cache
            && cache.generation == self.project_generation
            && cache.revision == state.revision
            && cache.selection == self.tracks.selection
        {
            return Rc::clone(&cache.ids);
        }
        let ids = self.selected_spectrum_ids().into();
        self.device_panel.project_spectrum.selection_cache = Some(SpectrumSelection {
            generation: self.project_generation,
            revision: state.revision,
            selection: self.tracks.selection.clone(),
            ids: Rc::clone(&ids),
        });
        ids
    }

    fn active_peak_hold_frame<'a>(
        &self,
        result: &'a PublishedProjectSpectrum,
    ) -> Option<&'a SpectrumFrame> {
        if self.device_panel.reference_player.monitor_reference
            && !self.device_panel.project_spectrum.options.compare_reference
        {
            result.reference_frame.as_deref()
        } else {
            result.frames().first()
        }
    }

    fn insight_layer(
        frame: &SpectrumFrame,
        insight: Option<&MainInsight>,
        color: u32,
        options: DisplayOptions,
        held: Option<&[f32; SPECTRUM_BANDS]>,
    ) -> SpectrumPlotLayer {
        let curve = |bins: &[f32; SPECTRUM_BANDS]| {
            let bands =
                process_display_bands(bins, frame.sample_rate_hz, options.slope, options.smoothing);
            map_bands_to_curve(&bands, frame.sample_rate_hz, options.range)
        };
        let trace = (options.peak_mode == PeakMode::Rms)
            .then(|| curve(insight.map_or(&[FLOOR_DBFS; SPECTRUM_BANDS], |data| &data.rms_dbfs)));
        let peak = match options.peak_mode {
            PeakMode::Rms | PeakMode::Off => None,
            PeakMode::Decay => Some(curve(&frame.peak_dbfs)),
            PeakMode::Hold => Some(curve(held.unwrap_or(&frame.peak_dbfs))),
        };
        SpectrumPlotLayer {
            points: curve(&frame.bins_dbfs),
            trace,
            peak,
            color,
        }
    }

    pub(super) fn update_max_peak_from(&mut self, frame: &SpectrumFrame) {
        if self.device_panel.project_spectrum.options.peak_mode != PeakMode::Hold {
            return;
        }
        let peaks = self
            .device_panel
            .project_spectrum
            .max_peak_dbfs
            .get_or_insert([FLOOR_DBFS; SPECTRUM_BANDS]);
        let mut changed = false;
        for (slot, &candidate) in peaks.iter_mut().zip(frame.peak_dbfs.iter()) {
            if candidate.is_finite() && candidate > *slot {
                *slot = candidate;
                changed = true;
            }
        }
        if changed {
            self.device_panel.project_spectrum.max_peak_epoch = self
                .device_panel
                .project_spectrum
                .max_peak_epoch
                .wrapping_add(1);
        }
    }

    pub(in crate::editor) fn tick_project_spectrum(&mut self, cx: &mut Context<Self>) -> bool {
        let spectrum_visible = self.device_panel.project_spectrum.visible
            && self.device_panel.project_spectrum.expanded
            && !self.persistence.opening_project
            && !self.device_panel.sample_recorder.visible;
        let detached_terrain = self.tick_terrain(spectrum_visible, cx);
        let spectrogram = self.active_spectrogram(spectrum_visible, cx);
        if !spectrum_visible
            && let Some(audio) = &self.audio
            && audio
                .control
                .reference_snapshot()
                .is_some_and(|s| s.monitor.band() != MonitorBand::Full)
        {
            let _ = audio.control.set_monitor_band(MonitorBand::Full);
        }
        let reference_metering = !self.persistence.opening_project
            && self.has_reference_track()
            && (self.device_panel.reference_player.visible
                || self.device_panel.reference_player.is_volume_match_pending());
        let expanded =
            spectrum_visible || reference_metering || detached_terrain || spectrogram.is_some();
        if !expanded {
            if let Some(audio) = self.audio.as_mut()
                && audio.control.project_spectrum_desired().is_some()
            {
                let _ = audio.control.project_spectrum_clear();
            }
            if !self.device_panel.project_spectrum.options.frozen
                && self.device_panel.project_spectrum.result.is_none()
                && self.device_panel.project_spectrum.output_identity.is_none()
            {
                return false;
            }
        }
        let selection = if detached_terrain
            || (spectrum_visible && self.device_panel.project_spectrum.mounted == Panel::Terrain)
        {
            Some(self.track_spectrum_ids())
        } else {
            (spectrum_visible || self.device_panel.project_spectrum.options.frozen)
                .then(|| self.display_spectrum_ids())
        };
        let ids = selection.as_deref().unwrap_or_default();
        let generation = self.project_generation;
        let floor = self.state.as_ref().and_then(|state| {
            self.audio_pub
                .audio_admission
                .published_audio_revision(generation, state.revision)
        });
        let mut result = None;
        let mut selection_changed = false;
        let mut awaiting_selection = false;
        if expanded && let Some(audio) = self.audio.as_mut() {
            let desired = audio.control.project_spectrum_desired();
            let same = desired.is_some_and(|s| {
                s.generation == generation
                    && s.tracks() == ids
                    && s.sample_rate_hz == audio.sample_rate
            });
            if !same {
                selection_changed = desired.is_some_and(|s| s.tracks() != ids);
                // Replace a valid selection directly. Publishing an inactive
                // capture between two tracks would interrupt the master stream.
                self.device_panel.project_spectrum.clear_max_peak();
                if floor.is_none_or(|floor| {
                    audio
                        .control
                        .project_spectrum_select(ids, generation, floor, audio.sample_rate)
                        .is_err()
                }) {
                    let _ = audio.control.project_spectrum_clear();
                }
            }
            result = audio.control.project_spectrum_latest().filter(|r| {
                r.selection.generation == generation
                    && r.selection.tracks() == ids
                    && r.selection.sample_rate_hz == audio.sample_rate
            });
            // Keep the original identity and timestamps during the handoff.
            // Only the master/reference displays can reuse a previous selection.
            let spectrum = &self.device_panel.project_spectrum;
            if result.is_none()
                && let Some(desired) = audio.control.project_spectrum_desired()
                && spectrum.output_identity == audio.control.output_identity()
                && let Some(previous) = spectrum.result.as_ref()
                && previous.can_bridge_selection(&desired, std::time::Instant::now())
            {
                awaiting_selection = true;
                result = Some(previous.clone());
            }
        }
        let output = self
            .audio
            .as_ref()
            .and_then(|a| a.control.output_identity());
        let output_identity = result.as_ref().and(output);

        // The spectrogram follows the live master even when the spectrum curve is frozen.
        if let Some(view) = &spectrogram {
            view.update(cx, |v, cx| {
                v.observe(generation, output, result.as_ref(), cx)
            });
        }

        // Preserve frozen snapshot while project/output identity remain valid.
        if self.device_panel.project_spectrum.options.frozen {
            let context_valid = self
                .device_panel
                .project_spectrum
                .result
                .as_ref()
                .is_some_and(|saved| {
                    saved.selection.generation == generation
                        && saved.selection.tracks() == ids
                        && (output_identity.is_none()
                            || self.device_panel.project_spectrum.output_identity
                                == output_identity)
                });
            if context_valid {
                return false;
            }
            self.device_panel.project_spectrum.options.frozen = false;
        }

        let same_result = match (&self.device_panel.project_spectrum.result, &result) {
            (Some(a), Some(b)) => {
                Arc::ptr_eq(&a.frames, &b.frames)
                    && Arc::ptr_eq(&a.main_insight, &b.main_insight)
                    && match (&a.reference_frame, &b.reference_frame) {
                        (Some(ra), Some(rb)) => Arc::ptr_eq(ra, rb),
                        (None, None) => true,
                        _ => false,
                    }
                    && match (&a.reference_insight, &b.reference_insight) {
                        (Some(ra), Some(rb)) => Arc::ptr_eq(ra, rb),
                        (None, None) => true,
                        _ => false,
                    }
                    && a.processed_at == b.processed_at
                    && a.captured_at == b.captured_at
                    && a.selection == b.selection
                    && a.applied_revision == b.applied_revision
            }
            (None, None) => true,
            _ => false,
        };
        if selection_changed
            || self.device_panel.project_spectrum.awaiting_selection != awaiting_selection
            || !same_result
            || self.device_panel.project_spectrum.output_identity != output_identity
        {
            self.device_panel.project_spectrum.plot_cache = None;
            self.device_panel.project_spectrum.insight_cache = None;
            if let Some(peak_frame) = result.as_ref().and_then(|r| self.active_peak_hold_frame(r)) {
                self.update_max_peak_from(peak_frame);
            }
            self.device_panel.project_spectrum.awaiting_selection = awaiting_selection;
            self.device_panel.project_spectrum.result = result;
            self.device_panel.project_spectrum.output_identity = output_identity;
            // Repaint ONLY the isolated insight canvases when already mounted,
            // avoiding full-window EditorView::render() at 60–120 Hz. Only mark
            // vsync activity when at least one canvas actually changed so silent
            // stopped frames still disarm cleanly.
            if self.device_panel.project_spectrum.mounted != Panel::Spectrum
                || ((detached_terrain || spectrogram.is_some()) && !spectrum_visible)
            {
                return false;
            }
            if self.device_panel.project_spectrum.canvas.is_some() {
                if self.sync_project_spectrum_canvas(std::time::Instant::now(), cx) {
                    self.device_panel.project_spectrum.tick_activity = true;
                }
                return false;
            }
            self.device_panel.project_spectrum.tick_activity = true;
            true
        } else {
            // Between audio callbacks on high-refresh displays (e.g. 120 Hz ProMotion),
            // smoothly advance the waveform's sub-column scroll phase without touching
            // `EditorView` or the spectrum canvas.
            if self.device_panel.project_spectrum.mounted == Panel::Spectrum
                && self.project_waveform_scroll_live()
                && let Some(waveform) = self.device_panel.project_spectrum.waveform_canvas.clone()
            {
                let now = std::time::Instant::now();
                let advanced = waveform.update(cx, |view, cx| {
                    if view.advance_scroll(now, true) {
                        cx.notify();
                        true
                    } else {
                        false
                    }
                });
                if advanced {
                    self.device_panel.project_spectrum.tick_activity = true;
                }
            }
            false
        }
    }

    fn project_waveform_scroll_live(&self) -> bool {
        let base_ready = self.device_panel.project_spectrum.visible
            && !self.device_panel.project_spectrum.options.frozen
            && self.device_panel.project_spectrum.expanded
            && self.device_panel.project_spectrum.result.is_some();
        if !base_ready {
            return false;
        }
        if self.device_panel.reference_player.monitor_reference {
            self.device_panel.reference_player.is_playing()
        } else {
            self.audio.as_ref().is_some_and(|audio| {
                audio
                    .control
                    .status()
                    .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire))
            })
        }
    }

    pub(in crate::editor) fn sync_project_spectrum_canvas(
        &mut self,
        now: std::time::Instant,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sync_project_spectrum_canvas_with_notify(now, true, cx)
    }

    pub(super) fn sync_project_spectrum_canvas_with_notify(
        &mut self,
        now: std::time::Instant,
        notify: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let active_theme = theme::ActiveTheme::get(cx);
        let style = theme::device_style(active_theme, theme::DeviceStyleRole::Display);
        let mut any_changed = false;
        if let Some(canvas) = self.device_panel.project_spectrum.canvas.clone() {
            let (layers, legend) = self.project_spectrum_layers_and_legend(now, active_theme);
            let config = self.project_spectrum_config(legend);
            any_changed |= canvas.update(cx, |view, cx| {
                let bass_changed = view.bass.sync(self, !layers.is_empty(), now);
                let changed = view.sync(layers, config, style) || bass_changed;
                if changed && notify {
                    cx.notify();
                }
                changed
            });
        }
        let has_waveform = self.device_panel.project_spectrum.waveform_canvas.is_some();
        let has_stereo = self.device_panel.project_spectrum.stereo_canvas.is_some();
        if has_waveform || has_stereo {
            let live_playing = self.project_waveform_scroll_live();
            let (waveform_data, stereo_data) = self.project_insight_data(now);
            if let Some(waveform) = self.device_panel.project_spectrum.waveform_canvas.clone() {
                let palette = theme::multiband_waveform_palette(active_theme);
                any_changed |= waveform.update(cx, |view, cx| {
                    let changed = view.sync(waveform_data, palette, style, now, live_playing);
                    if changed && notify {
                        cx.notify();
                    }
                    changed
                });
            }
            if let Some(stereo) = self.device_panel.project_spectrum.stereo_canvas.clone() {
                let colors = theme::meter_colors(active_theme);
                let mut stereo_data = stereo_data;
                stereo_data.target = theme::meter_target_spec(
                    active_theme,
                    style.rail,
                    self.active_target_gain_db(),
                );
                any_changed |= stereo.update(cx, |view, cx| {
                    let changed = view.sync(stereo_data, colors, style);
                    if changed && notify {
                        cx.notify();
                    }
                    changed
                });
            }
        }
        any_changed
    }

    pub(in crate::editor) fn project_insight_data(
        &mut self,
        now: std::time::Instant,
    ) -> (MultibandWaveformData, StereoMeterData) {
        let monitor_reference = self.device_panel.reference_player.monitor_reference;
        let label = Some(theme::text(if monitor_reference {
            "reference"
        } else {
            "main"
        }));
        let threshold_dbfs = Some(self.settings.waveform_threshold.active_threshold_dbfs());
        let empty = || {
            (
                MultibandWaveformData {
                    columns: Arc::from([]),
                    capacity: MAIN_WAVEFORM_COLUMNS,
                    column_cursor: 0,
                    sub_column_phase: 0.0,
                    label: label.clone(),
                    threshold_dbfs,
                },
                StereoMeterData::default(),
            )
        };
        if self.device_panel.project_spectrum.output_identity
            != self
                .audio
                .as_ref()
                .and_then(|a| a.control.output_identity())
            || !self.device_panel.project_spectrum.expanded
        {
            return empty();
        }
        let ids = self.display_spectrum_ids();
        let frozen = self.device_panel.project_spectrum.options.frozen;
        let Some(result) = self
            .device_panel
            .project_spectrum
            .result
            .as_ref()
            .filter(|r| {
                r.selection.generation == self.project_generation
                    && (r.is_fresh_at(now) || (frozen && r.selection.tracks() == ids.as_ref()))
            })
        else {
            return empty();
        };
        let Some(state) = self.state.as_ref() else {
            return empty();
        };
        if result.selection.sample_rate_hz != state.project.sample_rate() {
            return empty();
        }
        let insight = if monitor_reference {
            let Some(reference) = result.reference_insight.as_ref() else {
                return empty();
            };
            reference
        } else {
            &result.main_insight
        };
        let tracks_match = !self.device_panel.project_spectrum.awaiting_selection
            && result.selection.tracks() == ids.as_ref();
        let highlight_selected = self.device_panel.project_spectrum.highlight_selected;
        let source_ptr = Arc::as_ptr(insight);
        if let Some(cache) = self.device_panel.project_spectrum.insight_cache.as_ref()
            && cache.highlight_selected == highlight_selected
            && cache.tracks_match == tracks_match
            && cache.source_ptr == source_ptr
            && cache.monitor_reference == monitor_reference
        {
            let mut waveform = cache.waveform.clone();
            waveform.threshold_dbfs = threshold_dbfs;
            return (waveform, cache.stereo.clone());
        }
        let overlay = MainOverlaySource {
            output: self.device_panel.project_spectrum.output_identity,
            generation: result.selection.generation,
            selection_token: result.selection.token,
            audio_revision: result.applied_revision,
        };
        let full_mix = if monitor_reference || !tracks_match || ids.is_empty() {
            false
        } else if self
            .audio_pub
            .audio_admission
            .published_audio_revision(self.project_generation, state.revision)
            == Some(result.applied_revision)
        {
            // Direct taps precede group processing, returns and Main. Only
            // classify a capture using the solo state of its own revision.
            let tracks = state.project.tracks();
            let mut solos = tracks
                .iter()
                .filter(|t| t.soloed() || t.solo_locked())
                .peekable();
            let full = ids.len() == tracks.len()
                || (solos.peek().is_some()
                    && solos.all(|t| ids.binary_search(&t.id().value()).is_ok()));
            self.device_panel.project_spectrum.main_overlay = full.then_some(overlay);
            full
        } else {
            // The edit can arrive ahead of the analyzer. Keep mapping fresh
            // captures of the old mix consistently until the stream catches up.
            self.device_panel.project_spectrum.main_overlay.as_ref() == Some(&overlay)
        };
        let columns: Arc<[MultibandWaveformSample]> = insight
            .waveform_columns()
            .iter()
            .map(|c| {
                let (selected_peak_l, selected_peak_r, selected_rms) =
                    if !highlight_selected || monitor_reference || !tracks_match {
                        (0.0, 0.0, 0.0)
                    } else if full_mix {
                        (c.peak_l, c.peak_r, c.rms)
                    } else {
                        (c.selected_peak_l, c.selected_peak_r, c.selected_rms)
                    };
                MultibandWaveformSample {
                    peak_l: c.peak_l,
                    peak_r: c.peak_r,
                    rms: c.rms,
                    low: c.low,
                    mid: c.mid,
                    high: c.high,
                    selected_peak_l,
                    selected_peak_r,
                    selected_rms,
                }
            })
            .collect();
        let waveform = MultibandWaveformData {
            columns,
            capacity: MAIN_WAVEFORM_COLUMNS,
            column_cursor: insight.column_cursor,
            sub_column_phase: insight.sub_column_phase,
            label,
            threshold_dbfs,
        };
        let stereo = StereoMeterData {
            scope_points: Arc::from(insight.scope()),
            correlation: insight.correlation,
            balance: insight.balance,
            peak_l: insight.peak_l,
            peak_r: insight.peak_r,
            rms_l: insight.rms_l,
            rms_r: insight.rms_r,
            target: None,
        };
        self.device_panel.project_spectrum.insight_cache = Some(InsightCache {
            highlight_selected,
            tracks_match,
            source_ptr,
            monitor_reference,
            waveform: waveform.clone(),
            stereo: stereo.clone(),
        });
        (waveform, stereo)
    }

    fn notify_project_spectrum_options(&mut self, cx: &mut Context<Self>) {
        self.device_panel.project_spectrum.plot_cache = None;
        self.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
        cx.notify();
    }

    pub(super) fn cycle_spectrum_view(&mut self, cx: &mut Context<Self>) {
        let options = &mut self.device_panel.project_spectrum.options;
        options.view = options.view.next();
        self.notify_project_spectrum_options(cx);
    }

    pub(super) fn cycle_project_spectrum_slope(&mut self, cx: &mut Context<Self>) {
        self.device_panel.project_spectrum.options.slope =
            self.device_panel.project_spectrum.options.slope.next();
        self.notify_project_spectrum_options(cx);
    }

    pub(super) fn cycle_project_spectrum_smoothing(&mut self, cx: &mut Context<Self>) {
        self.device_panel.project_spectrum.options.smoothing =
            self.device_panel.project_spectrum.options.smoothing.next();
        self.notify_project_spectrum_options(cx);
    }

    pub(super) fn cycle_project_spectrum_range(&mut self, cx: &mut Context<Self>) {
        self.device_panel.project_spectrum.options.range =
            self.device_panel.project_spectrum.options.range.next();
        self.notify_project_spectrum_options(cx);
    }

    pub(super) fn zoom_project_spectrum_range(&mut self, zoom_in: bool, cx: &mut Context<Self>) {
        let next = if zoom_in {
            self.device_panel.project_spectrum.options.range.zoom_in()
        } else {
            self.device_panel.project_spectrum.options.range.zoom_out()
        };
        if next != self.device_panel.project_spectrum.options.range {
            self.device_panel.project_spectrum.options.range = next;
            self.notify_project_spectrum_options(cx);
        }
    }

    pub(super) fn cycle_project_spectrum_peak_mode(&mut self, cx: &mut Context<Self>) {
        let next = self.device_panel.project_spectrum.options.peak_mode.next();
        self.device_panel.project_spectrum.options.peak_mode = next;
        if next == PeakMode::Hold {
            self.device_panel.project_spectrum.max_peak_dbfs = self
                .device_panel
                .project_spectrum
                .result
                .as_ref()
                .and_then(|r| self.active_peak_hold_frame(r))
                .map(|m| m.peak_dbfs);
            self.device_panel.project_spectrum.max_peak_epoch = self
                .device_panel
                .project_spectrum
                .max_peak_epoch
                .wrapping_add(1);
        } else {
            self.device_panel.project_spectrum.clear_max_peak();
        }
        self.notify_project_spectrum_options(cx);
    }

    pub(super) fn toggle_project_spectrum_freeze(&mut self, cx: &mut Context<Self>) {
        self.device_panel.project_spectrum.options.frozen =
            !self.device_panel.project_spectrum.options.frozen;
        if !self.device_panel.project_spectrum.options.frozen {
            self.tick_project_spectrum(cx);
        }
        self.notify_project_spectrum_options(cx);
    }

    pub(super) fn reset_project_spectrum_peaks(&mut self, cx: &mut Context<Self>) {
        self.device_panel.project_spectrum.clear_max_peak();
        self.notify_project_spectrum_options(cx);
    }

    pub(super) fn toggle_project_spectrum(&mut self, cx: &mut Context<Self>) {
        self.cancel_project_spectrum_resize(cx);
        self.device_panel.project_spectrum.expanded = !self.device_panel.project_spectrum.expanded;
        self.device_panel.project_spectrum.awaiting_selection = false;
        self.device_panel.project_spectrum.result = None;
        self.device_panel.project_spectrum.options.frozen = false;
        self.device_panel.project_spectrum.clear_max_peak();
        // The tick clears capture only if no detached display still needs it.
        self.tick_project_spectrum(cx);
        cx.notify();
    }

    pub(in crate::editor) fn toggle_project_spectrum_pane(&mut self, cx: &mut Context<Self>) {
        self.cancel_project_spectrum_resize(cx);
        self.device_panel.project_spectrum.visible = !self.device_panel.project_spectrum.visible;
        self.tick_project_spectrum(cx);
        cx.notify();
    }

    fn listening_response(&mut self, max_hz: f32) -> Option<SpectrumPlotResponse> {
        let snapshot = self.audio.as_ref()?.control.reference_snapshot()?;
        let band = snapshot.monitor;
        let rate = snapshot.sample_rate;
        if !snapshot.available
            || band.band() == MonitorBand::Full
            || rate == 0
            || max_hz <= MIN_PLOT_HZ
        {
            return None;
        }
        let cache = &mut self.device_panel.project_spectrum.response_cache;
        if let Some((cached_band, cached_rate, max, response)) = cache
            && (*cached_band, *cached_rate, *max) == (band, rate, max_hz)
        {
            return Some(response.clone());
        }
        let log_span = (max_hz / MIN_PLOT_HZ).ln();
        let position = |hz: u16| ((hz as f32 / MIN_PLOT_HZ).ln() / log_span).clamp(0.0, 1.0);
        let gain = band.response_db(rate);
        let curve_db = (0..=192)
            .map(|i| {
                let x = i as f32 / 192.0;
                let hz = (MIN_PLOT_HZ * (x * log_span).exp()).min(max_hz);
                [x, gain(f64::from(hz))]
            })
            .collect();
        let response = SpectrumPlotResponse {
            passbands: band
                .ranges()
                .map(|(low, high)| [low.map_or(0.0, position), high.map_or(1.0, position)])
                .collect(),
            curve_db,
        };
        *cache = Some((band, rate, max_hz, response.clone()));
        Some(response)
    }

    pub(super) fn project_spectrum_config(
        &mut self,
        legend: Vec<SpectrumPlotLegendItem>,
    ) -> SpectrumPlotConfig {
        let sample_rate = self
            .state
            .as_ref()
            .map_or(48_000, |s| s.project.sample_rate());
        let max_hz = 20_000.0_f32.min(sample_rate as f32 * 0.5);
        let (min_dbfs, max_dbfs) = self
            .device_panel
            .project_spectrum
            .options
            .range
            .bounds_dbfs();
        SpectrumPlotConfig {
            min_hz: MIN_PLOT_HZ,
            max_hz,
            min_dbfs,
            max_dbfs,
            show_axes: true,
            peak_ribbon: matches!(
                self.device_panel.project_spectrum.options.peak_mode,
                PeakMode::Hold | PeakMode::Decay
            ),
            response: self.listening_response(max_hz),
            crosshair: None,
            badge: if self.device_panel.project_spectrum.options.frozen {
                Some(SharedString::from("frozen"))
            } else if self.device_panel.project_spectrum.options.compare_reference {
                Some(SharedString::from("compare"))
            } else if self.device_panel.reference_player.monitor_reference {
                Some(SharedString::from("reference"))
            } else {
                None
            },
            legend,
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn push_project_spectrum_for_test(
        &mut self,
        published: PublishedProjectSpectrum,
        now: std::time::Instant,
        cx: &mut Context<Self>,
    ) {
        self.device_panel.project_spectrum.result = Some(published);
        self.device_panel.project_spectrum.plot_cache = None;
        self.device_panel.project_spectrum.insight_cache = None;
        self.sync_project_spectrum_canvas(now, cx);
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn project_spectrum_has_crosshair_for_test(
        &self,
        cx: &gpui::App,
    ) -> bool {
        self.device_panel
            .project_spectrum
            .canvas
            .as_ref()
            .is_some_and(|canvas| canvas.read(cx).build_crosshair().is_some())
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn project_spectrum_frozen_for_test(&self) -> bool {
        self.device_panel.project_spectrum.options.frozen
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn project_spectrum_layers(
        &mut self,
        now: std::time::Instant,
        theme: impl theme::ThemeSource,
    ) -> SpectrumPlotLayers {
        self.project_spectrum_layers_and_legend(now, theme).0
    }

    pub(in crate::editor) fn project_spectrum_layers_and_legend(
        &mut self,
        now: std::time::Instant,
        theme: impl theme::ThemeSource,
    ) -> (SpectrumPlotLayers, Vec<SpectrumPlotLegendItem>) {
        if self.device_panel.project_spectrum.output_identity
            != self
                .audio
                .as_ref()
                .and_then(|a| a.control.output_identity())
        {
            return (SpectrumPlotLayers::default(), Vec::new());
        }
        if !self.device_panel.project_spectrum.expanded {
            return (SpectrumPlotLayers::default(), Vec::new());
        }
        let ids = self.display_spectrum_ids();
        let frozen = self.device_panel.project_spectrum.options.frozen;
        let Some(result) = self
            .device_panel
            .project_spectrum
            .result
            .as_ref()
            .filter(|r| {
                r.selection.generation == self.project_generation
                    && (r.is_fresh_at(now) || (frozen && r.selection.tracks() == ids.as_ref()))
            })
        else {
            return (SpectrumPlotLayers::default(), Vec::new());
        };
        let Some(state) = self.state.as_ref() else {
            return (SpectrumPlotLayers::default(), Vec::new());
        };
        if result.selection.sample_rate_hz != state.project.sample_rate() {
            return (SpectrumPlotLayers::default(), Vec::new());
        }
        let tracks_match = !self.device_panel.project_spectrum.awaiting_selection
            && result.selection.tracks() == ids.as_ref();
        let previous = result.selection.tracks();
        if !tracks_match
            && state
                .project
                .tracks()
                .iter()
                .filter(|track| previous.binary_search(&track.id().value()).is_ok())
                .count()
                != previous.len()
        {
            return (SpectrumPlotLayers::default(), Vec::new());
        }
        let source = (
            result.captured_at,
            result.processed_at,
            result.applied_revision,
            result.selection,
        );
        let active_theme = theme.active_theme();
        let palette = active_theme.preferences();
        let options = self.device_panel.project_spectrum.options;
        let monitor_reference = self.device_panel.reference_player.monitor_reference;
        let max_peak_epoch = self.device_panel.project_spectrum.max_peak_epoch;
        if let Some(cache) = self.device_panel.project_spectrum.plot_cache.as_ref()
            && cache.generation == self.project_generation
            && cache.legend_ids == ids
            && cache.tracks_match == tracks_match
            && cache.source == source
            && cache.revision == state.revision
            && cache.theme == palette
            && cache.options == options
            && cache.monitor_reference == monitor_reference
            && cache.max_peak_epoch == max_peak_epoch
        {
            return (cache.layers.clone(), cache.legend.clone());
        }
        let reference_color =
            theme::element_colors(active_theme, hex_project::ElementColor::Amber).accent;
        if monitor_reference && !options.compare_reference {
            let legend = vec![SpectrumPlotLegendItem {
                label: "reference".into(),
                color: reference_color,
            }];
            let layers = if let Some(ref_frame) = result.reference_frame.as_deref() {
                SpectrumPlotLayers::new(vec![Self::insight_layer(
                    ref_frame,
                    result.reference_insight.as_deref(),
                    reference_color,
                    options,
                    self.device_panel.project_spectrum.max_peak_dbfs.as_ref(),
                )])
                .unwrap_or_default()
            } else {
                SpectrumPlotLayers::default()
            };
            self.device_panel.project_spectrum.plot_cache = Some(PlotCache {
                legend_ids: ids,
                tracks_match,
                generation: self.project_generation,
                revision: state.revision,
                theme: palette,
                options,
                monitor_reference,
                max_peak_epoch,
                source,
                layers: layers.clone(),
                legend: legend.clone(),
            });
            return (layers, legend);
        }
        // One canonical traversal per revision/theme/result change, with bounded
        // binary lookup. Never a separate full project scan for each layer.
        let mut track_meta: Vec<Option<(u32, SharedString)>> = vec![None; ids.len()];
        for track in state.project.tracks() {
            if let Ok(index) = ids.binary_search(&track.id().value()) {
                track_meta[index] = Some((
                    theme::element_colors(active_theme, track.color()).accent,
                    theme::text(hex_session::service::text::verbatim(track.name())),
                ));
            }
        }
        let Some(track_meta) = track_meta.into_iter().collect::<Option<Vec<_>>>() else {
            return (SpectrumPlotLayers::default(), Vec::new());
        };
        let master_color = theme::device_analyzer_style(active_theme).output;
        let show_reference_layer = options.compare_reference && result.reference_frame.is_some();
        // Labels follow selection immediately. Only draw track curves once the
        // analyzer has supplied samples for this selection token.
        let layer_tracks = if tracks_match {
            track_meta.as_slice()
        } else {
            &[]
        };
        let mut colors: Vec<u32> = layer_tracks.iter().map(|(c, _)| *c).collect();
        if show_reference_layer {
            colors.push(reference_color);
        }
        colors.push(master_color);

        let mut legend = Vec::new();
        if !track_meta.is_empty() || show_reference_layer {
            legend.push(SpectrumPlotLegendItem {
                label: "master".into(),
                color: master_color,
            });
            if show_reference_layer {
                legend.push(SpectrumPlotLegendItem {
                    label: "reference".into(),
                    color: reference_color,
                });
            }
            for (color, name) in track_meta.iter().take(MAX_LEGEND_TRACKS) {
                legend.push(SpectrumPlotLegendItem {
                    label: truncate_label(name, 12).into(),
                    color: *color,
                });
            }
            if track_meta.len() > MAX_LEGEND_TRACKS {
                legend.push(SpectrumPlotLegendItem {
                    label: format!("+{}", track_meta.len() - MAX_LEGEND_TRACKS).into(),
                    color: active_theme.color(theme::PaletteRole::Muted),
                });
            }
        }

        // Unrelated edits update the lookup key without converting points again.
        if let Some(cache) = self.device_panel.project_spectrum.plot_cache.as_mut()
            && cache.generation == self.project_generation
            && cache.legend_ids == ids
            && cache.tracks_match == tracks_match
            && cache.source == source
            && cache.options == options
            && cache.monitor_reference == monitor_reference
            && cache.max_peak_epoch == max_peak_epoch
            && cache
                .layers
                .iter()
                .map(|l| l.color)
                .eq(colors.iter().copied())
            && cache.legend == legend
        {
            cache.revision = state.revision;
            cache.theme = palette;
            return (cache.layers.clone(), cache.legend.clone());
        }

        let rate = result.selection.sample_rate_hz;
        let mut layers = Vec::with_capacity(colors.len());
        for (index, &(color, _)) in layer_tracks.iter().enumerate() {
            let frame = &result.frames()[index + 1];
            let bands =
                process_display_bands(&frame.bins_dbfs, rate, options.slope, options.smoothing);
            layers.push(SpectrumPlotLayer {
                trace: None,
                points: map_bands_to_curve(&bands, rate, options.range),
                peak: None,
                color,
            });
        }
        if show_reference_layer && let Some(ref_frame) = result.reference_frame.as_deref() {
            layers.push(Self::insight_layer(
                ref_frame,
                result.reference_insight.as_deref(),
                reference_color,
                options,
                None,
            ));
        }
        // Keep the master on top. Only the primary source owns max hold.
        layers.push(Self::insight_layer(
            &result.frames()[0],
            Some(&result.main_insight),
            master_color,
            options,
            self.device_panel.project_spectrum.max_peak_dbfs.as_ref(),
        ));
        let layers = SpectrumPlotLayers::new(layers).unwrap_or_default();
        self.device_panel.project_spectrum.plot_cache = Some(PlotCache {
            legend_ids: ids,
            tracks_match,
            generation: self.project_generation,
            revision: state.revision,
            theme: palette,
            options,
            monitor_reference,
            max_peak_epoch,
            source,
            layers: layers.clone(),
            legend: legend.clone(),
        });
        (layers, legend)
    }
}
