//! Isolated batched stereo level-meter subview and clip-latch state.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum MeterLatchKey {
    ArrangementTrack(TrackId),
    ConsoleTrack(TrackId),
    Return(ReturnId),
    Main,
}

#[derive(Clone, Copy, Default)]
struct MeterClipLatch {
    latched: bool,
    previous_signal: bool,
}

impl MeterClipLatch {
    fn observe(&mut self, clipping: bool) {
        if clipping && !self.previous_signal {
            self.latched = true;
        }
        self.previous_signal = clipping;
    }
}

/// Isolated Console and Arrangement track/return/main stereo meters.
pub(in crate::editor) struct LiveMetersView {
    tracks: BTreeMap<TrackId, MeterReading>,
    returns: BTreeMap<ReturnId, MeterReading>,
    main: MeterReading,
    target_db: Option<f32>,
    project_generation: u64,
    clip_latches: std::collections::HashMap<MeterLatchKey, [MeterClipLatch; 2]>,
    held_peaks: std::collections::HashMap<MeterLatchKey, f32>,
    peak_labels: std::collections::HashMap<MeterLatchKey, (u32, gpui::SharedString)>,
    palette: ThemePreferences,
    slots: Rc<RefCell<PlaybackOverlaySlots>>,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) render_count: usize,
}

