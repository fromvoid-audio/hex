//! Opt-in spectrum slow-down, freeze, peak detection, and grab-to-create interaction
//! for [`ResponseGraph`].
//!
//! Hovering over an active analyzer trace starts a brief dwell timer; after
//! [`ENGAGE_DELAY`] the displayed spectrum progressively slows down via exponential
//! smoothing and shifts toward the graph accent color, freezing after
//! [`SLOW_STEPS`] steps and surfacing prominent local maxima as grabbable handles.
//! Dragging a frozen peak handle emits [`ResponseGraphCreationTrigger::SpectrumPeak`]
//! anchored at `[peak_x, 0.5]` so owners can create a zero-dB band at the peak's
//! frequency and pull it smoothly into a cut while returning the analyzer to live.

use super::*;
use std::time::Duration;

/// Initial dwell over the live spectrum before slow-down begins.
pub(super) const ENGAGE_DELAY: Duration = Duration::from_millis(200);
/// Number of smooth deceleration steps from slow-down start to full freeze.
pub(super) const SLOW_STEPS: u8 = 10;
/// Duration of each deceleration step (`10 * 35 ms = 350 ms`; `550 ms` total).
pub(super) const SLOW_STEP_INTERVAL: Duration = Duration::from_millis(35);

const MIN_HOVER_SPECTRUM_Y: f32 = 0.08;
const SPECTRUM_HOVER_ABOVE_PX: f32 = 24.0;
const MIN_PEAK_Y: f32 = 0.15;
const MIN_PEAK_PROMINENCE: f32 = 0.025;
const MIN_PEAK_SEPARATION_X: f32 = 0.045;
const MAX_PEAKS: usize = 6;
pub(super) const PEAK_HIT_RADIUS_PX: f32 = 10.0;
const PEAK_MARKER_RADIUS_PX: f32 = 4.0;
const PEAK_HOVER_RADIUS_PX: f32 = 5.5;
const PEAK_LABEL_MIN_GAP_PX: f32 = 46.0;
const SLOW_TINT_MAX: f32 = 0.75;

pub(super) enum Stage {
    Idle,
    Hovering,
    Slowing {
        progress: f32,
        display_analyzer: Vec<[f32; 2]>,
        display_peak: Option<Vec<[f32; 2]>>,
    },
    Frozen {
        display_analyzer: Vec<[f32; 2]>,
        display_peak: Option<Vec<[f32; 2]>>,
        peaks: Vec<[f32; 2]>,
        hovered_peak: Option<usize>,
    },
}

/// Owner-supplied formatter pairing a context key (such as sample rate) with a
/// function turning normalized peak X into a concise lowercase label.
pub type ResponseGraphSpectrumLabelFormatter = (u32, fn(f32, u32) -> SharedString);

pub(super) struct PaintAnalyzers<'a> {
    pub analyzer: Option<&'a [[f32; 2]]>,
    pub peak: Option<&'a [[f32; 2]]>,
    pub style: ResponseGraphAnalyzerStyle,
}

pub(super) struct SpectrumGrab {
    pub(super) enabled: bool,
    pub(super) label_formatter: Option<ResponseGraphSpectrumLabelFormatter>,
    pub(super) stage: Stage,
    pub(super) pointer: Option<Point<Pixels>>,
    pub(super) generation: u64,
    pub(super) task: Option<gpui::Task<()>>,
}

impl Default for SpectrumGrab {
    fn default() -> Self {
        Self {
            enabled: false,
            label_formatter: None,
            stage: Stage::Idle,
            pointer: None,
            generation: 0,
            task: None,
        }
    }
}

impl SpectrumGrab {
    pub(super) fn is_active(&self) -> bool {
        !matches!(self.stage, Stage::Idle)
    }

    pub(super) fn is_frozen(&self) -> bool {
        matches!(self.stage, Stage::Frozen { .. })
    }

    pub(super) fn peaks(&self) -> &[[f32; 2]] {
        match &self.stage {
            Stage::Frozen { peaks, .. } => peaks,
            _ => &[],
        }
    }

    pub(super) fn hovered_peak_index(&self) -> Option<usize> {
        match &self.stage {
            Stage::Frozen { hovered_peak, .. } => *hovered_peak,
            _ => None,
        }
    }

