// todo("windows"): remove
#![cfg_attr(windows, allow(dead_code))]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AtlasTextureId, AtlasTile, Background, Bounds, ContentMask, Corners, DrawStats, Edges,
    EntityId, Hsla, Pixels, Point, Radians, ScaledPixels, Size, bounds_tree::BoundsTree, point,
};
use collections::FxHasher;
use smallvec::SmallVec;
use std::{
    fmt::Debug,
    hash::{Hash, Hasher},
    iter::Peekable,
    ops::{Add, Deref, Range, Sub},
    slice,
    sync::Arc,
};

#[allow(non_camel_case_types, unused)]
pub(crate) type PathVertex_ScaledPixels = PathVertex<ScaledPixels>;

pub(crate) type DrawOrder = u32;

const MAX_ORDERED_GROUP_PRIMITIVES: usize = 16;
// Bounds the per-frame cost of grouping path batches into shared passes.
const MAX_PATH_AREA_COMPARISONS: usize = 1 << 16;
// Bounds the per-frame cost of packing. Live displays draw far fewer paths.
const MAX_PACKED_PATHS: usize = 128;
// Empty pixels between packed areas.
const PACKED_AREA_GAP: f32 = 1.0;
// Side of the squares in which changes are detected. Smaller ones redraw less but
// cost more to fingerprint.
const DAMAGE_TILE_SIZE: u32 = 64;
// Every primitive near damage is drawn once per area.
const MAX_DAMAGE_AREAS: usize = 8;
// Frees a retained picture after about two seconds of drawing without it.
const MAX_UNUSED_PICTURE_FRAMES: u32 = 240;
// Orders are assigned from one and `BoundsTree` keeps the largest one free.
pub(crate) const ALL_DRAW_ORDERS: Range<DrawOrder> = 0..DrawOrder::MAX;

#[derive(Default)]
pub(crate) struct Scene {
    paint_operations: Vec<PaintOperation>,
    // Sorted paint indices immediately after an outermost start or end.
    outer_layer_boundaries: Vec<usize>,
    unmatched_layer_end: Option<usize>,
    primitive_bounds: BoundsTree<ScaledPixels>,
    layer_stack: Vec<DrawOrder>,
    collecting_group: bool,
    group_primitives: Vec<(Primitive, Bounds<ScaledPixels>)>,
    max_order: DrawOrder,
    unchanged_prefix: Option<UnchangedPrefix>,
    drawn_frame: Option<u64>,
    pub(crate) shadows: Vec<Shadow>,
    pub(crate) quads: Vec<Quad>,
    pub(crate) paths: Vec<Path<ScaledPixels>>,
    pub(crate) underlines: Vec<Underline>,
    pub(crate) monochrome_sprites: Vec<MonochromeSprite>,
    pub(crate) polychrome_sprites: Vec<PolychromeSprite>,
    pub(crate) surfaces: Vec<PaintSurface>,
}

impl Scene {
    pub fn clear(&mut self) {
        self.paint_operations.clear();
        self.outer_layer_boundaries.clear();
        self.unmatched_layer_end = None;
        self.primitive_bounds.clear();
        self.layer_stack.clear();
        self.collecting_group = false;
        self.group_primitives.clear();
        self.max_order = 0;
        self.unchanged_prefix = None;
        self.drawn_frame = None;
        self.paths.clear();
        self.shadows.clear();
        self.quads.clear();
        self.underlines.clear();
        self.monochrome_sprites.clear();
        self.polychrome_sprites.clear();
        self.surfaces.clear();
    }

    pub fn len(&self) -> usize {
        self.paint_operations.len() + self.group_primitives.len()
    }

    pub fn push_layer(&mut self, bounds: Bounds<ScaledPixels>) {
        self.end_ordered_primitive_group();
        let order = self.primitive_bounds.insert(bounds);
        let outermost = self.layer_stack.is_empty();
        self.layer_stack.push(order);
        self.record_layer_start(bounds, outermost);
    }

    pub fn pop_layer(&mut self) {
        self.end_ordered_primitive_group();
        let matched = self.layer_stack.pop().is_some();
        self.record_layer_end(matched && self.layer_stack.is_empty());
        if !matched && self.unmatched_layer_end.is_none() {
            self.unmatched_layer_end = Some(self.len());
        }
    }

    fn record_layer_start(&mut self, bounds: Bounds<ScaledPixels>, outermost: bool) {
        self.paint_operations
            .push(PaintOperation::StartLayer(bounds));
        if outermost {
            self.outer_layer_boundaries.push(self.len());
        }
    }

    fn record_layer_end(&mut self, outermost: bool) {
        self.paint_operations.push(PaintOperation::EndLayer);
        if outermost {
            self.outer_layer_boundaries.push(self.len());
        }
    }

    pub fn insert_primitive(&mut self, primitive: impl Into<Primitive>) {
        let primitive = primitive.into();
        let clipped_bounds = primitive
            .painted_bounds()
            .intersect(&primitive.content_mask().bounds);

        if clipped_bounds.is_empty() {
            return;
        }

        if self.collecting_group {
            if self.group_primitives.len() < MAX_ORDERED_GROUP_PRIMITIVES
                && finite_scene_bounds(&clipped_bounds)
            {
                self.group_primitives.push((primitive, clipped_bounds));
                return;
            }
            self.end_ordered_primitive_group();
        }
        self.append_clipped_primitive(primitive, clipped_bounds);
    }

    pub(crate) fn start_ordered_primitive_group(&mut self) -> bool {
        if self.collecting_group || !self.layer_stack.is_empty() {
            return false;
        }
        self.collecting_group = true;
        true
    }

    pub(crate) fn end_ordered_primitive_group(&mut self) {
        if !self.collecting_group {
            return;
        }
        self.collecting_group = false;
        let mut primitives = std::mem::take(&mut self.group_primitives);
        if primitives.len() > 1 {
            let bounds: SmallVec<[Bounds<ScaledPixels>; MAX_ORDERED_GROUP_PRIMITIVES]> =
                primitives.iter().map(|(_, bounds)| *bounds).collect();
            let mut orders = [0; MAX_ORDERED_GROUP_PRIMITIVES];
            if self
                .primitive_bounds
                .insert_group(&bounds, &mut orders[..bounds.len()])
                .is_some()
            {
                for ((primitive, _), order) in primitives.drain(..).zip(orders) {
                    self.append_primitive(primitive, order);
                }
            }
        }
        for (primitive, clipped_bounds) in primitives.drain(..) {
            self.append_clipped_primitive(primitive, clipped_bounds);
        }
        self.group_primitives = primitives;
    }

    fn append_clipped_primitive(
        &mut self,
        primitive: Primitive,
        clipped_bounds: Bounds<ScaledPixels>,
    ) {
        let order = self
            .layer_stack
            .last()
            .copied()
            .unwrap_or_else(|| self.primitive_bounds.insert(clipped_bounds));
        self.append_primitive(primitive, order);
    }

    pub(crate) fn insert_disjoint_path_pair(&mut self, paths: [Path<ScaledPixels>; 2]) {
        self.end_ordered_primitive_group();
        let [first, second] = paths.each_ref().map(Path::clipped_bounds);
        let gap = ScaledPixels::from(1.0);
        let separated =
            first.bottom() + gap <= second.top() || second.bottom() + gap <= first.top();
        let union = first.union(&second);
        // Reconstructing right and bottom from a floating-point origin and
        // size can round an outer edge inward. Keep the ordinary insertion
        // whenever the reservation would not cover both clipped paths.
        if first.is_empty()
            || second.is_empty()
            || !separated
            || !finite_scene_bounds(&first)
            || !finite_scene_bounds(&second)
            || !finite_scene_bounds(&union)
            || union.right() < first.right().max(second.right())
            || union.bottom() < first.bottom().max(second.bottom())
        {
            for path in paths {
                self.insert_primitive(path);
            }
            return;
        }

        // One conservative reservation orders both disjoint paths relative to
        // surrounding primitives. Keep independent paint records and PathIds.
        let order = self
            .layer_stack
            .last()
            .copied()
            .unwrap_or_else(|| self.primitive_bounds.insert(union));
        for path in paths {
            self.append_primitive(Primitive::Path(path), order);
        }
    }

    /// Records that everything painted so far is the content identified by `id`,
    /// so a renderer may keep its pixels while later scenes carry the same `id`.
    ///
    /// Reserving the whole `viewport` orders all later drawing above the prefix.
    /// That adds constraints only between areas that do not overlap, so pixels
    /// are unchanged. The first prefix of a scene is kept.
    pub(crate) fn mark_unchanged_prefix(
        &mut self,
        viewport: Bounds<ScaledPixels>,
        id: UnchangedContentId,
    ) {
        self.end_ordered_primitive_group();
        // Platform surfaces can change without a repaint.
        if self.unchanged_prefix.is_some()
            || !self.layer_stack.is_empty()
            || !self.surfaces.is_empty()
            || self.len() == 0
        {
            return;
        }
        let end = self.primitive_bounds.insert(viewport);
        if end > self.max_order {
            self.unchanged_prefix = Some(UnchangedPrefix { id, end });
        }
    }

