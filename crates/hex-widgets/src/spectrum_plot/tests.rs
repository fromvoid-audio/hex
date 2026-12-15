use super::axes::{AxisLabelCache, AxisLabelKey, db_grid_values, resolved_axis_ranges};
use super::*;
use std::rc::Rc;

#[test]
fn malformed_or_excess_layers_are_refused_without_dropping_members() {
    let layer = SpectrumPlotLayer {
        trace: None,
        points: vec![[0.0, 0.0], [1.0, 1.0]],
        peak: Some(vec![[0.0, 0.5], [1.0, 1.0]]),
        color: 0x123456,
    };
    assert!(SpectrumPlotLayers::new(vec![layer.clone(); MAX_SPECTRUM_PLOT_LAYERS]).is_some());
    assert!(SpectrumPlotLayers::new(vec![layer.clone(); MAX_SPECTRUM_PLOT_LAYERS + 1]).is_none());
    let invalid_trace = SpectrumPlotLayer {
        trace: Some(vec![[0.0, 0.0], [1.0, f32::NAN]]),
        ..layer.clone()
    };
    assert!(SpectrumPlotLayers::new(vec![invalid_trace]).is_none());
    let invalid = SpectrumPlotLayer {
        points: vec![[1.0, 0.0], [0.0, 1.0]],
        ..layer
    };
    assert!(SpectrumPlotLayers::new(vec![invalid.clone()]).is_none());
    let invalid_peak = SpectrumPlotLayer {
        peak: Some(vec![[0.0, f32::NAN], [1.0, 1.0]]),
        points: vec![[0.0, 0.0], [1.0, 1.0]],
        ..invalid
    };
    assert!(SpectrumPlotLayers::new(vec![invalid_peak]).is_none());
}

#[test]
fn format_hz_and_note_maps_concert_pitch_and_rejects_invalid_frequencies() {
    assert_eq!(
        format_hz_and_note(440.0),
        Some(("440 hz".into(), "a4 +0c".into()))
    );
    assert_eq!(
        format_hz_and_note(261.62558),
        Some(("262 hz".into(), "c4 +0c".into()))
    );
    assert_eq!(
        format_hz_and_note(1_000.0),
        Some(("1.00 khz".into(), "b5 +21c".into()))
    );
    assert_eq!(
        format_hz_and_note(55.0),
        Some(("55.0 hz".into(), "a1 +0c".into()))
    );
    assert_eq!(format_hz_and_note(0.0), None);
    assert_eq!(format_hz_and_note(-100.0), None);
    assert_eq!(format_hz_and_note(f32::NAN), None);
    assert_eq!(format_hz_and_note(f32::INFINITY), None);
}

#[test]
fn spectrum_plot_bounds_switches_cleanly_between_compact_and_calibrated_axes() {
    let compact = Bounds::new(point(px(0.0), px(0.0)), size(px(400.0), px(18.0)));
    assert_eq!(
        spectrum_plot_bounds(compact, true),
        Bounds::new(point(px(4.0), px(4.0)), size(px(392.0), px(10.0)))
    );
    // Just below MIN_AXES_HEIGHT (48 px) stays compact; at 48 px switches to calibrated axes.
    let below_threshold = Bounds::new(point(px(0.0), px(0.0)), size(px(400.0), px(47.0)));
    assert_eq!(
        spectrum_plot_bounds(below_threshold, true),
        Bounds::new(point(px(4.0), px(4.0)), size(px(392.0), px(39.0)))
    );
    let at_threshold = Bounds::new(point(px(0.0), px(0.0)), size(px(400.0), px(48.0)));
    assert_eq!(
        spectrum_plot_bounds(at_threshold, true),
        Bounds::new(point(px(6.0), px(6.0)), size(px(360.0), px(24.0)))
    );
    let expanded = Bounds::new(point(px(10.0), px(20.0)), size(px(600.0), px(120.0)));
    assert_eq!(
        spectrum_plot_bounds(expanded, true),
        Bounds::new(point(px(16.0), px(26.0)), size(px(560.0), px(96.0)))
    );
    assert_eq!(
        spectrum_plot_bounds(expanded, false),
        Bounds::new(point(px(14.0), px(24.0)), size(px(592.0), px(112.0)))
    );
}

#[test]
fn db_grid_includes_zero_db_headroom_and_stays_bounded() {
    let with_headroom = db_grid_values(-72.0, 6.0, 120.0);
    assert!(with_headroom.iter().any(|db| db.abs() < 0.05));
    assert!(with_headroom.iter().all(|db| *db > -72.0 && *db < 6.0));
    let tight = db_grid_values(-96.0, 0.0, 40.0);
    assert!(!tight.is_empty() && tight.len() <= 8);
    assert!(db_grid_values(0.0, -12.0, 100.0).is_empty());
    assert!(db_grid_values(f32::NAN, 0.0, 100.0).is_empty());
    // Wide finite ranges saturate i32 casts without overflowing subtraction.
    let huge = db_grid_values(-1.0e11, 1.0e11, 120.0);
    assert!(huge.len() <= 33);
    assert!(huge.iter().all(|db| db.is_finite()));
}

