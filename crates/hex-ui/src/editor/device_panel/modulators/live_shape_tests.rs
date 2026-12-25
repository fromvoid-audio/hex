//! Every modulated shape a display showed, for the tests that play audio.
use super::*;
use std::cell::RefCell;

/// A display's own shape, and the modulated one drawn over it.
type Change = (DeviceId, Shape, Option<Shape>);

thread_local! {
    static CHANGES: RefCell<Vec<Change>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn record(device: DeviceId, own: &Shape, live: Option<&(Shape, u32)>) {
    let live = live.map(|(shape, _)| shape.clone());
    CHANGES.with_borrow_mut(|changes| changes.push((device, own.clone(), live)));
}

/// How many displays of `device` kept their own shape while the modulated one
/// took at least `forms` forms.
pub(in crate::editor::device_panel::modulators) fn moving(device: DeviceId, forms: usize) -> usize {
    let mut displays: Vec<(Shape, Vec<Shape>)> = Vec::new();
    CHANGES.with_borrow(|changes| {
        for (changed, own, live) in changes {
            let Some(live) = live.as_ref().filter(|_| *changed == device) else {
                continue;
            };
            assert_ne!(own, live, "an unmoved shape is not drawn twice");
            match displays.iter_mut().find(|(shape, _)| shape == own) {
                Some((_, seen)) if !seen.contains(live) => seen.push(live.clone()),
                Some(_) => {}
                None => displays.push((own.clone(), vec![live.clone()])),
            }
        }
    });
    displays
        .iter()
        .filter(|(_, seen)| seen.len() >= forms)
        .count()
}

/// Forget earlier tests on this thread.
pub(in crate::editor::device_panel::modulators) fn clear() {
    CHANGES.take();
}
