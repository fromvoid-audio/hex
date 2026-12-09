//! View-only catalog insertion target and leading hover-reveal `+` slot;
//! canonical chain edits remain with Service.
use super::*;
use std::time::{Duration, Instant};

pub(super) const LEADING_ADD_WIDTH: f32 = 24.0;
pub(super) const LEADING_ADD_TRIGGER_WIDTH: f32 = 8.0;
pub(super) const LEADING_ADD_HIGHLIGHT_WIDTH: f32 = 2.0;
pub(super) const LEADING_ADD_HIGHLIGHT_INSET_Y: f32 = hex_widgets::DEVICE_CORNER_RADIUS;
pub(super) const LEADING_ADD_HOVER_DELAY: Duration = Duration::from_millis(250);
pub(super) const LEADING_ADD_SLIDE_DURATION: Duration = Duration::from_millis(140);

/// View-only hover-reveal slide transition for the leading `+` section on a
/// populated device chain.
///
/// Hovering from closed lights up a leading-edge highlight line immediately and
/// waits `LEADING_ADD_HOVER_DELAY` before sliding the `+` section open so
/// accidental pointer passes do not shift the chain. Leaving cancels any
/// pending delay immediately, while re-hovering mid-close reverses smoothly
/// without pausing.
#[derive(Default)]
pub(in crate::editor) struct LeadingAddSlide {
    hovered: bool,
    from: f32,
    target: f32,
    started_at: Option<Instant>,
    delay_task: Option<gpui::Task<()>>,
}

impl LeadingAddSlide {
    fn active_duration(&self) -> Option<Duration> {
        let distance = (self.target - self.from).abs().clamp(0.0, 1.0);
        if distance <= f32::EPSILON || !distance.is_finite() {
            return None;
        }
        let nanos = (LEADING_ADD_SLIDE_DURATION.as_nanos() as f64 * f64::from(distance)).round();
        (nanos >= 1.0 && nanos.is_finite()).then(|| Duration::from_nanos(nanos as u64))
    }

    pub(super) fn is_hovered(&self) -> bool {
        self.hovered
    }

    pub(super) fn pending_delay(&self, now: Instant) -> Option<Duration> {
        let started_at = self.started_at?;
        (now < started_at && self.active_duration().is_some())
            .then(|| started_at.saturating_duration_since(now))
    }

    pub(super) fn progress(&self, now: Instant) -> f32 {
        let (Some(started_at), Some(duration)) = (self.started_at, self.active_duration()) else {
            return self.target.clamp(0.0, 1.0);
        };
        if now <= started_at {
            return self.from.clamp(0.0, 1.0);
        }
        let elapsed = now.saturating_duration_since(started_at);
        if elapsed >= duration {
            return self.target.clamp(0.0, 1.0);
        }
        let t = (elapsed.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0) as f32;
        // Cubic ease-out: responsive initial reveal with a gentle settle.
        let eased = 1.0 - (1.0 - t).powi(3);
        (self.from + (self.target - self.from) * eased).clamp(0.0, 1.0)
    }

    pub(super) fn is_animating(&self, now: Instant) -> bool {
        let (Some(started_at), Some(duration)) = (self.started_at, self.active_duration()) else {
            return false;
        };
        now >= started_at && now.saturating_duration_since(started_at) < duration
    }

    pub(super) fn sample(&mut self, now: Instant) -> (f32, bool) {
        let progress = self.progress(now);
        let animating = self.is_animating(now);
        if !animating && self.pending_delay(now).is_none() && self.started_at.is_some() {
            self.from = self.target.clamp(0.0, 1.0);
            self.started_at = None;
            self.delay_task = None;
        }
        (progress, animating)
    }

