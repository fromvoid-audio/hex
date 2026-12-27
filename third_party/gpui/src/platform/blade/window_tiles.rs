use crate::{PixelArea, TileFingerprints};
use anyhow::{Context as _, Result};
use blade_graphics as gpu;
use core_graphics::{
    color_space::{CGColorSpace, kCGColorSpaceSRGB},
    geometry::{CGPoint, CGRect, CGSize},
};
use foreign_types::ForeignType as _;
use objc::{
    class, msg_send,
    rc::{StrongPtr, autoreleasepool},
    runtime::{NO, Object, YES},
    sel, sel_impl,
};
use std::ffi::c_void;

/// Playheads, meters and faders are taller than wide, and so are the tiles. A
/// tile costs a render pass and a layer, so there should not be many.
/// The size is a multiple of the squares that are compared for changes.
const TILE_SIZE: [u32; 2] = [256, 512];
/// One buffer is on screen, one waits for the display and one is drawn. The
/// last is for a display server that is late.
const MAX_BUFFERS: usize = 4;
/// The space below may shrink or grow.
const LAYER_KEEPS_TOP: u32 = 1 << 3;
const PIXEL_FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");

unsafe extern "C" {
    fn CGColorSpaceCopyPropertyList(space: *const c_void) -> *mut Object;
}

/// Waits until the GPU has accepted the work, which takes about 0.1 ms. From then
/// on the system keeps the display from reading a surface before the GPU has
/// finished drawing it. Returns false if the caller must wait for the GPU itself.
pub(super) fn wait_until_scheduled(work: &gpu::SyncPoint) -> bool {
    const { assert!(size_of::<gpu::SyncPoint>() == size_of::<*mut Object>()) };
    // SAFETY: the pinned blade-graphics 0.7.1 keeps one field in a sync point, a
    // retained command buffer. As the sizes are equal, it is at offset zero. The
    // buffer stays alive while `work` is borrowed, and was committed by `submit`.
    unsafe {
        let buffer = *std::ptr::from_ref(work).cast::<*mut Object>();
        let known: objc::runtime::BOOL =
            msg_send![buffer, respondsToSelector: sel!(waitUntilScheduled)];
        if known == NO {
            return false;
        }
        let _: () = msg_send![buffer, waitUntilScheduled];
    }
    true
}

/// Shows a window as a grid of small layers, so that a small change costs little
/// both here and in the display server, which composes only changed layers. All
/// layers change in one transaction. All use is on the main thread.
pub(super) struct WindowTiles {
    /// Holds the layers of the tiles.
    layer: StrongPtr,
    size: gpu::Extent,
    tiles: Vec<WindowTile>,
    /// All pixels of the window, from which the tiles are copied.
    pub(super) picture: (gpu::Texture, gpu::TextureView),
    /// What `picture` shows, if known.
    pub(super) shown: Option<TileFingerprints>,
}

struct WindowTile {
    layer: StrongPtr,
    area: PixelArea,
    buffers: Vec<TileBuffer>,
    /// The buffer given to the layer last, which may not be on screen yet.
    presented: Option<usize>,
}

struct TileBuffer {
    surface: StrongPtr,
    view: gpu::TextureView,
}

/// A tile that must be drawn again, and the buffer to draw it into.
pub(super) struct ChangedTile {
    index: usize,
    buffer: usize,
    pub(super) area: PixelArea,
    /// The part of the area that changed.
    pub(super) change: PixelArea,
    pub(super) view: gpu::TextureView,
}