    /// Content that is unchanged since an earlier scene, drawn below the rest.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn unchanged_prefix(&self) -> Option<UnchangedPrefix> {
        self.unchanged_prefix
    }

    /// Identifies the finished scene, so a renderer may keep its pixels while
    /// it is shown again. Each drawn scene of a window needs its own `frame`.
    pub(crate) fn identify_drawn_frame(&mut self, frame: u64) {
        self.drawn_frame = Some(frame);
    }

    /// The bottommost content a renderer may keep: a prefix that later scenes
    /// share, or else the whole scene for when it is shown again.
    #[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
    pub(crate) fn retainable_content(&self) -> Option<UnchangedPrefix> {
        self.unchanged_prefix.or_else(|| {
            // Platform surfaces can change without a repaint.
            let drawn = self.drawn_frame.filter(|_| self.surfaces.is_empty())?;
            Some(UnchangedPrefix {
                id: UnchangedContentId { view: None, drawn },
                end: self.max_order.checked_add(1)?,
            })
        })
    }

    fn append_primitive(&mut self, mut primitive: Primitive, order: DrawOrder) {
        self.max_order = self.max_order.max(order);
        self.drawn_frame = None;
        // Drawing outside the viewport is not ordered above the prefix.
        if self
            .unchanged_prefix
            .is_some_and(|prefix| order <= prefix.end)
        {
            self.unchanged_prefix = None;
        }
        match &mut primitive {
            Primitive::Shadow(shadow) => {
                shadow.order = order;
                self.shadows.push(shadow.clone());
            }
            Primitive::Quad(quad) => {
                quad.order = order;
                self.quads.push(quad.clone());
            }
            Primitive::Path(path) => {
                path.order = order;
                path.id = PathId(self.paths.len());
                self.paths.push(path.clone());
            }
            Primitive::Underline(underline) => {
                underline.order = order;
                self.underlines.push(underline.clone());
            }
            Primitive::MonochromeSprite(sprite) => {
                sprite.order = order;
                self.monochrome_sprites.push(sprite.clone());
            }
            Primitive::PolychromeSprite(sprite) => {
                sprite.order = order;
                self.polychrome_sprites.push(sprite.clone());
            }
            Primitive::Surface(surface) => {
                surface.order = order;
                self.surfaces.push(surface.clone());
            }
        }
        self.paint_operations
            .push(PaintOperation::Primitive(primitive));
    }

    pub fn replay(&mut self, range: Range<usize>, prev_scene: &Scene) {
        self.end_ordered_primitive_group();
        if self.try_bulk_replay(range.clone(), prev_scene) {
            return;
        }
        self.replay_legacy(range, prev_scene);
    }

    // A cached subtree can retain its internal painter ordering. Reserving one
    // conservative union adds ordering constraints only between disjoint areas;
    // overlapping primitives and mixed-kind ties retain their original order.
    // Refused paths must not mutate any scene or bounds-tree state.
    fn try_bulk_replay(&mut self, range: Range<usize>, prev_scene: &Scene) -> bool {
        if !self.layer_stack.is_empty() {
            return false;
        }
        let Some(operations) = prev_scene.paint_operations.get(range.clone()) else {
            return false;
        };
        let preceding_boundaries = prev_scene
            .outer_layer_boundaries
            .partition_point(|end| *end <= range.start);
        if !preceding_boundaries.is_multiple_of(2)
            || prev_scene
                .unmatched_layer_end
                .is_some_and(|end| end <= range.start)
        {
            return false;
        }
        let mut depth = 0_usize;
        let mut envelope = None::<(Point<ScaledPixels>, Point<ScaledPixels>)>;
        let mut min_order = u32::MAX;
        let mut max_order = 0_u32;
        let mut visible = false;
        for operation in operations {
            let bounds = match operation {
                PaintOperation::Primitive(primitive) => {
                    if !finite_scene_bounds(primitive.bounds())
                        || !finite_scene_bounds(&primitive.content_mask().bounds)
                    {
                        return false;
                    }
                    let painted = primitive.painted_bounds();
                    if !finite_scene_bounds(&painted) {
                        return false;
                    }
                    let clipped = painted.intersect(&primitive.content_mask().bounds);
                    if clipped.is_empty() {
                        continue;
                    }
                    min_order = min_order.min(primitive.order());
                    max_order = max_order.max(primitive.order());
                    visible = true;
                    clipped
                }
                PaintOperation::StartLayer(bounds) => {
                    let Some(next) = depth.checked_add(1) else {
                        return false;
                    };
                    depth = next;
                    *bounds
                }
                PaintOperation::EndLayer => {
                    let Some(next) = depth.checked_sub(1) else {
                        return false;
                    };
                    depth = next;
                    continue;
                }
            };
            if !finite_scene_bounds(&bounds) {
                return false;
            }
            let bottom_right = bounds.bottom_right();
            envelope = Some(match envelope {
                Some((min, max)) => (min.min(&bounds.origin), max.max(&bottom_right)),
                None => (bounds.origin, bottom_right),
            });
        }
        if depth != 0 || !visible {
            return false;
        }
        let Some((min, max)) = envelope else {
            return false;
        };
        // Converting corners to an origin and size can round a far edge
        // inward. Such an envelope could hide an overlap from a later draw.
        let bounds = Bounds::from_corners(min, max);
        if !finite_scene_bounds(&bounds) || bounds.right() < max.x || bounds.bottom() < max.y {
            return false;
        }
        let span = max_order - min_order;
        let Some(base) = self.primitive_bounds.reserve(bounds, span) else {
            return false;
        };
        // All eligibility and overflow checks precede the reservation. Every
        // visible order lies in [min_order, max_order], so this addition fits.
        for operation in operations {
            match operation {
                PaintOperation::Primitive(primitive) => {
                    if !primitive
                        .painted_bounds()
                        .intersect(&primitive.content_mask().bounds)
                        .is_empty()
                    {
                        self.append_primitive(
                            primitive.clone(),
                            base + (primitive.order() - min_order),
                        );
                    }
                }
                PaintOperation::StartLayer(bounds) => {
                    self.record_layer_start(*bounds, depth == 0);
                    depth += 1;
                }
                PaintOperation::EndLayer => {
                    depth -= 1;
                    self.record_layer_end(depth == 0);
                }
            }
        }
        true
    }

    fn replay_legacy(&mut self, range: Range<usize>, prev_scene: &Scene) {
        for operation in &prev_scene.paint_operations[range] {
            match operation {
                PaintOperation::Primitive(primitive) => self.insert_primitive(primitive.clone()),
                PaintOperation::StartLayer(bounds) => self.push_layer(*bounds),
                PaintOperation::EndLayer => self.pop_layer(),
            }
        }
    }

    pub fn finish(&mut self) {
        self.end_ordered_primitive_group();
        self.shadows.sort_by_key(|shadow| shadow.order);
        self.quads.sort_by_key(|quad| quad.order);
        self.paths.sort_by_key(|path| path.order);
        self.underlines.sort_by_key(|underline| underline.order);
        self.monochrome_sprites
            .sort_by_key(|sprite| (sprite.order, sprite.tile.tile_id));
        self.polychrome_sprites
            .sort_by_key(|sprite| (sprite.order, sprite.tile.tile_id));
        self.surfaces.sort_by_key(|surface| surface.order);
    }

    /// Paths with draw orders in `orders` that can each be rasterized in one pass.
    /// Leaves out path batches that do not touch `damage`, if there is any.
    ///
    /// Renderers rasterize paths into an intermediate texture and copy each
    /// batch out of it. Consecutive batches share the texture until the pixels
    /// one batch copies overlap those of an earlier batch in the same pass.
    #[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
    pub(crate) fn path_passes(
        &self,
        orders: &Range<DrawOrder>,
        damage: Option<&[PixelArea]>,
    ) -> Vec<PathPass> {
        let mut passes: Vec<PathPass> = Vec::new();
        let mut occupied: Vec<PixelArea> = Vec::new();
        let mut end = self.paths.partition_point(|path| path.order < orders.start);
        for batch in self.batches_in(orders) {
            let PrimitiveBatch::Paths(paths) = batch else {
                continue;
            };
            let start = end;
            end += paths.len();
            if !batch.touches(damage) {
                continue;
            }
            let areas: Vec<_> = path_copy_bounds(paths).map(PixelArea::covering).collect();
            let shares_pass = areas.len().saturating_mul(occupied.len())
                <= MAX_PATH_AREA_COMPARISONS
                && areas
                    .iter()
                    .all(|area| occupied.iter().all(|other| area.is_disjoint(other)));
            match passes.last_mut() {
                Some(pass) if shares_pass => {
                    pass.batches += 1;
                    match pass.paths.last_mut() {
                        Some(range) if range.end == start => range.end = end,
                        _ => pass.paths.push(start..end),
                    }
                }
                _ => {
                    passes.push(PathPass {
                        batches: 1,
                        paths: SmallVec::from_iter([start..end]),
                    });
                    occupied.clear();
                }
            }
            occupied.extend(areas);
        }
        passes
    }

    /// Fingerprints what `content` draws in each tile of a window with the given
    /// size in pixels. Returns `None` if a primitive has no finite place.
    #[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
    pub(crate) fn tile_fingerprints(
        &self,
        content: UnchangedPrefix,
        width: u32,
        height: u32,
    ) -> Option<TileFingerprints> {
        let mut tiles = TileFingerprints::new(width, height);
        self.fingerprint_batches(&mut tiles, 0..content.end, content.id.drawn)?;
        Some(tiles)
    }

    /// Adds what the scene draws after `content` to the fingerprints of that
    /// content, for the pixels of the whole window. `drawn` must differ in every
    /// frame. Returns `None` if a primitive has no finite place.
    #[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
    pub(crate) fn window_fingerprints(
        &self,
        content: UnchangedPrefix,
        content_tiles: &TileFingerprints,
        drawn: u64,
    ) -> Option<TileFingerprints> {
        let mut tiles = content_tiles.clone();
        self.fingerprint_batches(&mut tiles, content.end..ALL_DRAW_ORDERS.end, drawn)?;
        Some(tiles)
    }

    /// An atlas can reuse the place of a dropped image for another one, so
    /// images count as changed whenever they are painted again. `painted` says
    /// when that was.
    fn fingerprint_batches(
        &self,
        tiles: &mut TileFingerprints,
        orders: Range<DrawOrder>,
        painted: u64,
    ) -> Option<()> {
        for batch in self.batches_in(&orders) {
            match batch {
                PrimitiveBatch::Shadows(shadows) => tiles.extend(shadows, 0)?,
                PrimitiveBatch::Quads(quads) => tiles.extend(quads, 1)?,
                PrimitiveBatch::Paths(paths) => tiles.extend(paths, 2)?,
                PrimitiveBatch::Underlines(underlines) => tiles.extend(underlines, 3)?,
                PrimitiveBatch::MonochromeSprites { sprites, .. } => tiles.extend(sprites, 4)?,
                PrimitiveBatch::PolychromeSprites { sprites, .. } => {
                    tiles.extend(sprites, painted.wrapping_add(5))?
                }
                PrimitiveBatch::Surfaces(_) => return None,
            }
        }
        Some(())
    }

    /// Places the areas covered by the path batches in `orders` side by side in
    /// a texture of the given size, so that one small pass rasterizes them all.
    /// Returns `None` if there are no paths, too many, or they do not fit.
    #[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
    pub(crate) fn pack_paths(
        &self,
        orders: &Range<DrawOrder>,
        width: u32,
        height: u32,
    ) -> Option<PackedPaths> {
        let paths = primitives_in(&self.paths, orders, |path| path.order);
        if paths.is_empty() || paths.len() > MAX_PACKED_PATHS {
            return None;
        }
        // Paths of one batch that touch the same pixels must stay together,
        // because each is copied with everything the batch drew in its bounds.
        let mut areas: Vec<PixelArea> = Vec::new();
        let mut area_of_path = Vec::with_capacity(paths.len());
        let mut batch_ranges = Vec::new();
        for batch in self.batches_in(orders) {
            let PrimitiveBatch::Paths(batch) = batch else {
                continue;
            };
            let first_area = areas.len();
            for path in batch {
                let mut area = PixelArea::covering(path.clipped_bounds());
                if !area.is_finite() {
                    return None;
                }
                // Growing an area can make it touch one it was apart from.
                while let Some(index) =
                    (first_area..areas.len()).find(|index| !areas[*index].is_disjoint(&area))
                {
                    area = area.union(&areas.swap_remove(index));
                }
                areas.push(area);
            }
            for path in batch {
                let area = PixelArea::covering(path.clipped_bounds());
                area_of_path.push(
                    (first_area..areas.len()).find(|index| !areas[*index].is_disjoint(&area))?,
                );
            }
            batch_ranges.push((batch, first_area..areas.len()));
        }

        let offsets = pack_areas(&areas, width as f32, height as f32)?;
        let mut copies = Vec::with_capacity(batch_ranges.len());
        let mut path_index = 0;
        for (batch, batch_areas) in batch_ranges {
            let batch_paths = &area_of_path[path_index..path_index + batch.len()];
            path_index += batch.len();
            let same_order = batch.first()?.order == batch.last()?.order;
            copies.push(
                batch_areas
                    .map(|area| PackedCopy {
                        offset: offsets[area],
                        // As in `path_copy_bounds`, copy each pixel once.
                        bounds: if same_order {
                            batch
                                .iter()
                                .zip(batch_paths)
                                .filter(|(_, path_area)| **path_area == area)
                                .map(|(path, _)| path.clipped_bounds())
                                .collect()
                        } else {
                            vec![areas[area].bounds()]
                        },
                    })
                    .collect(),
            );
        }
        Some(PackedPaths {
            path_offsets: area_of_path.iter().map(|area| offsets[*area]).collect(),
            copies,
        })
    }

    // Blade draws ranges of draw orders instead.
    #[allow(dead_code)]
    pub(crate) fn batches(&self) -> impl Iterator<Item = PrimitiveBatch<'_>> {
        self.batches_in(&ALL_DRAW_ORDERS)
    }

    /// Batches of the primitives whose draw orders are in `orders`.
    #[cfg_attr(
        all(
            any(target_os = "linux", target_os = "freebsd"),
            not(any(feature = "x11", feature = "wayland"))
        ),
        allow(dead_code)
    )]
    pub(crate) fn batches_in(
        &self,
        orders: &Range<DrawOrder>,
    ) -> impl Iterator<Item = PrimitiveBatch<'_>> {
        let shadows = primitives_in(&self.shadows, orders, |primitive| primitive.order);
        let quads = primitives_in(&self.quads, orders, |primitive| primitive.order);
        let paths = primitives_in(&self.paths, orders, |primitive| primitive.order);
        let underlines = primitives_in(&self.underlines, orders, |primitive| primitive.order);
        let monochrome_sprites = primitives_in(&self.monochrome_sprites, orders, |primitive| {
            primitive.order
        });
        let polychrome_sprites = primitives_in(&self.polychrome_sprites, orders, |primitive| {
            primitive.order
        });
        let surfaces = primitives_in(&self.surfaces, orders, |primitive| primitive.order);
        BatchIterator {
            shadows,
            shadows_start: 0,
            shadows_iter: shadows.iter().peekable(),
            quads,
            quads_start: 0,
            quads_iter: quads.iter().peekable(),
            paths,
            paths_start: 0,
            paths_iter: paths.iter().peekable(),
            underlines,
            underlines_start: 0,
            underlines_iter: underlines.iter().peekable(),
            monochrome_sprites,
            monochrome_sprites_start: 0,
            monochrome_sprites_iter: monochrome_sprites.iter().peekable(),
            polychrome_sprites,
            polychrome_sprites_start: 0,
            polychrome_sprites_iter: polychrome_sprites.iter().peekable(),
            surfaces,
            surfaces_start: 0,
            surfaces_iter: surfaces.iter().peekable(),
        }
    }
}

fn primitives_in<'a, T>(
    primitives: &'a [T],
    orders: &Range<DrawOrder>,
    order: impl Fn(&T) -> DrawOrder,
) -> &'a [T] {
    let start = primitives.partition_point(|primitive| order(primitive) < orders.start);
    let end = primitives.partition_point(|primitive| order(primitive) < orders.end);
    &primitives[start..end]
}

/// Identifies content that stays the same until it is painted again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct UnchangedContentId {
    /// The view that painted the content, or none for a whole scene.
    pub(crate) view: Option<EntityId>,
    /// Frame generation in which the content was painted.
    pub(crate) drawn: u64,
}

#[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
impl UnchangedContentId {
    /// Frames that must show the content before a renderer stores it. Storing
    /// adds a window-sized copy. A scene drawn at half the display rate is
    /// shown twice in a row without settling, so a whole scene waits longer.
    fn frames_before_storing(self) -> u32 {
        if self.view.is_some() { 1 } else { 2 }
    }
}

/// The primitives with draw orders below `end` are the content named by `id`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct UnchangedPrefix {
    pub(crate) id: UnchangedContentId,
    pub(crate) end: DrawOrder,
}

/// Path batches that can be rasterized together.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
pub(crate) struct PathPass {
    pub(crate) batches: usize,
    /// Slices of the scene's paths.
    pub(crate) paths: SmallVec<[Range<usize>; 1]>,
}

/// Adds everything that affects a primitive's pixels to a fingerprint, except
/// its draw order. Orders shift when unrelated content changes, and the sequence
/// of the fingerprints already covers them.
trait Fingerprint {
    /// Whole pixels the primitive may touch.
    fn painted_area(&self) -> PixelArea;
    fn write(&self, hasher: &mut FxHasher);
}

fn write_scaled(hasher: &mut FxHasher, values: impl IntoIterator<Item = ScaledPixels>) {
    for value in values {
        hasher.write_u32(value.0.to_bits());
    }
}

fn write_bounds(hasher: &mut FxHasher, bounds: &Bounds<ScaledPixels>) {
    let Bounds { origin, size } = bounds;
    write_scaled(hasher, [origin.x, origin.y, size.width, size.height]);
}

fn write_corners(hasher: &mut FxHasher, corners: &Corners<ScaledPixels>) {
    let Corners {
        top_left,
        top_right,
        bottom_right,
        bottom_left,
    } = corners;
    write_scaled(hasher, [*top_left, *top_right, *bottom_right, *bottom_left]);
}

fn write_color(hasher: &mut FxHasher, color: &Hsla) {
    let Hsla { h, s, l, a } = color;
    for value in [h, s, l, a] {
        hasher.write_u32(value.to_bits());
    }
}

fn write_background(hasher: &mut FxHasher, background: &Background) {
    hasher.write_u32(background.tag as u32);
    hasher.write_u32(background.color_space as u32);
    write_color(hasher, &background.solid);
    hasher.write_u32(background.gradient_angle_or_pattern_height.to_bits());
    for stop in &background.colors {
        write_color(hasher, &stop.color);
        hasher.write_u32(stop.percentage.to_bits());
    }
}

fn write_tile(hasher: &mut FxHasher, tile: &AtlasTile) {
    let AtlasTile {
        texture_id,
        tile_id,
        padding,
        bounds: Bounds { origin, size },
    } = tile;
    texture_id.hash(hasher);
    hasher.write_u32(tile_id.0);
    hasher.write_u32(*padding);
    for value in [origin.x, origin.y, size.width, size.height] {
        hasher.write_i32(value.0);
    }
}

impl Fingerprint for Shadow {
    fn painted_area(&self) -> PixelArea {
        // The shader draws the blur outside the bounds.
        let blur = self.bounds.dilate(self.blur_radius * 3.0);
        PixelArea::covering(blur.intersect(&self.content_mask.bounds))
    }

    fn write(&self, hasher: &mut FxHasher) {
        let Self {
            order: _,
            blur_radius,
            bounds,
            corner_radii,
            content_mask,
            color,
        } = self;
        write_scaled(hasher, [*blur_radius]);
        write_bounds(hasher, bounds);
        write_corners(hasher, corner_radii);
        write_bounds(hasher, &content_mask.bounds);
        write_color(hasher, color);
    }
}

impl Fingerprint for Quad {
    fn painted_area(&self) -> PixelArea {
        PixelArea::covering(self.bounds.intersect(&self.content_mask.bounds))
    }

    fn write(&self, hasher: &mut FxHasher) {
        let Self {
            order: _,
            border_style,
            bounds,
            content_mask,
            background,
            border_color,
            corner_radii,
            border_widths,
        } = self;
        border_style.hash(hasher);
        write_bounds(hasher, bounds);
        write_bounds(hasher, &content_mask.bounds);
        write_background(hasher, background);
        write_color(hasher, border_color);
        write_corners(hasher, corner_radii);
        let Edges {
            top,
            right,
            bottom,
            left,
        } = border_widths;
        write_scaled(hasher, [*top, *right, *bottom, *left]);
    }
}

impl Fingerprint for Path<ScaledPixels> {
    fn painted_area(&self) -> PixelArea {
        PixelArea::covering(self.clipped_bounds())
    }

    fn write(&self, hasher: &mut FxHasher) {
        write_bounds(hasher, &self.bounds);
        write_bounds(hasher, &self.content_mask.bounds);
        write_background(hasher, &self.color);
        for vertex in self.vertices.iter() {
            let position = vertex.xy_position;
            write_scaled(hasher, [position.x, position.y]);
            hasher.write_u32(vertex.st_position.x.to_bits());
            hasher.write_u32(vertex.st_position.y.to_bits());
        }
    }
}

impl Fingerprint for Underline {
    fn painted_area(&self) -> PixelArea {
        PixelArea::covering(self.bounds.intersect(&self.content_mask.bounds))
    }

    fn write(&self, hasher: &mut FxHasher) {
        let Self {
            order: _,
            pad: _,
            bounds,
            content_mask,
            color,
            thickness,
            wavy,
        } = self;
        write_bounds(hasher, bounds);
        write_bounds(hasher, &content_mask.bounds);
        write_color(hasher, color);
        write_scaled(hasher, [*thickness]);
        hasher.write_u32(*wavy);
    }
}

impl Fingerprint for MonochromeSprite {
    fn painted_area(&self) -> PixelArea {
        PixelArea::covering(self.painted_bounds().intersect(&self.content_mask.bounds))
    }

