use crate::TileFingerprints;
use anyhow::{Context as _, Result};
use blade_graphics as gpu;
use core_graphics::{
    color_space::{CGColorSpace, kCGColorSpaceSRGB},
    geometry::CGRect,
};
use foreign_types::ForeignType as _;
use objc::{
    class, msg_send,
    rc::{StrongPtr, autoreleasepool},
    runtime::{NO, Object, YES},
    sel, sel_impl,
};
use std::ffi::c_void;

/// One buffer is on screen, one waits for the display and one is drawn. The
/// last is for a display server that is late.
const MAX_BUFFERS: usize = 4;
const PIXEL_FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");
const LAYER_RESIZES_WITH_PARENT: u32 = 1 << 1 | 1 << 4;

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

/// Window-sized buffers that keep their pixels between frames, unlike the
/// drawables of a Metal layer. A frame then draws only what changed since its
/// buffer was last shown. All use is on the main thread.
pub(super) struct WindowBuffers {
    layer: StrongPtr,
    size: gpu::Extent,
    buffers: Vec<WindowBuffer>,
    /// The buffer presented last, which may not be on screen yet.
    presented: Option<usize>,
}

struct WindowBuffer {
    surface: StrongPtr,
    view: gpu::TextureView,
    shown: Option<TileFingerprints>,
}

impl WindowBuffers {
    pub(super) fn new(size: gpu::Extent) -> Self {
        // SAFETY: `new` returns an owned layer.
        let layer = unsafe { StrongPtr::new(msg_send![class!(CALayer), new]) };
        Self {
            layer,
            size,
            buffers: Vec::new(),
            presented: None,
        }
    }

    pub(super) fn size(&self) -> gpu::Extent {
        self.size
    }

    /// A buffer that the display does not read, and what it shows, if known.
    /// The caller redraws it, so its record is taken.
    pub(super) fn acquire(
        &mut self,
        gpu: &gpu::Context,
    ) -> Result<(usize, gpu::TextureView, Option<TileFingerprints>)> {
        let free = (0..self.buffers.len()).find(|index| {
            // SAFETY: the surface is alive, and any thread may ask this.
            let in_use: bool = unsafe {
                let in_use: objc::runtime::BOOL = msg_send![*self.buffers[*index].surface, isInUse];
                in_use != NO
            };
            !in_use && self.presented != Some(*index)
        });
        let index = match free {
            Some(index) => index,
            None => {
                anyhow::ensure!(
                    self.buffers.len() < MAX_BUFFERS,
                    "the display still reads every window buffer"
                );
                self.buffers.push(WindowBuffer::new(gpu, self.size)?);
                self.buffers.len() - 1
            }
        };
        let buffer = &mut self.buffers[index];
        Ok((index, buffer.view, buffer.shown.take()))
    }

    /// Shows a buffer, above the content of `parent` and below its other layers.
    /// The GPU must have accepted the work that draws it.
    pub(super) fn present(
        &mut self,
        index: usize,
        shown: Option<TileFingerprints>,
        parent: &metal::MetalLayerRef,
    ) {
        let buffer = &mut self.buffers[index];
        buffer.shown = shown;
        self.presented = Some(index);
        autoreleasepool(|| {
            // SAFETY: both layers and the surface are alive, the selectors have
            // these types, and Core Animation retains what it is given.
            unsafe {
                let _: () = msg_send![class!(CATransaction), begin];
                let _: () = msg_send![class!(CATransaction), setDisableActions: YES];
                let superlayer: *mut Object = msg_send![*self.layer, superlayer];
                if superlayer.is_null() {
                    let _: () = msg_send![*self.layer, setOpaque: YES];
                    let _: () = msg_send![*self.layer, setZPosition: -1.0_f64];
                    let _: () =
                        msg_send![*self.layer, setAutoresizingMask: LAYER_RESIZES_WITH_PARENT];
                    let _: () = msg_send![parent, insertSublayer: *self.layer atIndex: 0_u32];
                }
                let bounds: CGRect = msg_send![parent, bounds];
                let scale: f64 = msg_send![parent, contentsScale];
                let gravity: *mut Object = msg_send![parent, contentsGravity];
                let _: () = msg_send![*self.layer, setFrame: bounds];
                let _: () = msg_send![*self.layer, setContentsScale: scale];
                let _: () = msg_send![*self.layer, setContentsGravity: gravity];
                let _: () = msg_send![*self.layer, setContents: *buffer.surface];
                let _: () = msg_send![class!(CATransaction), commit];
            }
        });
    }

    /// Uncovers the parent layer. The GPU must have finished every frame that
    /// drew into the buffers.
    pub(super) fn destroy(mut self, gpu: &gpu::Context) {
        self.resize(gpu, self.size);
        // SAFETY: the layer is alive.
        unsafe {
            let _: () = msg_send![class!(CATransaction), begin];
            let _: () = msg_send![class!(CATransaction), setDisableActions: YES];
            let _: () = msg_send![*self.layer, removeFromSuperlayer];
            let _: () = msg_send![class!(CATransaction), commit];
        }
    }

    /// Drops the buffers. The layer shows the last one until the next frame. The
    /// GPU must have finished every frame that drew into them.
    pub(super) fn resize(&mut self, gpu: &gpu::Context, size: gpu::Extent) {
        for buffer in self.buffers.drain(..) {
            gpu.destroy_texture_view(buffer.view);
        }
        self.presented = None;
        self.size = size;
    }

    /// Reads the pixels presented last, as rows of BGRA.
    #[cfg(feature = "test-support")]
    pub(super) fn presented_pixels(&self) -> Option<Vec<u8>> {
        let surface = *self.buffers.get(self.presented?)?.surface;
        let (width, height) = (self.size.width as usize, self.size.height as usize);
        let mut pixels = Vec::with_capacity(width * height * 4);
        // SAFETY: the surface is locked while its rows are read, and each row
        // holds at least `width` pixels of 4 bytes.
        unsafe {
            let status: i32 = msg_send![surface, lockWithOptions: 1_u32
                seed: std::ptr::null_mut::<u32>()];
            if status != 0 {
                return None;
            }
            let base: *const u8 = msg_send![surface, baseAddress];
            let stride: isize = msg_send![surface, bytesPerRow];
            for row in 0..height {
                let row = base.offset(row as isize * stride);
                pixels.extend_from_slice(std::slice::from_raw_parts(row, width * 4));
            }
            let _: i32 = msg_send![surface, unlockWithOptions: 1_u32
                seed: std::ptr::null_mut::<u32>()];
        }
        Some(pixels)
    }
}

impl WindowBuffer {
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
                .context("could not create a texture for a window buffer")?;
                gpu::TextureView::from_metal_texture(&texture, gpu::TexelAspects::COLOR)
            };
            Ok(Self {
                surface,
                view,
                shown: None,
            })
        })
    }
}

/// Creates shared memory for one window-sized picture. A Metal layer without a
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
        anyhow::ensure!(!surface.is_null(), "could not create a window buffer");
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
