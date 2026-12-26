//! Configuration, model/analyzer/reference updates, static path caching, and
//! capture/cancellation lifecycle for `ResponseGraph`.
use super::*;

impl ResponseGraph {
    pub fn new(cx: &mut Context<Self>, id: impl Into<SharedString>, style: ControlStyle) -> Self {
        let model = ResponseGraphModel {
            primary: vec![[0.0, 0.5], [1.0, 0.5]],
            secondary: vec![[0.0, 0.5], [1.0, 0.5]],
            analyzer: None,
            input_analyzer: None,
            analyzer_peak: None,
            nodes: Vec::new(),
        };
        Self {
            id: id.into(),
            model,
            live: None,
            highlights: (Vec::new(), 0),
            node_policies: None,
            references: std::sync::Arc::from([]),
            style,
            analyzer_style: None,
            listening_ranges: Vec::new(),
            center_fill: false,
            axes: None,
            axis_label_widths: None,
            #[cfg(test)]
            axis_label_shapes: 0,
            curve_epoch: 0,
            static_paths: None,
            #[cfg(test)]
            static_path_builds: 0,
            bounds: None,
            drag: None,
            press: None,
            relative_command_y_nodes: Vec::new(),
            editable: false,
            creation_enabled: false,
            creation_drag_enabled: false,
            marquee_start: MarqueeStart::Disabled,
            marquee: None,
            creation_hint_resolver: None,
            creation_hover: None,
            curve_creation_enabled: false,
            curve_hover_pointer: None,
            curve_hover: None,
            spectrum_grab: spectrum_grab::SpectrumGrab::default(),
            circular_nodes: false,
            node_hover_pointer: None,
            hovered_node: None,
            creation_hint_was_focused: false,
            tab_navigation: false,
            backspace_removal: false,
            focus: cx.focus_handle(),
            focus_blur: None,
            scroll: scroll::State::default(),
        }
    }

    /// Optional owner-authored normalized axes; all graphics and input share this plot.
    pub fn set_axes(
        &mut self,
        axes: Option<ResponseGraphAxes>,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if axes.as_ref().is_some_and(|axes| !axes.valid()) {
            return Err("invalid response graph axes");
        }
        if self.axes != axes {
            self.axes = axes;
            self.axis_label_widths = None;
            self.curve_epoch = self.curve_epoch.wrapping_add(1);
            self.refresh_creation_hint(cx);
            self.refresh_curve_hover(cx);
            self.refresh_spectrum_grab_hover(cx);
            cx.notify();
        }
        Ok(())
    }

    /// Actual normalized plot rectangle, excluding optional axis labels.
    pub fn plot_bounds(&self) -> Option<Bounds<Pixels>> {
        self.bounds
            .map(|bounds| axes::plot_bounds(bounds, self.axes.is_some()))
    }

    /// Shade ordered normalized frequency ranges without changing curves or input.
    /// An empty list clears the overlay. A range clipped to one edge may be empty.
    pub fn set_listening_ranges(
        &mut self,
        ranges: Vec<[f32; 2]>,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if !spectrum_painter::valid_passbands(&ranges) {
            return Err("invalid listening ranges");
        }
        if self.listening_ranges != ranges {
            self.listening_ranges = ranges;
            cx.notify();
        }
        Ok(())
    }

    /// Shade the authored primary response to the midpoint on bipolar displays.
    /// Other plots keep their unfilled traces by default.
    pub fn set_center_fill(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.center_fill != enabled {
            self.center_fill = enabled;
            self.static_paths = None;
            cx.notify();
        }
    }

    /// Use circular node markers that fill on hover or selection. Input events
    /// and hit targets remain the same as the default graph presentation.
    pub fn set_circular_nodes(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.circular_nodes != enabled {
            self.circular_nodes = enabled;
            self.refresh_node_hover(cx);
            cx.notify();
        }
    }