    pub(super) fn hovered_peak(&self) -> Option<[f32; 2]> {
        match &self.stage {
            Stage::Frozen {
                peaks,
                hovered_peak: Some(index),
                ..
            } => peaks.get(*index).copied(),
            _ => None,
        }
    }

    pub(super) fn reset(&mut self) -> bool {
        let was_visual = matches!(self.stage, Stage::Slowing { .. } | Stage::Frozen { .. });
        self.generation = self.generation.wrapping_add(1);
        self.task = None;
        self.stage = Stage::Idle;
        was_visual
    }

    /// Resolve the analyzer curves and output tint to paint for the current stage.
    pub(super) fn paint_analyzers<'a>(
        &'a self,
        live_analyzer: Option<&'a [[f32; 2]]>,
        live_peak: Option<&'a [[f32; 2]]>,
        base_style: ResponseGraphAnalyzerStyle,
        accent: u32,
    ) -> PaintAnalyzers<'a> {
        match &self.stage {
            Stage::Idle | Stage::Hovering => PaintAnalyzers {
                analyzer: live_analyzer,
                peak: live_peak,
                style: base_style,
            },
            Stage::Slowing {
                progress,
                display_analyzer,
                display_peak,
            } => PaintAnalyzers {
                analyzer: Some(display_analyzer.as_slice()),
                peak: display_peak.as_deref(),
                style: ResponseGraphAnalyzerStyle {
                    input: base_style.input,
                    output: lerp_rgb(base_style.output, accent, progress * SLOW_TINT_MAX),
                },
            },
            Stage::Frozen {
                display_analyzer,
                display_peak,
                ..
            } => PaintAnalyzers {
                analyzer: Some(display_analyzer.as_slice()),
                peak: display_peak.as_deref(),
                style: ResponseGraphAnalyzerStyle {
                    input: base_style.input,
                    output: lerp_rgb(base_style.output, accent, SLOW_TINT_MAX),
                },
            },
        }
    }

    /// Feed a newly received live analyzer pair into the slowing/frozen display.
    /// Returns `true` when the painted curves changed and a redraw is needed.
    pub(super) fn on_live_analyzers(
        &mut self,
        live_analyzer: Option<&[[f32; 2]]>,
        live_peak: Option<&[[f32; 2]]>,
    ) -> bool {
        let Some(live_analyzer) = live_analyzer else {
            // Both callers already excluded identical frames. Removing a
            // trace changes the picture even if there was no grab to reset.
            self.reset();
            return true;
        };
        match &mut self.stage {
            Stage::Idle | Stage::Hovering => true,
            Stage::Slowing {
                progress,
                display_analyzer,
                display_peak,
            } => {
                let remaining = (1.0 - *progress).clamp(0.0, 1.0);
                let alpha = remaining * remaining * 0.35;
                blend_curve(display_analyzer, live_analyzer, alpha);
                match (display_peak, live_peak) {
                    (Some(display), Some(incoming)) => blend_curve(display, incoming, alpha),
                    (slot @ Some(_), None) => *slot = None,
                    (slot @ None, Some(incoming)) => *slot = Some(incoming.to_vec()),
                    (None, None) => {}
                }
                true
            }
            Stage::Frozen { .. } => false,
        }
    }
}

/// Interpolated normalized spectrum height at horizontal position `x`.
pub(super) fn spectrum_y_at_x(points: &[[f32; 2]], x: f32) -> Option<f32> {
    if points.len() < 2 || !x.is_finite() {
        return None;
    }
    let first = points[0];
    let last = *points.last()?;
    if x <= first[0] {
        return Some(first[1]);
    }
    if x >= last[0] {
        return Some(last[1]);
    }
    let idx = points.partition_point(|p| p[0] < x);
    if idx == 0 {
        return Some(first[1]);
    }
    let a = points[idx - 1];
    let b = points[idx];
    let dx = b[0] - a[0];
    if dx <= f32::EPSILON {
        return Some(a[1].max(b[1]));
    }
    let t = ((x - a[0]) / dx).clamp(0.0, 1.0);
    Some((a[1] + (b[1] - a[1]) * t).clamp(0.0, 1.0))
}