impl LiveMetersView {
    pub(super) fn new(
        slots: Rc<RefCell<PlaybackOverlaySlots>>,
        theme: impl theme::ThemeSource,
    ) -> Self {
        Self {
            tracks: BTreeMap::new(),
            returns: BTreeMap::new(),
            main: MeterReading::default(),
            target_db: None,
            project_generation: 0,
            clip_latches: std::collections::HashMap::new(),
            held_peaks: std::collections::HashMap::new(),
            peak_labels: std::collections::HashMap::new(),
            palette: theme::preferences_in(theme),
            slots,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    fn clear_clip_latch(&mut self, key: MeterLatchKey, channel: usize) {
        if let Some(latches) = self.clip_latches.get_mut(&key)
            && let Some(latch) = latches.get_mut(channel)
        {
            latch.latched = false;
        }
    }

    fn reset_peak_and_latch(&mut self, key: MeterLatchKey) {
        self.held_peaks.insert(key, 0.0);
        self.peak_labels.remove(&key);
        if let Some(latches) = self.clip_latches.get_mut(&key) {
            for latch in latches.iter_mut() {
                latch.latched = false;
            }
        }
    }

    fn peak_label(&mut self, key: MeterLatchKey, held: f32) -> gpui::SharedString {
        let bits = held.to_bits();
        if let Some((cached_bits, label)) = self.peak_labels.get(&key)
            && *cached_bits == bits
        {
            return label.clone();
        }
        let label = theme::text(hex_ui_model::track_meter_scale::compact_peak_readout(held));
        self.peak_labels.insert(key, (bits, label.clone()));
        label
    }

    fn observe_peak(&mut self, key: MeterLatchKey, reading: MeterReading) -> f32 {
        let sample = reading.peak_hold[0]
            .max(reading.peak_hold[1])
            .max(reading.level[0])
            .max(reading.level[1]);
        let entry = self.held_peaks.entry(key).or_insert(0.0);
        if sample.is_finite() && sample > *entry {
            *entry = sample;
        }
        *entry
    }

    fn observe_latch(&mut self, key: MeterLatchKey, reading: MeterReading) -> [bool; 2] {
        let latches = self.clip_latches.entry(key).or_default();
        for (ch, latch) in latches.iter_mut().enumerate() {
            let peak = reading.level[ch];
            let clipping = reading.clipped[ch] || (peak.is_finite() && peak > 1.0);
            latch.observe(clipping);
        }
        [latches[0].latched, latches[1].latched]
    }

    pub(super) fn sync_from(
        &mut self,
        meters: &crate::editor::track_meters::State,
        palette: ThemePreferences,
        target_db: Option<f32>,
        project_generation: u64,
    ) -> bool {
        let generation_changed = self.project_generation != project_generation;
        if generation_changed {
            self.project_generation = project_generation;
            self.clip_latches.clear();
            self.held_peaks.clear();
            self.peak_labels.clear();
        }
        let mut changed = generation_changed
            || self.palette != palette
            || self.target_db.map(f32::to_bits) != target_db.map(f32::to_bits)
            || !reading_bits_eq(self.main, meters.main_reading());
        let main = meters.main_reading();
        if !changed {
            changed = self.tracks.len() != meters.track_count()
                || self.returns.len() != meters.return_count()
                || meters.iter_track_readings().any(|(id, reading)| {
                    self.tracks
                        .get(&id)
                        .is_none_or(|prev| !reading_bits_eq(*prev, reading))
                })
                || meters.iter_return_readings().any(|(id, reading)| {
                    self.returns
                        .get(&id)
                        .is_none_or(|prev| !reading_bits_eq(*prev, reading))
                });
        }
        if !changed {
            return false;
        }
        self.palette = palette;
        self.target_db = target_db;
        self.main = main;
        // Update track/return readings in place to avoid freeing/rebuilding
        // BTreeMap nodes at 60 Hz during steady-state playback.
        let mut tracks_all_present = self.tracks.len() == meters.track_count();
        for (id, reading) in meters.iter_track_readings() {
            if let Some(slot) = self.tracks.get_mut(&id) {
                *slot = reading;
            } else {
                self.tracks.insert(id, reading);
                tracks_all_present = false;
            }
        }
        if !tracks_all_present || self.tracks.len() != meters.track_count() {
            self.tracks.clear();
            self.tracks.extend(meters.iter_track_readings());
        }
        let mut returns_all_present = self.returns.len() == meters.return_count();
        for (id, reading) in meters.iter_return_readings() {
            if let Some(slot) = self.returns.get_mut(&id) {
                *slot = reading;
            } else {
                self.returns.insert(id, reading);
                returns_all_present = false;
            }
        }
        if !returns_all_present || self.returns.len() != meters.return_count() {
            self.returns.clear();
            self.returns.extend(meters.iter_return_readings());
        }
        // Retain latches for live tracks/returns/main and update edge-triggered clips.
        let live_tracks = &self.tracks;
        let live_returns = &self.returns;
        self.clip_latches.retain(|key, _| match key {
            MeterLatchKey::ArrangementTrack(id) | MeterLatchKey::ConsoleTrack(id) => {
                live_tracks.contains_key(id)
            }
            MeterLatchKey::Return(id) => live_returns.contains_key(id),
            MeterLatchKey::Main => true,
        });
        self.held_peaks.retain(|key, _| match key {
            MeterLatchKey::ArrangementTrack(id) | MeterLatchKey::ConsoleTrack(id) => {
                live_tracks.contains_key(id)
            }
            MeterLatchKey::Return(id) => live_returns.contains_key(id),
            MeterLatchKey::Main => true,
        });
        self.peak_labels.retain(|key, _| match key {
            MeterLatchKey::ArrangementTrack(id) | MeterLatchKey::ConsoleTrack(id) => {
                live_tracks.contains_key(id)
            }
            MeterLatchKey::Return(id) => live_returns.contains_key(id),
            MeterLatchKey::Main => true,
        });
        true
    }
}

struct BatchedMeterEntry {
    #[cfg(feature = "ui-test-support")]
    target: MeterTarget,
    bounds: Bounds<Pixels>,
    clip_rect: Bounds<Pixels>,
    reading: MeterReading,
    latched: [bool; 2],
}

impl Render for LiveMetersView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let slots_rc = std::rc::Rc::clone(&self.slots);
        let Ok(slots) = slots_rc.try_borrow() else {
            return div().absolute().inset_0();
        };
        let active_theme = theme::ActiveTheme::get(cx);
        let style = theme::track_meter_style(active_theme);
        let colors = theme::meter_colors(active_theme);
        let target_spec = theme::meter_target_spec(active_theme, style.rail, self.target_db);
        let target_fraction = target_spec.map(|spec| {
            hex_ui_model::track_meter_scale::fraction(10_f32.powf(spec.target_db / 20.0))
                .clamp(0.0, 1.0)
        });
        let bar_w = hex_widgets::STEREO_PEAK_BAR_WIDTH;
        let bar_gap = hex_widgets::STEREO_PEAK_BAR_GAP;
        let unity_fraction = hex_ui_model::track_meter_scale::UNITY_FRACTION;
        let headroom_fraction = hex_ui_model::track_meter_scale::fraction(10_f32.powf(3.0 / 20.0));

        let mut entries = Vec::with_capacity(slots.meters.len());
        let mut latched_caps: Vec<(MeterLatchKey, usize, Bounds<Pixels>)> = Vec::new();
        for slot in &slots.meters {
            let clip = slot.clip_mask;
            let bounds = slot.bounds;
            if bounds.bottom() <= clip.top()
                || bounds.top() >= clip.bottom()
                || bounds.right() <= clip.left()
                || bounds.left() >= clip.right()
            {
                continue;
            }
            let clip_left = clip.left().max(bounds.left());
            let clip_top = clip.top().max(bounds.top());
            let clip_right = clip.right().min(bounds.right());
            let clip_bottom = clip.bottom().min(bounds.bottom());
            let clip_rect = Bounds::new(
                gpui::point(clip_left, clip_top),
                gpui::size(
                    (clip_right - clip_left).max(px(0.0)),
                    (clip_bottom - clip_top).max(px(0.0)),
                ),
            );
            let (latch_key, reading) = match slot.target {
                MeterTarget::ArrangementTrack { id, .. } => (
                    MeterLatchKey::ArrangementTrack(id),
                    self.tracks.get(&id).copied().unwrap_or_default(),
                ),
                MeterTarget::ConsoleTrack { id, .. } => (
                    MeterLatchKey::ConsoleTrack(id),
                    self.tracks.get(&id).copied().unwrap_or_default(),
                ),
                MeterTarget::Return { id, .. } | MeterTarget::ConsoleReturn { id, .. } => (
                    MeterLatchKey::Return(id),
                    self.returns.get(&id).copied().unwrap_or_default(),
                ),
                MeterTarget::Main { .. } | MeterTarget::ConsoleMain { .. } => {
                    (MeterLatchKey::Main, self.main)
                }
            };
            let latched = self.observe_latch(latch_key, reading);
            for (ch, &is_latched) in latched.iter().enumerate() {
                if is_latched {
                    let bar_x = bounds.origin.x + px((ch as f32) * (bar_w + bar_gap));
                    let cap_bounds = Bounds::new(
                        gpui::point(bar_x, bounds.origin.y),
                        gpui::size(px(bar_w), px(4.0).min(bounds.size.height)),
                    );
                    let visible_cap = cap_bounds.intersect(&clip_rect);
                    if !visible_cap.is_empty() {
                        latched_caps.push((latch_key, ch, visible_cap));
                    }
                }
            }
            entries.push(BatchedMeterEntry {
                #[cfg(feature = "ui-test-support")]
                target: slot.target,
                bounds,
                clip_rect,
                reading,
                latched,
            });
        }

        let batched_canvas = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                for entry in &entries {
                    let well_bounds = entry.bounds;
                    let well_h = f32::from(well_bounds.size.height).max(0.0);
                    #[cfg(feature = "ui-test-support")]
                    let base_id = match entry.target {
                        MeterTarget::ArrangementTrack { id, .. } => {
                            format!("track-output-meter-{}", id.value())
                        }
                        MeterTarget::ConsoleTrack { id, .. } => {
                            window.record_debug_bounds(
                                format!("console-track-meter-{}", id.value()),
                                well_bounds,
                            );
                            format!("track-output-meter-{}", id.value())
                        }
                        MeterTarget::Return { id, .. } | MeterTarget::ConsoleReturn { id, .. } => {
                            format!("return-output-meter-{}", id.value())
                        }
                        MeterTarget::Main { .. } | MeterTarget::ConsoleMain { .. } => {
                            "main-output-meter".to_string()
                        }
                    };
                    #[cfg(feature = "ui-test-support")]
                    window.record_debug_bounds(base_id.clone(), well_bounds);

                    window.with_content_mask(
                        Some(gpui::ContentMask {
                            bounds: entry.clip_rect,
                        }),
                        |window| {
                            for (ch, _side) in ["left", "right"].into_iter().enumerate() {
                                let bar_x =
                                    well_bounds.origin.x + px((ch as f32) * (bar_w + bar_gap));
                                let bar_bounds = Bounds::new(
                                    gpui::point(bar_x, well_bounds.origin.y),
                                    gpui::size(px(bar_w), well_bounds.size.height),
                                );
                                #[cfg(feature = "ui-test-support")]
                                let channel_id = format!("{base_id}-{_side}");
                                #[cfg(feature = "ui-test-support")]
                                window.record_debug_bounds(channel_id.clone(), bar_bounds);

                                // 1. Background rail.
                                window.paint_quad(gpui::fill(bar_bounds, rgb(style.rail)));

                                // 2. Active signal fill anchored at bottom (with optional target zone & pop-out).
                                let peak = entry.reading.level[ch];
                                let hold = entry.reading.peak_hold[ch];
                                let clipped =
                                    entry.reading.clipped[ch] || (peak.is_finite() && peak > 1.0);
                                let frac =
                                    hex_ui_model::track_meter_scale::fraction(peak).clamp(0.0, 1.0);
                                if let (Some(spec), Some(thresh)) = (target_spec, target_fraction) {
                                    let intersecting = spec.intersects_amplitude(peak);
                                    let zone_h = well_h * (1.0 - thresh);
                                    if zone_h > 0.0 {
                                        let zone_bounds = Bounds::new(
                                            gpui::point(bar_x, well_bounds.origin.y),
                                            gpui::size(px(bar_w), px(zone_h)),
                                        );
                                        window.paint_quad(gpui::fill(
                                            zone_bounds,
                                            rgb(if intersecting {
                                                spec.colors.zone_active
                                            } else {
                                                spec.colors.zone
                                            }),
                                        ));
                                        #[cfg(feature = "ui-test-support")]
                                        window.record_debug_bounds(
                                            format!("{channel_id}-target-zone"),
                                            zone_bounds,
                                        );
                                    }
                                    let lower_frac = if intersecting || frac > thresh {
                                        frac.min(thresh)
                                    } else {
                                        frac
                                    };
                                    let fill_h = if lower_frac.is_finite() {
                                        well_h * lower_frac
                                    } else {
                                        0.0
                                    };
                                    let fill_bounds = Bounds::new(
                                        gpui::point(
                                            bar_x,
                                            well_bounds.origin.y + px(well_h - fill_h),
                                        ),
                                        gpui::size(px(bar_w), px(fill_h)),
                                    );
                                    if fill_h > 0.0 {
                                        window
                                            .paint_quad(gpui::fill(fill_bounds, rgb(style.accent)));
                                    }
                                    #[cfg(feature = "ui-test-support")]
                                    window.record_debug_bounds(
                                        format!("{channel_id}-fill"),
                                        fill_bounds,
                                    );
                                    if frac > thresh {
                                        let hit_bottom =
                                            well_bounds.origin.y + px(well_h * (1.0 - thresh));
                                        let hit_top =
                                            well_bounds.origin.y + px(well_h * (1.0 - frac));
                                        let hit_h = (f32::from(hit_bottom - hit_top)).max(1.0);
                                        let hit_bounds = Bounds::new(
                                            gpui::point(bar_x, hit_top),
                                            gpui::size(px(bar_w), px(hit_h)),
                                        );
                                        window.paint_quad(gpui::fill(
                                            hit_bounds,
                                            rgb(if clipped {
                                                colors.clipping
                                            } else {
                                                spec.colors.hit
                                            }),
                                        ));
                                        #[cfg(feature = "ui-test-support")]
                                        window.record_debug_bounds(
                                            format!("{channel_id}-target-hit"),
                                            hit_bounds,
                                        );
                                    }
                                    let line_y = well_h * (1.0 - thresh);
                                    if intersecting {
                                        let pop_y =
                                            (line_y - 1.0).clamp(0.0, (well_h - 2.0).max(0.0));
                                        let pop_bounds = Bounds::new(
                                            gpui::point(bar_x, well_bounds.origin.y + px(pop_y)),
                                            gpui::size(px(bar_w), px(2.0)),
                                        );
                                        window.paint_quad(gpui::fill(
                                            pop_bounds,
                                            rgb(spec.colors.intersection),
                                        ));
                                        #[cfg(feature = "ui-test-support")]
                                        window.record_debug_bounds(
                                            format!("{channel_id}-target-intersection"),
                                            pop_bounds,
                                        );
                                    } else {
                                        let clamped_y = line_y.clamp(0.0, (well_h - 1.0).max(0.0));
                                        let line_bounds = Bounds::new(
                                            gpui::point(
                                                bar_x,
                                                well_bounds.origin.y + px(clamped_y),
                                            ),
                                            gpui::size(px(bar_w), px(1.0)),
                                        );
                                        window.paint_quad(gpui::fill(
                                            line_bounds,
                                            rgb(spec.colors.threshold_line),
                                        ));
                                        #[cfg(feature = "ui-test-support")]
                                        window.record_debug_bounds(
                                            format!("{channel_id}-target-line"),
                                            line_bounds,
                                        );
                                    }
                                } else {
                                    let fill_h = if frac.is_finite() { well_h * frac } else { 0.0 };
                                    let fill_bounds = Bounds::new(
                                        gpui::point(
                                            bar_x,
                                            well_bounds.origin.y + px(well_h - fill_h),
                                        ),
                                        gpui::size(px(bar_w), px(fill_h)),
                                    );
                                    if fill_h > 0.0 {
                                        window
                                            .paint_quad(gpui::fill(fill_bounds, rgb(style.accent)));
                                    }
                                    #[cfg(feature = "ui-test-support")]
                                    window.record_debug_bounds(
                                        format!("{channel_id}-fill"),
                                        fill_bounds,
                                    );
                                }

                                // 3. Latched clipping cap (4 px at top).
                                if entry.latched[ch] {
                                    let cap_bounds = Bounds::new(
                                        gpui::point(bar_x, well_bounds.origin.y),
                                        gpui::size(px(bar_w), px(4.0).min(well_bounds.size.height)),
                                    );
                                    window.paint_quad(gpui::fill(cap_bounds, rgb(colors.clipping)));
                                    #[cfg(feature = "ui-test-support")]
                                    window.record_debug_bounds(
                                        format!("{channel_id}-above"),
                                        cap_bounds,
                                    );
                                }

                                // 4. Peak-hold 1 px bar.
                                let hold_frac = hex_ui_model::track_meter_scale::fraction(hold);
                                if hold_frac.is_finite() && hold_frac > 0.0 {
                                    let clamped_hold = hold_frac.clamp(0.0, 1.0);
                                    let hold_color = if clipped || (hold.is_finite() && hold > 1.0)
                                    {
                                        colors.clipping
                                    } else if let Some(spec) =
                                        target_spec.filter(|spec| spec.intersects_amplitude(hold))
                                    {
                                        spec.colors.hit
                                    } else {
                                        style.text
                                    };
                                    let hold_bounds = Bounds::new(
                                        gpui::point(
                                            bar_x,
                                            well_bounds.origin.y
                                                + px(well_h * (1.0 - clamped_hold)),
                                        ),
                                        gpui::size(px(bar_w), px(1.0)),
                                    );
                                    window.paint_quad(gpui::fill(hold_bounds, rgb(hold_color)));
                                    #[cfg(feature = "ui-test-support")]
                                    window.record_debug_bounds(
                                        format!("{channel_id}-peak-hold"),
                                        hold_bounds,
                                    );
                                }

                                // 5. 1 px border outline.
                                window.paint_quad(gpui::outline(
                                    bar_bounds,
                                    rgb(style.border),
                                    gpui::BorderStyle::Solid,
                                ));

                                // 6. Unity and +3 dBFS headroom marks.
                                for (_name, mark_frac) in
                                    [("unity", unity_fraction), ("headroom", headroom_fraction)]
                                {
                                    let mark_bounds = Bounds::new(
                                        gpui::point(
                                            bar_x,
                                            well_bounds.origin.y + px(well_h * (1.0 - mark_frac)),
                                        ),
                                        gpui::size(px(bar_w), px(1.0)),
                                    );
                                    window.paint_quad(gpui::fill(mark_bounds, rgb(style.text)));
                                    #[cfg(feature = "ui-test-support")]
                                    window.record_debug_bounds(
                                        format!("{channel_id}-{_name}"),
                                        mark_bounds,
                                    );
                                }
                            }
                        },
                    );
                }
            },
        )
        .absolute()
        .inset_0();

        let mut container = div()
            .debug_selector(|| "live-meters-layer".into())
            .absolute()
            .inset_0()
            .child(batched_canvas);

        // Mount interactive click targets only for currently latched clipping caps
        // (zero elements during normal non-clipping playback).
        for (index, (key, ch, cap_bounds)) in latched_caps.into_iter().enumerate() {
            container = container.child(
                div()
                    .id(("live-meter-clip-cap", index))
                    .absolute()
                    .left(cap_bounds.origin.x)
                    .top(cap_bounds.origin.y)
                    .w(cap_bounds.size.width)
                    .h(cap_bounds.size.height)
                    .cursor_pointer()
                    .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.clear_clip_latch(key, ch);
                        cx.notify();
                    })),
            );
        }
        let control_style = theme::control_style(active_theme);
        for (index, slot) in slots.peak_readouts.iter().enumerate() {
            let visible = slot.bounds.intersect(&slot.clip_mask);
            if visible.is_empty() {
                continue;
            }
            let target = slot.target;
            let (key, reading) = match target {
                PeakReadoutTarget::Track(id) => (
                    MeterLatchKey::ConsoleTrack(id),
                    self.tracks.get(&id).copied().unwrap_or_default(),
                ),
                PeakReadoutTarget::Return(id) => (
                    MeterLatchKey::Return(id),
                    self.returns.get(&id).copied().unwrap_or_default(),
                ),
                PeakReadoutTarget::Main => (MeterLatchKey::Main, self.main),
            };
            let latched = self.observe_latch(key, reading);
            let held = self.observe_peak(key, reading);
            let clipped = latched[0] || latched[1] || (held.is_finite() && held > 1.0);
            let label = self.peak_label(key, held);
            let partially_clipped = visible != slot.bounds;
            let pill = div()
                .id(("live-peak-readout", index))
                .debug_selector(move || match target {
                    PeakReadoutTarget::Track(id) => format!("console-track-peak-{}", id.value()),
                    PeakReadoutTarget::Return(id) => format!("console-return-peak-{}", id.value()),
                    PeakReadoutTarget::Main => "console-main-peak".to_string(),
                })
                .absolute()
                .left(if partially_clipped {
                    slot.bounds.origin.x - visible.origin.x
                } else {
                    slot.bounds.origin.x
                })
                .top(if partially_clipped {
                    slot.bounds.origin.y - visible.origin.y
                } else {
                    slot.bounds.origin.y
                })
                .w(slot.bounds.size.width)
                .h(slot.bounds.size.height)
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(2.0))
                .border_1()
                .border_color(rgb(if clipped {
                    colors.clipping
                } else {
                    control_style.border
                }))
                .bg(rgb(if clipped {
                    colors.clipping
                } else {
                    control_style.background
                }))
                .text_size(px(8.5))
                .text_color(rgb(if clipped {
                    theme::readable_text(colors.clipping, control_style.text)
                } else if held > hex_ui_model::track_meter_scale::FLOOR_AMPLITUDE {
                    control_style.text
                } else {
                    control_style.muted
                }))
                .cursor_pointer()
                .tooltip(|_, cx| {
                    cx.new(|_| crate::editor::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: theme::text("peak hold · click to reset"),
                    })
                    .into()
                })
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    view.reset_peak_and_latch(key);
                    cx.notify();
                }))
                .child(label);
            if partially_clipped {
                container = container.child(
                    div()
                        .absolute()
                        .left(visible.origin.x)
                        .top(visible.origin.y)
                        .w(visible.size.width)
                        .h(visible.size.height)
                        .overflow_hidden()
                        .child(pill),
                );
            } else {
                container = container.child(pill);
            }
        }
        container
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn project_generation_change_clears_latches_peaks_and_cached_labels() {
        let mut view = LiveMetersView::new(
            Rc::new(RefCell::new(PlaybackOverlaySlots::default())),
            theme::ActiveTheme::default(),
        );
        let meters = crate::editor::track_meters::State::default();
        let palette = ThemePreferences::default();
        let clipping = MeterReading {
            level: [1.25, 0.5],
            peak_hold: [1.25, 0.5],
            clipped: [true, false],
        };
        assert_eq!(
            view.observe_latch(MeterLatchKey::Main, clipping),
            [true, false]
        );
        assert!(view.observe_peak(MeterLatchKey::Main, clipping) > 1.0);
        let _ = view.peak_label(MeterLatchKey::Main, 1.25);
        assert!(!view.clip_latches.is_empty());
        assert!(!view.held_peaks.is_empty());
        assert!(!view.peak_labels.is_empty());

        // Same generation with unchanged meters does not clear or report change.
        assert!(!view.sync_from(&meters, palette, None, 0));
        assert!(!view.clip_latches.is_empty());

        // Advancing project generation clears all latches, held peaks, and cached labels.
        assert!(view.sync_from(&meters, palette, None, 1));
        assert!(view.clip_latches.is_empty());
        assert!(view.held_peaks.is_empty());
        assert!(view.peak_labels.is_empty());
    }
}