    pub(super) fn refresh_node_hover(&mut self, cx: &mut Context<Self>) {
        let next = self
            .circular_nodes
            .then_some(self.node_hover_pointer)
            .flatten()
            .and_then(|pointer| self.pointer_hit(pointer))
            .and_then(|(_, hit)| match hit {
                creation_hint::Hit::Node(id)
                    if self.node_policy(id).is_none_or(|policy| policy.selectable) =>
                {
                    Some(id)
                }
                creation_hint::Hit::Node(_) | creation_hint::Hit::Blank { .. } => None,
            });
        if self.hovered_node != next {
            self.hovered_node = next;
            cx.notify();
        }
    }

    /// Allow blank plot presses to create one owner-defined point. Creation
    /// uses the first press by default. See [`Self::set_blank_marquee_enabled`]
    /// for the gestures available with blank-space selection.
    pub fn set_creation_enabled(&mut self, enabled: bool) {
        self.creation_enabled = enabled;
        if !enabled {
            self.creation_hover = None;
            self.reset_curve_creation_state();
            self.spectrum_grab.reset();
        }
    }

    /// Continue a blank press as Begin/Change/Commit/Release (or Cancel), using
    /// node_id zero throughout. The owner previews and commits its own stable
    /// identity; publication cannot redirect an already released pointer.
    /// Disabled by default so existing click-only owners retain their behavior.
    pub fn set_creation_drag_enabled(&mut self, enabled: bool) {
        self.creation_drag_enabled = enabled;
        if !enabled {
            self.reset_curve_creation_state();
            self.spectrum_grab.reset();
        }
    }