impl WindowTiles {
    /// `picture` must have the given size. The tiles destroy it.
    pub(super) fn new(size: gpu::Extent, picture: (gpu::Texture, gpu::TextureView)) -> Self {
        let layer = new_layer();
        let [width, height] = TILE_SIZE;
        let mut tiles = Vec::new();
        for top in (0..size.height).step_by(height as usize) {
            for left in (0..size.width).step_by(width as usize) {
                let tile = new_layer();
                // SAFETY: both layers are alive, and the outer retains the inner.
                unsafe {
                    let _: () = msg_send![*tile, setOpaque: YES];
                    // Neighbors must meet without a seam.
                    let _: () = msg_send![*tile, setEdgeAntialiasingMask: 0_u32];
                    let _: () = msg_send![*layer, addSublayer: *tile];
                }
                tiles.push(WindowTile {
                    layer: tile,
                    area: PixelArea {
                        left: left as f32,
                        top: top as f32,
                        right: (left + width).min(size.width) as f32,
                        bottom: (top + height).min(size.height) as f32,
                    },
                    buffers: Vec::new(),
                    presented: None,
                });
            }
        }
        Self {
            layer,
            size,
            tiles,
            picture,
            shown: None,
        }
    }

    pub(super) fn size(&self) -> gpu::Extent {
        self.size
    }

    /// Tiles that differ between what the window shows and `next`, with buffers
    /// that the display does not read. Without knowing both, that is all tiles.
    pub(super) fn acquire(
        &mut self,
        gpu: &gpu::Context,
        next: Option<&TileFingerprints>,
    ) -> Result<Vec<ChangedTile>> {
        let known = next.zip(self.shown.as_ref());
        let mut changed = Vec::new();
        for (index, tile) in self.tiles.iter_mut().enumerate() {
            let change = match known {
                Some((next, shown)) => next.change_within(shown, &tile.area),
                None => Some(tile.area),
            };
            let Some(change) = change else {
                continue;
            };
            let (buffer, view) = tile.acquire(gpu)?;
            changed.push(ChangedTile {
                index,
                buffer,
                area: tile.area,
                change,
                view,
            });
        }
        Ok(changed)
    }

    /// Shows the changed tiles together, above the content of `parent` and below
    /// its other layers. The GPU must have accepted the work that draws them.
    pub(super) fn present(&mut self, changed: &[ChangedTile], parent: &metal::MetalLayerRef) {
        // SAFETY: the layers and surfaces are alive, the selectors have these
        // types, and Core Animation retains what it is given.
        autoreleasepool(|| unsafe {
            let _: () = msg_send![class!(CATransaction), begin];
            let _: () = msg_send![class!(CATransaction), setDisableActions: YES];
            self.place(parent);
            for change in changed {
                let tile = &mut self.tiles[change.index];
                tile.presented = Some(change.buffer);
                let surface = *tile.buffers[change.buffer].surface;
                let _: () = msg_send![*tile.layer, setContents: surface];
            }
            let _: () = msg_send![class!(CATransaction), commit];
        });
    }

    /// Puts the tiles at the top left of `parent`, if they are not there yet.
    ///
    /// # Safety
    /// Must be called on the main thread in a transaction.
    unsafe fn place(&self, parent: &metal::MetalLayerRef) {
        // SAFETY: the layers are alive and the selectors have these types.
        unsafe {
            let bounds: CGRect = msg_send![parent, bounds];
            let scale: f64 = msg_send![parent, contentsScale];
            let points = |pixels: f32| f64::from(pixels) / scale;
            let height = points(self.size.height as f32);
            // The vertical axis of layers points up.
            let frame = CGRect::new(
                &CGPoint::new(0.0, bounds.size.height - height),
                &CGSize::new(points(self.size.width as f32), height),
            );
            let superlayer: *mut Object = msg_send![*self.layer, superlayer];
            let placed: CGRect = msg_send![*self.layer, frame];
            if !superlayer.is_null()
                && placed.origin.y == frame.origin.y
                && placed.size.width == frame.size.width
                && placed.size.height == frame.size.height
            {
                return;
            }
            let _: () = msg_send![*self.layer, setFrame: frame];
            for tile in &self.tiles {
                let origin =
                    CGPoint::new(points(tile.area.left), height - points(tile.area.bottom));
                let size = CGSize::new(points(tile.area.width()), points(tile.area.height()));
                let _: () = msg_send![*tile.layer, setContentsScale: scale];
                let _: () = msg_send![*tile.layer, setFrame: CGRect::new(&origin, &size)];
            }
            if superlayer.is_null() {
                let _: () = msg_send![*self.layer, setZPosition: -1.0_f64];
                let _: () = msg_send![*self.layer, setAutoresizingMask: LAYER_KEEPS_TOP];
                let _: () = msg_send![parent, insertSublayer: *self.layer atIndex: 0_u32];
            }
        }
    }