    pub(super) fn set_hovered(&mut self, hovered: bool, now: Instant) -> bool {
        if self.hovered == hovered {
            return false;
        }
        let current = self.progress(now);
        self.hovered = hovered;
        self.from = current;
        self.target = if hovered { 1.0 } else { 0.0 };
        self.delay_task = None;
        let delay = if hovered && current <= f32::EPSILON {
            LEADING_ADD_HOVER_DELAY
        } else {
            Duration::ZERO
        };
        self.started_at = ((self.target - self.from).abs() > f32::EPSILON)
            .then(|| now.checked_add(delay).unwrap_or(now));
        true
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LeadingAddLayout {
    revealed_width: f32,
    trailing_gap: f32,
    total_width: f32,
    hover_width: f32,
    opacity: f32,
    highlight_opacity: f32,
}

fn leading_add_layout(progress: f32, hovered: bool) -> LeadingAddLayout {
    let progress = progress.clamp(0.0, 1.0);
    let revealed_width = progress * LEADING_ADD_WIDTH;
    let trailing_gap = progress * DEVICE_CHAIN_PADDING;
    let opacity = (progress * 1.5).min(1.0);
    let highlight_opacity = if hovered {
        (1.0 - opacity).clamp(0.0, 1.0)
    } else {
        0.0
    };
    LeadingAddLayout {
        revealed_width,
        trailing_gap,
        total_width: DEVICE_CHAIN_PADDING + revealed_width + trailing_gap,
        hover_width: (DEVICE_CHAIN_PADDING + revealed_width).max(LEADING_ADD_TRIGGER_WIDTH),
        opacity,
        highlight_opacity,
    }
}

/// Canonical `before` anchor for `Target::First`.
///
/// Any pre-instrument MIDI processor occupies its own slot ahead of the audio
/// effect/instrument list and is not a valid `before` anchor for
/// `DeviceCommand::InsertDevice`, so track chains anchor before the first
/// non-MIDI-processor device.
fn first_chain_before_anchor(
    project: &hex_project::Project,
    owner: DevicePanelOwner,
) -> Option<DeviceId> {
    let midi_processor = match owner {
        DevicePanelOwner::Track(id) => project
            .track(id)
            .and_then(|track| track.midi_processor())
            .map(hex_project::Device::id),
        _ => None,
    };
    section_chain_ids(project, owner, hex_project::DeviceChainSection::Main)
        .into_iter()
        .find(|id| Some(*id) != midi_processor)
}

#[derive(Clone, Copy)]
pub(super) enum Target {
    First {
        generation: u64,
        owner: DevicePanelOwner,
    },
    OutFirst {
        generation: u64,
        owner: DevicePanelOwner,
    },
    After {
        generation: u64,
        owner: DevicePanelOwner,
        after: DeviceId,
    },
    Nested {
        generation: u64,
        owner: DevicePanelOwner,
        parent: DeviceId,
    },
}

impl Target {
    pub(super) fn nested(generation: u64, owner: DevicePanelOwner, parent: DeviceId) -> Self {
        Self::Nested {
            generation,
            owner,
            parent,
        }
    }

    pub(super) fn is_valid(&self, generation: u64, state: &ViewState) -> bool {
        let (target_generation, owner) = match *self {
            Self::First { generation, owner }
            | Self::OutFirst { generation, owner }
            | Self::After {
                generation, owner, ..
            }
            | Self::Nested {
                generation, owner, ..
            } => (generation, owner),
        };
        target_generation == generation && owner_exists(state, owner)
    }
}

/// Resolved catalog destination at activation time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Destination {
    Chain {
        section: hex_project::DeviceChainSection,
        before: Option<DeviceId>,
    },
    Nested {
        parent: DeviceId,
    },
}

/// True when the searchable picker was opened targeting the far-right `out` section.
pub(super) fn is_out_section(view: &EditorView, owner: DevicePanelOwner) -> bool {
    matches!(
        destination(view, owner),
        Some(Destination::Chain {
            section: hex_project::DeviceChainSection::Out,
            ..
        })
    )
}

/// Active nested parent when the searchable picker was opened from a nested slot.
pub(super) fn nested_parent(view: &EditorView, owner: DevicePanelOwner) -> Option<DeviceId> {
    let Target::Nested {
        generation,
        owner: target_owner,
        parent,
    } = view.device_panel.add_menu_target?
    else {
        return None;
    };
    if view.device_panel.owner != Some(owner)
        || target_owner != owner
        || generation != view.project_generation
    {
        return None;
    }
    let state = view.state.as_ref()?;
    nested::can_accept_nested_child(&state.project, parent).then_some(parent)
}

/// Resolve a chain-sibling `before` anchor for tests and callers expecting chain insertion.
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn before(view: &EditorView, owner: DevicePanelOwner) -> Option<Option<DeviceId>> {
    match destination(view, owner)? {
        Destination::Chain { before, .. } => Some(before),
        Destination::Nested { .. } => None,
    }
}

/// Resolve at activation time, so reordering preserves "after this device" and
/// deleting the source or changing owner never silently appends.
pub(super) fn destination(view: &EditorView, owner: DevicePanelOwner) -> Option<Destination> {
    if view.device_panel.owner != Some(owner) {
        return None;
    }
    let state = view.state.as_ref()?;
    let Some(target) = view.device_panel.add_menu_target else {
        return Some(Destination::Chain {
            section: hex_project::DeviceChainSection::Main,
            before: None,
        });
    };
    match target {
        Target::First {
            generation,
            owner: target_owner,
        } => {
            if target_owner != owner || generation != view.project_generation {
                return None;
            }
            let main_first = first_chain_before_anchor(&state.project, owner);
            Some(Destination::Chain {
                section: hex_project::DeviceChainSection::Main,
                before: main_first,
            })
        }
        Target::OutFirst {
            generation,
            owner: target_owner,
        } => {
            if target_owner != owner || generation != view.project_generation {
                return None;
            }
            let out_first =
                section_chain_ids(&state.project, owner, hex_project::DeviceChainSection::Out)
                    .into_iter()
                    .next();
            Some(Destination::Chain {
                section: hex_project::DeviceChainSection::Out,
                before: out_first,
            })
        }
        Target::After {
            generation,
            owner: target_owner,
            after,
        } => {
            if target_owner != owner || generation != view.project_generation {
                return None;
            }
            let section = project_owner(owner)
                .and_then(|project_owner| state.project.device_section(project_owner, after))
                .unwrap_or(hex_project::DeviceChainSection::Main);
            let order = section_chain_ids(&state.project, owner, section);
            if let Some(index) = order.iter().position(|id| *id == after) {
                return Some(Destination::Chain {
                    section,
                    before: order.get(index + 1).copied(),
                });
            }
            // Source post-instrument effects live in the retained source's child
            // unit rather than the track-local chain; insert into the same parent.
            let parent = state.project.device(after)?.parent()?;
            nested::can_accept_nested_child(&state.project, parent)
                .then_some(Destination::Nested { parent })
        }
        Target::Nested {
            generation,
            owner: target_owner,
            parent,
        } => {
            if target_owner != owner || generation != view.project_generation {
                return None;
            }
            nested::can_accept_nested_child(&state.project, parent)
                .then_some(Destination::Nested { parent })
        }
    }
}

pub(super) fn button(
    view: &EditorView,
    device: DeviceId,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let owner = view.device_panel.owner;
    let generation = view.project_generation;
    let selector = format!("device-{}-add-after", device.value());
    hex_widgets::action(theme::text("+"), theme::action_style(&*cx))
        .id(ElementId::Name(selector.clone().into()))
        .debug_selector(move || selector.clone())
        .size(px(10.0))
        .flex_shrink_0()
        .rounded_full()
        .text_size(px(10.0))
        .line_height(px(10.0))
        .tooltip(|_, cx| {
            cx.new(|_| super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: theme::text("insert device here"),
            })
            .into()
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |view, _, window, cx| {
            cx.stop_propagation();
            let Some(owner) = owner.filter(|owner| {
                generation == view.project_generation
                    && view.device_panel.owner == Some(*owner)
                    && view.state.as_ref().is_some_and(|state| {
                        chain_ids(&state.project, *owner).contains(&device)
                            || state
                                .project
                                .device(device)
                                .and_then(hex_project::Device::parent)
                                .is_some_and(|parent| {
                                    nested::can_accept_nested_child(&state.project, parent)
                                })
                    })
            }) else {
                return;
            };
            view.device_panel.add_menu_target = Some(Target::After {
                generation,
                owner,
                after: device,
            });
            device_picker::open(view, window, cx);
        }))
}

