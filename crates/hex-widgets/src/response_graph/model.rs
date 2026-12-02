//! Bounded model, event, cache-key, and interaction-state types for `ResponseGraph`.
use super::*;

// Bounded dense source-envelope models, including distinct incoming/right
// values at each of at most 1,024 authored points. Storage remains control-side.
pub(super) const MAX_CURVE_POINTS: usize = 2_050;
pub(super) const MAX_NODES: usize = 1_024;
pub(super) const MAX_ANALYZER_POINTS: usize = 256;
pub(super) const PLOT_INSET: f32 = 7.0;
pub(super) const NODE_RADIUS: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResponseGraphNode {
    pub id: u32,
    pub position: [f32; 2],
    pub enabled: bool,
    pub selected: bool,
    /// Optional node-specific color. Disabled overrides render at lower opacity.
    pub accent: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseGraphPhase {
    /// Owner-opted-in blank plot press at the configured click count.
    /// With creation dragging enabled, its pointer stream keeps node_id zero.
    Create,
    Select,
    /// Owner-opted-in Backspace on an idle, focused selected node. It names the
    /// first selected node; owners holding a marquee multi-selection remove
    /// their whole selection as one edit.
    Remove,
    /// Physical pointer press on a node; does not start a parameter edit.
    Press,
    Begin,
    Change,
    Commit,
    /// Physical pointer release after either a stationary press or an edit.
    Release,
    /// Physical pointer release outside the graph after preserving any edit.
    ReleaseOutside,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResponseGraphEvent {
    pub phase: ResponseGraphPhase,
    pub node_id: u32,
    pub position: [f32; 2],
    /// Modifiers captured when the pointer press began. Owners can select a
    /// paired edit target once at Begin and keep it stable for the gesture.
    pub modifiers: Modifiers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseGraphMarqueePhase {
    /// Live membership while the band is held; emitted only when it changes.
    Change,
    /// Final membership on release, or an empty set for a plain blank click
    /// that clears the selection.
    Commit,
    /// Escape, blur or capture loss: restores the press-time selection.
    Cancel,
}

/// Opt-in marquee selection result. `selected` is the complete resulting node
/// set (sorted), already combined with the press-time selection per
/// [`MarqueeMode`]. Owners replace their view-state selection with it.
#[derive(Clone, Debug, PartialEq)]
pub struct ResponseGraphMarqueeEvent {
    pub phase: ResponseGraphMarqueePhase,
    pub selected: Vec<u32>,
    pub modifiers: Modifiers,
}

#[derive(Clone, Debug)]
pub struct ResponseGraphModel {
    pub primary: Vec<[f32; 2]>,
    pub secondary: Vec<[f32; 2]>,
    /// Optional non-editable analyzer trace, painted behind the device response.
    pub analyzer: Option<Vec<[f32; 2]>>,
    /// Optional aligned input spectrum, independently hidden by its owner.
    pub input_analyzer: Option<Vec<[f32; 2]>>,
    /// Optional held-peak curve for the output analyzer, drawn as a thin line.
    pub analyzer_peak: Option<Vec<[f32; 2]>>,
    pub nodes: Vec<ResponseGraphNode>,
}

impl ResponseGraphModel {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.primary.len() < 2
            || self.primary.len() > MAX_CURVE_POINTS
            || self.secondary.len() != self.primary.len()
            || !valid_optional_analyzer(self.analyzer.as_deref())
            || !valid_optional_analyzer(self.input_analyzer.as_deref())
            || !valid_optional_analyzer(self.analyzer_peak.as_deref())
            || self.nodes.len() > MAX_NODES
            || !valid_curve(&self.primary)
            || !valid_curve(&self.secondary)
            || duplicate_node_ids(&self.nodes)
            || self.nodes.iter().any(|node| {
                !node.position[0].is_finite()
                    || !node.position[1].is_finite()
                    || !(0.0..=1.0).contains(&node.position[0])
                    || !(0.0..=1.0).contains(&node.position[1])
            })
        {
            return Err("invalid response graph model");
        }
        Ok(())
    }
}

pub(super) fn valid_optional_analyzer(curve: Option<&[[f32; 2]]>) -> bool {
    curve.is_none_or(|points| {
        points.len() >= 2 && points.len() <= MAX_ANALYZER_POINTS && valid_curve(points)
    })
}

fn duplicate_node_ids(nodes: &[ResponseGraphNode]) -> bool {
    if nodes.len() > MAX_NODES {
        return true;
    }
    let mut ids = [0; MAX_NODES];
    for (slot, node) in ids.iter_mut().zip(nodes) {
        *slot = node.id;
    }
    ids[..nodes.len()].sort_unstable();
    ids[..nodes.len()].windows(2).any(|pair| pair[0] == pair[1])
}

pub(super) fn valid_curve(points: &[[f32; 2]]) -> bool {
    points.iter().all(|[x, y]| {
        x.is_finite() && y.is_finite() && (0.0..=1.0).contains(x) && (0.0..=1.0).contains(y)
    }) && points.windows(2).all(|pair| pair[0][0] <= pair[1][0])
}

/// Passive normalized comparison curve. It has no nodes or input targets.
/// Owners retain domain meaning; the graph shares its exact plot projection.
#[derive(Clone, Debug, PartialEq)]
pub struct ResponseGraphReference {
    pub points: std::sync::Arc<[[f32; 2]]>,
    pub color: u32,
    pub opacity: f32,
}

/// Product-resolved spectrum colors, separate from response and control colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResponseGraphAnalyzerStyle {
    pub input: u32,
    pub output: u32,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct StaticPathCacheKey {
    origin_x_bits: u32,
    origin_y_bits: u32,
    width_bits: u32,
    height_bits: u32,
    style: ControlStyle,
    curve_epoch: u64,
}

impl StaticPathCacheKey {
    pub(super) fn new(plot: Bounds<Pixels>, style: ControlStyle, curve_epoch: u64) -> Self {
        Self {
            origin_x_bits: f32::from(plot.origin.x).to_bits(),
            origin_y_bits: f32::from(plot.origin.y).to_bits(),
            width_bits: f32::from(plot.size.width).to_bits(),
            height_bits: f32::from(plot.size.height).to_bits(),
            style,
            curve_epoch,
        }
    }
}

pub(super) struct CachedStaticPaths {
    pub(super) key: StaticPathCacheKey,
    pub(super) grid: Option<gpui::Path<Pixels>>,
    pub(super) references: Vec<(gpui::Path<Pixels>, gpui::Hsla)>,
    pub(super) secondary: Option<gpui::Path<Pixels>>,
    pub(super) primary: Option<gpui::Path<Pixels>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MarqueeStart {
    Disabled,
    Shift,
    Blank,
}

#[derive(Clone, Copy)]
pub(super) struct Drag {
    pub(super) node_id: u32,
    pub(super) pointer_origin: [f32; 2],
    pub(super) node_origin: [f32; 2],
    pub(super) modifiers: Modifiers,
    pub(super) relative_option_y: bool,
}

#[derive(Clone)]
pub(super) struct MarqueePress {
    pub(super) band: Marquee,
    /// Press-time selection, restored on cancel and combined with hits.
    pub(super) base: Vec<u32>,
    /// Last emitted membership, so unchanged movement emits nothing.
    pub(super) last: Vec<u32>,
    pub(super) mode: MarqueeMode,
    pub(super) modifiers: Modifiers,
    /// A Shift marquee press may create on release if it does not drag.
    pub(super) create_on_click: Option<[f32; 2]>,
    pub(super) active: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Press {
    pub(super) node_id: u32,
    pub(super) pointer_origin: [f32; 2],
    pub(super) node_origin: [f32; 2],
    pub(super) modifiers: Modifiers,
    pub(super) relative_option_y: bool,
}