    /// Uncovers the parent layer, or what replaces the tiles in the current
    /// transaction. The GPU must have finished every frame that used the tiles.
    pub(super) fn destroy(self, gpu: &gpu::Context) {
        for buffer in self.tiles.iter().flat_map(|tile| &tile.buffers) {
            gpu.destroy_texture_view(buffer.view);
        }
        gpu.destroy_texture_view(self.picture.1);
        gpu.destroy_texture(self.picture.0);
        // SAFETY: the layer is alive.
        unsafe {
            let _: () = msg_send![class!(CATransaction), begin];
            let _: () = msg_send![class!(CATransaction), setDisableActions: YES];
            let _: () = msg_send![*self.layer, removeFromSuperlayer];
            let _: () = msg_send![class!(CATransaction), commit];
        }
    }

    /// Reads the pixels presented last, as rows of BGRA. The GPU must have
    /// finished drawing them.
    #[cfg(feature = "test-support")]
    pub(super) fn presented_pixels(&self) -> Option<Vec<u8>> {
        let window_row = self.size.width as usize * 4;
        let mut pixels = vec![0; window_row * self.size.height as usize];
        for tile in &self.tiles {
            let surface = *tile.buffers[tile.presented?].surface;
            let row_bytes = tile.area.width() as usize * 4;
            // SAFETY: the surface is locked while its rows are read, and each
            // row holds at least the tile's width in pixels of 4 bytes.
            unsafe {
                let status: i32 = msg_send![surface, lockWithOptions: 1_u32
                    seed: std::ptr::null_mut::<u32>()];
                if status != 0 {
                    return None;
                }
                let base: *const u8 = msg_send![surface, baseAddress];
                let stride: isize = msg_send![surface, bytesPerRow];
                for row in 0..tile.area.height() as usize {
                    let source = base.offset(row as isize * stride);
                    let start =
                        (tile.area.top as usize + row) * window_row + tile.area.left as usize * 4;
                    pixels[start..start + row_bytes]
                        .copy_from_slice(std::slice::from_raw_parts(source, row_bytes));
                }
                let _: i32 = msg_send![surface, unlockWithOptions: 1_u32
                    seed: std::ptr::null_mut::<u32>()];
            }
        }
        Some(pixels)
    }
}

impl WindowTile {
    fn acquire(&mut self, gpu: &gpu::Context) -> Result<(usize, gpu::TextureView)> {
        let free = (0..self.buffers.len()).find(|index| {
            // SAFETY: the surface is alive, and any thread may ask this.
            let in_use: objc::runtime::BOOL =
                unsafe { msg_send![*self.buffers[*index].surface, isInUse] };
            in_use == NO && self.presented != Some(*index)
        });
        let index = match free {
            Some(index) => index,
            None => {
                anyhow::ensure!(
                    self.buffers.len() < MAX_BUFFERS,
                    "the display still reads every buffer of a tile"
                );
                let size = gpu::Extent {
                    width: self.area.width() as u32,
                    height: self.area.height() as u32,
                    depth: 1,
                };
                self.buffers.push(TileBuffer::new(gpu, size)?);
                self.buffers.len() - 1
            }
        };
        Ok((index, self.buffers[index].view))
    }
}