/// Leading `+` slot at the start of a device chain rail.
///
/// Owns the left `DEVICE_CHAIN_PADDING` gutter. On an empty chain, the `24px`
/// `+` section stays permanently visible. On a populated chain, hovering the
/// left edge of the rail lights up a slim highlight line immediately and, after
/// `LEADING_ADD_HOVER_DELAY`, smoothly slides the `+` section open so a new
/// device can be inserted before the first device in the chain.
pub(super) fn leading_chain_section(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    is_empty: bool,
) -> Stateful<Div> {
    leading_section_for(
        view,
        window,
        cx,
        is_empty,
        hex_project::DeviceChainSection::Main,
    )
}

/// Leading `+` slot at the start of the `out` effects rail, matching the main chain.
pub(super) fn leading_out_section(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    is_empty: bool,
) -> Stateful<Div> {
    leading_section_for(
        view,
        window,
        cx,
        is_empty,
        hex_project::DeviceChainSection::Out,
    )
}

fn leading_slide_mut(
    view: &mut EditorView,
    section: hex_project::DeviceChainSection,
) -> &mut LeadingAddSlide {
    match section {
        hex_project::DeviceChainSection::Main => &mut view.device_panel.leading_add,
        hex_project::DeviceChainSection::Out => &mut view.device_panel.out_section.leading_add,
    }
}