    fn write(&self, hasher: &mut FxHasher) {
        let Self {
            order: _,
            pad: _,
            bounds,
            content_mask,
            color,
            tile,
            transformation,
        } = self;
        write_bounds(hasher, bounds);
        write_bounds(hasher, &content_mask.bounds);
        write_color(hasher, color);
        write_tile(hasher, tile);
        let [x, y] = transformation.rotation_scale;
        for value in x.into_iter().chain(y).chain(transformation.translation) {
            hasher.write_u32(value.to_bits());
        }
    }
}

impl Fingerprint for PolychromeSprite {
    fn painted_area(&self) -> PixelArea {
        PixelArea::covering(self.bounds.intersect(&self.content_mask.bounds))
    }

    fn write(&self, hasher: &mut FxHasher) {
        let Self {
            order: _,
            pad: _,
            grayscale,
            opacity,
            bounds,
            content_mask,
            corner_radii,
            tile,
        } = self;
        hasher.write_u32(u32::from(*grayscale));
        hasher.write_u32(opacity.to_bits());
        write_bounds(hasher, bounds);
        write_bounds(hasher, &content_mask.bounds);
        write_corners(hasher, corner_radii);
        write_tile(hasher, tile);
    }
}

/// What a scene draws in each square tile of a window, in drawing sequence.
/// Tiles with equal fingerprints have equal pixels.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TileFingerprints {
    width: u32,
    height: u32,
    columns: usize,
    tiles: Vec<u64>,
}

#[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
impl TileFingerprints {
    fn new(width: u32, height: u32) -> Self {
        let columns = width.div_ceil(DAMAGE_TILE_SIZE) as usize;
        let rows = height.div_ceil(DAMAGE_TILE_SIZE) as usize;
        Self {
            width,
            height,
            columns,
            tiles: vec![0; columns * rows],
        }
    }

    fn extend(&mut self, primitives: &[impl Fingerprint], kind: u64) -> Option<()> {
        let tile = |edge: f32| (edge.max(0.0) / DAMAGE_TILE_SIZE as f32) as usize;
        for primitive in primitives {
            let area = primitive.painted_area();
            if !area.is_finite() {
                return None;
            }
            if area.is_empty() {
                continue;
            }
            let mut hasher = FxHasher::default();
            hasher.write_u64(kind);
            primitive.write(&mut hasher);
            let fingerprint = hasher.finish();
            let columns = tile(area.left)..(tile(area.right - 1.0) + 1).min(self.columns);
            let rows = tile(area.top)..tile(area.bottom - 1.0) + 1;
            if area.right <= 0.0 || area.bottom <= 0.0 || columns.is_empty() {
                continue;
            }
            for row in self
                .tiles
                .chunks_exact_mut(self.columns)
                .take(rows.end)
                .skip(rows.start)
            {
                for tile in &mut row[columns.clone()] {
                    *tile =
                        (tile.rotate_left(23) ^ fingerprint).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                }
            }
        }
        Some(())
    }

    /// The smallest area inside `within` that covers every difference from
    /// `before`, if there is any. The edges of `within` must lie on tile edges or
    /// on the edge of the window, and both must be of the same window size.
    #[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
    pub(crate) fn change_within(&self, before: &Self, within: &PixelArea) -> Option<PixelArea> {
        let tile = |edge: f32| (edge / DAMAGE_TILE_SIZE as f32).ceil() as usize;
        let columns = tile(within.left)..tile(within.right);
        let mut changed: Option<(Range<usize>, Range<usize>)> = None;
        for row in tile(within.top)..tile(within.bottom) {
            for column in columns.clone() {
                let index = row * self.columns + column;
                if self.tiles.get(index) == before.tiles.get(index) {
                    continue;
                }
                let here = (column..column + 1, row..row + 1);
                changed = Some(match changed {
                    Some((columns, rows)) => (join(&columns, &here.0), join(&rows, &here.1)),
                    None => here,
                });
            }
        }
        changed.map(|(columns, rows)| self.pixels_of(&columns, &rows))
    }

    fn pixels_of(&self, columns: &Range<usize>, rows: &Range<usize>) -> PixelArea {
        let edge =
            |tile: usize, limit: u32| (tile as f32 * DAMAGE_TILE_SIZE as f32).min(limit as f32);
        PixelArea {
            left: edge(columns.start, self.width),
            top: edge(rows.start, self.height),
            right: edge(columns.end, self.width),
            bottom: edge(rows.end, self.height),
        }
    }

    /// Separate areas that cover every tile that differs from `picture`, or
    /// `None` if redrawing them would not be worth it.
    fn damage_since(&self, picture: &Self) -> Option<Vec<PixelArea>> {
        if (self.width, self.height) != (picture.width, picture.height) {
            return None;
        }
        // Tile ranges as columns and rows.
        let mut areas: Vec<(Range<usize>, Range<usize>)> = Vec::new();
        for (row, (tiles, before)) in self
            .tiles
            .chunks_exact(self.columns.max(1))
            .zip(picture.tiles.chunks_exact(self.columns.max(1)))
            .enumerate()
        {
            let mut column = 0;
            while column < self.columns {
                let start = column;
                while column < self.columns && tiles[column] != before[column] {
                    column += 1;
                }
                if column == start {
                    column += 1;
                    continue;
                }
                match areas
                    .iter_mut()
                    .find(|(columns, rows)| *columns == (start..column) && rows.end == row)
                {
                    Some((_, rows)) => rows.end = row + 1,
                    None => areas.push((start..column, row..row + 1)),
                }
            }
        }
        if areas.len() > MAX_DAMAGE_AREAS {
            // Join whole bands of rows, because areas must not overlap.
            let mut bands: Vec<(Range<usize>, Range<usize>)> = Vec::new();
            areas.sort_by_key(|(_, rows)| rows.start);
            for (columns, rows) in areas {
                match bands.last_mut() {
                    Some((band_columns, band_rows)) if rows.start < band_rows.end => {
                        *band_columns = join(band_columns, &columns);
                        *band_rows = join(band_rows, &rows);
                    }
                    _ => bands.push((columns, rows)),
                }
            }
            while bands.len() > MAX_DAMAGE_AREAS {
                bands = bands
                    .chunks(2)
                    .map(|pair| {
                        let (first, last) = (&pair[0], &pair[pair.len() - 1]);
                        (join(&first.0, &last.0), join(&first.1, &last.1))
                    })
                    .collect();
            }
            areas = bands;
        }
        let damaged: usize = areas
            .iter()
            .map(|(columns, rows)| columns.len() * rows.len())
            .sum();
        if damaged * 2 > self.tiles.len() {
            return None;
        }
        Some(
            areas
                .iter()
                .map(|(columns, rows)| self.pixels_of(columns, rows))
                .collect(),
        )
    }
}

fn join(a: &Range<usize>, b: &Range<usize>) -> Range<usize> {
    a.start.min(b.start)..a.end.max(b.end)
}

/// How a renderer draws the retainable content of one frame.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
pub(crate) enum PrefixPicture {
    /// Draw its primitives as usual.
    Draw,
    /// Draw its primitives into the retained picture, then copy that.
    Store,
    /// Redraw these separate areas of the retained picture, then copy that.
    Redraw(Vec<PixelArea>),
    /// Copy the retained picture.
    Reuse,
}

/// Content and, if known, what it draws where.
type FingerprintedContent = (UnchangedContentId, Option<Arc<TileFingerprints>>);

/// Decides when a renderer's single retained picture is worth its cost.
#[derive(Default)]
#[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
pub(crate) struct PrefixPictureCache {
    previous: Option<FingerprintedContent>,
    /// Frames in a row that showed `previous`.
    shown_frames: u32,
    stored: Option<FingerprintedContent>,
    unused_frames: u32,
}

#[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
impl PrefixPictureCache {
    /// A small change redraws only its area of the picture. Otherwise storing
    /// costs a window-sized copy, so wait until the content settles: until it
    /// changes little, or several frames in a row show it. Content that keeps
    /// changing in most of the window is never stored.
    ///
    /// `fingerprints` is called only for content that differs from both the
    /// picture and the previous frame.
    pub(crate) fn next_frame(
        &mut self,
        id: Option<UnchangedContentId>,
        fingerprints: impl FnOnce() -> Option<TileFingerprints>,
    ) -> PrefixPicture {
        let same_id = |content: &Option<FingerprintedContent>| {
            content.as_ref().map(|(content, _)| *content) == id
        };
        let mut settled = false;
        if !same_id(&self.previous) {
            self.shown_frames = 0;
            let content = id.map(|id| {
                let tiles = match &self.stored {
                    Some((stored, tiles)) if *stored == id => tiles.clone(),
                    _ => fingerprints().map(Arc::new),
                };
                (id, tiles)
            });
            settled = damage(&content, &self.previous).is_some();
            self.previous = content;
        }
        let shown_before = self.shown_frames;
        self.shown_frames = self.shown_frames.saturating_add(1);
        let Some(id) = id else {
            return self.draw_without_picture();
        };
        let picture = if same_id(&self.stored) {
            PrefixPicture::Reuse
        } else if let Some(areas) = damage(&self.previous, &self.stored) {
            if areas.is_empty() {
                PrefixPicture::Reuse
            } else {
                PrefixPicture::Redraw(areas)
            }
        } else if settled || shown_before >= id.frames_before_storing() {
            PrefixPicture::Store
        } else {
            return self.draw_without_picture();
        };
        self.unused_frames = 0;
        self.stored.clone_from(&self.previous);
        picture
    }

    fn draw_without_picture(&mut self) -> PrefixPicture {
        self.unused_frames = self.unused_frames.saturating_add(1);
        if self.unused_frames >= MAX_UNUSED_PICTURE_FRAMES {
            self.stored = None;
        }
        PrefixPicture::Draw
    }

    /// What the retained picture shows, if that is known.
    pub(crate) fn picture_fingerprints(&self) -> Option<&TileFingerprints> {
        self.stored.as_ref()?.1.as_deref()
    }

    /// Whether the picture may still be reused, so its memory must be kept.
    pub(crate) fn holds_picture(&self) -> bool {
        self.stored.is_some()
    }
}

#[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
impl DrawStats {
    /// Counts one frame. `previous` is the content of the frame before it.
    pub(crate) fn count_frame(
        &mut self,
        picture: &PrefixPicture,
        content: Option<UnchangedContentId>,
        previous: Option<UnchangedContentId>,
    ) {
        self.frames += 1;
        self.repaints += u64::from(content != previous);
        self.uncached += u64::from(content.is_none_or(|content| content.view.is_none()));
        match picture {
            PrefixPicture::Draw => self.picture_draws += 1,
            PrefixPicture::Store => self.picture_stores += 1,
            PrefixPicture::Redraw(areas) => {
                self.picture_redraws += 1;
                self.redrawn_pixels += areas.iter().map(PixelArea::pixels).sum::<u64>();
            }
            PrefixPicture::Reuse => self.picture_reuses += 1,
        }
    }
}

/// Areas to redraw to turn `before` into `after`, if they are small and known.
fn damage(
    after: &Option<FingerprintedContent>,
    before: &Option<FingerprintedContent>,
) -> Option<Vec<PixelArea>> {
    let (_, after) = after.as_ref()?;
    let (_, before) = before.as_ref()?;
    after.as_ref()?.damage_since(before.as_ref()?)
}

/// Areas a renderer copies from the intermediate texture for one path batch.
///
/// Each pixel must be copied once, in case of transparent paths. Paths with the
/// same draw order are disjoint, so each is copied individually. A batch that
/// combines draw orders needs one copy of the area spanning all its paths.
#[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
pub(crate) fn path_copy_bounds(
    paths: &[Path<ScaledPixels>],
) -> impl Iterator<Item = Bounds<ScaledPixels>> + '_ {
    let same_order = paths.first().map(|path| path.order) == paths.last().map(|path| path.order);
    let spanning = (!same_order)
        .then(|| {
            paths
                .iter()
                .map(Path::clipped_bounds)
                .reduce(|spanning, bounds| spanning.union(&bounds))
        })
        .flatten();
    let individual = if same_order { paths } else { &[] };
    individual.iter().map(Path::clipped_bounds).chain(spanning)
}

/// Where to rasterize path batches in a texture smaller than the window.
#[derive(Debug)]
#[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
pub(crate) struct PackedPaths {
    /// Whole-pixel distance from window to texture, for each path in order.
    pub(crate) path_offsets: Vec<Point<ScaledPixels>>,
    /// The copies that draw each path batch, in batch order.
    pub(crate) copies: Vec<Vec<PackedCopy>>,
}

/// Areas of the window to copy from the texture at one offset.
#[derive(Debug)]
#[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
pub(crate) struct PackedCopy {
    pub(crate) offset: Point<ScaledPixels>,
    pub(crate) bounds: Vec<Bounds<ScaledPixels>>,
}

/// Places areas on shelves, tallest first, and returns each area's offset.
fn pack_areas(areas: &[PixelArea], width: f32, height: f32) -> Option<Vec<Point<ScaledPixels>>> {
    let mut tallest_first: Vec<_> = (0..areas.len()).collect();
    tallest_first.sort_by(|a, b| areas[*b].height().total_cmp(&areas[*a].height()));
    let mut offsets = vec![Point::default(); areas.len()];
    let (mut x, mut shelf_top, mut shelf_bottom) = (0.0, 0.0, 0.0);
    for index in tallest_first {
        let area = &areas[index];
        if x > 0.0 && x + area.width() > width {
            x = 0.0;
            shelf_top = shelf_bottom + PACKED_AREA_GAP;
        }
        if x + area.width() > width || shelf_top + area.height() > height {
            return None;
        }
        offsets[index] = point(
            ScaledPixels(x - area.left),
            ScaledPixels(shelf_top - area.top),
        );
        shelf_bottom = f32::max(shelf_bottom, shelf_top + area.height());
        x += area.width() + PACKED_AREA_GAP;
    }
    Some(offsets)
}

/// Whole pixels touched by a primitive.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PixelArea {
    pub(crate) left: f32,
    pub(crate) top: f32,
    pub(crate) right: f32,
    pub(crate) bottom: f32,
}

impl PixelArea {
    fn covering(bounds: Bounds<ScaledPixels>) -> Self {
        Self {
            left: bounds.left().0.floor(),
            top: bounds.top().0.floor(),
            right: bounds.right().0.ceil(),
            bottom: bounds.bottom().0.ceil(),
        }
    }

    pub(crate) fn width(&self) -> f32 {
        self.right - self.left
    }

    pub(crate) fn height(&self) -> f32 {
        self.bottom - self.top
    }

    pub(crate) fn pixels(&self) -> u64 {
        (self.width() * self.height()) as u64
    }

    fn is_empty(&self) -> bool {
        self.width() <= 0.0 || self.height() <= 0.0
    }

    fn is_finite(&self) -> bool {
        self.width().is_finite() && self.height().is_finite()
    }