fn new_layer() -> StrongPtr {
    // SAFETY: `new` returns an owned layer.
    unsafe { StrongPtr::new(msg_send![class!(CALayer), new]) }
}

impl TileBuffer {
    fn new(gpu: &gpu::Context, size: gpu::Extent) -> Result<Self> {
        autoreleasepool(|| {
            let surface = create_surface(size)?;
            let descriptor = metal::TextureDescriptor::new();
            descriptor.set_pixel_format(metal::MTLPixelFormat::BGRA8Unorm);
            descriptor.set_width(size.width.into());
            descriptor.set_height(size.height.into());
            descriptor.set_usage(metal::MTLTextureUsage::RenderTarget);
            let device = gpu.metal_device();
            // SAFETY: the context keeps its device alive, and both types name
            // the same Objective-C protocol.
            let device: &metal::DeviceRef = unsafe {
                foreign_types::ForeignTypeRef::from_ptr(
                    objc2::rc::Retained::as_ptr(&device) as *mut _
                )
            };
            descriptor.set_storage_mode(if device.has_unified_memory() {
                metal::MTLStorageMode::Shared
            } else {
                metal::MTLStorageMode::Managed
            });
            // SAFETY: the method returns an owned texture or null. The view takes
            // its own reference, which `destroy_texture_view` gives back. The
            // texture keeps the surface alive.
            let view = unsafe {
                let texture: *mut Object = msg_send![device,
                    newTextureWithDescriptor: descriptor.as_ptr() as *mut Object
                    iosurface: *surface
                    plane: 0_usize];
                let texture = objc2::rc::Retained::from_raw(
                    texture as *mut objc2::runtime::ProtocolObject<dyn objc2_metal::MTLTexture>,
                )
                .context("could not create a texture for a window tile")?;
                gpu::TextureView::from_metal_texture(&texture, gpu::TexelAspects::COLOR)
            };
            Ok(Self { surface, view })
        })
    }
}

/// Creates shared memory for the pixels of one tile. A Metal layer without a
/// color space shows its pixels as sRGB, so the surface must say the same.
fn create_surface(size: gpu::Extent) -> Result<StrongPtr> {
    // SAFETY: the selectors have these types. `initWithProperties:` consumes the
    // allocation and returns an owned surface or null. The dictionary and its
    // values are autoreleased, and the caller drains the pool.
    unsafe {
        let string = |text: &std::ffi::CStr| -> *mut Object {
            msg_send![class!(NSString), stringWithUTF8String: text.as_ptr()]
        };
        let number = |value: u32| -> *mut Object {
            msg_send![class!(NSNumber), numberWithUnsignedInt: value]
        };
        let properties: *mut Object = msg_send![class!(NSMutableDictionary), dictionary];
        for (key, value) in [
            (c"IOSurfaceWidth", size.width),
            (c"IOSurfaceHeight", size.height),
            (c"IOSurfaceBytesPerElement", 4),
            (c"IOSurfacePixelFormat", PIXEL_FORMAT_BGRA),
        ] {
            let _: () = msg_send![properties, setObject: number(value) forKey: string(key)];
        }
        let surface: *mut Object = msg_send![class!(IOSurface), alloc];
        let surface: *mut Object = msg_send![surface, initWithProperties: properties];
        anyhow::ensure!(!surface.is_null(), "could not create a window tile");
        let surface = StrongPtr::new(surface);
        let srgb = CGColorSpace::create_with_name(kCGColorSpaceSRGB)
            .context("the sRGB color space is missing")?;
        let color_space = CGColorSpaceCopyPropertyList(srgb.as_ptr() as *const c_void);
        anyhow::ensure!(!color_space.is_null(), "the sRGB color space is not usable");
        let color_space = StrongPtr::new(color_space);
        let _: () = msg_send![*surface, setAttachment: *color_space
            forKey: string(c"IOSurfaceColorSpace")];
        Ok(surface)
    }
}