fn schedule_leading_open_wakeup(
    view: &mut EditorView,
    section: hex_project::DeviceChainSection,
    delay: Duration,
    cx: &mut Context<EditorView>,
) {
    let delay_task = cx.spawn(async move |view, cx| {
        cx.background_executor().timer(delay).await;
        let _ = view.update(cx, |view, cx| {
            let slide = leading_slide_mut(view, section);
            slide.delay_task = None;
            if slide.is_hovered() {
                view.surfaces.device_panel.update(cx, |_, cx| cx.notify());
            }
        });
    });
    leading_slide_mut(view, section).delay_task = Some(delay_task);
}

fn leading_section_for(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    is_empty: bool,
    section: hex_project::DeviceChainSection,
) -> Stateful<Div> {
    let (zone_id, trigger_id, highlight_id, slide_id) = match section {
        hex_project::DeviceChainSection::Main => (
            "device-chain-leading-add-zone",
            "device-chain-leading-add-trigger",
            "device-chain-leading-add-highlight",
            "device-chain-leading-add-slide",
        ),
        hex_project::DeviceChainSection::Out => (
            "device-out-leading-add-zone",
            "device-out-leading-add-trigger",
            "device-out-leading-add-highlight",
            "device-out-leading-add-slide",
        ),
    };
    if is_empty {
        leading_slide_mut(view, section).reset();
        return div()
            .id(zone_id)
            .debug_selector(move || zone_id.into())
            .h(px(DEVICE_FRAME_HEIGHT))
            .flex()
            .flex_shrink_0()
            .pl(px(DEVICE_CHAIN_PADDING))
            .pr(px(DEVICE_CHAIN_PADDING))
            .child(empty_section_for(view, cx, section));
    }

    let now = cx.background_executor().now();
    let drag_active =
        view.device_panel.active_native_drag.is_some() || view.browser.active_audio_drag.is_some();
    let (progress, animating, hovered, reschedule_delay) = {
        let slide = leading_slide_mut(view, section);
        if drag_active {
            slide.set_hovered(false, now);
        }
        let (progress, animating) = slide.sample(now);
        let hovered = slide.is_hovered();
        let reschedule_delay = (!animating && slide.delay_task.is_none())
            .then(|| slide.pending_delay(now))
            .flatten();
        (progress, animating, hovered, reschedule_delay)
    };
    if animating {
        if let Some(window) = window {
            window.request_animation_frame();
        }
    } else if let Some(remaining) = reschedule_delay {
        schedule_leading_open_wakeup(view, section, remaining, cx);
    }

    let layout = leading_add_layout(progress, hovered);

    let trigger = div()
        .id(trigger_id)
        .debug_selector(move || trigger_id.into())
        .absolute()
        .left_0()
        .top(px(-DEVICE_CHAIN_PADDING))
        .w(px(layout.hover_width))
        .h(px(DEVICE_FRAME_HEIGHT + DEVICE_CHAIN_PADDING * 2.0))
        .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
            let effective = *hovered
                && !view.device_panel.add_menu_open
                && view.device_panel.active_native_drag.is_none()
                && view.browser.active_audio_drag.is_none();
            let now = cx.background_executor().now();
            if leading_slide_mut(view, section).set_hovered(effective, now) {
                if let Some(delay) = leading_slide_mut(view, section).pending_delay(now) {
                    schedule_leading_open_wakeup(view, section, delay, cx);
                }
                view.surfaces.device_panel.update(cx, |_, cx| cx.notify());
            }
        }));

    let mut zone = div()
        .id(zone_id)
        .debug_selector(move || zone_id.into())
        .relative()
        .h(px(DEVICE_FRAME_HEIGHT))
        .w(px(layout.total_width))
        .flex()
        .flex_shrink_0()
        .pl(px(DEVICE_CHAIN_PADDING))
        .pr(px(layout.trailing_gap));

    if layout.highlight_opacity > 0.0 {
        let active_theme = theme::ActiveTheme::get(cx);
        let highlight_left = (DEVICE_CHAIN_PADDING - LEADING_ADD_HIGHLIGHT_WIDTH) * 0.5;
        let highlight = div()
            .debug_selector(move || highlight_id.into())
            .absolute()
            .left(px(highlight_left))
            .top(px(LEADING_ADD_HIGHLIGHT_INSET_Y))
            .w(px(LEADING_ADD_HIGHLIGHT_WIDTH))
            .h(px(DEVICE_FRAME_HEIGHT - LEADING_ADD_HIGHLIGHT_INSET_Y * 2.0))
            .rounded_full()
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Secondary,
            )))
            .opacity(layout.highlight_opacity);
        zone = zone.child(highlight);
    }

    zone = zone.child(trigger);

    if layout.revealed_width > 0.0 {
        let slide = div()
            .id(slide_id)
            .debug_selector(move || slide_id.into())
            .w(px(layout.revealed_width))
            .h(px(DEVICE_FRAME_HEIGHT))
            .flex()
            .flex_shrink_0()
            .justify_end()
            .overflow_hidden()
            .opacity(layout.opacity)
            .child(empty_section_for(view, cx, section));
        zone = zone.child(slide);
    }

    zone
}