/// Returns `true` when `pointer` sits inside the plot on or below the active
/// spectrum trace (within [`SPECTRUM_HOVER_ABOVE_PX`] above the trace crest).
pub(super) fn pointer_over_spectrum(
    analyzer: &[[f32; 2]],
    analyzer_peak: Option<&[[f32; 2]]>,
    plot: Bounds<Pixels>,
    pointer: Point<Pixels>,
) -> bool {
    if !plot.contains(&pointer) {
        return false;
    }
    let width = f32::from(plot.size.width);
    let height = f32::from(plot.size.height);
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return false;
    }
    let nx = (f32::from(pointer.x - plot.left()) / width).clamp(0.0, 1.0);
    let ny = (1.0 - f32::from(pointer.y - plot.top()) / height).clamp(0.0, 1.0);
    let Some(level_y) = spectrum_y_at_x(analyzer, nx) else {
        return false;
    };
    let peak_y = analyzer_peak
        .and_then(|peak| spectrum_y_at_x(peak, nx))
        .unwrap_or(0.0);
    let spec_y = level_y.max(peak_y);
    if spec_y < MIN_HOVER_SPECTRUM_Y {
        return false;
    }
    let margin = (SPECTRUM_HOVER_ABOVE_PX / height).min(0.25);
    ny <= spec_y + margin
}

/// Exponentially blend `incoming` into `display` while preserving monotone X.
pub(super) fn blend_curve(display: &mut Vec<[f32; 2]>, incoming: &[[f32; 2]], alpha: f32) {
    let alpha = alpha.clamp(0.0, 1.0);
    if display.len() == incoming.len()
        && display
            .iter()
            .zip(incoming.iter())
            .all(|(a, b)| (a[0] - b[0]).abs() <= 1e-4)
    {
        for (dst, src) in display.iter_mut().zip(incoming.iter()) {
            dst[1] = (dst[1] + (src[1] - dst[1]) * alpha).clamp(0.0, 1.0);
        }
    } else {
        display.clear();
        display.extend_from_slice(incoming);
    }
}

/// Detect up to [`MAX_PEAKS`] prominent, well-separated local maxima on a
/// normalized spectrum curve, returned left-to-right in X order.
pub(super) fn detect_peaks(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let len = points.len();
    if len < 3 {
        return Vec::new();
    }
    let mut candidates: Vec<(f32, [f32; 2])> = Vec::new();
    let mut i = 1;
    while i + 1 < len {
        let h = points[i][1];
        if h < MIN_PEAK_Y || h <= points[i - 1][1] {
            i += 1;
            continue;
        }
        // Collapse flat plateaus so a two-bin crest yields one centered peak.
        let mut end = i;
        while end + 1 < len - 1 && (points[end + 1][1] - h).abs() <= f32::EPSILON {
            end += 1;
        }
        if h > points[end + 1][1] {
            let mid = (i + end) / 2;
            let mut left_min = h;
            for p in points[..i].iter().rev() {
                if p[1] > h {
                    break;
                }
                left_min = left_min.min(p[1]);
            }
            let mut right_min = h;
            for p in &points[end + 1..] {
                if p[1] > h {
                    break;
                }
                right_min = right_min.min(p[1]);
            }
            let prominence = h - left_min.max(right_min);
            if prominence >= MIN_PEAK_PROMINENCE {
                let score = h + 0.5 * prominence;
                candidates.push((score, points[mid]));
            }
        }
        i = end + 1;
    }
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1[0].total_cmp(&b.1[0])));
    let mut selected: Vec<[f32; 2]> = Vec::with_capacity(MAX_PEAKS);
    for (_, point) in candidates {
        if selected.len() >= MAX_PEAKS {
            break;
        }
        if selected
            .iter()
            .all(|picked| (picked[0] - point[0]).abs() >= MIN_PEAK_SEPARATION_X)
        {
            selected.push(point);
        }
    }
    selected.sort_by(|a, b| a[0].total_cmp(&b[0]));
    selected
}