    fn union(&self, other: &Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    pub(crate) fn bounds(&self) -> Bounds<ScaledPixels> {
        Bounds {
            origin: point(ScaledPixels(self.left), ScaledPixels(self.top)),
            size: Size {
                width: ScaledPixels(self.width()),
                height: ScaledPixels(self.height()),
            },
        }
    }

    /// Non-finite edges compare false, so such areas never share a pass.
    pub(crate) fn is_disjoint(&self, other: &Self) -> bool {
        self.right <= other.left
            || other.right <= self.left
            || self.bottom <= other.top
            || other.bottom <= self.top
    }
}

fn finite_scene_bounds(bounds: &Bounds<ScaledPixels>) -> bool {
    let values = [
        bounds.origin.x.0,
        bounds.origin.y.0,
        bounds.size.width.0,
        bounds.size.height.0,
        bounds.right().0,
        bounds.bottom().0,
    ];
    values.into_iter().all(f32::is_finite)
        && bounds.size.width.0 >= 0.0
        && bounds.size.height.0 >= 0.0
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Default)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
pub(crate) enum PrimitiveKind {
    Shadow,
    #[default]
    Quad,
    Path,
    Underline,
    MonochromeSprite,
    PolychromeSprite,
    Surface,
}

pub(crate) enum PaintOperation {
    Primitive(Primitive),
    StartLayer(Bounds<ScaledPixels>),
    EndLayer,
}

#[derive(Clone)]
pub(crate) enum Primitive {
    Shadow(Shadow),
    Quad(Quad),
    Path(Path<ScaledPixels>),
    Underline(Underline),
    MonochromeSprite(MonochromeSprite),
    PolychromeSprite(PolychromeSprite),
    Surface(PaintSurface),
}

impl Primitive {
    fn order(&self) -> DrawOrder {
        match self {
            Primitive::Shadow(value) => value.order,
            Primitive::Quad(value) => value.order,
            Primitive::Path(value) => value.order,
            Primitive::Underline(value) => value.order,
            Primitive::MonochromeSprite(value) => value.order,
            Primitive::PolychromeSprite(value) => value.order,
            Primitive::Surface(value) => value.order,
        }
    }
    pub fn bounds(&self) -> &Bounds<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &shadow.bounds,
            Primitive::Quad(quad) => &quad.bounds,
            Primitive::Path(path) => &path.bounds,
            Primitive::Underline(underline) => &underline.bounds,
            Primitive::MonochromeSprite(sprite) => &sprite.bounds,
            Primitive::PolychromeSprite(sprite) => &sprite.bounds,
            Primitive::Surface(surface) => &surface.bounds,
        }
    }

    fn painted_bounds(&self) -> Bounds<ScaledPixels> {
        if let Self::MonochromeSprite(sprite) = self {
            return sprite.painted_bounds();
        }
        *self.bounds()
    }

    pub fn content_mask(&self) -> &ContentMask<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &shadow.content_mask,
            Primitive::Quad(quad) => &quad.content_mask,
            Primitive::Path(path) => &path.content_mask,
            Primitive::Underline(underline) => &underline.content_mask,
            Primitive::MonochromeSprite(sprite) => &sprite.content_mask,
            Primitive::PolychromeSprite(sprite) => &sprite.content_mask,
            Primitive::Surface(surface) => &surface.content_mask,
        }
    }
}

#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
struct BatchIterator<'a> {
    shadows: &'a [Shadow],
    shadows_start: usize,
    shadows_iter: Peekable<slice::Iter<'a, Shadow>>,
    quads: &'a [Quad],
    quads_start: usize,
    quads_iter: Peekable<slice::Iter<'a, Quad>>,
    paths: &'a [Path<ScaledPixels>],
    paths_start: usize,
    paths_iter: Peekable<slice::Iter<'a, Path<ScaledPixels>>>,
    underlines: &'a [Underline],
    underlines_start: usize,
    underlines_iter: Peekable<slice::Iter<'a, Underline>>,
    monochrome_sprites: &'a [MonochromeSprite],
    monochrome_sprites_start: usize,
    monochrome_sprites_iter: Peekable<slice::Iter<'a, MonochromeSprite>>,
    polychrome_sprites: &'a [PolychromeSprite],
    polychrome_sprites_start: usize,
    polychrome_sprites_iter: Peekable<slice::Iter<'a, PolychromeSprite>>,
    surfaces: &'a [PaintSurface],
    surfaces_start: usize,
    surfaces_iter: Peekable<slice::Iter<'a, PaintSurface>>,
}

impl<'a> Iterator for BatchIterator<'a> {
    type Item = PrimitiveBatch<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut orders_and_kinds = [
            (
                self.shadows_iter.peek().map(|s| s.order),
                PrimitiveKind::Shadow,
            ),
            (self.quads_iter.peek().map(|q| q.order), PrimitiveKind::Quad),
            (self.paths_iter.peek().map(|q| q.order), PrimitiveKind::Path),
            (
                self.underlines_iter.peek().map(|u| u.order),
                PrimitiveKind::Underline,
            ),
            (
                self.monochrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::MonochromeSprite,
            ),
            (
                self.polychrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::PolychromeSprite,
            ),
            (
                self.surfaces_iter.peek().map(|s| s.order),
                PrimitiveKind::Surface,
            ),
        ];
        orders_and_kinds.sort_by_key(|(order, kind)| (order.unwrap_or(u32::MAX), *kind));

        let first = orders_and_kinds[0];
        let second = orders_and_kinds[1];
        let (batch_kind, max_order_and_kind) = if first.0.is_some() {
            (first.1, (second.0.unwrap_or(u32::MAX), second.1))
        } else {
            return None;
        };

