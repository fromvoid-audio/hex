//! View-only catalog insertion target and unified hover-reveal `+` bar;
//! canonical chain edits remain with Service.
use super::*;
use std::time::{Duration, Instant};

pub(super) const ADD_BAR_WIDTH: f32 = 12.0;
pub(super) const ADD_TRIGGER_WIDTH: f32 = 8.0;
pub(super) const ADD_HIGHLIGHT_WIDTH: f32 = 2.0;
pub(super) const ADD_HIGHLIGHT_INSET_Y: f32 = hex_widgets::DEVICE_CORNER_RADIUS;
pub(super) const ADD_HOVER_DELAY: Duration = Duration::from_millis(130);
pub(super) const ADD_SLIDE_DURATION: Duration = Duration::from_millis(90);

/// Identifies a `+` insertion slot across the main and out rails.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum AddSlot {
    First,
    OutFirst,
    After(DeviceId),
    Nested(DeviceId),
}

impl AddSlot {
    fn is_leading(self) -> bool {
        matches!(self, Self::First | Self::OutFirst)
    }

    fn part_id(self, part: &str) -> gpui::SharedString {
        match self {
            Self::First => format!("device-chain-leading-add-{part}"),
            Self::OutFirst => format!("device-out-leading-add-{part}"),
            Self::After(device) => format!("device-{}-add-after-{part}", device.value()),
            Self::Nested(parent) => format!("device-{}-append-nested-{part}", parent.value()),
        }
        .into()
    }

    fn section_id(self) -> gpui::SharedString {
        match self {
            Self::First => "device-chain-empty-section".into(),
            Self::OutFirst => "device-out-empty-section".into(),
            Self::After(_) | Self::Nested(_) => self.part_id("section"),
        }
    }

    fn button_id(self) -> gpui::SharedString {
        match self {
            Self::First => "device-chain-empty-add".into(),
            Self::OutFirst => "device-out-empty-add".into(),
            Self::After(device) => format!("device-{}-add-after", device.value()).into(),
            Self::Nested(parent) => format!("device-{}-append-nested", parent.value()).into(),
        }
    }

    fn tooltip(self) -> &'static str {
        match self {
            Self::OutFirst => "insert out effect here",
            Self::Nested(_) => "append nested effect",
            Self::First | Self::After(_) => "insert device here",
        }
    }
}

/// View-only hover-reveal slide transition for one `+` insertion bar.
///
/// Hovering from closed lights up a slim highlight line immediately and waits
/// `ADD_HOVER_DELAY` before sliding the `+` bar open so accidental pointer
/// passes do not shift the chain. Leaving cancels any pending delay
/// immediately, while re-hovering mid-close reverses smoothly without pausing.
#[derive(Default)]
struct AddBarSlide {
    hovered: bool,
    from: f32,
    target: f32,
    started_at: Option<Instant>,
    delay_task: Option<gpui::Task<()>>,
}

impl AddBarSlide {
    fn active_duration(&self) -> Option<Duration> {
        let distance = (self.target - self.from).abs().clamp(0.0, 1.0);
        if distance <= f32::EPSILON || !distance.is_finite() {
            return None;
        }
        let nanos = (ADD_SLIDE_DURATION.as_nanos() as f64 * f64::from(distance)).round();
        (nanos >= 1.0 && nanos.is_finite()).then(|| Duration::from_nanos(nanos as u64))
    }

    fn is_hovered(&self) -> bool {
        self.hovered
    }

    fn pending_delay(&self, now: Instant) -> Option<Duration> {
        let started_at = self.started_at?;
        (now < started_at && self.active_duration().is_some())
            .then(|| started_at.saturating_duration_since(now))
    }