#[test]
fn resolved_axis_ranges_always_produces_positive_finite_spans() {
    let inverted_high_hz = SpectrumPlotConfig {
        min_hz: 24_000.0,
        max_hz: 12_000.0,
        min_dbfs: 6.0,
        max_dbfs: f32::NAN,
        ..SpectrumPlotConfig::default()
    };
    let (min_hz, max_hz, min_dbfs, max_dbfs) = resolved_axis_ranges(&inverted_high_hz);
    assert_eq!((min_hz, max_hz), (20.0, 20_000.0));
    assert_eq!((min_dbfs, max_dbfs), (-96.0, 0.0));
    assert!((max_hz / min_hz).ln() > 0.0);
    assert!(max_dbfs - min_dbfs > 0.0);

    let equal_edge = SpectrumPlotConfig {
        min_hz: 20_000.0,
        max_hz: 20_000.0,
        min_dbfs: 0.0,
        max_dbfs: 0.0,
        ..SpectrumPlotConfig::default()
    };
    assert_eq!(
        resolved_axis_ranges(&equal_edge),
        (20.0, 20_000.0, -96.0, 0.0)
    );

    let extreme_db = SpectrumPlotConfig {
        min_hz: 40.0,
        max_hz: 16_000.0,
        min_dbfs: -f32::MAX,
        max_dbfs: f32::MAX,
        ..SpectrumPlotConfig::default()
    };
    assert_eq!(
        resolved_axis_ranges(&extreme_db),
        (40.0, 16_000.0, -96.0, 0.0)
    );
}

#[test]
fn axis_label_cache_reuses_identical_keys_invalidates_on_changes_and_stays_bounded() {
    let base_key = AxisLabelKey {
        min_hz_bits: 20.0_f32.to_bits(),
        max_hz_bits: 20_000.0_f32.to_bits(),
        min_dbfs_bits: (-96.0_f32).to_bits(),
        max_dbfs_bits: 0.0_f32.to_bits(),
        plot_w_bits: 640.0_f32.to_bits(),
        plot_h_bits: 180.0_f32.to_bits(),
        right_margin_bits: AXIS_RIGHT_INSET.to_bits(),
        scale_bits: 2.0_f32.to_bits(),
        muted_rgb: 0x888888,
        font: gpui::font("Ioskeley Mono"),
    };

    let mut cache: AxisLabelCache<usize> = AxisLabelCache::new(3);
    let mut builds = 0;

    // Repeated identical frames hit cache without rebuilding.
    let first = cache.get_or_insert_with(base_key.clone(), || {
        builds += 1;
        builds
    });
    let second = cache.get_or_insert_with(base_key.clone(), || {
        builds += 1;
        builds
    });
    assert_eq!(builds, 1);
    assert!(Rc::ptr_eq(&first, &second));

    // Changing range, plot dimensions, DPI scale, or theme color misses cache.
    let zoomed = AxisLabelKey {
        min_hz_bits: 40.0_f32.to_bits(),
        ..base_key.clone()
    };
    let resized = AxisLabelKey {
        plot_w_bits: 800.0_f32.to_bits(),
        ..base_key.clone()
    };
    let recolored = AxisLabelKey {
        muted_rgb: 0xaaaaaa,
        ..base_key.clone()
    };
    let _ = cache.get_or_insert_with(zoomed.clone(), || {
        builds += 1;
        builds
    });
    let _ = cache.get_or_insert_with(resized.clone(), || {
        builds += 1;
        builds
    });
    assert_eq!(builds, 3);
    assert_eq!(cache.len(), 3);

    // Touching base_key promotes it in LRU order so inserting `recolored`
    // evicts `zoomed` rather than `base_key`.
    let hit = cache.get_or_insert_with(base_key.clone(), || {
        builds += 1;
        builds
    });
    assert_eq!(builds, 3);
    assert!(Rc::ptr_eq(&first, &hit));

    let _ = cache.get_or_insert_with(recolored, || {
        builds += 1;
        builds
    });
    assert_eq!(builds, 4);
    assert_eq!(cache.len(), 3);

    // `base_key` is still cached; `zoomed` was evicted and must rebuild.
    let still_hit = cache.get_or_insert_with(base_key, || {
        builds += 1;
        builds
    });
    assert_eq!(builds, 4);
    assert!(Rc::ptr_eq(&first, &still_hit));

    let rebuilt = cache.get_or_insert_with(zoomed, || {
        builds += 1;
        builds
    });
    assert_eq!(builds, 5);
    assert_eq!(*rebuilt, 5);
    assert_eq!(cache.len(), 3);
}