        match batch_kind {
            PrimitiveKind::Shadow => {
                let shadows_start = self.shadows_start;
                let mut shadows_end = shadows_start + 1;
                self.shadows_iter.next();
                while self
                    .shadows_iter
                    .next_if(|shadow| (shadow.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    shadows_end += 1;
                }
                self.shadows_start = shadows_end;
                Some(PrimitiveBatch::Shadows(
                    &self.shadows[shadows_start..shadows_end],
                ))
            }
            PrimitiveKind::Quad => {
                let quads_start = self.quads_start;
                let mut quads_end = quads_start + 1;
                self.quads_iter.next();
                while self
                    .quads_iter
                    .next_if(|quad| (quad.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    quads_end += 1;
                }
                self.quads_start = quads_end;
                Some(PrimitiveBatch::Quads(&self.quads[quads_start..quads_end]))
            }
            PrimitiveKind::Path => {
                let paths_start = self.paths_start;
                let mut paths_end = paths_start + 1;
                self.paths_iter.next();
                while self
                    .paths_iter
                    .next_if(|path| (path.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    paths_end += 1;
                }
                self.paths_start = paths_end;
                Some(PrimitiveBatch::Paths(&self.paths[paths_start..paths_end]))
            }
            PrimitiveKind::Underline => {
                let underlines_start = self.underlines_start;
                let mut underlines_end = underlines_start + 1;
                self.underlines_iter.next();
                while self
                    .underlines_iter
                    .next_if(|underline| (underline.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    underlines_end += 1;
                }
                self.underlines_start = underlines_end;
                Some(PrimitiveBatch::Underlines(
                    &self.underlines[underlines_start..underlines_end],
                ))
            }
            PrimitiveKind::MonochromeSprite => {
                let texture_id = self.monochrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.monochrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.monochrome_sprites_iter.next();
                while self
                    .monochrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.monochrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::MonochromeSprites {
                    texture_id,
                    sprites: &self.monochrome_sprites[sprites_start..sprites_end],
                })
            }
            PrimitiveKind::PolychromeSprite => {
                let texture_id = self.polychrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.polychrome_sprites_start;
                let mut sprites_end = self.polychrome_sprites_start + 1;
                self.polychrome_sprites_iter.next();
                while self
                    .polychrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.polychrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::PolychromeSprites {
                    texture_id,
                    sprites: &self.polychrome_sprites[sprites_start..sprites_end],
                })
            }
            PrimitiveKind::Surface => {
                let surfaces_start = self.surfaces_start;
                let mut surfaces_end = surfaces_start + 1;
                self.surfaces_iter.next();
                while self
                    .surfaces_iter
                    .next_if(|surface| (surface.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    surfaces_end += 1;
                }
                self.surfaces_start = surfaces_end;
                Some(PrimitiveBatch::Surfaces(
                    &self.surfaces[surfaces_start..surfaces_end],
                ))
            }
        }
    }
}

#[derive(Debug)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
pub(crate) enum PrimitiveBatch<'a> {
    Shadows(&'a [Shadow]),
    Quads(&'a [Quad]),
    Paths(&'a [Path<ScaledPixels>]),
    Underlines(&'a [Underline]),
    MonochromeSprites {
        texture_id: AtlasTextureId,
        sprites: &'a [MonochromeSprite],
    },
    PolychromeSprites {
        texture_id: AtlasTextureId,
        sprites: &'a [PolychromeSprite],
    },
    Surfaces(&'a [PaintSurface]),
}

#[cfg_attr(not(feature = "macos-blade"), allow(dead_code))]
impl PrimitiveBatch<'_> {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Shadows(shadows) => shadows.len(),
            Self::Quads(quads) => quads.len(),
            Self::Paths(paths) => paths.len(),
            Self::Underlines(underlines) => underlines.len(),
            Self::MonochromeSprites { sprites, .. } => sprites.len(),
            Self::PolychromeSprites { sprites, .. } => sprites.len(),
            Self::Surfaces(surfaces) => surfaces.len(),
        }
    }

    /// Whether the batch draws in any of the areas. No damage means everywhere.
    pub(crate) fn touches(&self, damage: Option<&[PixelArea]>) -> bool {
        fn any(primitives: &[impl Fingerprint], damage: &[PixelArea]) -> bool {
            primitives.iter().any(|primitive| {
                let area = primitive.painted_area();
                damage.iter().any(|damage| !area.is_disjoint(damage))
            })
        }
        let Some(damage) = damage else {
            return true;
        };
        match self {
            Self::Shadows(shadows) => any(shadows, damage),
            Self::Quads(quads) => any(quads, damage),
            Self::Paths(paths) => any(paths, damage),
            Self::Underlines(underlines) => any(underlines, damage),
            Self::MonochromeSprites { sprites, .. } => any(sprites, damage),
            Self::PolychromeSprites { sprites, .. } => any(sprites, damage),
            Self::Surfaces(_) => true,
        }
    }
}

#[derive(Default, Debug, Clone)]
#[repr(C)]
pub(crate) struct Quad {
    pub order: DrawOrder,
    pub border_style: BorderStyle,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub background: Background,
    pub border_color: Hsla,
    pub corner_radii: Corners<ScaledPixels>,
    pub border_widths: Edges<ScaledPixels>,
}

impl From<Quad> for Primitive {
    fn from(quad: Quad) -> Self {
        Primitive::Quad(quad)
    }
}

#[derive(Debug, Clone)]
#[repr(C)]
pub(crate) struct Underline {
    pub order: DrawOrder,
    pub pad: u32, // align to 8 bytes
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub thickness: ScaledPixels,
    pub wavy: u32,
}

impl From<Underline> for Primitive {
    fn from(underline: Underline) -> Self {
        Primitive::Underline(underline)
    }
}

#[derive(Debug, Clone)]
#[repr(C)]
pub(crate) struct Shadow {
    pub order: DrawOrder,
    pub blur_radius: ScaledPixels,
    pub bounds: Bounds<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
}

impl From<Shadow> for Primitive {
    fn from(shadow: Shadow) -> Self {
        Primitive::Shadow(shadow)
    }
}

/// The style of a border.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[repr(C)]
pub enum BorderStyle {
    /// A solid border.
    #[default]
    Solid = 0,
    /// A dashed border.
    Dashed = 1,
}

/// A data type representing a 2 dimensional transformation that can be applied to an element.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct TransformationMatrix {
    /// 2x2 matrix containing rotation and scale,
    /// stored row-major
    pub rotation_scale: [[f32; 2]; 2],
    /// translation vector
    pub translation: [f32; 2],
}

impl Eq for TransformationMatrix {}

impl TransformationMatrix {
    /// The unit matrix, has no effect.
    pub fn unit() -> Self {
        Self {
            rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
            translation: [0.0, 0.0],
        }
    }

    /// Move the origin by a given point
    pub fn translate(mut self, point: Point<ScaledPixels>) -> Self {
        self.compose(Self {
            rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
            translation: [point.x.0, point.y.0],
        })
    }

    /// Clockwise rotation in radians around the origin
    pub fn rotate(self, angle: Radians) -> Self {
        self.compose(Self {
            rotation_scale: [
                [angle.0.cos(), -angle.0.sin()],
                [angle.0.sin(), angle.0.cos()],
            ],
            translation: [0.0, 0.0],
        })
    }

    /// Scale around the origin
    pub fn scale(self, size: Size<f32>) -> Self {
        self.compose(Self {
            rotation_scale: [[size.width, 0.0], [0.0, size.height]],
            translation: [0.0, 0.0],
        })
    }

    /// Perform matrix multiplication with another transformation
    /// to produce a new transformation that is the result of
    /// applying both transformations: first, `other`, then `self`.
    #[inline]
    pub fn compose(self, other: TransformationMatrix) -> TransformationMatrix {
        if other == Self::unit() {
            return self;
        }
        // Perform matrix multiplication
        TransformationMatrix {
            rotation_scale: [
                [
                    self.rotation_scale[0][0] * other.rotation_scale[0][0]
                        + self.rotation_scale[0][1] * other.rotation_scale[1][0],
                    self.rotation_scale[0][0] * other.rotation_scale[0][1]
                        + self.rotation_scale[0][1] * other.rotation_scale[1][1],
                ],
                [
                    self.rotation_scale[1][0] * other.rotation_scale[0][0]
                        + self.rotation_scale[1][1] * other.rotation_scale[1][0],
                    self.rotation_scale[1][0] * other.rotation_scale[0][1]
                        + self.rotation_scale[1][1] * other.rotation_scale[1][1],
                ],
            ],
            translation: [
                self.translation[0]
                    + self.rotation_scale[0][0] * other.translation[0]
                    + self.rotation_scale[0][1] * other.translation[1],
                self.translation[1]
                    + self.rotation_scale[1][0] * other.translation[0]
                    + self.rotation_scale[1][1] * other.translation[1],
            ],
        }
    }

    /// Apply transformation to a point, mainly useful for debugging
    pub fn apply(&self, point: Point<Pixels>) -> Point<Pixels> {
        let input = [point.x.0, point.y.0];
        let mut output = self.translation;
        for (i, output_cell) in output.iter_mut().enumerate() {
            for (k, input_cell) in input.iter().enumerate() {
                *output_cell += self.rotation_scale[i][k] * *input_cell;
            }
        }
        Point::new(output[0].into(), output[1].into())
    }
}

impl Default for TransformationMatrix {
    fn default() -> Self {
        Self::unit()
    }
}

#[derive(Clone, Debug)]
#[repr(C)]
pub(crate) struct MonochromeSprite {
    pub order: DrawOrder,
    pub pad: u32, // align to 8 bytes
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub tile: AtlasTile,
    pub transformation: TransformationMatrix,
}

impl MonochromeSprite {
    pub(crate) fn painted_bounds(&self) -> Bounds<ScaledPixels> {
        if self.transformation == TransformationMatrix::unit() {
            return self.bounds;
        }
        let transform = |point: Point<ScaledPixels>| {
            self.transformation
                .apply(point.map(|p| Pixels(p.0)))
                .map(|p| ScaledPixels(p.0))
        };
        let first = transform(self.bounds.origin);
        let mut min = first;
        let mut max = first;
        for corner in [
            self.bounds.top_right(),
            self.bounds.bottom_left(),
            self.bounds.bottom_right(),
        ] {
            let p = transform(corner);
            min.x = min.x.min(p.x);
            min.y = min.y.min(p.y);
            max.x = max.x.max(p.x);
            max.y = max.y.max(p.y);
        }
        Bounds::from_corners(min, max)
    }
}

impl From<MonochromeSprite> for Primitive {
    fn from(sprite: MonochromeSprite) -> Self {
        Primitive::MonochromeSprite(sprite)
    }
}

#[derive(Clone, Debug)]
#[repr(C)]
pub(crate) struct PolychromeSprite {
    pub order: DrawOrder,
    pub pad: u32, // align to 8 bytes
    pub grayscale: bool,
    pub opacity: f32,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
    pub tile: AtlasTile,
}

impl From<PolychromeSprite> for Primitive {
    fn from(sprite: PolychromeSprite) -> Self {
        Primitive::PolychromeSprite(sprite)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PaintSurface {
    pub order: DrawOrder,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    #[cfg(target_os = "macos")]
    pub image_buffer: core_video::pixel_buffer::CVPixelBuffer,
}

impl From<PaintSurface> for Primitive {
    fn from(surface: PaintSurface) -> Self {
        Primitive::Surface(surface)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PathId(pub(crate) usize);

/// Mutable construction keeps a directly owned Vec; only finished scaled meshes
/// pay for sharing. Metadata remains in Path, separate from immutable vertex bytes.
#[derive(Clone)]
pub(crate) enum PathVertices<P: Clone + Debug + Default + PartialEq> {
    Owned(Vec<PathVertex<P>>),
    Shared(Arc<Vec<PathVertex<P>>>),
}
impl<P: Clone + Debug + Default + PartialEq> Deref for PathVertices<P> {
    type Target = [PathVertex<P>];
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Owned(vertices) => vertices.as_slice(),
            Self::Shared(vertices) => vertices.as_slice(),
        }
    }
}
impl<P: Clone + Debug + Default + PartialEq> Debug for PathVertices<P> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.deref().fmt(formatter)
    }
}
impl<P: Clone + Debug + Default + PartialEq> PathVertices<P> {
    fn make_mut(&mut self) -> &mut Vec<PathVertex<P>> {
        match self {
            Self::Owned(vertices) => vertices,
            Self::Shared(vertices) => Arc::make_mut(vertices),
        }
    }
}

/// A line made up of a series of vertices and control points.
#[derive(Clone, Debug)]
pub struct Path<P: Clone + Debug + Default + PartialEq> {
    pub(crate) id: PathId,
    pub(crate) order: DrawOrder,
    pub(crate) bounds: Bounds<P>,
    pub(crate) content_mask: ContentMask<P>,
    // Scaled Scene clones share mesh bytes; mutable construction stays owned.
    pub(crate) vertices: PathVertices<P>,
    pub(crate) color: Background,
    start: Point<P>,
    current: Point<P>,
    contour_count: usize,
}

impl Path<Pixels> {
    /// Create a new path with the given starting point.
    pub fn new(start: Point<Pixels>) -> Self {
        Self {
            id: PathId(0),
            order: DrawOrder::default(),
            vertices: PathVertices::Owned(Vec::new()),
            start,
            current: start,
            bounds: Bounds {
                origin: start,
                size: Default::default(),
            },
            content_mask: Default::default(),
            color: Default::default(),
            contour_count: 0,
        }
    }

    /// Scale this path by the given factor.
    pub fn scale(&self, factor: f32) -> Path<ScaledPixels> {
        Path {
            id: self.id,
            order: self.order,
            bounds: self.bounds.scale(factor),
            content_mask: self.content_mask.scale(factor),
            vertices: PathVertices::Shared(Arc::new(
                self.vertices
                    .iter()
                    .map(|vertex| vertex.scale(factor))
                    .collect(),
            )),
            start: self.start.map(|start| start.scale(factor)),
            current: self.current.scale(factor),
            contour_count: self.contour_count,
            color: self.color,
        }
    }

    /// Move the start, current point to the given point.
    pub fn move_to(&mut self, to: Point<Pixels>) {
        self.contour_count += 1;
        self.start = to;
        self.current = to;
    }

    /// Draw a straight line from the current point to the given point.
    pub fn line_to(&mut self, to: Point<Pixels>) {
        self.contour_count += 1;
        if self.contour_count > 1 {
            self.push_triangle(
                (self.start, self.current, to),
                (point(0., 1.), point(0., 1.), point(0., 1.)),
            );
        }
        self.current = to;
    }

    /// Draw a curve from the current point to the given point, using the given control point.
    pub fn curve_to(&mut self, to: Point<Pixels>, ctrl: Point<Pixels>) {
        self.contour_count += 1;
        if self.contour_count > 1 {
            self.push_triangle(
                (self.start, self.current, to),
                (point(0., 1.), point(0., 1.), point(0., 1.)),
            );
        }

        self.push_triangle(
            (self.current, ctrl, to),
            (point(0., 0.), point(0.5, 0.), point(1., 1.)),
        );
        self.current = to;
    }

    /// Push a triangle to the Path.
    pub fn push_triangle(
        &mut self,
        xy: (Point<Pixels>, Point<Pixels>, Point<Pixels>),
        st: (Point<f32>, Point<f32>, Point<f32>),
    ) {
        self.bounds = self
            .bounds
            .union(&Bounds {
                origin: xy.0,
                size: Default::default(),
            })
            .union(&Bounds {
                origin: xy.1,
                size: Default::default(),
            })
            .union(&Bounds {
                origin: xy.2,
                size: Default::default(),
            });

        let vertices = self.vertices.make_mut();
        vertices.push(PathVertex {
            xy_position: xy.0,
            st_position: st.0,
            content_mask: Default::default(),
        });
        vertices.push(PathVertex {
            xy_position: xy.1,
            st_position: st.1,
            content_mask: Default::default(),
        });
        vertices.push(PathVertex {
            xy_position: xy.2,
            st_position: st.2,
            content_mask: Default::default(),
        });
    }
}

impl<T> Path<T>
where
    T: Clone + Debug + Default + PartialEq + PartialOrd + Add<T, Output = T> + Sub<Output = T>,
{
    #[allow(unused)]
    pub(crate) fn clipped_bounds(&self) -> Bounds<T> {
        self.bounds.intersect(&self.content_mask.bounds)
    }
}

impl From<Path<ScaledPixels>> for Primitive {
    fn from(path: Path<ScaledPixels>) -> Self {
        Primitive::Path(path)
    }
}

#[derive(Clone, Debug)]
#[repr(C)]
pub(crate) struct PathVertex<P: Clone + Debug + Default + PartialEq> {
    pub(crate) xy_position: Point<P>,
    pub(crate) st_position: Point<f32>,
    pub(crate) content_mask: ContentMask<P>,
}

impl PathVertex<Pixels> {
    pub fn scale(&self, factor: f32) -> PathVertex<ScaledPixels> {
        PathVertex {
            xy_position: self.xy_position.scale(factor),
            st_position: self.st_position,
            content_mask: self.content_mask.scale(factor),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn verify_bulk_replay() -> Result<(), String> {
    replay_verification::verify()
}

// Std-only fixtures run through Hex's existing root-locked test-support graph.
#[cfg(any(test, feature = "test-support"))]
mod replay_verification {
    use super::*;
    use crate::{AtlasTextureKind, TileId, rgba};

    fn require(value: bool, message: &str) -> Result<(), String> {
        if value {
            Ok(())
        } else {
            Err(message.to_owned())
        }
    }

    fn bounds(x: f32, y: f32, width: f32, height: f32, scale: f32) -> Bounds<ScaledPixels> {
        Bounds {
            origin: point((x * scale).into(), (y * scale).into()),
            size: Size {
                width: (width * scale).into(),
                height: (height * scale).into(),
            },
        }
    }

    fn primitive(
        kind: usize,
        id: u32,
        bounds: Bounds<ScaledPixels>,
        mask: Bounds<ScaledPixels>,
    ) -> Primitive {
        let color = Hsla {
            h: id as f32 / 256.0,
            s: 0.6,
            l: 0.4,
            a: 0.37,
        };
        let content_mask = ContentMask { bounds: mask };
        match kind % 6 {
            0 => Shadow {
                order: 0,
                blur_radius: 2.0.into(),
                bounds,
                corner_radii: Default::default(),
                content_mask,
                color,
            }
            .into(),
            1 => Quad {
                bounds,
                content_mask,
                background: rgba(0x3366cc80).into(),
                border_color: color,
                ..Default::default()
            }
            .into(),
            2 => Path {
                id: PathId(0),
                order: 0,
                bounds,
                content_mask: content_mask.clone(),
                vertices: PathVertices::Shared(Arc::new(vec![PathVertex {
                    xy_position: bounds.origin,
                    st_position: point(0.0, 0.0),
                    content_mask,
                }])),
                color: color.into(),
                start: bounds.origin,
                current: bounds.bottom_right(),
                contour_count: 1,
            }
            .into(),
            3 => Underline {
                order: 0,
                pad: id,
                bounds,
                content_mask,
                color,
                thickness: 1.0.into(),
                wavy: id % 2,
            }
            .into(),
            4 => MonochromeSprite {
                order: 0,
                pad: id,
                bounds,
                content_mask,
                color,
                tile: AtlasTile {
                    texture_id: AtlasTextureId {
                        index: id % 2,
                        kind: AtlasTextureKind::Monochrome,
                    },
                    tile_id: TileId(id % 3),
                    padding: 0,
                    bounds: Default::default(),
                },
                transformation: TransformationMatrix::unit(),
            }
            .into(),
            _ => PolychromeSprite {
                order: 0,
                pad: id,
                grayscale: id % 2 == 0,
                opacity: 0.37,
                bounds,
                content_mask,
                corner_radii: Default::default(),
                tile: AtlasTile {
                    texture_id: AtlasTextureId {
                        index: id % 2,
                        kind: AtlasTextureKind::Polychrome,
                    },
                    tile_id: TileId(id % 3),
                    padding: 0,
                    bounds: Default::default(),
                },
            }
            .into(),
        }
    }

    fn describe(primitive: &Primitive, normalize: bool) -> String {
        let mut primitive = primitive.clone();
        let order = if normalize { 0 } else { primitive.order() };
        match &mut primitive {
            Primitive::Shadow(value) => {
                value.order = order;
                format!("shadow:{value:?}")
            }
            Primitive::Quad(value) => {
                value.order = order;
                format!("quad:{value:?}")
            }
            Primitive::Path(value) => {
                value.order = order;
                if normalize {
                    value.id = PathId(0);
                }
                format!("path:{value:?}")
            }
            Primitive::Underline(value) => {
                value.order = order;
                format!("underline:{value:?}")
            }
            Primitive::MonochromeSprite(value) => {
                value.order = order;
                format!("mono:{value:?}")
            }
            Primitive::PolychromeSprite(value) => {
                value.order = order;
                format!("poly:{value:?}")
            }
            Primitive::Surface(value) => {
                value.order = order;
                format!("surface:{value:?}")
            }
        }
    }

    fn operations(scene: &Scene, normalize: bool) -> Vec<String> {
        scene
            .paint_operations
            .iter()
            .map(|operation| match operation {
                PaintOperation::Primitive(value) => describe(value, normalize),
                PaintOperation::StartLayer(bounds) => format!("start:{bounds:?}"),
                PaintOperation::EndLayer => "end".to_owned(),
            })
            .collect()
    }

    fn fingerprint(scene: &Scene) -> String {
        format!(
            "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
            operations(scene, false),
            scene.primitive_bounds,
            scene.layer_stack,
            scene.shadows,
            scene.quads,
            scene.paths,
            scene.underlines,
            scene.monochrome_sprites,
            scene.polychrome_sprites,
            scene.surfaces
        )
    }

    fn painted(scene: &Scene) -> Vec<(Bounds<ScaledPixels>, String)> {
        let mut primitives = Vec::new();
        for batch in scene.batches() {
            match batch {
                PrimitiveBatch::Shadows(values) => {
                    primitives.extend(values.iter().cloned().map(Primitive::from))
                }
                PrimitiveBatch::Quads(values) => {
                    primitives.extend(values.iter().cloned().map(Primitive::from))
                }
                PrimitiveBatch::Paths(values) => {
                    primitives.extend(values.iter().cloned().map(Primitive::from))
                }
                PrimitiveBatch::Underlines(values) => {
                    primitives.extend(values.iter().cloned().map(Primitive::from))
                }
                PrimitiveBatch::MonochromeSprites { sprites, .. } => {
                    primitives.extend(sprites.iter().cloned().map(Primitive::from))
                }
                PrimitiveBatch::PolychromeSprites { sprites, .. } => {
                    primitives.extend(sprites.iter().cloned().map(Primitive::from))
                }
                PrimitiveBatch::Surfaces(values) => {
                    primitives.extend(values.iter().cloned().map(Primitive::from))
                }
            }
        }
        primitives
            .iter()
            .map(|primitive| {
                (
                    primitive
                        .painted_bounds()
                        .intersect(&primitive.content_mask().bounds),
                    describe(primitive, true),
                )
            })
            .collect()
    }

    fn equivalent(fast: &mut Scene, legacy: &mut Scene) -> Result<(), String> {
        require(
            operations(fast, true) == operations(legacy, true),
            "operation payload/layer stream changed",
        )?;
        require(
            fast.paths
                .iter()
                .map(|path| path.id)
                .eq(legacy.paths.iter().map(|path| path.id)),
            "replayed PathId assignment differs",
        )?;
        require(
            fast.paths
                .iter()
                .enumerate()
                .all(|(index, path)| path.id == PathId(index)),
            "replayed paths lack fresh contiguous ids",
        )?;
        fast.finish();
        legacy.finish();
        let actual = painted(fast);
        let expected = painted(legacy);
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        for (bounds, _) in actual.iter().chain(&expected) {
            xs.extend([bounds.origin.x.0, bounds.right().0]);
            ys.extend([bounds.origin.y.0, bounds.bottom().0]);
        }
        xs.sort_by(f32::total_cmp);
        xs.dedup();
        ys.sort_by(f32::total_cmp);
        ys.dedup();
        // Every elementary overlap cell is checked, not just operation order:
        // disjoint objects may gain constraints, but mixed-kind/alpha painter
        // order at any potentially painted location must match the old batches.
        for x in xs.windows(2) {
            for y in ys.windows(2) {
                let probe = point(
                    (x[0] + (x[1] - x[0]) * 0.5).into(),
                    (y[0] + (y[1] - y[0]) * 0.5).into(),
                );
                let active = |items: &[(Bounds<ScaledPixels>, String)]| {
                    items
                        .iter()
                        .filter(|(bounds, _)| bounds.contains(&probe))
                        .map(|(_, payload)| payload.clone())
                        .collect::<Vec<_>>()
                };
                if active(&actual) != active(&expected) {
                    return Err(format!("mixed painter order changed at {probe:?}"));
                }
            }
        }
        Ok(())
    }

    fn refused(scene: &mut Scene, range: Range<usize>, previous: &Scene) -> Result<(), String> {
        let before = fingerprint(scene);
        require(
            !scene.try_bulk_replay(range, previous),
            "ineligible replay accepted",
        )?;
        require(
            before == fingerprint(scene),
            "refused replay mutated scene/bounds-tree state",
        )
    }

    fn source(scale: f32, seed: u32) -> (Scene, Range<usize>) {
        let mut scene = Scene::default();
        let mask = bounds(-40.0, -40.0, 160.0, 160.0, scale);
        scene.insert_primitive(primitive(
            2,
            200,
            bounds(-8.0, -6.0, 19.0, 15.0, scale),
            mask,
        ));
        let start = scene.len();
        let mut state = u64::from(seed);
        for index in 0..24_u32 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let x = ((state >> 32) % 48) as f32 - 12.0;
            let y = ((state >> 40) % 32) as f32 - 8.0;
            if index == 8 {
                scene.push_layer(bounds(-14.0, -10.0, 70.0, 52.0, scale));
            }
            if index == 11 {
                scene.push_layer(bounds(-8.0, -5.0, 45.0, 40.0, scale));
            }
            if index == 15 {
                scene.pop_layer();
            }
            if index == 18 {
                scene.pop_layer();
            }
            let clip = if index % 5 == 0 {
                bounds(0.0, 0.0, 23.5, 17.25, scale)
            } else {
                mask
            };
            scene.insert_primitive(primitive(
                index as usize,
                index,
                bounds(x + 0.25, y + 0.5, 17.75, 13.25, scale),
                clip,
            ));
        }
        let end = scene.len();
        (scene, start..end)
    }

    fn verify_path_clone_value_semantics() -> Result<(), String> {
        fn bits<P: Clone + Debug + Default + PartialEq>(
            vertices: &[PathVertex<P>],
            raw: impl Fn(&P) -> f32,
        ) -> Vec<[u32; 8]> {
            vertices
                .iter()
                .map(|v| {
                    [
                        raw(&v.xy_position.x).to_bits(),
                        raw(&v.xy_position.y).to_bits(),
                        v.st_position.x.to_bits(),
                        v.st_position.y.to_bits(),
                        raw(&v.content_mask.bounds.origin.x).to_bits(),
                        raw(&v.content_mask.bounds.origin.y).to_bits(),
                        raw(&v.content_mask.bounds.size.width).to_bits(),
                        raw(&v.content_mask.bounds.size.height).to_bits(),
                    ]
                })
                .collect()
        }
        let mut original = Path::new(point(Pixels(-0.0), Pixels(0.25)));
        original.line_to(point(Pixels(2.5), Pixels(-3.75)));
        original.curve_to(
            point(Pixels(6.25), Pixels(4.5)),
            point(Pixels(1.125), Pixels(-0.0)),
        );
        let before = bits(&original.vertices, |v| v.0);
        let before_bounds = original.bounds;
        let mut edited = original.clone();
        edited.line_to(point(Pixels(123.0), Pixels(456.0)));
        require(
            bits(&original.vertices, |v| v.0) == before && original.bounds == before_bounds,
            "clone mutation changed original mesh or bounds",
        )?;
        require(
            edited.vertices.len() > original.vertices.len()
                && !std::ptr::eq(original.vertices.as_ptr(), edited.vertices.as_ptr()),
            "clone append did not detach mesh storage",
        )?;
        let mut shared_edit = original.clone();
        shared_edit.vertices = PathVertices::Shared(Arc::new(shared_edit.vertices.to_vec()));
        let shared_before = shared_edit.clone();
        shared_edit.line_to(point(Pixels(77.0), Pixels(88.0)));
        require(
            bits(&shared_before.vertices, |v| v.0) == before,
            "shared path mutation changed retained mesh",
        )?;
        let retained = original.clone();
        original.line_to(point(Pixels(-70.0), Pixels(-80.0)));
        require(
            bits(&retained.vertices, |v| v.0) == before,
            "original mutation changed retained clone",
        )?;
        for factor in [0.5, 1.0, 1.25, 2.0, 3.0] {
            let scaled = retained.scale(factor);
            let expected = before
                .iter()
                .map(|old| {
                    let mut next = *old;
                    for i in [0, 1, 4, 5, 6, 7] {
                        next[i] = (f32::from_bits(old[i]) * factor).to_bits();
                    }
                    next
                })
                .collect::<Vec<_>>();
            require(
                bits(&scaled.vertices, |v| v.0) == expected,
                "scaled shared path differs from scalar coordinate/ST/mask bits",
            )?;
            let other = scaled.clone();
            require(
                std::ptr::eq(scaled.vertices.as_ptr(), other.vertices.as_ptr()),
                "scaled path clone copied mesh storage",
            )?;
        }
        Ok(())
    }

    fn verify_disjoint_path_pair() -> Result<(), String> {
        fn path(
            id: u32,
            bounds: Bounds<ScaledPixels>,
            mask: Bounds<ScaledPixels>,
        ) -> Result<Path<ScaledPixels>, String> {
            let Primitive::Path(path) = primitive(2, id, bounds, mask) else {
                return Err("path fixture did not produce a path".to_owned());
            };
            Ok(path)
        }

        fn operation_order(scene: &Scene, index: usize) -> Result<u32, String> {
            match scene.paint_operations.get(index) {
                Some(PaintOperation::Primitive(primitive)) => Ok(primitive.order()),
                _ => Err("expected primitive paint operation".to_owned()),
            }
        }

        let mask = bounds(-20.0, -20.0, 60.0, 80.0, 1.0);
        let upper_bounds = bounds(0.0, 0.0, 12.0, 10.0, 1.0);
        let lower_bounds = bounds(0.0, 12.0, 12.0, 10.0, 1.0);
        let upper = path(20, upper_bounds, mask)?;
        let lower = path(21, lower_bounds, mask)?;

        // One conservative union order must respect neighbors overlapping
        // either member while retaining two separate path operations/IDs.
        let mut ordered = Scene::default();
        ordered.insert_primitive(primitive(1, 22, bounds(1.0, 2.0, 4.0, 4.0, 1.0), mask));
        ordered.insert_disjoint_path_pair([upper.clone(), lower.clone()]);
        ordered.insert_primitive(primitive(1, 23, bounds(1.0, 14.0, 4.0, 4.0, 1.0), mask));
        require(
            ordered.len() == 4,
            "pair did not preserve separate paint records",
        )?;
        let pair_order = operation_order(&ordered, 1)?;
        require(
            operation_order(&ordered, 0)? < pair_order
                && pair_order == operation_order(&ordered, 2)?,
            "pair order did not follow the earlier overlapping neighbor",
        )?;
        require(
            pair_order < operation_order(&ordered, 3)?,
            "later primitive overlapping the pair was not ordered afterward",
        )?;
        require(
            ordered.paths[0].id == PathId(0) && ordered.paths[1].id == PathId(1),
            "pair paths did not receive separate contiguous IDs",
        )?;

        // Overlap and a clipped-away member must use ordinary insertion.
        let mut overlapping = Scene::default();
        overlapping.insert_disjoint_path_pair([
            upper.clone(),
            path(24, bounds(0.0, 9.5, 12.0, 10.0, 1.0), mask)?,
        ]);
        require(
            overlapping.len() == 2,
            "overlapping fallback dropped a path",
        )?;
        require(
            operation_order(&overlapping, 0)? < operation_order(&overlapping, 1)?,
            "overlapping pair incorrectly shared an order",
        )?;
        let mut subpixel_gap = Scene::default();
        subpixel_gap.insert_primitive(primitive(1, 30, bounds(1.0, 2.0, 4.0, 4.0, 1.0), mask));
        subpixel_gap.insert_disjoint_path_pair([
            upper.clone(),
            path(29, bounds(0.0, 10.5, 12.0, 10.0, 1.0), mask)?,
        ]);
        require(
            operation_order(&subpixel_gap, 1)? > operation_order(&subpixel_gap, 2)?,
            "subpixel gap incorrectly qualified for a shared order",
        )?;

        let wide_mask = bounds(-100_000_016.0, -20.0, 100_000_032.0, 80.0, 1.0);
        let far_upper = bounds(-100_000_000.0, 0.0, 32.0, 10.0, 1.0);
        let near_lower = bounds(0.0, 12.0, 1.0, 10.0, 1.0);
        require(
            far_upper.union(&near_lower).right() < near_lower.right(),
            "inward-rounding fixture no longer loses the right edge",
        )?;
        let mut rounded_union = Scene::default();
        rounded_union.insert_primitive(primitive(1, 31, far_upper, wide_mask));
        rounded_union.insert_disjoint_path_pair([
            path(32, far_upper, wide_mask)?,
            path(33, near_lower, wide_mask)?,
        ]);
        require(
            operation_order(&rounded_union, 1)? > operation_order(&rounded_union, 2)?,
            "inward-rounded reservation incorrectly shared an order",
        )?;

        let narrow_mask = bounds(-1.0, -1.0, 14.0, 12.0, 1.0);
        let mut clipped = Scene::default();
        clipped.insert_disjoint_path_pair([
            path(25, upper_bounds, narrow_mask)?,
            path(26, lower_bounds, narrow_mask)?,
        ]);
        require(
            clipped.len() == 1 && clipped.paths[0].id == PathId(0),
            "clipped member was not omitted with normal single-path semantics",
        )?;

        // A containing layer supplies the shared order; pair insertion must
        // not add nested layer records of its own.
        let layer_bounds = bounds(-5.0, -5.0, 30.0, 35.0, 1.0);
        let mut layered = Scene::default();
        layered.push_layer(layer_bounds);
        layered.insert_disjoint_path_pair([upper.clone(), lower.clone()]);
        layered.pop_layer();
        require(
            layered.len() == 4,
            "pair added layer records inside its owner layer",
        )?;
        require(
            operation_order(&layered, 1)? == operation_order(&layered, 2)?,
            "pair did not inherit the containing layer order",
        )?;

        // Cached replay of the adjacent independent operations must match the
        // legacy path, including fresh PathIds and painted-cell order.
        let mut fast = Scene::default();
        let mut legacy = Scene::default();
        require(
            fast.try_bulk_replay(0..ordered.len(), &ordered),
            "bulk replay refused a cached disjoint path pair",
        )?;
        legacy.replay_legacy(0..ordered.len(), &ordered);
        equivalent(&mut fast, &mut legacy)?;
        Ok(())
    }

    fn verify_rounded_replay_envelope() -> Result<(), String> {
        let near_path = bounds(0.1, 0.0, 0.18, 1.0, 1.0);
        let far_quad = bounds(-1_000_000.0, 0.0, 1.0, 1.0, 1.0);
        let cover = bounds(0.26, 0.0, 0.005, 1.0, 1.0);
        let mut previous = Scene::default();
        previous.insert_primitive(primitive(2, 20, near_path, near_path));
        previous.insert_primitive(primitive(1, 21, far_quad, far_quad));

        let mut fast = Scene::default();
        let mut legacy = Scene::default();
        refused(&mut fast, 0..previous.len(), &previous)?;
        fast.replay(0..previous.len(), &previous);
        legacy.replay_legacy(0..previous.len(), &previous);
        let cover = primitive(1, 22, cover, cover);
        fast.insert_primitive(cover.clone());
        legacy.insert_primitive(cover);
        equivalent(&mut fast, &mut legacy)
    }

    fn verify_fresh_ordered_group() -> Result<(), String> {
        let mask = bounds(1.0, 0.0, 24.0, 22.0, 2.0);
        let background = primitive(1, 46, mask, mask);
        let mut ordinary = Scene::default();
        ordinary.insert_primitive(background.clone());
        let mut grouped = Scene::default();
        grouped.insert_primitive(background);

        let range = |left| {
            [
                (1, bounds(left, 1.0, 5.5, 18.0, 2.0)),
                (2, bounds(left + 1.5, 0.0, 4.0, 4.5, 2.0)),
                (1, bounds(left + 5.5, 3.0, 0.5, 15.0, 2.0)),
            ]
        };
        for x in [-2.25, 2.25, 7.75, 13.25, 18.75] {
            require(
                grouped.start_ordered_primitive_group(),
                "clip group refused",
            )?;
            require(
                !grouped.start_ordered_primitive_group(),
                "nested collector replaced the active group",
            )?;
            for (kind, bounds) in range(x) {
                let value = primitive(kind, 47 + kind as u32, bounds, mask);
                ordinary.insert_primitive(value.clone());
                grouped.insert_primitive(value);
            }
            grouped.end_ordered_primitive_group();
        }
        require(
            grouped.start_ordered_primitive_group(),
            "overflow fixture refused",
        )?;
        for i in 0..=MAX_ORDERED_GROUP_PRIMITIVES {
            let value = primitive(i % 2 + 1, 51 + i as u32, mask, mask);
            ordinary.insert_primitive(value.clone());
            grouped.insert_primitive(value);
        }
        grouped.end_ordered_primitive_group();

        require(
            grouped.start_ordered_primitive_group(),
            "layer fixture refused",
        )?;
        let overlay = primitive(1, 72, mask, mask);
        grouped.insert_primitive(overlay.clone());
        ordinary.insert_primitive(overlay.clone());
        grouped.push_layer(mask);
        ordinary.push_layer(mask);
        grouped.insert_primitive(overlay.clone());
        ordinary.insert_primitive(overlay);
        grouped.pop_layer();
        ordinary.pop_layer();
        grouped.end_ordered_primitive_group();
        require(
            operations(&ordinary, false) == operations(&grouped, false),
            "group changed exact primitive order, paint payload or path ID",
        )?;
        equivalent(&mut grouped, &mut ordinary)?;
        let mut retained = Scene::default();
        let mut reference = Scene::default();
        retained.replay(0..grouped.len(), &grouped);
        reference.replay_legacy(0..ordinary.len(), &ordinary);
        let cover = primitive(2, 73, mask, mask);
        retained.insert_primitive(cover.clone());
        reference.insert_primitive(cover);
        equivalent(&mut retained, &mut reference)
    }

    fn verify_transformed_sprite_coverage() -> Result<(), String> {
        for scale in [1.0, 2.0] {
            let mask = bounds(7.0, 4.0, 5.0, 8.0, scale);
            let authored = bounds(14.0, 3.0, 10.0, 7.0, scale);
            let Primitive::MonochromeSprite(mut sprite) = primitive(4, 41, authored, mask) else {
                return Err("expected monochrome sprite".to_owned());
            };
            sprite.transformation = TransformationMatrix {
                rotation_scale: [[0.0, 1.0], [-1.0, 0.0]],
                translation: [8.0 * scale, 28.0 * scale],
            };
            require(
                !authored.intersects(&mask),
                "authored glyph should miss the mask",
            )?;
            require(
                sprite.painted_bounds().intersects(&mask),
                "rotated glyph lost fixture coverage",
            )?;
            let mut previous = Scene::default();
            previous.insert_primitive(primitive(1, 40, mask, mask));
            previous.insert_primitive(sprite.clone());
            previous.insert_primitive(primitive(4, 42, mask, mask));
            // A transformed-away saved record must be skipped, even if its
            // authored rectangle intersects the mask.
            let invisible = MonochromeSprite {
                order: 0,
                bounds: mask,
                transformation: sprite
                    .transformation
                    .translate(point(40.0_f32.into(), 40.0_f32.into())),
                ..sprite
            };
            previous
                .paint_operations
                .push(PaintOperation::Primitive(invisible.into()));
            let range = 0..previous.len();
            let cover = primitive(2, 43, mask, mask);
            let mut fast = Scene::default();
            let mut legacy = Scene::default();
            require(
                fast.try_bulk_replay(range.clone(), &previous),
                "sprite range refused fast replay",
            )?;
            legacy.replay_legacy(range.clone(), &previous);
            fast.insert_primitive(cover.clone());
            legacy.insert_primitive(cover);
            equivalent(&mut fast, &mut legacy)?;

            let mut fallback = Scene::default();
            let mut expected = Scene::default();
            fallback.push_layer(mask);
            expected.push_layer(mask);
            fallback.replay(range.clone(), &previous);
            expected.replay_legacy(range, &previous);
            fallback.pop_layer();
            expected.pop_layer();
            equivalent(&mut fallback, &mut expected)?;
        }
        Ok(())
    }

    fn content_id(drawn: u64) -> UnchangedContentId {
        UnchangedContentId {
            view: Some(EntityId::from(7)),
            drawn,
        }
    }

    fn verify_retainable_content() -> Result<(), String> {
        let viewport = bounds(0.0, 0.0, 200.0, 200.0, 1.0);
        let mut scene = Scene::default();
        for id in 0..3 {
            let area = bounds(10.0, 10.0, 40.0, 40.0, 1.0);
            scene.insert_primitive(primitive(1, id, area, viewport));
            scene.insert_primitive(primitive(2, id, area, viewport));
        }
        scene.finish();
        require(
            scene.retainable_content().is_none(),
            "unidentified scene was retainable",
        )?;
        scene.identify_drawn_frame(5);
        let Some(whole) = scene.retainable_content() else {
            return Err("identified scene was not retainable".to_owned());
        };
        require(
            whole.id
                == UnchangedContentId {
                    view: None,
                    drawn: 5,
                }
                && scene.batches_in(&(0..whole.end)).count()
                    == scene.batches_in(&ALL_DRAW_ORDERS).count()
                && scene
                    .batches_in(&(whole.end..ALL_DRAW_ORDERS.end))
                    .next()
                    .is_none(),
            "retained scene left out primitives",
        )?;
        // A prefix that later scenes share is worth more than one scene.
        scene.mark_unchanged_prefix(viewport, content_id(4));
        require(
            scene
                .retainable_content()
                .is_some_and(|content| content.id == content_id(4)),
            "whole scene replaced a shared prefix",
        )?;
        scene.clear();
        require(
            scene.retainable_content().is_none(),
            "cleared scene kept its identity",
        )?;
        scene.identify_drawn_frame(6);
        scene.insert_primitive(primitive(1, 0, viewport, viewport));
        require(
            scene.retainable_content().is_none(),
            "changed scene kept its identity",
        )
    }

    fn verify_unchanged_prefix() -> Result<(), String> {
        let viewport = bounds(0.0, 0.0, 200.0, 200.0, 1.0);
        let kinds = |scene: &Scene, orders: &Range<DrawOrder>| {
            scene
                .batches_in(orders)
                .map(|batch| match batch {
                    PrimitiveBatch::Quads(quads) => ("quads", quads.len()),
                    PrimitiveBatch::Paths(paths) => ("paths", paths.len()),
                    _ => ("other", 0),
                })
                .collect::<Vec<_>>()
        };
        // The later quad and path sit in an empty corner, where they would
        // otherwise share draw orders with the prefix.
        let build = |marked: bool| {
            let mut scene = Scene::default();
            for id in 0..3 {
                let area = bounds(10.0, 10.0, 40.0, 40.0, 1.0);
                scene.insert_primitive(primitive(1, id, area, viewport));
            }
            scene.insert_primitive(primitive(2, 3, bounds(10.0, 10.0, 9.0, 9.0, 1.0), viewport));
            if marked {
                scene.mark_unchanged_prefix(viewport, content_id(1));
            }
            let corner = bounds(150.0, 150.0, 20.0, 20.0, 1.0);
            scene.insert_primitive(primitive(1, 4, corner, viewport));
            scene.insert_primitive(primitive(2, 5, corner, viewport));
            scene
        };
        let mut scene = build(true);
        // A second prefix must not replace the first.
        scene.mark_unchanged_prefix(viewport, content_id(2));
        scene.finish();
        let Some(prefix) = scene.unchanged_prefix() else {
            return Err("unchanged prefix was refused".to_owned());
        };
        require(prefix.id == content_id(1), "unchanged prefix was replaced")?;
        require(
            kinds(&scene, &(0..prefix.end)) == [("quads", 3), ("paths", 1)]
                && kinds(&scene, &(prefix.end..DrawOrder::MAX)) == [("quads", 1), ("paths", 1)],
            "unchanged prefix did not separate earlier and later drawing",
        )?;
        require(
            path_ranges(&scene, &(0..prefix.end), None) == [0..1]
                && path_ranges(&scene, &(prefix.end..DrawOrder::MAX), None) == [1..2],
            "path passes crossed the unchanged prefix",
        )?;
        require(
            build(false).unchanged_prefix().is_none(),
            "unmarked scene reported an unchanged prefix",
        )?;

        let mut outside = build(true);
        let far = bounds(500.0, 500.0, 20.0, 20.0, 1.0);
        outside.insert_primitive(primitive(1, 6, far, far));
        require(
            outside.unchanged_prefix().is_none(),
            "drawing ordered below the prefix kept it",
        )?;

        let mut layered = Scene::default();
        layered.push_layer(viewport);
        layered.insert_primitive(primitive(1, 0, far, far));
        layered.mark_unchanged_prefix(viewport, content_id(1));
        require(
            layered.unchanged_prefix().is_none(),
            "open layer accepted an unchanged prefix",
        )?;
        scene.clear();
        scene.mark_unchanged_prefix(viewport, content_id(1));
        require(
            scene.unchanged_prefix().is_none(),
            "empty scene accepted an unchanged prefix",
        )
    }

    fn verify_tile_damage() -> Result<(), String> {
        const WIDTH: u32 = 640;
        const HEIGHT: u32 = 400;
        // Each entry is a kind, an id that sets the color, and x, y, width and height.
        type Item = (usize, u32, [f32; 4]);
        let tiles = |items: &[Item], drawn: u64| {
            let mask = bounds(0.0, 0.0, WIDTH as f32, HEIGHT as f32, 1.0);
            let mut scene = Scene::default();
            for (kind, id, [x, y, width, height]) in items {
                let area = bounds(*x, *y, *width, *height, 1.0);
                scene.insert_primitive(primitive(*kind, *id, area, mask));
            }
            scene.finish();
            scene.identify_drawn_frame(drawn);
            let content = scene.retainable_content()?;
            scene.tile_fingerprints(content, WIDTH, HEIGHT)
        };
        let damage = |after: &[Item], before: &[Item]| {
            let areas = tiles(after, 2)?.damage_since(&tiles(before, 1)?)?;
            Some(
                areas
                    .iter()
                    .map(|area| [area.left, area.top, area.right, area.bottom])
                    .collect::<Vec<_>>(),
            )
        };
        let background = (1, 0, [0.0, 0.0, 640.0, 400.0]);
        for kind in 0..5 {
            let before = [background, (kind, 1, [70.0, 70.0, 20.0, 20.0])];
            require(
                damage(&before, &before) == Some(vec![]),
                "unchanged content was damaged",
            )?;
            require(
                damage(&before[..1], &before) == Some(vec![[64.0, 64.0, 128.0, 128.0]]),
                "removed primitive did not damage exactly its tile",
            )?;
            require(
                damage(&[background, (kind, 9, before[1].2)], &before)
                    == Some(vec![[64.0, 64.0, 128.0, 128.0]]),
                "recolored primitive did not damage exactly its tile",
            )?;
            require(
                damage(
                    &[background, (kind, 1, [330.0, 330.0, 20.0, 20.0])],
                    &before,
                ) == Some(vec![
                    [64.0, 64.0, 128.0, 128.0],
                    [320.0, 320.0, 384.0, 384.0],
                ]),
                "moved primitive did not damage where it was and is",
            )?;
        }
        // The blur of a shadow reaches outside its bounds.
        require(
            damage(
                &[background, (0, 1, [130.0, 70.0, 20.0, 20.0])],
                &[background],
            ) == Some(vec![[64.0, 64.0, 192.0, 128.0]]),
            "shadow blur was not damaged",
        )?;
        let image = [background, (5, 1, [70.0, 70.0, 20.0, 20.0])];
        require(
            damage(&image, &image) == Some(vec![[64.0, 64.0, 128.0, 128.0]]),
            "repainted image was treated as unchanged",
        )?;
        let (below, above) = (
            (1, 1, [70.0, 70.0, 20.0, 20.0]),
            (1, 2, [80.0, 80.0, 20.0, 20.0]),
        );
        require(
            damage(&[background, above, below], &[background, below, above])
                == Some(vec![[64.0, 64.0, 128.0, 128.0]]),
            "changed drawing sequence was not damaged",
        )?;
        require(
            damage(&[(1, 3, background.2)], &[background]).is_none(),
            "a change of the whole window was redrawn in parts",
        )?;
        // The last row and column of tiles end at the window's edge.
        require(
            damage(
                &[background, (1, 1, [630.0, 390.0, 50.0, 50.0])],
                &[background],
            ) == Some(vec![[576.0, 384.0, 640.0, 400.0]]),
            "damage left the window",
        )?;
        // Scattered changes are joined, but the areas must stay separate.
        let mut scattered = vec![background];
        for index in 0..12_u32 {
            let (column, row) = (index % 4 * 2, index / 4 * 2);
            let position = [
                column as f32 * 64.0 + 5.0,
                row as f32 * 64.0 + 5.0,
                9.0,
                9.0,
            ];
            scattered.push((1, index + 1, position));
        }
        let joined = tiles(&scattered, 2)
            .zip(tiles(&scattered[..1], 1))
            .and_then(|(after, before)| after.damage_since(&before));
        require(
            joined.is_some_and(|areas| {
                areas.len() <= MAX_DAMAGE_AREAS
                    && areas.iter().enumerate().all(|(index, area)| {
                        areas[..index].iter().all(|other| area.is_disjoint(other))
                    })
                    && scattered[1..].iter().all(|(_, _, [x, y, ..])| {
                        areas.iter().any(|area| {
                            area.left <= *x && *x < area.right && area.top <= *y && *y < area.bottom
                        })
                    })
            }),
            "joined damage overlapped or missed a change",
        )?;

        // The picture follows small changes and waits out large ones.
        let small = |id| vec![background, (1, id, [70.0, 70.0, 20.0, 20.0])];
        let large = |id| vec![(1, id, background.2)];
        let mut cache = PrefixPictureCache::default();
        let mut run = |drawn: u64, items: &[Item]| {
            let id = UnchangedContentId { view: None, drawn };
            cache.next_frame(Some(id), || tiles(items, drawn))
        };
        let area = PixelArea {
            left: 64.0,
            top: 64.0,
            right: 128.0,
            bottom: 128.0,
        };
        let redraw = || PrefixPicture::Redraw(vec![area]);
        let pictures = [
            run(1, &small(1)),
            run(2, &small(2)),
            run(2, &small(2)),
            run(3, &small(3)),
            run(4, &small(3)),
            run(5, &large(50)),
            run(6, &large(60)),
            run(7, &small(4)),
            run(8, &small(3)),
        ];
        use PrefixPicture::{Draw, Reuse, Store};
        let expected = [
            Draw,
            Store,
            Reuse,
            redraw(),
            Reuse,
            Draw,
            Draw,
            redraw(),
            redraw(),
        ];
        require(
            pictures == expected,
            &format!("picture did not follow the content: {pictures:?}"),
        )
    }

    fn verify_draw_stats() -> Result<(), String> {
        let area = |left, right| PixelArea {
            left,
            top: 0.0,
            right,
            bottom: 64.0,
        };
        let whole = |drawn| UnchangedContentId { view: None, drawn };
        let redraw = PrefixPicture::Redraw(vec![area(0.0, 64.0), area(128.0, 256.0)]);
        let mut stats = DrawStats::default();
        let mut previous = None;
        for (picture, content) in [
            (PrefixPicture::Draw, None),
            (PrefixPicture::Draw, Some(whole(1))),
            (PrefixPicture::Store, Some(content_id(2))),
            (PrefixPicture::Reuse, Some(content_id(2))),
            (redraw, Some(content_id(3))),
        ] {
            stats.count_frame(&picture, content, previous);
            previous = content;
        }
        let expected = DrawStats {
            frames: 5,
            repaints: 3,
            uncached: 2,
            picture_draws: 2,
            picture_stores: 1,
            picture_redraws: 1,
            picture_reuses: 1,
            redrawn_pixels: 192 * 64,
            ..DrawStats::default()
        };
        require(stats == expected, &format!("miscounted frames: {stats:?}"))
    }

    fn verify_prefix_picture_cache() -> Result<(), String> {
        use PrefixPicture::{Draw, Reuse, Store};
        let mut cache = PrefixPictureCache::default();
        let mut run = |frames: &[(Option<u64>, PrefixPicture)], message: &str| {
            frames.iter().try_for_each(|(painted, expected)| {
                let picture = cache.next_frame(painted.map(content_id), || None);
                require(picture == *expected, message)
            })
        };
        run(
            &[
                (None, Draw),
                (Some(1), Draw),
                (Some(1), Store),
                (Some(1), Reuse),
            ],
            "settled content was not stored once and reused",
        )?;
        run(
            &[
                (None, Draw),
                (Some(2), Draw),
                (None, Draw),
                (Some(3), Draw),
                (Some(4), Draw),
            ],
            "changing content was stored or drawn from an old picture",
        )?;
        run(
            &[
                (Some(4), Store),
                (Some(4), Reuse),
                (None, Draw),
                (Some(4), Reuse),
            ],
            "changed content did not replace the picture",
        )?;
        require(cache.holds_picture(), "picture in use was released")?;

        let mut show = |frames: &[(u64, PrefixPicture)], message: &str| {
            frames.iter().try_for_each(|(drawn, expected)| {
                let id = UnchangedContentId {
                    view: None,
                    drawn: *drawn,
                };
                require(cache.next_frame(Some(id), || None) == *expected, message)
            })
        };
        show(
            &[(4, Draw), (4, Draw), (4, Store), (4, Reuse), (4, Reuse)],
            "scene shown again was not stored once and reused",
        )?;
        show(
            &[(5, Draw), (5, Draw), (6, Draw), (6, Draw), (7, Draw)],
            "scene drawn at half the display rate was stored",
        )?;
        for _ in 0..MAX_UNUSED_PICTURE_FRAMES {
            cache.next_frame(None, || None);
        }
        require(!cache.holds_picture(), "unused picture was kept")
    }

    fn verify_packed_paths() -> Result<(), String> {
        const WIDTH: u32 = 100;
        let window = bounds(0.0, 0.0, 1000.0, 1000.0, 1.0);
        let build = |items: &[(usize, [f32; 4])]| {
            let mut scene = Scene::default();
            for (id, (kind, [x, y, width, height])) in items.iter().enumerate() {
                let area = bounds(*x, *y, *width, *height, 1.0);
                scene.insert_primitive(primitive(*kind, id as u32, area, window));
            }
            scene.finish();
            scene
        };
        // Two batches over the same pixels, separated by a quad, and a distant
        // path that shares the first batch.
        let scene = build(&[
            (2, [500.0, 400.0, 60.0, 20.0]),
            (2, [10.0, 900.0, 30.5, 10.0]),
            (1, [500.0, 400.0, 60.0, 20.0]),
            (2, [500.0, 400.0, 60.0, 20.0]),
        ]);
        let Some(packed) = scene.pack_paths(&ALL_DRAW_ORDERS, WIDTH, 41) else {
            return Err("areas that fit were not packed".to_owned());
        };
        require(
            packed.copies.iter().map(Vec::len).eq([2, 1])
                && packed.path_offsets.len() == scene.paths.len(),
            "distant paths were not packed separately",
        )?;
        let placed: Vec<_> = packed
            .copies
            .iter()
            .flatten()
            .flat_map(|copy| {
                copy.bounds.iter().map(|bounds| {
                    PixelArea::covering(Bounds {
                        origin: bounds.origin + copy.offset,
                        size: bounds.size,
                    })
                })
            })
            .collect();
        for (index, area) in placed.iter().enumerate() {
            require(
                area.left >= 0.0 && area.top >= 0.0 && area.right <= 100.0 && area.bottom <= 41.0,
                "packed area left the texture",
            )?;
            require(
                placed[..index].iter().all(|other| area.is_disjoint(other)),
                "packed areas overlap",
            )?;
        }
        require(
            packed
                .path_offsets
                .iter()
                .all(|offset| offset.x == offset.x.round() && offset.y == offset.y.round()),
            "packing moved paths by part of a pixel",
        )?;
        require(
            scene.pack_paths(&ALL_DRAW_ORDERS, WIDTH, 40).is_none()
                && scene.pack_paths(&ALL_DRAW_ORDERS, 59, 1000).is_none()
                && build(&[]).pack_paths(&ALL_DRAW_ORDERS, WIDTH, 41).is_none(),
            "shapes that do not fit were packed",
        )?;

        // The last path joins two that were apart, so all three move together
        // and the combined draw orders are copied once.
        let scene = build(&[
            (2, [100.0, 100.0, 10.0, 10.0]),
            (2, [120.0, 100.0, 10.0, 10.0]),
            (2, [105.0, 105.0, 20.0, 10.0]),
        ]);
        let joined = scene.pack_paths(&ALL_DRAW_ORDERS, WIDTH, 41);
        require(
            joined.is_some_and(|packed| {
                packed.copies.len() == 1
                    && packed.copies[0].len() == 1
                    && packed.copies[0][0].bounds == [bounds(100.0, 100.0, 30.0, 15.0, 1.0)]
                    && packed
                        .path_offsets
                        .windows(2)
                        .all(|pair| pair[0] == pair[1])
            }),
            "touching paths were separated",
        )
    }

    /// Slices of paths in the passes, in sequence.
    fn path_ranges(
        scene: &Scene,
        orders: &Range<DrawOrder>,
        damage: Option<&[PixelArea]>,
    ) -> Vec<Range<usize>> {
        let passes = scene.path_passes(orders, damage);
        passes.into_iter().flat_map(|pass| pass.paths).collect()
    }

    fn verify_damaged_path_passes() -> Result<(), String> {
        let mask = bounds(0.0, 0.0, 200.0, 200.0, 1.0);
        let mut scene = Scene::default();
        // A quad over each path and under the next one separates the batches.
        for (id, x) in [10.0, 60.0, 110.0].into_iter().enumerate() {
            let path = bounds(x, 10.0, 20.0, 20.0, 1.0);
            let quad = bounds(x, 10.0, 60.0, 20.0, 1.0);
            scene.insert_primitive(primitive(2, id as u32, path, mask));
            scene.insert_primitive(primitive(1, id as u32, quad, mask));
        }
        scene.finish();
        let area = |left, right| PixelArea {
            left,
            top: 0.0,
            right,
            bottom: 64.0,
        };
        let passes = |damage: &[PixelArea]| scene.path_passes(&ALL_DRAW_ORDERS, Some(damage));
        let pass = |batches, paths: &[Range<usize>]| PathPass {
            batches,
            paths: paths.iter().cloned().collect(),
        };
        require(
            scene.path_passes(&ALL_DRAW_ORDERS, None) == [pass(3, &[0..3])],
            "separate path batches did not share a pass",
        )?;
        require(
            passes(&[area(0.0, 64.0), area(128.0, 192.0)]) == [pass(3, &[0..3])]
                && passes(&[area(0.0, 20.0), area(120.0, 192.0)]) == [pass(2, &[0..1, 2..3])]
                && passes(&[area(150.0, 192.0)]).is_empty(),
            "path pass did not match the damaged batches",
        )
    }

    fn verify_path_passes() -> Result<(), String> {
        const QUAD: usize = 1;
        const PATH: usize = 2;
        // Each entry is a kind and its x, y, width and height. A quad over a
        // path, or under one, splits the paths into separate batches.
        let passes = |items: &[(usize, [f32; 4])]| {
            let mask = bounds(0.0, 0.0, 200.0, 200.0, 1.0);
            let mut scene = Scene::default();
            for (id, (kind, [x, y, width, height])) in items.iter().enumerate() {
                let area = bounds(*x, *y, *width, *height, 1.0);
                scene.insert_primitive(primitive(*kind, id as u32, area, mask));
            }
            scene.finish();
            let batches = scene
                .batches()
                .filter(|batch| matches!(batch, PrimitiveBatch::Paths(_)))
                .count();
            (batches, path_ranges(&scene, &ALL_DRAW_ORDERS, None))
        };
        let split = |second: [f32; 4]| {
            passes(&[
                (PATH, [10.0, 10.0, 20.0, 20.0]),
                (QUAD, [10.0, 10.0, 20.0, 20.0]),
                (QUAD, [60.0, 60.0, 20.0, 20.0]),
                (QUAD, [60.0, 60.0, 20.0, 20.0]),
                (PATH, second),
            ])
        };
        require(passes(&[]) == (0, vec![]), "pass without paths")?;
        require(
            split([60.0, 60.0, 20.0, 20.0]) == (2, vec![0..2]),
            "separate paths did not share a pass",
        )?;
        require(
            split([30.0, 10.0, 40.0, 60.0]) == (2, vec![0..2]),
            "paths meeting at a pixel edge did not share a pass",
        )?;
        require(
            split([29.0, 10.0, 40.0, 60.0]) == (2, vec![0..1, 1..2]),
            "overlapping paths shared a pass",
        )?;
        require(
            passes(&[
                (PATH, [10.0, 10.0, 20.4, 20.0]),
                (QUAD, [10.0, 10.0, 20.0, 20.0]),
                (QUAD, [60.0, 60.0, 20.0, 20.0]),
                (QUAD, [60.0, 60.0, 20.0, 20.0]),
                (PATH, [30.6, 10.0, 40.0, 60.0]),
            ]) == (2, vec![0..1, 1..2]),
            "paths sharing a fractional pixel shared a pass",
        )?;
        // The first batch combines draw orders, so it copies the area spanning
        // both its paths, which the last path overlaps without touching either.
        require(
            passes(&[
                (PATH, [10.0, 10.0, 20.0, 20.0]),
                (PATH, [25.0, 25.0, 20.0, 20.0]),
                (QUAD, [35.0, 20.0, 10.0, 10.0]),
                (PATH, [36.0, 10.0, 9.0, 14.0]),
            ]) == (2, vec![0..2, 2..3]),
            "a path inside another batch's copied area shared its pass",
        )
    }

    pub(super) fn verify() -> Result<(), String> {
        verify_transformed_sprite_coverage()?;
        verify_fresh_ordered_group()?;
        verify_path_clone_value_semantics()?;
        verify_disjoint_path_pair()?;
        verify_rounded_replay_envelope()?;
        verify_path_passes()?;
        verify_damaged_path_passes()?;
        verify_packed_paths()?;
        verify_unchanged_prefix()?;
        verify_retainable_content()?;
        verify_prefix_picture_cache()?;
        verify_tile_damage()?;
        verify_draw_stats()?;
        for scale in [1.0, 2.0] {
            for seed in 1..=12 {
                let (previous, range) = source(scale, seed);
                let mut fast = Scene::default();
                let mut legacy = Scene::default();
                let mask = bounds(-40.0, -40.0, 160.0, 160.0, scale);
                let prefix = primitive(2, 100, bounds(-10.0, -6.0, 30.0, 19.0, scale), mask);
                fast.insert_primitive(prefix.clone());
                legacy.insert_primitive(prefix);
                require(
                    fast.try_bulk_replay(range.clone(), &previous),
                    "balanced mixed replay unexpectedly refused",
                )?;
                legacy.replay_legacy(range.clone(), &previous);
                // Another cached range, followed by a live translucent overlay.
                require(
                    fast.try_bulk_replay(range.clone(), &previous),
                    "second cached range refused",
                )?;
                legacy.replay_legacy(range, &previous);
                let suffix = primitive(1, 101, bounds(-3.0, -1.0, 44.0, 31.0, scale), mask);
                fast.insert_primitive(suffix.clone());
                legacy.insert_primitive(suffix);
                equivalent(&mut fast, &mut legacy)?;
                let mut next_fast = Scene::default();
                let mut next_legacy = Scene::default();
                require(
                    next_fast.try_bulk_replay(0..fast.len(), &fast),
                    "repeated fast replay refused",
                )?;
                next_legacy.replay_legacy(0..legacy.len(), &legacy);
                equivalent(&mut next_fast, &mut next_legacy)?;
                // Current external layer must preserve the original fallback.
                let mut fallback = Scene::default();
                let mut reference = Scene::default();
                fallback.push_layer(mask);
                reference.push_layer(mask);
                refused(&mut fallback, 0..next_fast.len(), &next_fast)?;
                fallback.replay(0..next_fast.len(), &next_fast);
                reference.replay_legacy(0..next_legacy.len(), &next_legacy);
                fallback.pop_layer();
                reference.pop_layer();
                equivalent(&mut fallback, &mut reference)?;

                // Fixed cached content across generations, with fresh live
                // prefix/overlay each frame. Rebased intervals must not grow
                // merely because the previous source was itself bulk replayed.
                let mut old_fast = fast;
                let mut old_legacy = legacy;
                let mut cached_fast = 1..old_fast.len() - 1;
                let mut cached_legacy = 1..old_legacy.len() - 1;
                let span = |scene: &Scene, range: Range<usize>| {
                    let mut orders = scene.paint_operations[range]
                        .iter()
                        .filter_map(|operation| match operation {
                            PaintOperation::Primitive(value) => Some(value.order()),
                            _ => None,
                        });
                    let first = orders.next().unwrap_or(0);
                    let (min, max) = orders.fold((first, first), |(min, max), order| {
                        (min.min(order), max.max(order))
                    });
                    max - min
                };
                let original_span = span(&old_fast, cached_fast.clone());
                for generation in 0..8 {
                    let mut current_fast = Scene::default();
                    let mut current_legacy = Scene::default();
                    let prefix = primitive(
                        2,
                        150,
                        bounds(-10.0 + generation as f32 * 0.5, -6.0, 30.0, 19.0, scale),
                        mask,
                    );
                    current_fast.insert_primitive(prefix.clone());
                    current_legacy.insert_primitive(prefix);
                    let start = current_fast.len();
                    require(
                        current_fast.try_bulk_replay(cached_fast, &old_fast),
                        "bulk-to-bulk cached generation refused",
                    )?;
                    current_legacy.replay_legacy(cached_legacy, &old_legacy);
                    let end = current_fast.len();
                    require(
                        span(&current_fast, start..end) == original_span,
                        "cached order span inflated across frames",
                    )?;
                    let overlay = primitive(
                        1,
                        151,
                        bounds(-3.0, generation as f32 * 0.25, 44.0, 31.0, scale),
                        mask,
                    );
                    current_fast.insert_primitive(overlay.clone());
                    current_legacy.insert_primitive(overlay);
                    equivalent(&mut current_fast, &mut current_legacy)?;
                    cached_fast = start..end;
                    cached_legacy = 1..current_legacy.len() - 1;
                    old_fast = current_fast;
                    old_legacy = current_legacy;
                }
            }
        }
        let area = bounds(0.0, 0.0, 20.0, 20.0, 1.0);
        let mut previous = Scene::default();
        previous.push_layer(area);
        previous.insert_primitive(primitive(1, 1, area, area));
        previous.pop_layer();
        let mut destination = Scene::default();
        refused(&mut destination, 1..2, &previous)?; // Old external layer.
        refused(&mut destination, 0..2, &previous)?; // Unbalanced contained layer.
        refused(&mut destination, 2..3, &previous)?; // End without start.
        refused(&mut destination, 4..5, &previous)?; // Invalid internal range.
        refused(&mut destination, 0..0, &previous)?; // Empty range safely falls back.
        let mut nested = Scene::default();
        nested.push_layer(area);
        nested.push_layer(area);
        nested.insert_primitive(primitive(1, 1, area, area));
        nested.pop_layer();
        nested.insert_primitive(primitive(1, 2, area, area));
        nested.pop_layer();
        nested.insert_primitive(primitive(1, 3, area, area));
        refused(&mut destination, 2..3, &nested)?;
        refused(&mut destination, 4..5, &nested)?;
        let mut replayed = Scene::default();
        require(
            replayed.try_bulk_replay(0..7, &nested),
            "balanced nested layer should replay",
        )?;
        refused(&mut destination, 2..3, &replayed)?;
        refused(&mut destination, 4..5, &replayed)?;
        require(
            destination.try_bulk_replay(6..7, &replayed),
            "range after outer layer should replay",
        )?;
        destination.clear();
        let mut malformed_prefix = Scene::default();
        malformed_prefix.pop_layer();
        malformed_prefix
            .paint_operations
            .push(PaintOperation::Primitive(primitive(1, 2, area, area)));
        refused(&mut destination, 1..2, &malformed_prefix)?;
        refused(&mut destination, 0..1, &malformed_prefix)?;
        let mut empty = Scene::default();
        empty
            .paint_operations
            .push(PaintOperation::Primitive(primitive(
                1,
                3,
                bounds(0.0, 0.0, 0.0, 10.0, 1.0),
                area,
            )));
        refused(&mut destination, 0..1, &empty)?;
        destination.replay(0..1, &empty);
        require(
            destination.len() == 0,
            "empty primitive replay gained a paint operation",
        )?;
        for invalid in [
            bounds(f32::NAN, 0.0, 1.0, 1.0, 1.0),
            bounds(0.0, 0.0, f32::INFINITY, 1.0, 1.0),
        ] {
            let mut source = Scene::default();
            source
                .paint_operations
                .push(PaintOperation::Primitive(primitive(1, 4, invalid, area)));
            refused(&mut destination, 0..1, &source)?;
        }
        let negative = bounds(0.0, 0.0, -1.0, 10.0, 1.0);
        let mut invalid_layer = Scene::default();
        invalid_layer.push_layer(negative);
        invalid_layer
            .paint_operations
            .push(PaintOperation::Primitive(primitive(1, 7, area, area)));
        invalid_layer.pop_layer();
        refused(&mut destination, 0..3, &invalid_layer)?;
        for (extent, mask) in [
            (negative, area),
            (area, negative),
            (area, bounds(0.0, 0.0, f32::INFINITY, 10.0, 1.0)),
        ] {
            let mut invalid = Scene::default();
            invalid
                .paint_operations
                .push(PaintOperation::Primitive(primitive(1, 8, extent, mask)));
            refused(&mut destination, 0..1, &invalid)?;
        }
        let mut clipped = Scene::default();
        clipped.insert_primitive(primitive(1, 9, area, area));
        clipped
            .paint_operations
            .push(PaintOperation::Primitive(primitive(
                3,
                10,
                bounds(50.0, 50.0, 10.0, 10.0, 1.0),
                area,
            )));
        clipped.insert_primitive(primitive(2, 11, area, area));
        let mut fast_clipped = Scene::default();
        let mut old_clipped = Scene::default();
        require(
            fast_clipped.try_bulk_replay(0..clipped.len(), &clipped),
            "mixed visible/clipped replay refused",
        )?;
        old_clipped.replay_legacy(0..clipped.len(), &clipped);
        equivalent(&mut fast_clipped, &mut old_clipped)?;
        let mut overflow_union = Scene::default();
        for x in [-3.0e38, 2.0e38] {
            let extent = bounds(x, 0.0, 1.0e38, 1.0, 1.0);
            overflow_union
                .paint_operations
                .push(PaintOperation::Primitive(primitive(1, 5, extent, extent)));
        }
        refused(&mut destination, 0..2, &overflow_union)?;
        let before = fingerprint(&destination);
        require(
            destination
                .primitive_bounds
                .reserve(area, u32::MAX)
                .is_none(),
            "overflowing reservation accepted",
        )?;
        require(
            before == fingerprint(&destination),
            "overflowing reservation mutated tree",
        )?;
        require(
            destination
                .primitive_bounds
                .reserve(area, u32::MAX - 2)
                .is_some(),
            "valid near-limit reservation refused",
        )?;
        let mut normal = Scene::default();
        normal.insert_primitive(primitive(1, 6, area, area));
        refused(&mut destination, 0..normal.len(), &normal)?;
        Ok(())
    }
}

impl Path<Pixels> {
    /// Translate in logical pixels, then scale the retained path into a scene path.
    pub(crate) fn scale_with_offset(
        &self,
        factor: f32,
        offset: Point<Pixels>,
        content_mask: &ContentMask<Pixels>,
    ) -> Path<ScaledPixels> {
        Path {
            id: self.id,
            order: self.order,
            bounds: Bounds {
                origin: (self.bounds.origin + offset).scale(factor),
                size: self.bounds.size.scale(factor),
            },
            content_mask: content_mask.scale(factor),
            vertices: PathVertices::Shared(Arc::new(
                self.vertices
                    .iter()
                    .map(|vertex| vertex.scale_with_offset(factor, offset))
                    .collect(),
            )),
            start: (self.start + offset).scale(factor),
            current: (self.current + offset).scale(factor),
            contour_count: self.contour_count,
            color: self.color,
        }
    }
}

impl PathVertex<Pixels> {
    fn scale_with_offset(&self, factor: f32, offset: Point<Pixels>) -> PathVertex<ScaledPixels> {
        PathVertex {
            xy_position: (self.xy_position + offset).scale(factor),
            st_position: self.st_position,
            content_mask: self.content_mask.scale(factor),
        }
    }
}