/// Compact leading-chain section with a `+` button matching the post-meter insertion control.
fn empty_section_for(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    section: hex_project::DeviceChainSection,
) -> Stateful<Div> {
    let (section_id, button_id, tooltip_text) = match section {
        hex_project::DeviceChainSection::Main => (
            "device-chain-empty-section",
            "device-chain-empty-add",
            "insert device here",
        ),
        hex_project::DeviceChainSection::Out => (
            "device-out-empty-section",
            "device-out-empty-add",
            "insert out effect here",
        ),
    };
    let active_theme = theme::ActiveTheme::get(cx);
    let owner = view.device_panel.owner;
    let generation = view.project_generation;
    let button = hex_widgets::action(theme::text("+"), theme::action_style(active_theme))
        .id(button_id)
        .debug_selector(move || button_id.into())
        .size(px(14.0))
        .flex_shrink_0()
        .rounded_full()
        .text_size(px(10.0))
        .line_height(px(12.0));
    div()
        .id(section_id)
        .debug_selector(move || section_id.into())
        .w(px(LEADING_ADD_WIDTH))
        .h(px(DEVICE_FRAME_HEIGHT))
        .flex()
        .flex_shrink_0()
        .flex_col()
        .items_center()
        .justify_center()
        .rounded(px(hex_widgets::DEVICE_CORNER_RADIUS))
        .border_1()
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Border,
        )))
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Background,
        )))
        .hover(move |style| {
            style.bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Raised,
            )))
        })
        .cursor_pointer()
        .tooltip(move |_, cx| {
            cx.new(|_| super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: theme::text(tooltip_text),
            })
            .into()
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |view, _, window, cx| {
            cx.stop_propagation();
            let Some(owner) = owner.filter(|owner| {
                generation == view.project_generation && view.device_panel.owner == Some(*owner)
            }) else {
                return;
            };
            view.device_panel.add_menu_target = Some(match section {
                hex_project::DeviceChainSection::Main => Target::First { generation, owner },
                hex_project::DeviceChainSection::Out => Target::OutFirst { generation, owner },
            });
            device_picker::open(view, window, cx);
        }))
        .child(button)
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;

    #[test]
    fn leading_add_slide_waits_for_hover_delay_cancels_early_and_reverses_mid_flight() {
        let t0 = Instant::now();
        let mut slide = LeadingAddSlide::default();
        assert_eq!(slide.sample(t0), (0.0, false));
        assert!(!slide.is_hovered());
        assert_eq!(slide.pending_delay(t0), None);
        assert!(!slide.set_hovered(false, t0));

        // Hovering from closed arms the hover-intent delay without sliding yet.
        assert!(slide.set_hovered(true, t0));
        assert!(!slide.set_hovered(true, t0));
        assert!(slide.is_hovered());
        assert_eq!(slide.pending_delay(t0), Some(LEADING_ADD_HOVER_DELAY));
        assert_eq!(slide.sample(t0), (0.0, false));

        let mid_delay = t0 + LEADING_ADD_HOVER_DELAY / 2;
        assert_eq!(
            slide.pending_delay(mid_delay),
            Some(LEADING_ADD_HOVER_DELAY - LEADING_ADD_HOVER_DELAY / 2)
        );
        assert_eq!(slide.sample(mid_delay), (0.0, false));

        // Leaving before the delay expires cancels cleanly and never opens.
        assert!(slide.set_hovered(false, mid_delay));
        assert!(!slide.is_hovered());
        assert_eq!(slide.pending_delay(mid_delay), None);
        assert_eq!(slide.sample(mid_delay), (0.0, false));
        assert_eq!(
            slide.sample(t0 + LEADING_ADD_HOVER_DELAY + LEADING_ADD_SLIDE_DURATION),
            (0.0, false)
        );

        // Hovering again from closed waits the full delay, then slides smoothly open.
        let t1 = t0 + Duration::from_secs(1);
        assert!(slide.set_hovered(true, t1));
        assert_eq!(slide.sample(t1), (0.0, false));
        let open_start = t1 + LEADING_ADD_HOVER_DELAY;
        assert_eq!(slide.pending_delay(open_start), None);
        assert_eq!(slide.sample(open_start), (0.0, true));

        let mid = open_start + LEADING_ADD_SLIDE_DURATION / 2;
        let (mid_progress, mid_animating) = slide.sample(mid);
        assert!(mid_animating);
        assert!(
            mid_progress > 0.5 && mid_progress < 1.0,
            "cubic ease-out should be past halfway at midpoint, got {mid_progress}"
        );

        let end = open_start + LEADING_ADD_SLIDE_DURATION;
        assert_eq!(slide.sample(end), (1.0, false));
        assert_eq!(slide.sample(end + Duration::from_secs(1)), (1.0, false));

        // Reverse from fully open back to closed immediately (no close delay).
        assert!(slide.set_hovered(false, end));
        assert_eq!(slide.pending_delay(end), None);
        let close_quarter = end + LEADING_ADD_SLIDE_DURATION / 4;
        let (closing, closing_animating) = slide.sample(close_quarter);
        assert!(closing_animating);
        assert!(closing > 0.0 && closing < 1.0);

        // Re-hover mid-close: must reverse smoothly from `closing` without delay or jumping.
        assert!(slide.set_hovered(true, close_quarter));
        assert_eq!(slide.pending_delay(close_quarter), None);
        let (reversed_start, reversed_animating) = slide.sample(close_quarter);
        assert!(reversed_animating);
        assert!((reversed_start - closing).abs() < 1e-5);

        // Proportional remaining duration finishes before a full slide duration.
        let remaining_duration = Duration::from_nanos(
            (LEADING_ADD_SLIDE_DURATION.as_nanos() as f64 * f64::from(1.0 - closing)).round()
                as u64,
        );
        let (settled, still_animating) = slide.sample(close_quarter + remaining_duration);
        assert_eq!(settled, 1.0);
        assert!(!still_animating);

        slide.reset();
        assert!(!slide.is_hovered());
        assert_eq!(slide.sample(end + Duration::from_secs(2)), (0.0, false));
    }

    #[test]
    fn leading_add_layout_preserves_closed_gutter_highlight_crossfade_and_hover_hysteresis() {
        let closed_idle = leading_add_layout(0.0, false);
        assert_eq!(closed_idle.revealed_width, 0.0);
        assert_eq!(closed_idle.trailing_gap, 0.0);
        assert_eq!(closed_idle.total_width, DEVICE_CHAIN_PADDING);
        assert_eq!(closed_idle.hover_width, LEADING_ADD_TRIGGER_WIDTH);
        assert_eq!(closed_idle.opacity, 0.0);
        assert_eq!(closed_idle.highlight_opacity, 0.0);

        // Waiting in the hover delay lights up the highlight line without shifting layout.
        let closed_hovered = leading_add_layout(0.0, true);
        assert_eq!(closed_hovered.revealed_width, 0.0);
        assert_eq!(closed_hovered.trailing_gap, 0.0);
        assert_eq!(closed_hovered.total_width, DEVICE_CHAIN_PADDING);
        assert_eq!(closed_hovered.hover_width, LEADING_ADD_TRIGGER_WIDTH);
        assert_eq!(closed_hovered.opacity, 0.0);
        assert_eq!(closed_hovered.highlight_opacity, 1.0);

        let mut previous = closed_hovered;
        for step in 1..=20 {
            let progress = step as f32 / 20.0;
            let current = leading_add_layout(progress, true);
            assert!(current.revealed_width > previous.revealed_width);
            assert!(current.total_width > previous.total_width);
            assert!(current.hover_width >= previous.hover_width);
            assert!(current.hover_width >= LEADING_ADD_TRIGGER_WIDTH);
            assert!(current.hover_width >= DEVICE_CHAIN_PADDING + current.revealed_width);
            assert!(current.opacity >= previous.opacity && current.opacity <= 1.0);
            assert!(
                current.highlight_opacity <= previous.highlight_opacity
                    && current.highlight_opacity >= 0.0
            );
            // Closing unhovered must never flash the highlight line back on.
            assert_eq!(leading_add_layout(progress, false).highlight_opacity, 0.0);
            previous = current;
        }

        let open = leading_add_layout(1.0, true);
        assert_eq!(open.revealed_width, LEADING_ADD_WIDTH);
        assert_eq!(open.trailing_gap, DEVICE_CHAIN_PADDING);
        assert_eq!(
            open.total_width,
            DEVICE_CHAIN_PADDING + LEADING_ADD_WIDTH + DEVICE_CHAIN_PADDING
        );
        assert_eq!(open.hover_width, DEVICE_CHAIN_PADDING + LEADING_ADD_WIDTH);
        assert_eq!(open.opacity, 1.0);
        assert_eq!(open.highlight_opacity, 0.0);
    }

    #[test]
    fn first_chain_before_anchor_inserts_before_first_and_skips_midi_processor() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 16).unwrap();
        let hex_project::Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "chain".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let hex_project::Created::ReturnTrack(return_id) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "ret".into(),
            }))
            .unwrap()
        else {
            panic!("return track");
        };
        let utility = || {
            hex_engine::default_native_device_state(
                hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
            )
            .unwrap()
        };

        // Empty owners resolve to `None` (insert first device).
        for owner in [
            DevicePanelOwner::Track(track),
            DevicePanelOwner::Main,
            DevicePanelOwner::Return(return_id),
        ] {
            assert_eq!(first_chain_before_anchor(editor.project(), owner), None);
        }

        // Track with one effect: anchor points before that effect and inserts ahead of it.
        let hex_project::Created::Device(first_effect) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility(),
            }))
            .unwrap()
        else {
            panic!("first effect");
        };
        let anchor = first_chain_before_anchor(editor.project(), DevicePanelOwner::Track(track));
        assert_eq!(anchor, Some(first_effect));
        let hex_project::Created::Device(prepended_effect) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: anchor,
                state: utility(),
            }))
            .unwrap()
        else {
            panic!("prepended effect");
        };
        assert_eq!(
            chain_ids(editor.project(), DevicePanelOwner::Track(track)),
            vec![prepended_effect, first_effect]
        );

        // Track with a leading MIDI processor: anchor skips MIDI processor so effect insertion succeeds.
        let midi_type =
            hex_engine::native_device_catalog_for_class(NativeDeviceClass::MidiProcessor)
                .unwrap()
                .remove(0)
                .type_id;
        let hex_project::Created::Device(midi_id) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMidiProcessor {
                    track,
                    state: hex_engine::default_native_device_state_for_class(
                        NativeDeviceClass::MidiProcessor,
                        midi_type,
                    )
                    .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("midi processor");
        };
        let anchor_after_midi =
            first_chain_before_anchor(editor.project(), DevicePanelOwner::Track(track));
        assert_eq!(anchor_after_midi, Some(prepended_effect));
        let hex_project::Created::Device(before_fx) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: anchor_after_midi,
                state: utility(),
            }))
            .unwrap()
        else {
            panic!("effect after midi");
        };
        assert_eq!(
            chain_ids(editor.project(), DevicePanelOwner::Track(track)),
            vec![midi_id, before_fx, prepended_effect, first_effect]
        );

        // Main and Return buses resolve before their first effect.
        let hex_project::Created::Device(main_first) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: utility(),
                },
            ))
            .unwrap()
        else {
            panic!("main effect");
        };
        assert_eq!(
            first_chain_before_anchor(editor.project(), DevicePanelOwner::Main),
            Some(main_first)
        );
        let hex_project::Created::Device(return_first) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: return_id,
                    before: None,
                    state: utility(),
                },
            ))
            .unwrap()
        else {
            panic!("return effect");
        };
        assert_eq!(
            first_chain_before_anchor(editor.project(), DevicePanelOwner::Return(return_id)),
            Some(return_first)
        );
    }
}