    fn progress(&self, now: Instant) -> f32 {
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

    fn is_animating(&self, now: Instant) -> bool {
        let (Some(started_at), Some(duration)) = (self.started_at, self.active_duration()) else {
            return false;
        };
        now >= started_at && now.saturating_duration_since(started_at) < duration
    }

    fn sample(&mut self, now: Instant) -> (f32, bool) {
        let progress = self.progress(now);
        let animating = self.is_animating(now);
        if !animating && self.pending_delay(now).is_none() && self.started_at.is_some() {
            self.from = self.target.clamp(0.0, 1.0);
            self.started_at = None;
            self.delay_task = None;
        }
        (progress, animating)
    }

    fn set_hovered(&mut self, hovered: bool, now: Instant) -> bool {
        if self.hovered == hovered {
            return false;
        }
        let current = self.progress(now);
        self.hovered = hovered;
        self.from = current;
        self.target = if hovered { 1.0 } else { 0.0 };
        self.delay_task = None;
        let delay = if hovered && current <= f32::EPSILON {
            ADD_HOVER_DELAY
        } else {
            Duration::ZERO
        };
        self.started_at = ((self.target - self.from).abs() > f32::EPSILON)
            .then(|| now.checked_add(delay).unwrap_or(now));
        true
    }

    fn is_settled_closed(&self, now: Instant) -> bool {
        !self.hovered
            && !self.is_animating(now)
            && self.pending_delay(now).is_none()
            && self.target <= f32::EPSILON
            && self.progress(now) <= f32::EPSILON
    }
}

/// Sparse map of active hover-reveal `+` bar transitions; settled closed slots
/// are pruned automatically so resting chains retain zero entries.
#[derive(Default)]
pub(in crate::editor) struct AddBarSlides {
    slides: HashMap<AddSlot, AddBarSlide>,
    hover_epoch: u64,
}

impl AddBarSlides {
    fn sample(&mut self, slot: AddSlot, now: Instant) -> (f32, bool, bool, Option<Duration>) {
        let Some(slide) = self.slides.get_mut(&slot) else {
            return (0.0, false, false, None);
        };
        let (progress, animating) = slide.sample(now);
        let hovered = slide.is_hovered();
        let reschedule_delay = (!animating && slide.delay_task.is_none())
            .then(|| slide.pending_delay(now))
            .flatten();
        if slide.is_settled_closed(now) {
            self.slides.remove(&slot);
        }
        (progress, animating, hovered, reschedule_delay)
    }

    fn set_hovered(&mut self, slot: AddSlot, hovered: bool, now: Instant) -> bool {
        let mut changed = false;
        if hovered {
            for (&other, slide) in &mut self.slides {
                if other != slot && slide.is_hovered() {
                    changed |= slide.set_hovered(false, now);
                }
            }
            changed |= self.slides.entry(slot).or_default().set_hovered(true, now);
        } else if let Some(slide) = self.slides.get_mut(&slot) {
            changed |= slide.set_hovered(false, now);
            if slide.is_settled_closed(now) {
                self.slides.remove(&slot);
            }
        }
        changed
    }

    fn set_all_unhovered(&mut self, now: Instant) {
        self.slides.retain(|_, slide| {
            slide.set_hovered(false, now);
            !slide.is_settled_closed(now)
        });
    }

    fn pending_delay(&self, slot: AddSlot, now: Instant) -> Option<Duration> {
        self.slides
            .get(&slot)
            .and_then(|slide| slide.pending_delay(now))
    }

    fn is_hovered(&self, slot: AddSlot) -> bool {
        self.slides.get(&slot).is_some_and(AddBarSlide::is_hovered)
    }

    fn set_delay_task(&mut self, slot: AddSlot, task: Option<gpui::Task<()>>) {
        if let Some(slide) = self.slides.get_mut(&slot) {
            slide.delay_task = task;
        }
    }

    fn reset_slot(&mut self, slot: AddSlot) {
        self.slides.remove(&slot);
    }

    pub(super) fn retain_devices(&mut self, alive: &HashSet<DeviceId>) {
        self.slides.retain(|slot, _| match slot {
            AddSlot::First | AddSlot::OutFirst => true,
            AddSlot::After(id) | AddSlot::Nested(id) => alive.contains(id),
        });
    }