/// Closest frozen peak handle within `radius_px` pixels of `pointer`.
pub(super) fn closest_peak(
    peaks: &[[f32; 2]],
    plot: Bounds<Pixels>,
    pointer: Point<Pixels>,
    radius_px: f32,
) -> Option<usize> {
    let width = f32::from(plot.size.width);
    let height = f32::from(plot.size.height);
    if peaks.is_empty()
        || !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || !radius_px.is_finite()
        || radius_px < 0.0
    {
        return None;
    }
    let px = f32::from(pointer.x - plot.left());
    let py = f32::from(pointer.y - plot.top());
    if !px.is_finite() || !py.is_finite() {
        return None;
    }
    let max_dist_sq = radius_px * radius_px;
    let mut best: Option<(usize, f32)> = None;
    for (index, peak) in peaks.iter().enumerate() {
        let dx = px - peak[0] * width;
        let dy = py - (1.0 - peak[1]) * height;
        let dist_sq = dx.mul_add(dx, dy * dy);
        if dist_sq <= max_dist_sq && best.is_none_or(|(_, best_dist)| dist_sq < best_dist) {
            best = Some((index, dist_sq));
        }
    }
    best.map(|(index, _)| index)
}

pub(super) fn lerp_rgb(from: u32, to: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |shift: u32| -> u32 {
        let a = ((from >> shift) & 0xff) as f32;
        let b = ((to >> shift) & 0xff) as f32;
        (a + (b - a) * t).round().clamp(0.0, 255.0) as u32
    };
    (mix(16) << 16) | (mix(8) << 8) | mix(0)
}

pub(super) fn paint_frozen_peaks(
    plot: Bounds<Pixels>,
    peaks: &[[f32; 2]],
    hovered_peak: Option<usize>,
    grabbed_peak: Option<usize>,
    style: ControlStyle,
    window: &mut Window,
) {
    let width = plot.size.width;
    let height = plot.size.height;
    if peaks.is_empty() || width <= px(0.0) || height <= px(0.0) {
        return;
    }
    let origin = plot.origin;
    let accent: gpui::Hsla = rgb(style.accent).into();
    let zero_y = origin.y + height * 0.5;
    for (index, peak) in peaks.iter().enumerate() {
        let active = hovered_peak == Some(index) || grabbed_peak == Some(index);
        let center = point(
            origin.x + width * peak[0],
            origin.y + height * (1.0 - peak[1]),
        );
        if active {
            let mut stem = PathBuilder::stroke(px(1.0));
            stem.move_to(center);
            stem.line_to(point(center.x, zero_y));
            if let Ok(path) = stem.build() {
                window.paint_path(path, accent.opacity(0.45));
            }
        }
        let radius = px(if active {
            PEAK_HOVER_RADIUS_PX
        } else {
            PEAK_MARKER_RADIUS_PX
        });
        let fill = if active { accent } else { accent.opacity(0.28) };
        let border_color = if active {
            rgb(style.text).into()
        } else {
            accent.opacity(0.9)
        };
        let border_width = px(if active { 1.5 } else { 1.25 });
        window.paint_quad(quad(
            Bounds::new(
                point(center.x - radius, center.y - radius),
                size(radius * 2.0, radius * 2.0),
            ),
            radius,
            fill,
            border_width,
            border_color,
            Default::default(),
        ));
    }
}