    /// Opt into marquee selection from Shift blank presses (see
    /// [`crate::marquee`]). Plain blank presses keep the ordinary creation
    /// stream. A Shift blank press that crosses the drag threshold draws a band
    /// and emits [`ResponseGraphMarqueeEvent`]s; without movement it emits
    /// Create on release when creation is enabled (closed by a node-zero
    /// Release for creation-drag owners), otherwise a Commit with an empty set
    /// so the owner clears its selection. Option Shift blank presses on
    /// creation-drag owners keep the held creation stream. Node presses keep
    /// their select/drag stream: owners moving a multi-selection apply the
    /// dragged node's delta to the other selected nodes in one edit.
    pub fn set_marquee_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.set_marquee_start(
            if enabled {
                MarqueeStart::Shift
            } else {
                MarqueeStart::Disabled
            },
            cx,
        );
    }

    /// Use blank drags for marquee selection and stationary blank clicks to
    /// clear it. With creation enabled, a blank double-click starts creation
    /// on its second press. With creation dragging enabled, Command alone also
    /// starts creation on the first press. Either press can continue into a drag.
    /// Shift+Cmd still toggles the marquee hits against the prior selection.
    pub fn set_blank_marquee_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.set_marquee_start(
            if enabled {
                MarqueeStart::Blank
            } else {
                MarqueeStart::Disabled
            },
            cx,
        );
    }

    fn set_marquee_start(&mut self, start: MarqueeStart, cx: &mut Context<Self>) {
        if self.marquee_start != start {
            if self.marquee.is_some() {
                self.cancel(cx);
            }
            if start != MarqueeStart::Blank {
                self.clear_deferred_curve_press(cx);
                self.reset_spectrum_grab(cx);
            }
        }
        self.marquee_start = start;
    }

    /// Opt existing nodes into relative vertical Command drags, independent of
    /// their bounded display Y coordinate. Empty by default. Only these pointer
    /// streams may emit position Y outside [0, 1], bounded to [-8, 8]. Owners
    /// subtract the Begin node origin and apply their existing parameter codec.
    pub fn set_relative_command_y_nodes(
        &mut self,
        mut nodes: Vec<u32>,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if nodes.len() > MAX_NODES || nodes.contains(&0) {
            return Err("invalid relative drag nodes");
        }
        nodes.sort_unstable();
        nodes.dedup();
        if self
            .drag
            .is_some_and(|drag| drag.relative_command_y && !nodes.contains(&drag.node_id))
            || self
                .press
                .is_some_and(|press| press.relative_command_y && !nodes.contains(&press.node_id))
        {
            self.cancel(cx);
        }
        self.relative_command_y_nodes = nodes;
        Ok(())
    }

    /// Capture Backspace only while this graph owns focus. Owners decide how
    /// an emitted stable node identity maps to their canonical removal command.
    /// Empty, disabled or held-pointer graphs consume the key without removal.
    /// Its scoped Escape binding preserves held-pointer cancellation before
    /// ancestor application actions can handle the key.
    pub fn set_backspace_removal(&mut self, enabled: bool) {
        self.backspace_removal = enabled;
    }

    /// Opt into rendered-order Tab traversal; unavailable controls are skipped.
    /// Owners choose participation without changing pointer or edit semantics.
    pub fn set_tab_navigation(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.tab_navigation = enabled;
        let tab_stop = self.tab_navigation && self.editable;
        if self.focus.tab_stop != tab_stop {
            self.focus = self.focus.clone().tab_index(0).tab_stop(tab_stop);
            cx.notify();
        }
    }

    /// Borrow the accepted analyzer curves, output first then input, in normalized display
    /// coordinates. This transfers no capture, FFT or project ownership and
    /// does not expose the separate held node-position gesture.
    pub fn analyzer_layers(&self) -> [Option<&[[f32; 2]]>; 2] {
        [
            self.model.analyzer.as_deref(),
            self.model.input_analyzer.as_deref(),
        ]
    }

    /// Install at most four bounded, noninteractive curves. Invalid input leaves
    /// the previous display intact. Repaints only clone the shared allocation.
    pub fn set_references(
        &mut self,
        references: Vec<ResponseGraphReference>,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if references.len() > 4
            || references.iter().any(|curve| {
                !(2..=MAX_CURVE_POINTS).contains(&curve.points.len())
                    || !valid_curve(&curve.points)
                    || curve.color > 0xffffff
                    || !curve.opacity.is_finite()
                    || !(0.0..=1.0).contains(&curve.opacity)
            })
        {
            return Err("invalid graph references");
        }
        if self.references.as_ref() != references.as_slice() {
            self.references = references.into();
            self.curve_epoch = self.curve_epoch.wrapping_add(1);
            cx.notify();
        }
        Ok(())
    }

    pub fn references(&self) -> &[ResponseGraphReference] {
        &self.references
    }

    /// Update only the live analyzer traces without cloning or re-validating
    /// static response curves, nodes, or re-tessellating cached grid/response
    /// paths. Returns `Ok(true)` when any analyzer curve changed.
    pub fn set_analyzers(
        &mut self,
        analyzer: Option<Vec<[f32; 2]>>,
        input_analyzer: Option<Vec<[f32; 2]>>,
        analyzer_peak: Option<Vec<[f32; 2]>>,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        if !valid_optional_analyzer(analyzer.as_deref())
            || !valid_optional_analyzer(input_analyzer.as_deref())
            || !valid_optional_analyzer(analyzer_peak.as_deref())
        {
            return Err("invalid response graph analyzer");
        }
        if self.model.analyzer == analyzer
            && self.model.input_analyzer == input_analyzer
            && self.model.analyzer_peak == analyzer_peak
        {
            return Ok(false);
        }
        self.model.analyzer = analyzer;
        self.model.input_analyzer = input_analyzer;
        self.model.analyzer_peak = analyzer_peak;
        let visual_changed = self.spectrum_grab.on_live_analyzers(
            self.model.analyzer.as_deref(),
            self.model.analyzer_peak.as_deref(),
        );
        if visual_changed {
            cx.notify();
        }
        Ok(visual_changed)
    }

    /// Show where live modulation puts the response, or clear it with `None`.
    /// Editing, hit testing and the model are not affected. Returns `Ok(true)`
    /// when the picture changed.
    pub fn set_live(
        &mut self,
        live: Option<ResponseGraphLive>,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        if live.as_ref().is_some_and(|live| !live.valid()) {
            return Err("invalid live response");
        }
        if self.live == live {
            return Ok(false);
        }
        self.live = live;
        cx.notify();
        Ok(true)
    }

    /// Ring these nodes, wherever they are drawn. An empty list clears them.
    pub fn set_highlighted_nodes(
        &mut self,
        mut nodes: Vec<u32>,
        color: u32,
        cx: &mut Context<Self>,
    ) {
        nodes.sort_unstable();
        let highlights = (nodes, color);
        if self.highlights != highlights {
            self.highlights = highlights;
            cx.notify();
        }
    }

    pub fn highlighted_nodes(&self) -> &[u32] {
        &self.highlights.0
    }

    pub fn live(&self) -> Option<&ResponseGraphLive> {
        self.live.as_ref()
    }

    pub fn set_model(
        &mut self,
        model: ResponseGraphModel,
        style: ControlStyle,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        model.validate()?;
        let style = style.validate()?;
        self.install_validated_model(model, None, style, cx);
        Ok(())
    }

    /// Atomically validate and install a graph model paired with per-node
    /// selection, edit admission, and axis-constraint policies. Refusals leave
    /// the prior model, policies, and style intact. Active pointer gestures are
    /// not restarted by value refreshes; revoked or removed nodes retire once.
    pub fn set_model_with_node_policies(
        &mut self,
        model: ResponseGraphModel,
        policies: Vec<ResponseGraphNodePolicy>,
        style: ControlStyle,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        model.validate()?;
        let style = style.validate()?;
        validate_node_policies(&model.nodes, &policies)?;
        self.install_validated_model(model, Some(policies), style, cx);
        Ok(())
    }

    fn install_validated_model(
        &mut self,
        model: ResponseGraphModel,
        policies: Option<Vec<ResponseGraphNodePolicy>>,
        style: ControlStyle,
        cx: &mut Context<Self>,
    ) {
        let curves_changed =
            self.model.primary != model.primary || self.model.secondary != model.secondary;
        let policies_changed = self.node_policies != policies;
        let analyzer_changed = self.model.analyzer != model.analyzer
            || self.model.analyzer_peak != model.analyzer_peak;
        let non_analyzer_changed = curves_changed
            || policies_changed
            || self.model.input_analyzer != model.input_analyzer
            || self.model.nodes != model.nodes
            || self.style != style;
        if !analyzer_changed && !non_analyzer_changed {
            return;
        }
        self.model = model;
        self.node_policies = policies;
        let grab_visual_changed = if analyzer_changed {
            self.spectrum_grab.on_live_analyzers(
                self.model.analyzer.as_deref(),
                self.model.analyzer_peak.as_deref(),
            )
        } else {
            false
        };
        if curves_changed {
            self.curve_epoch = self.curve_epoch.wrapping_add(1);
        }
        self.retire_missing_scroll_node(cx);
        self.reconcile_active_node_policy(cx);
        self.style = style;
        self.refresh_creation_hint(cx);
        self.refresh_curve_hover(cx);
        self.refresh_node_hover(cx);
        self.refresh_spectrum_grab_hover(cx);
        if non_analyzer_changed || grab_visual_changed {
            cx.notify();
        }
    }

    pub fn node_policy(&self, id: u32) -> Option<ResponseGraphNodePolicy> {
        self.node_policies
            .as_deref()?
            .iter()
            .find(|policy| policy.node_id == id)
            .copied()
    }

    fn reconcile_active_node_policy(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.drag
            && drag.node_id != 0
        {
            let next_policy = if self.node_policies.is_some() {
                self.node_policy(drag.node_id)
                    .filter(|policy| policy.selectable && policy.editable)
                    .map(Some)
            } else {
                self.model
                    .nodes
                    .iter()
                    .any(|node| node.id == drag.node_id)
                    .then_some(None)
            };
            match next_policy {
                Some(policy) => {
                    if let Some(active) = self.drag.as_mut() {
                        active.policy = policy;
                    }
                }
                None => {
                    self.drag = None;
                    let position = self
                        .model
                        .nodes
                        .iter()
                        .find(|node| node.id == drag.node_id)
                        .map_or(drag.node_origin, |node| node.position);
                    cx.emit(ResponseGraphEvent {
                        phase: ResponseGraphPhase::Cancel,
                        node_id: drag.node_id,
                        position,
                        modifiers: drag.modifiers,
                    });
                }
            }
        }
        if let Some(press) = self.press
            && press.node_id != 0
        {
            let next_policy = if self.node_policies.is_some() {
                self.node_policy(press.node_id)
                    .filter(|policy| policy.selectable)
                    .map(Some)
            } else {
                self.model
                    .nodes
                    .iter()
                    .any(|node| node.id == press.node_id)
                    .then_some(None)
            };
            match next_policy {
                Some(policy) => {
                    if let Some(active) = self.press.as_mut() {
                        active.policy = policy;
                    }
                }
                None => {
                    self.press = None;
                    let position = self
                        .model
                        .nodes
                        .iter()
                        .find(|node| node.id == press.node_id)
                        .map_or(press.node_origin, |node| node.position);
                    cx.emit(ResponseGraphEvent {
                        phase: ResponseGraphPhase::Release,
                        node_id: press.node_id,
                        position,
                        modifiers: press.modifiers,
                    });
                }
            }
        }
    }

    pub(super) fn ensure_static_paths(
        &mut self,
        bounds: Bounds<Pixels>,
    ) -> Option<std::rc::Rc<CachedStaticPaths>> {
        let plot = axes::plot_bounds(bounds, self.axes.is_some());
        if plot.size.width <= px(0.0) || plot.size.height <= px(0.0) {
            return None;
        }
        let key = StaticPathCacheKey::new(plot, self.style, self.curve_epoch);
        if let Some(cached) = &self.static_paths
            && cached.key == key
        {
            return Some(std::rc::Rc::clone(cached));
        }
        let origin = plot.origin;
        let width = plot.size.width;
        let height = plot.size.height;
        let grid = paint::build_grid_path(origin, width, height, self.axes.as_ref());
        let references = self
            .references
            .iter()
            .filter_map(|reference| {
                let path =
                    paint::build_curve_path(origin, width, height, &reference.points, px(0.8))?;
                let color = gpui::Hsla::from(rgb(reference.color)).alpha(reference.opacity);
                Some((path, color))
            })
            .collect();
        let secondary =
            paint::build_curve_path(origin, width, height, &self.model.secondary, px(0.75));
        let primary = paint::build_curve_path(origin, width, height, &self.model.primary, px(1.15));
        let cached = std::rc::Rc::new(CachedStaticPaths {
            key,
            grid,
            center_fill: if self.center_fill {
                paint::build_center_fill(plot, &self.model.primary)
            } else {
                None
            },
            references,
            secondary,
            primary,
        });
        #[cfg(test)]
        {
            self.static_path_builds = self.static_path_builds.saturating_add(1);
        }
        self.static_paths = Some(std::rc::Rc::clone(&cached));
        Some(cached)
    }

    /// Inject semantic analyzer colors without changing response appearance.
    pub fn set_analyzer_style(
        &mut self,
        style: ResponseGraphAnalyzerStyle,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if style.input > 0xffffff || style.output > 0xffffff {
            return Err("invalid analyzer style");
        }
        if self.analyzer_style != Some(style) {
            self.analyzer_style = Some(style);
            cx.notify();
        }
        Ok(())
    }

    /// Current displayed node position, without waiting for the next paint.
    pub fn node_position(&self, id: u32) -> Option<[f32; 2]> {
        self.model
            .nodes
            .iter()
            .find(|node| node.id == id)
            .map(|node| node.position)
    }

    /// True during the second press on this node, before it becomes a drag.
    pub fn is_node_double_pressed(&self, id: u32) -> bool {
        self.press
            .is_some_and(|press| press.node_id == id && id != 0 && press.double_click)
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Opt into focused keyboard node selection/editing and fine pointer drags.
    /// The default preserves the graph's existing select-and-drag behavior.
    pub fn set_editable(&mut self, editable: bool, cx: &mut Context<Self>) {
        if !editable {
            self.finish_scroll(true, cx);
            self.clear_deferred_curve_press(cx);
            self.clear_creation_hint(cx);
            self.clear_curve_hover(cx);
            self.reset_spectrum_grab(cx);
        }
        if self.editable != editable {
            self.editable = editable;
            let tab_stop = self.tab_navigation && self.editable;
            if self.focus.tab_stop != tab_stop {
                self.focus = self.focus.clone().tab_index(0).tab_stop(tab_stop);
            }
            cx.notify();
        }
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.clear_creation_hint(cx);
        self.clear_curve_hover(cx);
        self.reset_spectrum_grab(cx);
        self.finish_scroll(true, cx);
        if let Some(press) = self.marquee.take() {
            if press.active {
                cx.emit(ResponseGraphMarqueeEvent {
                    phase: ResponseGraphMarqueePhase::Cancel,
                    selected: press.base,
                    modifiers: press.modifiers,
                });
            }
            cx.notify();
        }
        if let Some(drag) = self.drag.take() {
            let position = self
                .model
                .nodes
                .iter()
                .find(|node| node.id == drag.node_id)
                .map_or([0.5, 0.5], |node| node.position);
            cx.emit(ResponseGraphEvent {
                phase: ResponseGraphPhase::Cancel,
                node_id: drag.node_id,
                position,
                modifiers: drag.modifiers,
            });
            cx.notify();
        } else if let Some(press) = self.press.take() {
            if press.deferred_create == model::DeferredCreate::None {
                cx.emit(ResponseGraphEvent {
                    phase: ResponseGraphPhase::Cancel,
                    node_id: press.node_id,
                    position: press.node_origin,
                    modifiers: press.modifiers,
                });
            }
            cx.notify();
        }
    }

    /// Release active pointer, marquee, and scroll interaction state without
    /// emitting a `Cancel` event. Returns `true` when any interaction state was
    /// cleared. Used when the owning editor finalizes or supersedes the live
    /// gesture via a barrier (such as A/B comparison, Undo, Redo, or Save)
    /// while input is active.
    pub fn release_pointer_capture(&mut self, cx: &mut Context<Self>) -> bool {
        self.clear_creation_hint(cx);
        self.clear_curve_hover(cx);
        self.reset_spectrum_grab(cx);
        let changed = self.drag.take().is_some()
            | self.press.take().is_some()
            | self.marquee.take().is_some()
            | self.release_scroll();
        if changed {
            cx.notify();
        }
        changed
    }

    pub(super) fn normalized_position(&self, position: Point<Pixels>) -> Option<[f32; 2]> {
        self.unclamped_position(position)
            .map(|position| position.map(|value| value.clamp(0.0, 1.0)))
    }

    pub(super) fn unclamped_position(&self, position: Point<Pixels>) -> Option<[f32; 2]> {
        let bounds = self.plot_bounds()?;
        if bounds.size.width <= px(0.0) || bounds.size.height <= px(0.0) {
            return None;
        }
        Some([
            (position.x - bounds.left()) / bounds.size.width,
            1.0 - (position.y - bounds.top()) / bounds.size.height,
        ])
    }
}
