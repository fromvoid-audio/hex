//! Four quarter notes on the project grid. Each slot contains the most recent
//! measured pair of fundamental and upper partial levels, never interpolated.
pub(super) const SLOTS: usize = 64;
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct History {
    pub(super) levels: [Option<[f32; 2]>; SLOTS],
    last: Option<u64>,
}
impl Default for History {
    fn default() -> Self {
        Self {
            levels: [None; SLOTS],
            last: None,
        }
    }
}
impl History {
    pub(super) fn record(&mut self, quarters: f64, levels: Option<[f32; 2]>) {
        let tick = (quarters * 16.).floor() as u64;
        if let Some(last) = self.last {
            let period = SLOTS as u64;
            // Keep the previous sweep when a loop lands just across the grid seam.
            let advance = tick.checked_sub(last).unwrap_or_else(|| {
                let wrapped = (tick % period + period - last % period) % period;
                if wrapped <= 4 { wrapped } else { period }
            });
            if advance >= SLOTS as u64 {
                self.levels.fill(None);
            } else {
                for offset in 1..advance {
                    self.levels[((last % period + offset) % period) as usize] = None;
                }
            }
        }
        self.levels[(tick % SLOTS as u64) as usize] = levels;
        self.last = Some(tick);
    }
    pub(super) fn cursor(&self) -> Option<usize> {
        self.last.map(|t| (t % SLOTS as u64) as usize)
    }
}
#[test]
fn beat_grid_keeps_previous_pass_until_overwritten_and_clears_after_seek() {
    let mut h = History::default();
    let hit = Some([-9., -21.]);
    h.record(1.25, hit);
    assert_eq!(h.levels[20], hit);
    assert_eq!(h.cursor(), Some(20));
    for i in 21..=64 {
        h.record(i as f64 / 16., hit);
    }
    assert_eq!(h.levels[0], hit);
    assert_eq!(h.levels[20], hit);
    h.record(4.125, None);
    assert_eq!(h.levels[1], None);
    assert_eq!(h.levels[2], None);
    h.record(0.5, hit);
    assert_eq!(h.levels[20], None);
    assert_eq!(h.levels[8], hit);
}

#[test]
fn continuous_four_beat_loop_retains_its_tail() {
    let mut h = History::default();
    let hit = Some([-8., -23.]);
    h.record(3.9375, hit);
    h.record(0., None);
    assert_eq!(h.levels[63], hit);
}

pub(super) fn analysis_frame(cursor: u64, delay: u64, region: Option<(u64, u64)>) -> Option<u64> {
    if let Some((start, end)) = region
        && (start..end).contains(&cursor)
    {
        let span = end - start;
        let offset = cursor - start;
        let back = delay % span;
        if back > offset {
            return Some(end - (back - offset));
        }
        return Some(cursor - back);
    }
    cursor.checked_sub(delay)
}

#[test]
fn window_center_wraps_inside_enabled_loop() {
    assert_eq!(analysis_frame(2050, 200, Some((2000, 6000))), Some(5850));
    assert_eq!(analysis_frame(50, 200, None), None);
    assert_eq!(analysis_frame(900, 200, Some((2000, 6000))), Some(700));
}
