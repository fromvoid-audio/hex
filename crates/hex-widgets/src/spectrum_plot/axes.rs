//! Calibrated logarithmic Hz and dBFS grids, cached shaped tick labels, and layer helpers.
use super::SpectrumPlotConfig;
use crate::ControlStyle;
use gpui::{
    App, Bounds, Font, Hsla, Pixels, ShapedLine, SharedString, TextRun, Window, fill, point, px,
    rgb, size,
};
use std::{cell::RefCell, rc::Rc};

const MAX_AXIS_LABEL_CACHE_ENTRIES: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AxisLabelKey {
    pub(super) min_hz_bits: u32,
    pub(super) max_hz_bits: u32,
    pub(super) min_dbfs_bits: u32,
    pub(super) max_dbfs_bits: u32,
    pub(super) plot_w_bits: u32,
    pub(super) plot_h_bits: u32,
    pub(super) right_margin_bits: u32,
    pub(super) scale_bits: u32,
    pub(super) muted_rgb: u32,
    pub(super) font: Font,
}

struct CachedLabel {
    rel_x: f32,
    rel_y: f32,
    shaped: ShapedLine,
}

struct CachedAxisLabels {
    freq_labels: Vec<CachedLabel>,
    db_labels: Vec<CachedLabel>,
}

/// Bounded main-thread LRU cache for static shaped axis tick labels across
/// 30–60 fps animated spectrum repaints.
pub(super) struct AxisLabelCache<V> {
    capacity: usize,
    entries: Vec<(AxisLabelKey, Rc<V>)>,
}

impl<V> AxisLabelCache<V> {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: Vec::with_capacity(capacity.max(1)),
        }
    }

    pub(super) fn get_or_insert_with(
        &mut self,
        key: AxisLabelKey,
        build: impl FnOnce() -> V,
    ) -> Rc<V> {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            let entry = self.entries.remove(pos);
            let value = Rc::clone(&entry.1);
            self.entries.push(entry);
            return value;
        }
        let value = Rc::new(build());
        if self.entries.len() >= self.capacity {
            self.entries.remove(0);
        }
        self.entries.push((key, Rc::clone(&value)));
        value
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

thread_local! {
    static AXIS_LABEL_CACHE: RefCell<AxisLabelCache<CachedAxisLabels>> =
        RefCell::new(AxisLabelCache::new(MAX_AXIS_LABEL_CACHE_ENTRIES));
}

#[inline]
pub(super) fn snap_px(val: f32, scale: f32) -> f32 {
    if scale > 0.0 && val.is_finite() {
        (val * scale).round() / scale
    } else {
        val
    }
}

#[inline]
pub(super) fn hairline_px(scale: f32) -> Pixels {
    px(1.0 / scale.max(1.0))
}

fn can_reserve_layer(bounds: Bounds<Pixels>, mask: Bounds<Pixels>, scale: f32) -> bool {
    let clipped = bounds.intersect(&mask);
    let reserved = clipped.scale(scale);
    !clipped.is_empty()
        && !reserved.is_empty()
        && [
            reserved.left(),
            reserved.right(),
            reserved.top(),
            reserved.bottom(),
        ]
        .into_iter()
        .all(|edge| f64::from(edge).is_finite())
}

pub(super) fn with_layer(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    paint: impl FnOnce(&mut Window),
) {
    let mask = window.content_mask().bounds;
    let scale = window.scale_factor();
    if can_reserve_layer(bounds, mask, scale) {
        window.paint_layer(bounds, paint);
    } else {
        paint(window);
    }
}

struct FreqTick {
    hz: f32,
    label: &'static str,
    major: bool,
    priority: u8,
}

const FREQ_TICKS: &[FreqTick] = &[
    FreqTick {
        hz: 20.0,
        label: "20",
        major: false,
        priority: 2,
    },
    FreqTick {
        hz: 30.0,
        label: "30",
        major: false,
        priority: 1,
    },
    FreqTick {
        hz: 50.0,
        label: "50",
        major: false,
        priority: 1,
    },
    FreqTick {
        hz: 100.0,
        label: "100",
        major: true,
        priority: 0,
    },
    FreqTick {
        hz: 200.0,
        label: "200",
        major: false,
        priority: 1,
    },
    FreqTick {
        hz: 300.0,
        label: "300",
        major: false,
        priority: 2,
    },
    FreqTick {
        hz: 500.0,
        label: "500",
        major: false,
        priority: 1,
    },
    FreqTick {
        hz: 1_000.0,
        label: "1k",
        major: true,
        priority: 0,
    },
    FreqTick {
        hz: 2_000.0,
        label: "2k",
        major: false,
        priority: 1,
    },
    FreqTick {
        hz: 3_000.0,
        label: "3k",
        major: false,
        priority: 2,
    },
    FreqTick {
        hz: 5_000.0,
        label: "5k",
        major: false,
        priority: 1,
    },
    FreqTick {
        hz: 10_000.0,
        label: "10k",
        major: true,
        priority: 0,
    },
    FreqTick {
        hz: 20_000.0,
        label: "20k",
        major: false,
        priority: 1,
    },
];