    pub(super) fn reset(&mut self) {
        self.slides.clear();
        self.hover_epoch = self.hover_epoch.wrapping_add(1);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct AddBarLayout {
    revealed_width: f32,
    trailing_gap: f32,
    total_width: f32,
    trigger_left: f32,
    hover_width: f32,
    opacity: f32,
    highlight_opacity: f32,
}

fn add_bar_layout(progress: f32, hovered: bool, is_leading: bool) -> AddBarLayout {
    let progress = progress.clamp(0.0, 1.0);
    let revealed_width = progress * ADD_BAR_WIDTH;
    let trailing_gap = progress * DEVICE_CHAIN_PADDING;
    let opacity = (progress * 1.5).min(1.0);
    let highlight_opacity = if hovered {
        (1.0 - opacity).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let trigger_left = if is_leading {
        0.0
    } else {
        -(ADD_TRIGGER_WIDTH - DEVICE_CHAIN_PADDING) * 0.5
    };
    let trigger_right =
        (DEVICE_CHAIN_PADDING + revealed_width).max(trigger_left + ADD_TRIGGER_WIDTH);
    AddBarLayout {
        revealed_width,
        trailing_gap,
        total_width: DEVICE_CHAIN_PADDING + revealed_width + trailing_gap,
        trigger_left,
        hover_width: trigger_right - trigger_left,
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
    let track_midi_processors = match owner {
        DevicePanelOwner::Track(id) => project
            .track(id)
            .map(hex_project::Track::midi_processors)
            .unwrap_or(&[]),
        _ => &[],
    };
    section_chain_ids(project, owner, hex_project::DeviceChainSection::Main)
        .into_iter()
        .find(|id| {
            !track_midi_processors
                .iter()
                .any(|device| device.id() == *id)
        })
}

#[derive(Clone, Copy)]
pub(super) enum Target {
    DrumPad {
        target: drum_panel::Target,
        class: NativeDeviceClass,
    },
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
            Self::DrumPad { target, .. } => return target.valid(generation, state),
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
        // A pad insertion must never fall back to editing the outer track.
        Target::DrumPad { .. } => None,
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
            let section = state
                .project
                .device_section(project_owner(owner), after)
                .unwrap_or(hex_project::DeviceChainSection::Main);
            let order = section_chain_ids(&state.project, owner, section);
            if let Some(index) = order.iter().position(|id| *id == after) {
                return Some(Destination::Chain {
                    section,
                    before: order[index + 1..].iter().copied().find(|&id| {
                        !nested::hidden_by_collapsed_ancestor(
                            &view.device_panel.chain_expansion,
                            &state.project,
                            id,
                        )
                    }),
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

/// Leading `+` slot at the start of a device chain rail.
///
/// Owns the left `DEVICE_CHAIN_PADDING` gutter. On an empty chain, the compact
/// `12px` `+` bar stays permanently visible. On a populated chain, hovering the
/// left edge lights up a slim highlight line immediately and, after
/// `ADD_HOVER_DELAY`, smoothly slides the `+` bar open.
pub(super) fn leading_chain_section(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    is_empty: bool,
) -> Stateful<Div> {
    render_slot(view, window, cx, AddSlot::First, is_empty)
}

/// Leading `+` slot at the start of the `out` effects rail, matching the main chain.
pub(super) fn leading_out_section(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    is_empty: bool,
) -> Stateful<Div> {
    render_slot(view, window, cx, AddSlot::OutFirst, is_empty)
}

/// A visible card can close multiple nested chains. Reserve their bars in
/// the same geometry used for scrolling and unmounted card placeholders.
pub(super) struct RailGeometry {
    pub(super) cards: Vec<(DeviceId, f32)>,
    nested_ends: HashMap<DeviceId, Vec<DeviceId>>,
}

pub(super) fn rail_geometry<'a>(
    view: &EditorView,
    devices: impl Iterator<Item = (&'a hex_project::Device, f32)>,
) -> RailGeometry {
    let mut cards = Vec::with_capacity(devices.size_hint().0);
    let mut nested_ends = HashMap::new();
    let mut parents = Vec::new();
    let mut devices = devices.peekable();
    while let Some((device, mut width)) = devices.next() {
        let next_parent = devices.peek().and_then(|(next, _)| next.parent());
        // Visible devices are in depth-first order. Entering a child opens
        // a chain, and leaving its last descendant closes it inside out.
        if next_parent == Some(device.id()) {
            parents.push(device.id());
        } else {
            // An explicitly opened empty chain ends on its own parent card,
            // inside any other chains ending at that same card.
            if view.device_panel.chain_expansion.get(&device.id()) == Some(&true) {
                parents.push(device.id());
            }
            while let Some(&parent) = parents.last() {
                if next_parent == Some(parent) {
                    break;
                }
                parents.pop();
                if view
                    .state
                    .as_ref()
                    .is_some_and(|state| nested::can_accept_nested_child(&state.project, parent))
                {
                    nested_ends
                        .entry(device.id())
                        .or_insert_with(Vec::new)
                        .push(parent);
                    width += DEVICE_CHAIN_PADDING + ADD_BAR_WIDTH;
                }
            }
        }
        cards.push((device.id(), width));
    }
    RailGeometry { cards, nested_ends }
}

/// Post-meter `+` slot immediately to the right of `device`'s output meter.
///
/// Owns the trailing `DEVICE_CHAIN_PADDING` gutter. The final slot in a chain
/// (`is_last`) stays permanently visible so appending requires no hover delay;
/// intervening slots ahead of another device use the same hover-highlight,
/// delay, and slide reveal as the leading slot.
pub(super) fn after_device_section(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    is_last: bool,
    geometry: &RailGeometry,
) -> Stateful<Div> {
    let outer = render_slot(view, window, cx, AddSlot::After(device), is_last);
    let Some(parents) = geometry.nested_ends.get(&device) else {
        return outer;
    };
    let mut bars = div()
        .id(("device-append-bars", device.value()))
        .flex()
        .flex_shrink_0();
    for &parent in parents {
        bars = bars.child(add_bar(view, cx, AddSlot::Nested(parent)).ml(px(DEVICE_CHAIN_PADDING)));
    }
    bars.child(outer)
}

fn schedule_open_wakeup(
    view: &mut EditorView,
    slot: AddSlot,
    delay: Duration,
    cx: &mut Context<EditorView>,
) {
    let delay_task = cx.spawn(async move |view, cx| {
        cx.background_executor().timer(delay).await;
        let _ = view.update(cx, |view, cx| {
            view.device_panel.add_slides.set_delay_task(slot, None);
            if view.device_panel.add_slides.is_hovered(slot) {
                view.surfaces.device_panel.update(cx, |_, cx| cx.notify());
            }
        });
    });
    view.device_panel
        .add_slides
        .set_delay_task(slot, Some(delay_task));
}

fn render_slot(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    slot: AddSlot,
    always_open: bool,
) -> Stateful<Div> {
    let zone_id = slot.part_id("zone");
    if always_open {
        view.device_panel.add_slides.reset_slot(slot);
        let zone_selector = zone_id.clone();
        return div()
            .id(ElementId::Name(zone_id))
            .debug_selector(move || zone_selector.to_string())
            .h(px(DEVICE_FRAME_HEIGHT))
            .flex()
            .flex_shrink_0()
            .pl(px(DEVICE_CHAIN_PADDING))
            .pr(px(DEVICE_CHAIN_PADDING))
            .child(add_bar(view, cx, slot));
    }

    let now = cx.background_executor().now();
    let drag_active =
        view.device_panel.active_native_drag.is_some() || view.browser.active_audio_drag.is_some();
    if drag_active {
        view.device_panel.add_slides.set_all_unhovered(now);
    }
    let (progress, animating, hovered, reschedule_delay) =
        view.device_panel.add_slides.sample(slot, now);
    if animating {
        if let Some(window) = window {
            window.request_animation_frame();
        }
    } else if let Some(remaining) = reschedule_delay {
        schedule_open_wakeup(view, slot, remaining, cx);
    }

    let layout = add_bar_layout(progress, hovered, slot.is_leading());

    let hover_epoch = view.device_panel.add_slides.hover_epoch;
    let trigger_id = slot.part_id("trigger");
    let trigger_selector = trigger_id.clone();
    let trigger = div()
        .id((trigger_id, hover_epoch as usize))
        .debug_selector(move || trigger_selector.to_string())
        .absolute()
        .left(px(layout.trigger_left))
        .top(px(-DEVICE_CHAIN_PADDING))
        .w(px(layout.hover_width))
        .h(px(DEVICE_FRAME_HEIGHT + DEVICE_CHAIN_PADDING * 2.0))
        .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
            let effective = *hovered
                && !view.device_panel.add_menu_open
                && view.device_panel.active_native_drag.is_none()
                && view.browser.active_audio_drag.is_none();
            let now = cx.background_executor().now();
            if view
                .device_panel
                .add_slides
                .set_hovered(slot, effective, now)
            {
                if let Some(delay) = view.device_panel.add_slides.pending_delay(slot, now) {
                    schedule_open_wakeup(view, slot, delay, cx);
                }
                view.surfaces.device_panel.update(cx, |_, cx| cx.notify());
            }
        }));

    let zone_selector = zone_id.clone();
    let mut zone = div()
        .id(ElementId::Name(zone_id))
        .debug_selector(move || zone_selector.to_string())
        .relative()
        .h(px(DEVICE_FRAME_HEIGHT))
        .w(px(layout.total_width))
        .flex()
        .flex_shrink_0()
        .pl(px(DEVICE_CHAIN_PADDING))
        .pr(px(layout.trailing_gap));

    if layout.highlight_opacity > 0.0 {
        let active_theme = theme::ActiveTheme::get(cx);
        let highlight_left = (DEVICE_CHAIN_PADDING - ADD_HIGHLIGHT_WIDTH) * 0.5;
        let highlight_id = slot.part_id("highlight");
        let highlight = div()
            .debug_selector(move || highlight_id.to_string())
            .absolute()
            .left(px(highlight_left))
            .top(px(ADD_HIGHLIGHT_INSET_Y))
            .w(px(ADD_HIGHLIGHT_WIDTH))
            .h(px(DEVICE_FRAME_HEIGHT - ADD_HIGHLIGHT_INSET_Y * 2.0))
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
        let slide_id = slot.part_id("slide");
        let slide_selector = slide_id.clone();
        let slide = div()
            .id(ElementId::Name(slide_id))
            .debug_selector(move || slide_selector.to_string())
            .w(px(layout.revealed_width))
            .h(px(DEVICE_FRAME_HEIGHT))
            .flex()
            .flex_shrink_0()
            .justify_end()
            .overflow_hidden()
            .opacity(layout.opacity)
            .child(add_bar(view, cx, slot));
        zone = zone.child(slide);
    }

    zone
}

/// The instrument anchors the whole shared housing in the track chain.
/// Resolve it when opening the outer picker so later collapse changes cannot
/// turn a track insertion into a nested edit.
fn after_anchor(view: &EditorView, owner: DevicePanelOwner, device: DeviceId) -> Option<DeviceId> {
    let project = &view.state.as_ref()?.project;
    if let DevicePanelOwner::Track(track) = owner
        && let Some(source) = project
            .track(track)?
            .source_id()
            .and_then(|id| project.native_source(id))
        && let Some(last) = source.post_instrument_effects().iter().rfind(|effect| {
            !nested::hidden_by_collapsed_ancestor(
                &view.device_panel.chain_expansion,
                project,
                effect.id(),
            )
        })
        && last.id() == device
    {
        return Some(source.instrument().id());
    }
    if chain_ids(project, owner).contains(&device) {
        return Some(device);
    }
    let parent = project.device(device)?.parent()?;
    nested::can_accept_nested_child(project, parent).then_some(device)
}

/// Compact `12px` insertion bar with a centered `+` button, shared by leading
/// and post-meter slots across every chain rail.
fn add_bar(view: &EditorView, cx: &mut Context<EditorView>, slot: AddSlot) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let owner = view.device_panel.owner;
    let generation = view.project_generation;
    let button_id = slot.button_id();
    let button_selector = button_id.clone();
    let section_id = slot.section_id();
    let section_selector = section_id.clone();
    let tooltip_text = slot.tooltip();
    let border = match slot {
        AddSlot::Nested(parent) => {
            let depth = view
                .state
                .as_ref()
                .map_or(1, |state| nested::depth(&state.project, parent) + 1);
            nested::membership_marker_color(active_theme, depth)
        }
        _ => theme::color_in(active_theme, theme::PaletteRole::Border),
    };
    let button = hex_widgets::action(theme::text("+"), theme::action_style(active_theme))
        .id(ElementId::Name(button_id))
        .debug_selector(move || button_selector.to_string())
        .size(px(10.0))
        .flex_shrink_0()
        .rounded_full()
        .text_size(px(10.0))
        .line_height(px(10.0));
    div()
        .id(ElementId::Name(section_id))
        .debug_selector(move || section_selector.to_string())
        .w(px(ADD_BAR_WIDTH))
        .h(px(DEVICE_FRAME_HEIGHT))
        .flex()
        .flex_shrink_0()
        .flex_col()
        .items_center()
        .justify_center()
        .rounded(px(hex_widgets::DEVICE_CORNER_RADIUS))
        .border_1()
        .border_color(rgb(border))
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
            let target = match slot {
                AddSlot::First => Target::First { generation, owner },
                AddSlot::OutFirst => Target::OutFirst { generation, owner },
                AddSlot::Nested(parent) => {
                    if !view.state.as_ref().is_some_and(|state| {
                        nested::can_accept_nested_child(&state.project, parent)
                    }) {
                        return;
                    }
                    Target::nested(generation, owner, parent)
                }
                AddSlot::After(device) => {
                    let Some(after) = after_anchor(view, owner, device) else {
                        return;
                    };
                    Target::After {
                        generation,
                        owner,
                        after,
                    }
                }
            };
            view.device_panel.add_menu_target = Some(target);
            device_picker::open(view, window, cx);
        }))
        .child(button)
        .map(|bar| match slot {
            AddSlot::Nested(parent) => nested::drop_target(bar, parent, cx),
            _ => bar,
        })
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor) fn reveal_after(
    editor: &gpui::Entity<EditorView>,
    visual: &mut gpui::VisualTestContext,
    device: DeviceId,
) -> Bounds<Pixels> {
    let trigger_sel: &'static str =
        Box::leak(format!("device-{}-add-after-trigger", device.value()).into_boxed_str());
    let button_sel: &'static str =
        Box::leak(format!("device-{}-add-after", device.value()).into_boxed_str());
    if let Some(button) = visual.debug_bounds(button_sel) {
        return button;
    }
    let trigger = visual
        .debug_bounds(trigger_sel)
        .unwrap_or_else(|| panic!("missing {trigger_sel}"));
    visual.simulate_mouse_move(trigger.center(), None, gpui::Modifiers::default());
    visual.run_until_parked();
    visual.executor().advance_clock(ADD_HOVER_DELAY);
    visual.run_until_parked();
    visual.executor().advance_clock(ADD_SLIDE_DURATION);
    editor.update(&mut *visual, |view, cx| {
        view.surfaces.device_panel.update(cx, |_, cx| cx.notify());
    });
    visual.run_until_parked();
    visual
        .debug_bounds(button_sel)
        .unwrap_or_else(|| panic!("missing {button_sel} after hover reveal"))
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor) fn reveal_and_click_after(
    editor: &gpui::Entity<EditorView>,
    visual: &mut gpui::VisualTestContext,
    device: DeviceId,
) -> Bounds<Pixels> {
    let button = reveal_after(editor, visual, device);
    visual.simulate_click(button.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    button
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;

    #[test]
    fn add_bar_slide_waits_for_hover_delay_cancels_early_and_reverses_mid_flight() {
        let t0 = Instant::now();
        let mut slide = AddBarSlide::default();
        assert_eq!(slide.sample(t0), (0.0, false));
        assert!(!slide.is_hovered());
        assert_eq!(slide.pending_delay(t0), None);
        assert!(!slide.set_hovered(false, t0));

        // Hovering from closed arms the hover-intent delay without sliding yet.
        assert!(slide.set_hovered(true, t0));
        assert!(!slide.set_hovered(true, t0));
        assert!(slide.is_hovered());
        assert_eq!(slide.pending_delay(t0), Some(ADD_HOVER_DELAY));
        assert_eq!(slide.sample(t0), (0.0, false));

        let mid_delay = t0 + ADD_HOVER_DELAY / 2;
        assert_eq!(
            slide.pending_delay(mid_delay),
            Some(ADD_HOVER_DELAY - ADD_HOVER_DELAY / 2)
        );
        assert_eq!(slide.sample(mid_delay), (0.0, false));

        // Leaving before the delay expires cancels cleanly and never opens.
        assert!(slide.set_hovered(false, mid_delay));
        assert!(!slide.is_hovered());
        assert_eq!(slide.pending_delay(mid_delay), None);
        assert_eq!(slide.sample(mid_delay), (0.0, false));
        assert_eq!(
            slide.sample(t0 + ADD_HOVER_DELAY + ADD_SLIDE_DURATION),
            (0.0, false)
        );

        // Hovering again from closed waits the full delay, then slides smoothly open.
        let t1 = t0 + Duration::from_secs(1);
        assert!(slide.set_hovered(true, t1));
        assert_eq!(slide.sample(t1), (0.0, false));
        let open_start = t1 + ADD_HOVER_DELAY;
        assert_eq!(slide.pending_delay(open_start), None);
        assert_eq!(slide.sample(open_start), (0.0, true));

        let mid = open_start + ADD_SLIDE_DURATION / 2;
        let (mid_progress, mid_animating) = slide.sample(mid);
        assert!(mid_animating);
        assert!(
            mid_progress > 0.5 && mid_progress < 1.0,
            "cubic ease-out should be past halfway at midpoint, got {mid_progress}"
        );

        let end = open_start + ADD_SLIDE_DURATION;
        assert_eq!(slide.sample(end), (1.0, false));
        assert_eq!(slide.sample(end + Duration::from_secs(1)), (1.0, false));

        // Reverse from fully open back to closed immediately (no close delay).
        assert!(slide.set_hovered(false, end));
        assert_eq!(slide.pending_delay(end), None);
        let close_quarter = end + ADD_SLIDE_DURATION / 4;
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
            (ADD_SLIDE_DURATION.as_nanos() as f64 * f64::from(1.0 - closing)).round() as u64,
        );
        let (settled, still_animating) = slide.sample(close_quarter + remaining_duration);
        assert_eq!(settled, 1.0);
        assert!(!still_animating);
    }

    #[test]
    fn add_bar_slides_keeps_single_hovered_slot_and_prunes_settled_entries() {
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
        let hex_project::Created::Device(device_id) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: hex_engine::default_native_device_state(
                    hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                )
                .unwrap(),
            }))
            .unwrap()
        else {
            panic!("device");
        };