impl ResponseGraph {
    /// Opt into hovering the live spectrum to slow it down, freeze it, surface
    /// prominent peaks, and grab-drag a peak to create a node at its frequency.
    /// Disabled by default.
    pub fn set_spectrum_grab_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.spectrum_grab.enabled == enabled {
            return;
        }
        self.spectrum_grab.enabled = enabled;
        if !enabled {
            self.reset_spectrum_grab(cx);
        }
    }

    /// Optional owner-supplied formatter turning normalized peak X into a
    /// concise lowercase label (for example `"440 hz"` or `"2.4 khz"`).
    pub fn set_spectrum_grab_label_formatter(
        &mut self,
        formatter: Option<ResponseGraphSpectrumLabelFormatter>,
        cx: &mut Context<Self>,
    ) {
        if self.spectrum_grab.label_formatter == formatter {
            return;
        }
        self.spectrum_grab.label_formatter = formatter;
        if self.spectrum_grab.is_frozen() {
            cx.notify();
        }
    }

    /// Whether the spectrum is currently frozen with grabbable peaks visible.
    pub fn spectrum_grab_frozen(&self) -> bool {
        self.spectrum_grab.is_frozen()
    }

    /// Whether the spectrum is currently in the slow-down transition toward freeze.
    pub fn spectrum_grab_slowing(&self) -> bool {
        matches!(self.spectrum_grab.stage, Stage::Slowing { .. })
    }

    /// Normalized `[x, y]` coordinates of currently displayed frozen spectrum peaks.
    pub fn spectrum_grab_peaks(&self) -> &[[f32; 2]] {
        self.spectrum_grab.peaks()
    }

    /// Normalized `[x, y]` coordinate of the currently hovered frozen spectrum peak.
    pub fn hovered_spectrum_peak(&self) -> Option<[f32; 2]> {
        self.spectrum_grab.hovered_peak()
    }

    pub(super) fn grabbed_spectrum_peak_index(&self) -> Option<usize> {
        match self.press.map(|press| press.deferred_create) {
            Some(model::DeferredCreate::SpectrumPeak(index)) => Some(index),
            _ => None,
        }
    }

    pub(super) fn can_spectrum_grab(&self) -> bool {
        self.spectrum_grab.enabled
            && self.editable
            && self.creation_enabled
            && self.creation_drag_enabled
            && self.marquee_start == MarqueeStart::Blank
            && self.drag.is_none()
            && self.press.is_none()
            && self.marquee.is_none()
            && !self.scroll.active()
            && self.model.analyzer.is_some()
    }

    pub(super) fn reset_spectrum_grab(&mut self, cx: &mut Context<Self>) {
        if self.spectrum_grab.reset() {
            cx.notify();
        }
    }

    pub(super) fn clear_spectrum_grab_pointer(&mut self, cx: &mut Context<Self>) {
        self.spectrum_grab.pointer = None;
        self.reset_spectrum_grab(cx);
    }

    pub(super) fn hit_spectrum_peak(&self, pointer: Point<Pixels>) -> Option<(usize, [f32; 2])> {
        let Stage::Frozen { peaks, .. } = &self.spectrum_grab.stage else {
            return None;
        };
        let plot = self.plot_bounds()?;
        let index = closest_peak(peaks, plot, pointer, PEAK_HIT_RADIUS_PX)?;
        Some((index, peaks[index]))
    }

    pub(super) fn hover_spectrum_grab(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if event.pressed_button.is_some() || event.modifiers != Modifiers::default() {
            if self.grabbed_spectrum_peak_index().is_none() {
                self.reset_spectrum_grab(cx);
            }
            return;
        }
        self.spectrum_grab.pointer = Some(event.position);
        self.refresh_spectrum_grab_hover(cx);
    }

    pub(super) fn refresh_spectrum_grab_hover(&mut self, cx: &mut Context<Self>) {
        if self.grabbed_spectrum_peak_index().is_some() {
            return;
        }
        let Some(pointer) = self.spectrum_grab.pointer else {
            self.reset_spectrum_grab(cx);
            return;
        };
        if !self.can_spectrum_grab() {
            self.reset_spectrum_grab(cx);
            return;
        }
        let Some(plot) = self.plot_bounds() else {
            self.reset_spectrum_grab(cx);
            return;
        };
        if !plot.contains(&pointer) {
            self.reset_spectrum_grab(cx);
            return;
        }
        let over_existing_node = matches!(
            self.pointer_hit(pointer),
            Some((_, creation_hint::Hit::Node(_)))
        );
        match &mut self.spectrum_grab.stage {
            Stage::Idle => {
                if over_existing_node {
                    return;
                }
                let Some(analyzer) = self.model.analyzer.as_deref() else {
                    return;
                };
                if pointer_over_spectrum(
                    analyzer,
                    self.model.analyzer_peak.as_deref(),
                    plot,
                    pointer,
                ) {
                    self.start_spectrum_grab_timer(cx);
                }
            }
            Stage::Hovering => {
                let still_over = !over_existing_node
                    && self.model.analyzer.as_deref().is_some_and(|analyzer| {
                        pointer_over_spectrum(
                            analyzer,
                            self.model.analyzer_peak.as_deref(),
                            plot,
                            pointer,
                        )
                    });
                if !still_over {
                    self.reset_spectrum_grab(cx);
                }
            }
            Stage::Slowing { .. } => {
                // Keep slowing as long as the pointer stays inside the plot.
            }
            Stage::Frozen {
                peaks,
                hovered_peak,
                ..
            } => {
                let next = if over_existing_node {
                    None
                } else {
                    closest_peak(peaks, plot, pointer, PEAK_HIT_RADIUS_PX)
                };
                if *hovered_peak != next {
                    *hovered_peak = next;
                    cx.notify();
                }
            }
        }
    }

    fn start_spectrum_grab_timer(&mut self, cx: &mut Context<Self>) {
        self.spectrum_grab.generation = self.spectrum_grab.generation.wrapping_add(1);
        let generation = self.spectrum_grab.generation;
        self.spectrum_grab.stage = Stage::Hovering;
        let task = cx.spawn(async move |entity, cx| {
            cx.background_executor().timer(ENGAGE_DELAY).await;
            let enter_slow = entity.update(cx, |graph, cx| graph.begin_slow_step(generation, cx));
            if !matches!(enter_slow, Ok(true)) {
                return;
            }
            for step in 2..=SLOW_STEPS {
                cx.background_executor().timer(SLOW_STEP_INTERVAL).await;
                let keep_going = entity.update(cx, |graph, cx| {
                    graph.advance_slow_step(generation, step, cx)
                });
                if !matches!(keep_going, Ok(true)) {
                    return;
                }
            }
        });
        self.spectrum_grab.task = Some(task);
    }

    fn begin_slow_step(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
        if self.spectrum_grab.generation != generation
            || !matches!(self.spectrum_grab.stage, Stage::Hovering)
            || !self.can_spectrum_grab()
        {
            return false;
        }
        let Some(analyzer) = self.model.analyzer.as_ref() else {
            self.reset_spectrum_grab(cx);
            return false;
        };
        self.spectrum_grab.stage = Stage::Slowing {
            progress: 1.0 / f32::from(SLOW_STEPS),
            display_analyzer: analyzer.clone(),
            display_peak: self.model.analyzer_peak.clone(),
        };
        cx.notify();
        true
    }

    fn advance_slow_step(&mut self, generation: u64, step: u8, cx: &mut Context<Self>) -> bool {
        if self.spectrum_grab.generation != generation || !self.can_spectrum_grab() {
            return false;
        }
        if step < SLOW_STEPS {
            let Stage::Slowing { progress, .. } = &mut self.spectrum_grab.stage else {
                return false;
            };
            *progress = f32::from(step) / f32::from(SLOW_STEPS);
            cx.notify();
            return true;
        }
        let previous = std::mem::replace(&mut self.spectrum_grab.stage, Stage::Idle);
        let Stage::Slowing {
            display_analyzer,
            display_peak,
            ..
        } = previous
        else {
            return false;
        };
        // Put handles on the held-peak trace that is painted throughout the freeze.
        let peaks = detect_peaks(display_peak.as_deref().unwrap_or(&display_analyzer));
        if peaks.is_empty() {
            self.spectrum_grab.task = None;
            cx.notify();
            return false;
        }
        let hovered_peak = self
            .spectrum_grab
            .pointer
            .zip(self.plot_bounds())
            .and_then(|(pointer, plot)| {
                let over_node = matches!(
                    self.pointer_hit(pointer),
                    Some((_, creation_hint::Hit::Node(_)))
                );
                (!over_node).then(|| closest_peak(&peaks, plot, pointer, PEAK_HIT_RADIUS_PX))
            })
            .flatten();
        self.spectrum_grab.stage = Stage::Frozen {
            display_analyzer,
            display_peak,
            peaks,
            hovered_peak,
        };
        self.spectrum_grab.task = None;
        if hovered_peak.is_some() {
            self.clear_curve_hover(cx);
            self.refresh_creation_hint(cx);
        }
        cx.notify();
        false
    }

    pub(super) fn spectrum_grab_overlay_elements(&self) -> Vec<gpui::AnyElement> {
        let Stage::Frozen {
            peaks,
            hovered_peak,
            ..
        } = &self.spectrum_grab.stage
        else {
            return Vec::new();
        };
        let (Some(bounds), Some(plot)) = (self.bounds, self.plot_bounds()) else {
            return Vec::new();
        };
        let width = f32::from(plot.size.width);
        let height = f32::from(plot.size.height);
        if width <= 0.0 || height <= 0.0 {
            return Vec::new();
        }
        let grabbed = self.grabbed_spectrum_peak_index();
        let active_index = grabbed.or(*hovered_peak);
        let accent: gpui::Hsla = rgb(self.style.accent).into();
        let panel_bg: gpui::Hsla = rgb(self.style.surface).into();
        let text_color = rgb(self.style.text);
        let plot_left_rel = f32::from(plot.left() - bounds.left());
        let plot_top_rel = f32::from(plot.top() - bounds.top());

        let mut elements: Vec<gpui::AnyElement> = Vec::with_capacity(peaks.len() + 1);

        // Subtle frozen-mode indicator in the top-right corner of the plot.
        let badge_id = self.id.clone();
        elements.push(
            div()
                .debug_selector(move || format!("{badge_id}-spectrum-grab-badge"))
                .absolute()
                .left(px(plot_left_rel + (width - 66.0).max(2.0)))
                .top(px(plot_top_rel + 3.0))
                .px(px(4.0))
                .py(px(1.0))
                .rounded(px(2.0))
                .bg(panel_bg.opacity(0.85))
                .border_1()
                .border_color(accent.opacity(0.6))
                .text_size(px(8.0))
                .line_height(px(10.0))
                .text_color(accent)
                .whitespace_nowrap()
                .child("grab peak")
                .into_any_element(),
        );

        let mut placed_label_xs: Vec<f32> = Vec::with_capacity(peaks.len());
        if let Some(active) = active_index.and_then(|idx| peaks.get(idx)) {
            placed_label_xs.push(active[0] * width);
        }

        for (index, peak) in peaks.iter().enumerate() {
            let is_active = active_index == Some(index);
            let cx_rel = plot_left_rel + peak[0] * width;
            let cy_rel = plot_top_rel + (1.0 - peak[1]) * height;
            let hit_r = PEAK_HIT_RADIUS_PX;
            let peak_id = self.id.clone();
            elements.push(
                div()
                    .debug_selector(move || format!("{peak_id}-spectrum-peak-{index}"))
                    .absolute()
                    .left(px(cx_rel - hit_r))
                    .top(px(cy_rel - hit_r))
                    .w(px(hit_r * 2.0))
                    .h(px(hit_r * 2.0))
                    .into_any_element(),
            );
            let Some((rate, format_fn)) = self.spectrum_grab.label_formatter else {
                continue;
            };
            let px_x = peak[0] * width;
            let fits = is_active
                || placed_label_xs
                    .iter()
                    .all(|other_x| (other_x - px_x).abs() >= PEAK_LABEL_MIN_GAP_PX);
            if !fits {
                continue;
            }
            if !is_active {
                placed_label_xs.push(px_x);
            }
            let label = format_fn(peak[0], rate);
            let approx_w = (label.len() as f32 * 5.0 + 8.0).max(28.0);
            let label_left = (cx_rel - approx_w * 0.5).clamp(
                plot_left_rel + 2.0,
                (plot_left_rel + width - approx_w - 2.0).max(plot_left_rel + 2.0),
            );
            let label_top = (cy_rel - 20.0).max(plot_top_rel + 2.0);
            let label_id = self.id.clone();
            elements.push(
                div()
                    .debug_selector(move || format!("{label_id}-spectrum-peak-label-{index}"))
                    .absolute()
                    .left(px(label_left))
                    .top(px(label_top))
                    .px(px(3.0))
                    .py(px(1.0))
                    .rounded(px(2.0))
                    .bg(if is_active {
                        accent.opacity(0.92)
                    } else {
                        panel_bg.opacity(0.82)
                    })
                    .border_1()
                    .border_color(if is_active {
                        accent
                    } else {
                        accent.opacity(0.45)
                    })
                    .text_size(px(8.0))
                    .line_height(px(10.0))
                    .text_color(if is_active {
                        rgb(self.style.accent_text)
                    } else {
                        text_color
                    })
                    .whitespace_nowrap()
                    .child(label)
                    .into_any_element(),
            );
        }

        elements
    }
}

#[cfg(test)]
mod tests;