fn choose_db_step(span_db: f32, plot_height: f32) -> f32 {
    for step in [6.0, 12.0, 18.0, 24.0] {
        let px_per_step = plot_height * (step / span_db);
        if px_per_step >= 18.0 {
            return step;
        }
    }
    24.0
}

pub(super) fn resolved_axis_ranges(config: &SpectrumPlotConfig) -> (f32, f32, f32, f32) {
    let (min_hz, max_hz) = if config.min_hz.is_finite()
        && config.max_hz.is_finite()
        && config.min_hz > 0.0
        && config.max_hz > config.min_hz
        && {
            let span = (config.max_hz / config.min_hz).ln();
            span.is_finite() && span > 0.0
        } {
        (config.min_hz, config.max_hz)
    } else {
        (20.0, 20_000.0)
    };
    let (min_dbfs, max_dbfs) = if config.min_dbfs.is_finite()
        && config.max_dbfs.is_finite()
        && config.max_dbfs > config.min_dbfs
        && (config.max_dbfs - config.min_dbfs).is_finite()
    {
        (config.min_dbfs, config.max_dbfs)
    } else {
        (-96.0, 0.0)
    };
    (min_hz, max_hz, min_dbfs, max_dbfs)
}

pub(super) fn db_grid_values(min_dbfs: f32, max_dbfs: f32, plot_height: f32) -> Vec<f32> {
    let span = max_dbfs - min_dbfs;
    if !span.is_finite() || span <= 0.0 || !plot_height.is_finite() || plot_height <= 0.0 {
        return Vec::new();
    }
    let step = choose_db_step(span, plot_height);
    let top_multiple = (max_dbfs / step).floor() as i32;
    let bot_multiple = (min_dbfs / step).ceil() as i32;
    let mut values = Vec::new();
    let count = top_multiple
        .saturating_sub(bot_multiple)
        .saturating_add(1)
        .clamp(0, 32);
    for idx in 0..count {
        let db = top_multiple.saturating_sub(idx) as f32 * step;
        if db.is_finite() && db >= min_dbfs + 0.01 && db <= max_dbfs - 0.01 {
            values.push(db);
        }
    }
    // Always include 0 dBFS reference line when headroom puts it inside the plot.
    if min_dbfs < -0.01 && max_dbfs > 0.01 && !values.iter().any(|db| db.abs() < 0.05) {
        values.push(0.0);
        values.sort_by(|a, b| b.total_cmp(a));
    }
    values
}