        let t0 = Instant::now();
        let mut slides = AddBarSlides::default();
        let first = AddSlot::First;
        let after = AddSlot::After(device_id);

        assert!(slides.set_hovered(first, true, t0));
        assert!(slides.is_hovered(first));
        let open_at = t0 + ADD_HOVER_DELAY + ADD_SLIDE_DURATION;
        assert_eq!(slides.sample(first, open_at).0, 1.0);

        // Hovering another slot immediately un-hovers the first without leaving two open.
        assert!(slides.set_hovered(after, true, open_at));
        assert!(!slides.is_hovered(first));
        assert!(slides.is_hovered(after));

        let closed_at = open_at + ADD_SLIDE_DURATION;
        assert_eq!(slides.sample(first, closed_at).0, 0.0);
        assert!(!slides.slides.contains_key(&first));

        // Removing the device drops its slide state without affecting leading slots.
        let after_open = open_at + ADD_HOVER_DELAY + ADD_SLIDE_DURATION;
        assert_eq!(slides.sample(after, after_open).0, 1.0);
        slides.retain_devices(&HashSet::new());
        assert!(slides.slides.is_empty());

        // Leaving an active slot and settling prunes its entry back to empty.
        assert!(slides.set_hovered(AddSlot::OutFirst, true, after_open));
        let out_open = after_open + ADD_HOVER_DELAY + ADD_SLIDE_DURATION;
        assert_eq!(slides.sample(AddSlot::OutFirst, out_open).0, 1.0);
        assert!(slides.set_hovered(AddSlot::OutFirst, false, out_open));
        assert_eq!(
            slides
                .sample(AddSlot::OutFirst, out_open + ADD_SLIDE_DURATION)
                .0,
            0.0
        );
        assert!(slides.slides.is_empty());
    }

    #[test]
    fn add_bar_layout_preserves_closed_gutter_highlight_crossfade_and_hover_hysteresis() {
        for is_leading in [true, false] {
            let closed_idle = add_bar_layout(0.0, false, is_leading);
            assert_eq!(closed_idle.revealed_width, 0.0);
            assert_eq!(closed_idle.trailing_gap, 0.0);
            assert_eq!(closed_idle.total_width, DEVICE_CHAIN_PADDING);
            assert_eq!(closed_idle.hover_width, ADD_TRIGGER_WIDTH);
            assert_eq!(closed_idle.opacity, 0.0);
            assert_eq!(closed_idle.highlight_opacity, 0.0);

            // Waiting in the hover delay lights up the highlight line without shifting layout.
            let closed_hovered = add_bar_layout(0.0, true, is_leading);
            assert_eq!(closed_hovered.revealed_width, 0.0);
            assert_eq!(closed_hovered.trailing_gap, 0.0);
            assert_eq!(closed_hovered.total_width, DEVICE_CHAIN_PADDING);
            assert_eq!(closed_hovered.hover_width, ADD_TRIGGER_WIDTH);
            assert_eq!(closed_hovered.opacity, 0.0);
            assert_eq!(closed_hovered.highlight_opacity, 1.0);

            let mut previous = closed_hovered;
            for step in 1..=20 {
                let progress = step as f32 / 20.0;
                let current = add_bar_layout(progress, true, is_leading);
                assert!(current.revealed_width > previous.revealed_width);
                assert!(current.total_width > previous.total_width);
                assert_eq!(current.trigger_left, previous.trigger_left);
                assert!(current.hover_width >= previous.hover_width);
                assert!(current.hover_width >= ADD_TRIGGER_WIDTH);
                assert!(
                    current.trigger_left + current.hover_width
                        >= DEVICE_CHAIN_PADDING + current.revealed_width
                );
                assert!(current.opacity >= previous.opacity && current.opacity <= 1.0);
                assert!(
                    current.highlight_opacity <= previous.highlight_opacity
                        && current.highlight_opacity >= 0.0
                );
                // Closing unhovered must never flash the highlight line back on.
                assert_eq!(
                    add_bar_layout(progress, false, is_leading).highlight_opacity,
                    0.0
                );
                previous = current;
            }

            let open = add_bar_layout(1.0, true, is_leading);
            assert_eq!(open.revealed_width, ADD_BAR_WIDTH);
            assert_eq!(open.trailing_gap, DEVICE_CHAIN_PADDING);
            assert_eq!(
                open.total_width,
                DEVICE_CHAIN_PADDING + ADD_BAR_WIDTH + DEVICE_CHAIN_PADDING
            );
            assert_eq!(
                open.trigger_left + open.hover_width,
                DEVICE_CHAIN_PADDING + ADD_BAR_WIDTH
            );
            assert_eq!(open.opacity, 1.0);
            assert_eq!(open.highlight_opacity, 0.0);
        }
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