pub(super) fn paint_grid_and_axes(
    bounds: Bounds<Pixels>,
    plot: Bounds<Pixels>,
    config: &SpectrumPlotConfig,
    use_axes: bool,
    style: ControlStyle,
    window: &mut Window,
    cx: &mut App,
) {
    let scale = window.scale_factor();
    let line_px = hairline_px(scale);
    let plot_w = f32::from(plot.size.width);
    let plot_h = f32::from(plot.size.height);
    let (min_hz, max_hz, min_dbfs, max_dbfs) = resolved_axis_ranges(config);
    let log_span = (max_hz / min_hz).ln();
    let db_span = max_dbfs - min_dbfs;

    let rail_hsla: Hsla = rgb(style.rail).into();
    let border_hsla: Hsla = rgb(style.border).into();
    let muted_hsla: Hsla = rgb(style.muted).into();
    let minor_grid = rail_hsla.opacity(0.45);
    let major_grid = rail_hsla.opacity(0.95);
    let zero_db_grid = border_hsla.opacity(0.85);

    let db_lines = db_grid_values(min_dbfs, max_dbfs, plot_h);

    with_layer(bounds, window, |window| {
        // Horizontal calibrated dB gridlines.
        for &db in &db_lines {
            let norm_y = ((db - min_dbfs) / db_span).clamp(0.0, 1.0);
            let y = snap_px(f32::from(plot.top()) + plot_h * (1.0 - norm_y), scale);
            let color = if db.abs() < 0.05 && max_dbfs > 0.01 {
                zero_db_grid
            } else {
                minor_grid
            };
            window.paint_quad(fill(
                Bounds::new(point(plot.left(), px(y)), size(plot.size.width, line_px)),
                color,
            ));
        }
        // Subtle plot baseline & top boundary frame when axes are shown.
        if use_axes {
            let bottom_y = snap_px(f32::from(plot.bottom()), scale);
            window.paint_quad(fill(
                Bounds::new(
                    point(plot.left(), px(bottom_y)),
                    size(plot.size.width, line_px),
                ),
                major_grid,
            ));
            let right_x = snap_px(f32::from(plot.right()), scale);
            window.paint_quad(fill(
                Bounds::new(
                    point(px(right_x), plot.top()),
                    size(line_px, plot.size.height),
                ),
                minor_grid,
            ));
        }

        // Vertical logarithmic frequency gridlines.
        for tick in FREQ_TICKS {
            if tick.hz <= min_hz * 1.001 || tick.hz >= max_hz * 0.999 {
                continue;
            }
            let norm_x = ((tick.hz / min_hz).ln() / log_span).clamp(0.0, 1.0);
            let x = snap_px(f32::from(plot.left()) + plot_w * norm_x, scale);
            let color = if tick.major { major_grid } else { minor_grid };
            window.paint_quad(fill(
                Bounds::new(point(px(x), plot.top()), size(line_px, plot.size.height)),
                color,
            ));
        }

        if !use_axes {
            return;
        }

        // Paint crisp lowercase frequency & dB labels directly in the same layer,
        // reusing cached shaped runs across animated frames when axis geometry,
        // range, scale, font, and palette are unchanged.
        let font = window.text_style().font();
        let font_size = px(8.5);
        let line_height = px(10.0);
        let label_color = muted_hsla.opacity(0.85);
        let major_label_color = muted_hsla;
        let right_margin = f32::from(bounds.right() - plot.right());

        let key = AxisLabelKey {
            min_hz_bits: min_hz.to_bits(),
            max_hz_bits: max_hz.to_bits(),
            min_dbfs_bits: min_dbfs.to_bits(),
            max_dbfs_bits: max_dbfs.to_bits(),
            plot_w_bits: plot_w.to_bits(),
            plot_h_bits: plot_h.to_bits(),
            right_margin_bits: right_margin.to_bits(),
            scale_bits: scale.to_bits(),
            muted_rgb: style.muted,
            font: font.clone(),
        };

        let cached = AXIS_LABEL_CACHE.with(|cache| {
            cache.borrow_mut().get_or_insert_with(key, || {
                let max_priority = if plot_w >= 760.0 {
                    2
                } else if plot_w >= 380.0 {
                    1
                } else {
                    0
                };
                let mut freq_labels = Vec::with_capacity(FREQ_TICKS.len());
                let mut last_right = f32::NEG_INFINITY;
                for tick in FREQ_TICKS {
                    if tick.priority > max_priority
                        || tick.hz < min_hz * 0.99
                        || tick.hz > max_hz * 1.01
                    {
                        continue;
                    }
                    let norm_x = ((tick.hz / min_hz).ln() / log_span).clamp(0.0, 1.0);
                    let center_x = plot_w * norm_x;
                    let text: SharedString = tick.label.into();
                    let run = TextRun {
                        len: text.len(),
                        font: font.clone(),
                        color: if tick.major {
                            major_label_color
                        } else {
                            label_color
                        },
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped = window
                        .text_system()
                        .shape_line(text, font_size, &[run], None);
                    let w = f32::from(shaped.width);
                    let rel_left = (center_x - w * 0.5).clamp(0.0, (plot_w - w).max(0.0));
                    if rel_left < last_right + 6.0 {
                        continue;
                    }
                    last_right = rel_left + w;
                    freq_labels.push(CachedLabel {
                        rel_x: rel_left,
                        rel_y: 4.0,
                        shaped,
                    });
                }

                // Right-margin dBFS labels, skipping labels too close to top/bottom edges.
                let mut db_labels = Vec::with_capacity(db_lines.len());
                let mut last_label_y = f32::NEG_INFINITY;
                for &db in &db_lines {
                    let norm_y = ((db - min_dbfs) / db_span).clamp(0.0, 1.0);
                    let rel_y = plot_h * (1.0 - norm_y);
                    if rel_y < 4.0 || rel_y > plot_h - 4.0 {
                        continue;
                    }
                    if (rel_y - last_label_y).abs() < 12.0 {
                        continue;
                    }
                    last_label_y = rel_y;
                    let text: SharedString = if db.abs() < 0.05 {
                        "0".into()
                    } else {
                        format!("{db:.0}").into()
                    };
                    let run = TextRun {
                        len: text.len(),
                        font: font.clone(),
                        color: if db.abs() < 0.05 && max_dbfs > 0.01 {
                            major_label_color
                        } else {
                            label_color
                        },
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped = window
                        .text_system()
                        .shape_line(text, font_size, &[run], None);
                    let rel_x = (right_margin - 4.0 - f32::from(shaped.width)).max(3.0);
                    db_labels.push(CachedLabel {
                        rel_x,
                        rel_y: rel_y - 5.0,
                        shaped,
                    });
                }

                CachedAxisLabels {
                    freq_labels,
                    db_labels,
                }
            })
        });

        for label in &cached.freq_labels {
            let _ = label.shaped.paint(
                point(
                    plot.left() + px(label.rel_x),
                    plot.bottom() + px(label.rel_y),
                ),
                line_height,
                window,
                cx,
            );
        }
        for label in &cached.db_labels {
            let _ = label.shaped.paint(
                point(plot.right() + px(label.rel_x), plot.top() + px(label.rel_y)),
                line_height,
                window,
                cx,
            );
        }
    });
}
