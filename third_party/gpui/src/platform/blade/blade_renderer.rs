// Doing `if let` gives you nice scoping with passes/encoders
#![allow(irrefutable_let_patterns)]

#[cfg(target_os = "macos")]
use super::window_tiles::{ChangedTile, WindowTiles, wait_until_scheduled};
use super::{BladeAtlas, BladeContext};
use crate::{
    ALL_DRAW_ORDERS, Background, Bounds, DevicePixels, DrawOrder, DrawStats, GpuSpecs,
    MonochromeSprite, PackedPaths, Path, PathPass, PixelArea, Point, PolychromeSprite,
    PrefixPicture, PrefixPictureCache, PrimitiveBatch, Quad, ScaledPixels, Scene, Shadow, Size,
    UnchangedContentId, UnchangedPrefix, Underline, path_copy_bounds,
};
use blade_graphics as gpu;
use blade_util::{BufferBelt, BufferBeltDescriptor};
use bytemuck::{Pod, Zeroable};
#[cfg(target_os = "macos")]
use media::core_video::CVMetalTextureCache;
use std::{ops::Range, sync::Arc};

const MAX_FRAME_TIME_MS: u32 = 10000;
// Packed path targets are as wide as the window and this fraction of its height,
// smallest first. Clearing and resolving a target costs time for every pixel.
const PACKED_TARGET_HEIGHT_DIVISORS: [u32; 2] = [8, 3];

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GlobalParams {
    viewport_size: [f32; 2],
    premultiplied_alpha: u32,
    pad: u32,
}

//Note: we can't use `Bounds` directly here because
// it doesn't implement Pod + Zeroable
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PodBounds {
    origin: [f32; 2],
    size: [f32; 2],
}

impl From<Bounds<ScaledPixels>> for PodBounds {
    fn from(bounds: Bounds<ScaledPixels>) -> Self {
        Self {
            origin: [bounds.origin.x.0, bounds.origin.y.0],
            size: [bounds.size.width.0, bounds.size.height.0],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SurfaceParams {
    bounds: PodBounds,
    content_mask: PodBounds,
}

#[derive(blade_macros::ShaderData)]
struct ShaderQuadsData {
    globals: GlobalParams,
    b_quads: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderShadowsData {
    globals: GlobalParams,
    b_shadows: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderPathRasterizationData {
    globals: GlobalParams,
    b_path_vertices: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderPathsData {
    globals: GlobalParams,
    t_sprite: gpu::TextureView,
    s_sprite: gpu::Sampler,
    b_path_sprites: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderUnderlinesData {
    globals: GlobalParams,
    b_underlines: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderMonoSpritesData {
    globals: GlobalParams,
    gamma_ratios: [f32; 4],
    grayscale_enhanced_contrast: f32,
    t_sprite: gpu::TextureView,
    s_sprite: gpu::Sampler,
    b_mono_sprites: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderPolySpritesData {
    globals: GlobalParams,
    t_sprite: gpu::TextureView,
    s_sprite: gpu::Sampler,
    b_poly_sprites: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderSurfacesData {
    globals: GlobalParams,
    surface_locals: SurfaceParams,
    t_y: gpu::TextureView,
    t_cb_cr: gpu::TextureView,
    s_surface: gpu::Sampler,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[repr(C)]
struct PathSprite {
    bounds: Bounds<ScaledPixels>,
}

#[derive(Clone, Debug)]
#[repr(C)]
struct PathRasterizationVertex {
    xy_position: Point<ScaledPixels>,
    st_position: Point<f32>,
    color: Background,
    bounds: Bounds<ScaledPixels>,
}

struct BladePipelines {
    quads: gpu::RenderPipeline,
    shadows: gpu::RenderPipeline,
    path_rasterization: gpu::RenderPipeline,
    paths: gpu::RenderPipeline,
    picture: gpu::RenderPipeline,
    underlines: gpu::RenderPipeline,
    mono_sprites: gpu::RenderPipeline,
    poly_sprites: gpu::RenderPipeline,
    surfaces: gpu::RenderPipeline,
}

impl BladePipelines {
    fn new(gpu: &gpu::Context, surface_info: gpu::SurfaceInfo, path_sample_count: u32) -> Self {
        use gpu::ShaderData as _;

        log::info!(
            "Initializing Blade pipelines for surface {:?}",
            surface_info
        );
        let shader = gpu.create_shader(gpu::ShaderDesc {
            source: include_str!("shaders.wgsl"),
        });
        shader.check_struct_size::<GlobalParams>();
        shader.check_struct_size::<SurfaceParams>();
        shader.check_struct_size::<Quad>();
        shader.check_struct_size::<Shadow>();
        shader.check_struct_size::<PathRasterizationVertex>();
        shader.check_struct_size::<PathSprite>();
        shader.check_struct_size::<Underline>();
        shader.check_struct_size::<MonochromeSprite>();
        shader.check_struct_size::<PolychromeSprite>();

        // See https://apoorvaj.io/alpha-compositing-opengl-blending-and-premultiplied-alpha/
        let blend_mode = match surface_info.alpha {
            gpu::AlphaMode::Ignored => gpu::BlendState::ALPHA_BLENDING,
            gpu::AlphaMode::PreMultiplied => gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
            gpu::AlphaMode::PostMultiplied => gpu::BlendState::ALPHA_BLENDING,
        };
        let color_targets = &[gpu::ColorTargetState {
            format: surface_info.format,
            blend: Some(blend_mode),
            write_mask: gpu::ColorWrites::default(),
        }];

        Self {
            quads: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "quads",
                data_layouts: &[&ShaderQuadsData::layout()],
                vertex: shader.at("vs_quad"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_quad")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
            shadows: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "shadows",
                data_layouts: &[&ShaderShadowsData::layout()],
                vertex: shader.at("vs_shadow"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_shadow")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
            path_rasterization: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "path_rasterization",
                data_layouts: &[&ShaderPathRasterizationData::layout()],
                vertex: shader.at("vs_path_rasterization"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleList,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_path_rasterization")),
                // The original implementation was using ADDITIVE blende mode,
                // I don't know why
                // color_targets: &[gpu::ColorTargetState {
                //     format: PATH_TEXTURE_FORMAT,
                //     blend: Some(gpu::BlendState::ADDITIVE),
                //     write_mask: gpu::ColorWrites::default(),
                // }],
                color_targets: &[gpu::ColorTargetState {
                    format: surface_info.format,
                    blend: Some(gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: gpu::ColorWrites::default(),
                }],
                multisample_state: gpu::MultisampleState {
                    sample_count: path_sample_count,
                    ..Default::default()
                },
            }),
            paths: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "paths",
                data_layouts: &[&ShaderPathsData::layout()],
                vertex: shader.at("vs_path"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_path")),
                color_targets: &[gpu::ColorTargetState {
                    format: surface_info.format,
                    blend: Some(gpu::BlendState {
                        color: gpu::BlendComponent::OVER,
                        alpha: gpu::BlendComponent::ADDITIVE,
                    }),
                    write_mask: gpu::ColorWrites::default(),
                }],
                multisample_state: gpu::MultisampleState::default(),
            }),
            picture: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "retained picture",
                data_layouts: &[&ShaderPathsData::layout()],
                vertex: shader.at("vs_path"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_path")),
                color_targets: &[gpu::ColorTargetState {
                    format: surface_info.format,
                    // Replace the target, alpha included.
                    blend: None,
                    write_mask: gpu::ColorWrites::default(),
                }],
                multisample_state: gpu::MultisampleState::default(),
            }),
            underlines: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "underlines",
                data_layouts: &[&ShaderUnderlinesData::layout()],
                vertex: shader.at("vs_underline"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_underline")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
            mono_sprites: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "mono-sprites",
                data_layouts: &[&ShaderMonoSpritesData::layout()],
                vertex: shader.at("vs_mono_sprite"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_mono_sprite")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
            poly_sprites: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "poly-sprites",
                data_layouts: &[&ShaderPolySpritesData::layout()],
                vertex: shader.at("vs_poly_sprite"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_poly_sprite")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
            surfaces: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "surfaces",
                data_layouts: &[&ShaderSurfacesData::layout()],
                vertex: shader.at("vs_surface"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_surface")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
        }
    }

    fn destroy(&mut self, gpu: &gpu::Context) {
        gpu.destroy_render_pipeline(&mut self.quads);
        gpu.destroy_render_pipeline(&mut self.shadows);
        gpu.destroy_render_pipeline(&mut self.path_rasterization);
        gpu.destroy_render_pipeline(&mut self.paths);
        gpu.destroy_render_pipeline(&mut self.picture);
        gpu.destroy_render_pipeline(&mut self.underlines);
        gpu.destroy_render_pipeline(&mut self.mono_sprites);
        gpu.destroy_render_pipeline(&mut self.poly_sprites);
        gpu.destroy_render_pipeline(&mut self.surfaces);
    }
}

pub struct BladeSurfaceConfig {
    pub size: gpu::Extent,
    pub transparent: bool,
}

//Note: we could see some of these fields moved into `BladeContext`
// so that they are shared between windows. E.g. `pipelines`.
// But that is complicated by the fact that pipelines depend on
// the format and alpha mode.
pub struct BladeRenderer {
    gpu: Arc<gpu::Context>,
    surface: gpu::Surface,
    surface_config: gpu::SurfaceConfig,
    command_encoder: gpu::CommandEncoder,
    last_sync_point: Option<gpu::SyncPoint>,
    pipelines: BladePipelines,
    instance_belt: BufferBelt,
    atlas: Arc<BladeAtlas>,
    atlas_sampler: gpu::Sampler,
    #[cfg(target_os = "macos")]
    core_video_texture_cache: CVMetalTextureCache,
    path_target: PathTarget,
    /// Smaller targets for packed paths, created when first used.
    packed_path_targets: [Option<PathTarget>; PACKED_TARGET_HEIGHT_DIVISORS.len()],
    picture_cache: PrefixPictureCache,
    stats: DrawStats,
    /// Retainable content of the latest frame.
    latest_content: Option<UnchangedContentId>,
    picture: Option<RetainedPicture>,
    /// Used for opaque windows. The surface shows frames without it.
    #[cfg(target_os = "macos")]
    window_tiles: Option<WindowTiles>,
    rendering_parameters: RenderingParameters,
}

impl BladeRenderer {
    pub fn new<I: raw_window_handle::HasWindowHandle + raw_window_handle::HasDisplayHandle>(
        context: &BladeContext,
        window: &I,
        config: BladeSurfaceConfig,
    ) -> anyhow::Result<Self> {
        let surface_config = gpu::SurfaceConfig {
            size: config.size,
            usage: gpu::TextureUsage::TARGET,
            display_sync: gpu::DisplaySync::Recent,
            color_space: gpu::ColorSpace::Srgb,
            allow_exclusive_full_screen: false,
            transparent: config.transparent,
        };
        let surface = context
            .gpu
            .create_surface_configured(window, surface_config)
            .map_err(|err| anyhow::anyhow!("Failed to create surface: {err:?}"))?;

        let command_encoder = context.gpu.create_command_encoder(gpu::CommandEncoderDesc {
            name: "main",
            buffer_count: 2,
        });
        let rendering_parameters = RenderingParameters::from_env(context);
        let pipelines = BladePipelines::new(
            &context.gpu,
            surface.info(),
            rendering_parameters.path_sample_count,
        );
        let instance_belt = BufferBelt::new(BufferBeltDescriptor {
            memory: gpu::Memory::Shared,
            min_chunk_size: 0x1000,
            alignment: 0x40, // Vulkan `minStorageBufferOffsetAlignment` on Intel Xe
        });
        let atlas = Arc::new(BladeAtlas::new(&context.gpu));
        let atlas_sampler = context.gpu.create_sampler(gpu::SamplerDesc {
            name: "path rasterization sampler",
            mag_filter: gpu::FilterMode::Linear,
            min_filter: gpu::FilterMode::Linear,
            ..Default::default()
        });

        let path_target = PathTarget::new(
            &context.gpu,
            surface.info().format,
            config.size,
            rendering_parameters.path_sample_count,
        );

        #[cfg(target_os = "macos")]
        let core_video_texture_cache = unsafe {
            CVMetalTextureCache::new(
                objc2::rc::Retained::as_ptr(&context.gpu.metal_device()) as *mut _
            )
            .unwrap()
        };

        Ok(Self {
            gpu: Arc::clone(&context.gpu),
            surface,
            surface_config,
            command_encoder,
            last_sync_point: None,
            pipelines,
            instance_belt,
            atlas,
            atlas_sampler,
            #[cfg(target_os = "macos")]
            core_video_texture_cache,
            path_target,
            packed_path_targets: Default::default(),
            picture_cache: PrefixPictureCache::default(),
            stats: DrawStats::default(),
            latest_content: None,
            picture: None,
            #[cfg(target_os = "macos")]
            window_tiles: None,
            rendering_parameters,
        })
    }

    fn wait_for_gpu(&mut self) {
        if let Some(last_sp) = self.last_sync_point.take()
            && !self.gpu.wait_for(&last_sp, MAX_FRAME_TIME_MS)
        {
            log::error!("GPU hung");
            #[cfg(target_os = "linux")]
            if self.gpu.device_information().driver_name == "radv" {
                log::error!(
                    "there's a known bug with amdgpu/radv, try setting ZED_PATH_SAMPLE_COUNT=0 as a workaround"
                );
                log::error!(
                    "if that helps you're running into https://github.com/zed-industries/zed/issues/26143"
                );
            }
            log::error!(
                "your device information is: {:?}",
                self.gpu.device_information()
            );
            while !self.gpu.wait_for(&last_sp, MAX_FRAME_TIME_MS) {}
        }
    }

    pub fn update_drawable_size(&mut self, size: Size<DevicePixels>) {
        self.update_drawable_size_impl(size, false);
    }

    /// Like `update_drawable_size` but skips the check that the size has changed. This is useful in
    /// cases like restoring a window from minimization where the size is the same but the
    /// renderer's swap chain needs to be recreated.
    #[cfg_attr(
        any(target_os = "macos", target_os = "linux", target_os = "freebsd"),
        allow(dead_code)
    )]
    pub fn update_drawable_size_even_if_unchanged(&mut self, size: Size<DevicePixels>) {
        self.update_drawable_size_impl(size, true);
    }

    fn update_drawable_size_impl(&mut self, size: Size<DevicePixels>, always_resize: bool) {
        let gpu_size = gpu::Extent {
            width: size.width.0 as u32,
            height: size.height.0 as u32,
            depth: 1,
        };

        if always_resize || gpu_size != self.surface_config.size {
            self.wait_for_gpu();
            self.discard_picture();
            self.surface_config.size = gpu_size;
            self.gpu
                .reconfigure_surface(&mut self.surface, self.surface_config);
            self.destroy_path_targets();
            self.path_target = PathTarget::new(
                &self.gpu,
                self.surface.info().format,
                gpu_size,
                self.rendering_parameters.path_sample_count,
            );
        }
    }

    pub fn update_transparency(&mut self, transparent: bool) {
        if transparent != self.surface_config.transparent {
            self.wait_for_gpu();
            self.discard_picture();
            #[cfg(target_os = "macos")]
            self.discard_window_tiles();
            self.surface_config.transparent = transparent;
            self.gpu
                .reconfigure_surface(&mut self.surface, self.surface_config);
            self.pipelines.destroy(&self.gpu);
            self.pipelines = BladePipelines::new(
                &self.gpu,
                self.surface.info(),
                self.rendering_parameters.path_sample_count,
            );
        }
    }

    #[cfg_attr(
        any(target_os = "macos", feature = "wayland", target_os = "windows"),
        allow(dead_code)
    )]
    pub fn viewport_size(&self) -> gpu::Extent {
        self.surface_config.size
    }

    pub fn sprite_atlas(&self) -> &Arc<BladeAtlas> {
        &self.atlas
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn gpu_specs(&self) -> GpuSpecs {
        let info = self.gpu.device_information();

        GpuSpecs {
            is_software_emulated: info.is_software_emulated,
            device_name: info.device_name.clone(),
            driver_name: info.driver_name.clone(),
            driver_info: info.driver_info.clone(),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn layer(&self) -> &metal::MetalLayerRef {
        // SAFETY: Surface retains this CAMetalLayer for the lifetime of self.
        // The pointer does not transfer ownership to the caller.
        unsafe { foreign_types::ForeignTypeRef::from_ptr(self.layer_ptr()) }
    }

    #[cfg(target_os = "macos")]
    pub fn layer_ptr(&self) -> *mut metal::CAMetalLayer {
        objc2::rc::Retained::as_ptr(&self.surface.metal_layer()) as *mut _
    }

    #[profiling::function]
    fn rasterize_paths<'a>(
        &mut self,
        target: PathTarget,
        paths: impl Iterator<Item = (&'a Path<ScaledPixels>, Point<ScaledPixels>)>,
    ) {
        self.command_encoder.init_texture(target.texture);
        if let Some((msaa_texture, _)) = target.msaa {
            self.command_encoder.init_texture(msaa_texture);
        }

        let render_target = if let Some((_, msaa_view)) = target.msaa {
            gpu::RenderTarget {
                view: msaa_view,
                init_op: gpu::InitOp::Clear(gpu::TextureColor::TransparentBlack),
                finish_op: gpu::FinishOp::ResolveTo(target.view),
            }
        } else {
            gpu::RenderTarget {
                view: target.view,
                init_op: gpu::InitOp::Clear(gpu::TextureColor::TransparentBlack),
                finish_op: gpu::FinishOp::Store,
            }
        };
        if let mut pass = self.command_encoder.render(
            "rasterize paths",
            gpu::RenderTargetSet {
                colors: &[render_target],
                depth_stencil: None,
            },
        ) {
            let globals = GlobalParams {
                viewport_size: target.viewport_size(),
                premultiplied_alpha: 0,
                pad: 0,
            };
            let mut encoder = pass.with(&self.pipelines.path_rasterization);

            let mut vertices = Vec::new();
            for (path, offset) in paths {
                let mut bounds = path.clipped_bounds();
                bounds.origin = bounds.origin + offset;
                vertices.extend(path.vertices.iter().map(|v| PathRasterizationVertex {
                    xy_position: v.xy_position + offset,
                    st_position: v.st_position,
                    color: path.color,
                    bounds,
                }));
            }
            let vertex_buf = unsafe { self.instance_belt.alloc_typed(&vertices, &self.gpu) };
            encoder.bind(
                0,
                &ShaderPathRasterizationData {
                    globals,
                    b_path_vertices: vertex_buf,
                },
            );
            encoder.draw(0, vertices.len() as u32, 0, 1);
        }
    }

    pub fn destroy(&mut self) {
        self.wait_for_gpu();
        self.discard_picture();
        #[cfg(target_os = "macos")]
        self.discard_window_tiles();
        self.atlas.destroy();
        self.gpu.destroy_sampler(self.atlas_sampler);
        self.instance_belt.destroy(&self.gpu);
        self.gpu.destroy_command_encoder(&mut self.command_encoder);
        self.pipelines.destroy(&self.gpu);
        self.gpu.destroy_surface(&mut self.surface);
        self.destroy_path_targets();
    }

    fn destroy_path_targets(&mut self) {
        let packed = self.packed_path_targets.iter_mut().filter_map(Option::take);
        for target in packed.chain([self.path_target]) {
            target.destroy(&self.gpu);
        }
    }

    pub(crate) fn draw_stats(&self) -> DrawStats {
        self.stats
    }

    pub fn draw(&mut self, scene: &Scene) {
        #[cfg(target_os = "macos")]
        if self.draw_changes(scene) {
            return;
        }
        self.command_encoder.start();
        self.atlas.before_frame(&mut self.command_encoder, scene);

        let frame = {
            profiling::scope!("acquire frame");
            self.surface.acquire_frame()
        };
        self.command_encoder.init_texture(frame.texture());
        self.encode_scene(scene, frame.texture_view());

        self.command_encoder.present(frame);
        let sync_point = self.gpu.submit(&mut self.command_encoder);

        profiling::scope!("finish");
        self.instance_belt.flush(&sync_point);

        self.wait_for_gpu();
        self.atlas.after_frame(&sync_point);
        self.last_sync_point = Some(sync_point);
    }

    /// Draws the areas that changed since the last frame and shows the window
    /// tiles that contain them. Returns whether the frame is shown.
    #[cfg(target_os = "macos")]
    fn draw_changes(&mut self, scene: &Scene) -> bool {
        let gpu::SurfaceConfig {
            size, transparent, ..
        } = self.surface_config;
        let format = self.surface.info().format;
        if transparent
            || size.width == 0
            || size.height == 0
            || format != gpu::TextureFormat::Bgra8Unorm
        {
            return false;
        }
        self.wait_for_gpu();
        let (mut window, outdated) = match self.window_tiles.take() {
            Some(window) if window.size() == size => (window, None),
            outdated => {
                let picture =
                    create_window_texture(&self.gpu, "window", format, size.width, size.height);
                (WindowTiles::new(size, picture), outdated)
            }
        };

        self.command_encoder.start();
        self.command_encoder.init_texture(window.picture.0);
        self.atlas.before_frame(&mut self.command_encoder, scene);
        let retained = self.update_picture(scene);
        let shown = retained.and_then(|(content, _)| {
            let tiles = self.picture_cache.picture_fingerprints()?;
            scene.window_fingerprints(content, tiles, self.stats.frames)
        });
        let changed = window.acquire(&self.gpu, shown.as_ref());
        let known = shown.is_some() && window.shown.is_some();
        window.shown = shown;
        let changes: Option<Vec<_>> = match &changed {
            Ok(changed) if known => Some(changed.iter().map(|tile| tile.change).collect()),
            _ => None,
        };
        self.encode_window(scene, retained, window.picture.1, changes.as_deref());
        for tile in changed.iter().flatten() {
            self.stats.updated_pixels += tile.area.pixels();
            self.encode_tile(tile, window.picture.1);
        }

        let sync_point = self.gpu.submit(&mut self.command_encoder);
        self.instance_belt.flush(&sync_point);
        self.atlas.after_frame(&sync_point);
        let scheduled = wait_until_scheduled(&sync_point);
        self.last_sync_point = Some(sync_point);
        if !scheduled {
            self.wait_for_gpu();
        }
        let shown = match changed {
            Ok(changed) => {
                window.present(&changed, self.layer());
                self.window_tiles = Some(window);
                true
            }
            Err(error) => {
                log::warn!("showing a frame without window tiles: {error:#}");
                self.wait_for_gpu();
                window.destroy(&self.gpu);
                false
            }
        };
        // The previous size stays on screen until something replaces it.
        if let Some(outdated) = outdated {
            outdated.destroy(&self.gpu);
        }
        shown
    }

    /// Copies a tile of the window's picture into the tile's buffer.
    #[cfg(target_os = "macos")]
    fn encode_tile(&mut self, tile: &ChangedTile, picture: gpu::TextureView) {
        let gpu::Extent { width, height, .. } = self.surface_config.size;
        let viewport_size = [width as f32, height as f32];
        let sprite = PathSprite {
            bounds: tile.area.bounds(),
        };
        let instance_buf = unsafe { self.instance_belt.alloc_typed(&[sprite], &self.gpu) };
        let mut pass = self.command_encoder.render(
            "window tile",
            gpu::RenderTargetSet {
                colors: &[gpu::RenderTarget {
                    view: tile.view,
                    init_op: gpu::InitOp::DontCare,
                    finish_op: gpu::FinishOp::Store,
                }],
                depth_stencil: None,
            },
        );
        let mut encoder = pass.with(&self.pipelines.picture);
        // The shader takes texture positions from window positions, so draw in
        // those and move the tile to the origin of its buffer.
        encoder.set_viewport(&gpu::Viewport {
            x: -tile.area.left,
            y: -tile.area.top,
            w: viewport_size[0],
            h: viewport_size[1],
            depth: 0.0..1.0,
        });
        encoder.bind(
            0,
            &ShaderPathsData {
                globals: GlobalParams {
                    viewport_size,
                    premultiplied_alpha: 0,
                    pad: 0,
                },
                t_sprite: picture,
                s_sprite: self.atlas_sampler,
                b_path_sprites: instance_buf,
            },
        );
        encoder.draw(0, 4, 0, 1);
    }

    /// The GPU must have finished every frame that used the tiles.
    #[cfg(target_os = "macos")]
    fn discard_window_tiles(&mut self) {
        if let Some(window) = self.window_tiles.take() {
            window.destroy(&self.gpu);
        }
    }

    pub fn render_to_rgba(&mut self, scene: &Scene) -> Result<(u32, u32, Vec<u8>), String> {
        self.wait_for_gpu();
        let width = self.surface_config.size.width;
        let height = self.surface_config.size.height;
        if width == 0 || height == 0 {
            return Err("cannot capture zero-sized GPU surface".into());
        }
        let format = self.surface.info().format;
        let bgra = match format {
            gpu::TextureFormat::Bgra8Unorm | gpu::TextureFormat::Bgra8UnormSrgb => true,
            gpu::TextureFormat::Rgba8Unorm | gpu::TextureFormat::Rgba8UnormSrgb => false,
            other => return Err(format!("unsupported capture surface format: {other:?}")),
        };
        let unaligned_row = width
            .checked_mul(4)
            .ok_or_else(|| "capture row size overflow".to_owned())?;
        let bytes_per_row = unaligned_row
            .checked_add(255)
            .map(|value| value & !255)
            .ok_or_else(|| "aligned capture row size overflow".to_owned())?;
        let total_bytes = u64::from(bytes_per_row)
            .checked_mul(u64::from(height))
            .ok_or_else(|| "capture buffer size overflow".to_owned())?;
        let total_bytes_usize =
            usize::try_from(total_bytes).map_err(|_| "capture buffer size overflow".to_owned())?;
        let rgba_bytes = u64::from(unaligned_row)
            .checked_mul(u64::from(height))
            .and_then(|bytes| usize::try_from(bytes).ok())
            .ok_or_else(|| "capture pixel vector overflow".to_owned())?;
        let extent = gpu::Extent {
            width,
            height,
            depth: 1,
        };

        let target_texture = self.gpu.create_texture(gpu::TextureDesc {
            name: "capture target",
            format,
            size: extent,
            array_layer_count: 1,
            mip_level_count: 1,
            sample_count: 1,
            dimension: gpu::TextureDimension::D2,
            usage: gpu::TextureUsage::TARGET | gpu::TextureUsage::COPY,
            external: None,
        });
        let target_view = self.gpu.create_texture_view(
            target_texture,
            gpu::TextureViewDesc {
                name: "capture target view",
                format,
                dimension: gpu::ViewDimension::D2,
                subresources: &gpu::TextureSubresources::default(),
            },
        );
        let readback_buffer = self.gpu.create_buffer(gpu::BufferDesc {
            name: "capture readback",
            size: total_bytes,
            memory: gpu::Memory::Shared,
        });

        self.command_encoder.start();
        self.atlas.before_frame(&mut self.command_encoder, scene);
        self.command_encoder.init_texture(target_texture);
        self.encode_scene(scene, target_view);
        {
            let mut transfer = self.command_encoder.transfer("capture readback");
            transfer.copy_texture_to_buffer(
                gpu::TexturePiece {
                    texture: target_texture,
                    mip_level: 0,
                    array_layer: 0,
                    origin: [0, 0, 0],
                },
                gpu::BufferPiece {
                    buffer: readback_buffer,
                    offset: 0,
                },
                bytes_per_row,
                extent,
            );
        }

        let sync_point = self.gpu.submit(&mut self.command_encoder);
        self.instance_belt.flush(&sync_point);
        self.atlas.after_frame(&sync_point);
        if !self.gpu.wait_for(&sync_point, MAX_FRAME_TIME_MS) {
            log::error!("GPU hung during capture readback");
            while !self.gpu.wait_for(&sync_point, MAX_FRAME_TIME_MS) {}
        }
        self.last_sync_point = None;

        let mut rgba = Vec::with_capacity(rgba_bytes);
        let raw_ptr = readback_buffer.data();
        if raw_ptr.is_null() {
            self.gpu.destroy_buffer(readback_buffer);
            self.gpu.destroy_texture_view(target_view);
            self.gpu.destroy_texture(target_texture);
            return Err("capture readback buffer mapped null".into());
        }
        // SAFETY: `wait_for` has completed GPU writes to `readback_buffer`, which
        // was allocated with `total_bytes` in `Memory::Shared` host-readable memory.
        let mapped = unsafe { std::slice::from_raw_parts(raw_ptr, total_bytes_usize) };
        let row_stride = bytes_per_row as usize;
        let row_bytes = unaligned_row as usize;
        for y in 0..(height as usize) {
            let row = &mapped[y * row_stride..y * row_stride + row_bytes];
            if bgra {
                for px in row.chunks_exact(4) {
                    rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                }
            } else {
                for px in row.chunks_exact(4) {
                    rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
            }
        }

        self.gpu.destroy_buffer(readback_buffer);
        self.gpu.destroy_texture_view(target_view);
        self.gpu.destroy_texture(target_texture);
        Ok((width, height, rgba))
    }

    /// The GPU must have finished every frame that used the picture.
    fn discard_picture(&mut self) {
        self.picture_cache = PrefixPictureCache::default();
        self.destroy_picture_texture();
    }

    fn destroy_picture_texture(&mut self) {
        let Some(picture) = self.picture.take() else {
            return;
        };
        for (texture, view) in [picture.pixels, picture.transparent] {
            self.gpu.destroy_texture_view(view);
            self.gpu.destroy_texture(texture);
        }
    }

    /// Draws all of `scene`, keeping the pixels of its retainable content.
    fn encode_scene(&mut self, scene: &Scene, target_view: gpu::TextureView) {
        let retained = self.update_picture(scene);
        self.encode_window(scene, retained, target_view, None);
    }

    /// Keeps the pixels of the scene's retainable content between frames, so that
    /// later frames copy them and draw only what follows. Returns that content
    /// and its picture, unless all of the scene must be drawn.
    fn update_picture(&mut self, scene: &Scene) -> Option<(UnchangedPrefix, gpu::TextureView)> {
        let content = scene.retainable_content();
        let size = self.surface_config.size;
        let update = self
            .picture_cache
            .next_frame(content.map(|content| content.id), || {
                scene.tile_fingerprints(content?, size.width, size.height)
            });
        let id = content.map(|content| content.id);
        self.stats.count_frame(&update, id, self.latest_content);
        self.stats.window_pixels = u64::from(size.width) * u64::from(size.height);
        self.latest_content = id;
        if !self.picture_cache.holds_picture() {
            // `draw` and `render_to_rgba` wait for each frame they submit.
            self.destroy_picture_texture();
        }
        let content = content.filter(|_| update != PrefixPicture::Draw)?;
        let picture = self.retained_picture();
        let orders = 0..content.end;
        match &update {
            PrefixPicture::Draw | PrefixPicture::Reuse => {}
            PrefixPicture::Store => {
                self.command_encoder.init_texture(picture.pixels.0);
                self.encode_batches(scene, orders, picture.pixels.1, Backdrop::Transparent);
            }
            PrefixPicture::Redraw(damage) => {
                let background = Backdrop::Kept {
                    damage,
                    replacement: picture.transparent.1,
                };
                self.encode_batches(scene, orders, picture.pixels.1, background);
            }
        }
        Some((content, picture.pixels.1))
    }

    /// Draws `scene` over the picture of its retained content. With `changes`,
    /// the target keeps its pixels outside of those areas.
    fn encode_window(
        &mut self,
        scene: &Scene,
        retained: Option<(UnchangedPrefix, gpu::TextureView)>,
        target_view: gpu::TextureView,
        changes: Option<&[PixelArea]>,
    ) {
        if changes.is_some_and(<[_]>::is_empty) {
            return;
        }
        let (orders, background) = match (retained, changes) {
            (None, _) => (ALL_DRAW_ORDERS, Backdrop::Transparent),
            (Some((content, picture)), None) => {
                (content.end..ALL_DRAW_ORDERS.end, Backdrop::Picture(picture))
            }
            (Some((content, picture)), Some(damage)) => (
                content.end..ALL_DRAW_ORDERS.end,
                Backdrop::Kept {
                    damage,
                    replacement: picture,
                },
            ),
        };
        self.encode_batches(scene, orders, target_view, background);
    }

    fn retained_picture(&mut self) -> RetainedPicture {
        if let Some(picture) = self.picture {
            return picture;
        }
        let format = self.surface.info().format;
        let size = self.surface_config.size;
        let pixels = create_window_texture(
            &self.gpu,
            "retained picture",
            format,
            size.width,
            size.height,
        );
        let transparent = create_window_texture(&self.gpu, "transparent pixel", format, 1, 1);
        self.command_encoder.init_texture(transparent.0);
        drop(self.command_encoder.render(
            "transparent pixel",
            gpu::RenderTargetSet {
                colors: &[gpu::RenderTarget {
                    view: transparent.1,
                    init_op: gpu::InitOp::Clear(gpu::TextureColor::TransparentBlack),
                    finish_op: gpu::FinishOp::Store,
                }],
                depth_stencil: None,
            },
        ));
        *self.picture.insert(RetainedPicture {
            pixels,
            transparent,
        })
    }

    /// Rasterizes all paths in `orders` in the smallest target that holds them.
    ///
    /// Only packs content drawn over a retained picture. Moving a path can shift
    /// an antialiasing sample that lies exactly on its edge, so unchanged content
    /// would flicker if it were packed in some frames and not in others.
    fn rasterize_packed_paths(
        &mut self,
        scene: &Scene,
        orders: &Range<DrawOrder>,
        damage: Option<&[PixelArea]>,
    ) -> Option<(PackedPaths, PathTarget)> {
        let needed = scene
            .batches_in(orders)
            .any(|batch| matches!(batch, PrimitiveBatch::Paths(_)) && batch.touches(damage));
        if orders.start == ALL_DRAW_ORDERS.start || !needed {
            return None;
        }
        let window = self.surface_config.size;
        for (index, divisor) in PACKED_TARGET_HEIGHT_DIVISORS.into_iter().enumerate() {
            let size = gpu::Extent {
                height: window.height.div_ceil(divisor),
                ..window
            };
            let Some(packed) = scene.pack_paths(orders, size.width, size.height) else {
                continue;
            };
            let target = *self.packed_path_targets[index].get_or_insert_with(|| {
                PathTarget::new(
                    &self.gpu,
                    self.surface.info().format,
                    size,
                    self.rendering_parameters.path_sample_count,
                )
            });
            let start = scene
                .paths
                .partition_point(|path| path.order < orders.start);
            let paths = scene.paths[start..].iter();
            self.stats.packed_path_passes += 1;
            self.rasterize_paths(target, paths.zip(packed.path_offsets.iter().copied()));
            return Some((packed, target));
        }
        None
    }

    /// Prepares `target_view` as `background` says, and draws the primitives of
    /// `scene` whose draw orders are in `orders`.
    fn encode_batches(
        &mut self,
        scene: &Scene,
        orders: Range<DrawOrder>,
        target_view: gpu::TextureView,
        background: Backdrop,
    ) {
        let damage = match background {
            Backdrop::Kept { damage, .. } => Some(damage),
            Backdrop::Transparent | Backdrop::Picture(_) => None,
        };
        let globals = GlobalParams {
            viewport_size: [
                self.surface_config.size.width as f32,
                self.surface_config.size.height as f32,
            ],
            premultiplied_alpha: match self.surface.info().alpha {
                gpu::AlphaMode::Ignored | gpu::AlphaMode::PostMultiplied => 0,
                gpu::AlphaMode::PreMultiplied => 1,
            },
            pad: 0,
        };

        let packed = self.rasterize_packed_paths(scene, &orders, damage);
        // A path pass that does not fit a packed target covers the whole window
        // and interrupts the main pass, so share those between batches and run
        // the first before the main pass opens.
        let mut path_passes = match packed {
            Some(_) => Vec::new(),
            None => scene.path_passes(&orders, damage),
        }
        .into_iter();
        let mut rasterized_batches = 0;
        if let Some(path_pass) = path_passes.next() {
            rasterized_batches = path_pass.batches;
            self.stats.path_passes += 1;
            self.rasterize_paths(self.path_target, unmoved(scene, &path_pass));
        }
        let mut path_batch = 0;

        let mut pass = self.command_encoder.render(
            "main",
            gpu::RenderTargetSet {
                colors: &[gpu::RenderTarget {
                    view: target_view,
                    init_op: match damage {
                        Some(_) => gpu::InitOp::Load,
                        None => gpu::InitOp::Clear(gpu::TextureColor::TransparentBlack),
                    },
                    finish_op: gpu::FinishOp::Store,
                }],
                depth_stencil: None,
            },
        );

        let replacement = match background {
            Backdrop::Transparent => None,
            Backdrop::Picture(picture) => {
                let bounds = Bounds {
                    origin: Point::default(),
                    size: Size {
                        width: ScaledPixels(globals.viewport_size[0]),
                        height: ScaledPixels(globals.viewport_size[1]),
                    },
                };
                Some((picture, vec![PathSprite { bounds }]))
            }
            Backdrop::Kept {
                damage,
                replacement,
            } => {
                let sprites = damage.iter().map(|area| PathSprite {
                    bounds: area.bounds(),
                });
                Some((replacement, sprites.collect()))
            }
        };
        if let Some((texture, sprites)) = replacement {
            let instance_buf = unsafe { self.instance_belt.alloc_typed(&sprites, &self.gpu) };
            let mut encoder = pass.with(&self.pipelines.picture);
            encoder.bind(
                0,
                &ShaderPathsData {
                    globals,
                    t_sprite: texture,
                    s_sprite: self.atlas_sampler,
                    b_path_sprites: instance_buf,
                },
            );
            encoder.draw(0, 4, 0, sprites.len() as u32);
        }

        profiling::scope!("render pass");
        for batch in scene.batches_in(&orders) {
            let packed_batch = path_batch;
            path_batch += usize::from(matches!(batch, PrimitiveBatch::Paths(_)));
            if !batch.touches(damage) {
                continue;
            }
            self.stats.primitives += batch.len() as u64;
            match batch {
                PrimitiveBatch::Quads(quads) => {
                    let instance_buf = unsafe { self.instance_belt.alloc_typed(quads, &self.gpu) };
                    let mut encoder = pass.with(&self.pipelines.quads);
                    encoder.bind(
                        0,
                        &ShaderQuadsData {
                            globals,
                            b_quads: instance_buf,
                        },
                    );
                    draw_instances(&mut encoder, quads.len(), damage);
                }
                PrimitiveBatch::Shadows(shadows) => {
                    let instance_buf =
                        unsafe { self.instance_belt.alloc_typed(shadows, &self.gpu) };
                    let mut encoder = pass.with(&self.pipelines.shadows);
                    encoder.bind(
                        0,
                        &ShaderShadowsData {
                            globals,
                            b_shadows: instance_buf,
                        },
                    );
                    draw_instances(&mut encoder, shadows.len(), damage);
                }
                PrimitiveBatch::Paths(paths) => {
                    if let Some((packed, target)) = &packed {
                        let mut encoder = pass.with(&self.pipelines.paths);
                        let [width, height] = target.viewport_size();
                        for copy in &packed.copies[packed_batch] {
                            let sprites: Vec<_> = copy
                                .bounds
                                .iter()
                                .map(|bounds| PathSprite {
                                    bounds: Bounds {
                                        origin: bounds.origin + copy.offset,
                                        size: bounds.size,
                                    },
                                })
                                .collect();
                            let instance_buf =
                                unsafe { self.instance_belt.alloc_typed(&sprites, &self.gpu) };
                            // The shader takes texture positions from drawing
                            // positions, so draw in the target's coordinates
                            // and move the result back into place.
                            encoder.set_viewport(&gpu::Viewport {
                                x: -copy.offset.x.0,
                                y: -copy.offset.y.0,
                                w: width,
                                h: height,
                                depth: 0.0..1.0,
                            });
                            encoder.bind(
                                0,
                                &ShaderPathsData {
                                    globals: GlobalParams {
                                        viewport_size: [width, height],
                                        ..globals
                                    },
                                    t_sprite: target.view,
                                    s_sprite: self.atlas_sampler,
                                    b_path_sprites: instance_buf,
                                },
                            );
                            draw_instances(&mut encoder, sprites.len(), damage);
                        }
                        encoder.set_viewport(&gpu::Viewport {
                            x: 0.0,
                            y: 0.0,
                            w: globals.viewport_size[0],
                            h: globals.viewport_size[1],
                            depth: 0.0..1.0,
                        });
                        continue;
                    }
                    if rasterized_batches == 0
                        && let Some(path_pass) = path_passes.next()
                    {
                        rasterized_batches = path_pass.batches;
                        drop(pass);
                        self.stats.path_passes += 1;
                        self.rasterize_paths(self.path_target, unmoved(scene, &path_pass));
                        pass = self.command_encoder.render(
                            "main",
                            gpu::RenderTargetSet {
                                colors: &[gpu::RenderTarget {
                                    view: target_view,
                                    init_op: gpu::InitOp::Load,
                                    finish_op: gpu::FinishOp::Store,
                                }],
                                depth_stencil: None,
                            },
                        );
                    }
                    rasterized_batches -= 1;
                    let mut encoder = pass.with(&self.pipelines.paths);
                    let sprites: Vec<_> = path_copy_bounds(paths)
                        .map(|bounds| PathSprite { bounds })
                        .collect();
                    let instance_buf =
                        unsafe { self.instance_belt.alloc_typed(&sprites, &self.gpu) };
                    encoder.bind(
                        0,
                        &ShaderPathsData {
                            globals,
                            t_sprite: self.path_target.view,
                            s_sprite: self.atlas_sampler,
                            b_path_sprites: instance_buf,
                        },
                    );
                    draw_instances(&mut encoder, sprites.len(), damage);
                }
                PrimitiveBatch::Underlines(underlines) => {
                    let instance_buf =
                        unsafe { self.instance_belt.alloc_typed(underlines, &self.gpu) };
                    let mut encoder = pass.with(&self.pipelines.underlines);
                    encoder.bind(
                        0,
                        &ShaderUnderlinesData {
                            globals,
                            b_underlines: instance_buf,
                        },
                    );
                    draw_instances(&mut encoder, underlines.len(), damage);
                }
                PrimitiveBatch::MonochromeSprites {
                    texture_id,
                    sprites,
                } => {
                    let tex_info = self.atlas.get_texture_info(texture_id);
                    let instance_buf =
                        unsafe { self.instance_belt.alloc_typed(sprites, &self.gpu) };
                    let mut encoder = pass.with(&self.pipelines.mono_sprites);
                    encoder.bind(
                        0,
                        &ShaderMonoSpritesData {
                            globals,
                            gamma_ratios: self.rendering_parameters.gamma_ratios,
                            grayscale_enhanced_contrast: self
                                .rendering_parameters
                                .grayscale_enhanced_contrast,
                            t_sprite: tex_info.raw_view,
                            s_sprite: self.atlas_sampler,
                            b_mono_sprites: instance_buf,
                        },
                    );
                    draw_instances(&mut encoder, sprites.len(), damage);
                }
                PrimitiveBatch::PolychromeSprites {
                    texture_id,
                    sprites,
                } => {
                    let tex_info = self.atlas.get_texture_info(texture_id);
                    let instance_buf =
                        unsafe { self.instance_belt.alloc_typed(sprites, &self.gpu) };
                    let mut encoder = pass.with(&self.pipelines.poly_sprites);
                    encoder.bind(
                        0,
                        &ShaderPolySpritesData {
                            globals,
                            t_sprite: tex_info.raw_view,
                            s_sprite: self.atlas_sampler,
                            b_poly_sprites: instance_buf,
                        },
                    );
                    draw_instances(&mut encoder, sprites.len(), damage);
                }
                PrimitiveBatch::Surfaces(surfaces) => {
                    let mut _encoder = pass.with(&self.pipelines.surfaces);

                    for surface in surfaces {
                        #[cfg(not(target_os = "macos"))]
                        {
                            let _ = surface;
                            continue;
                        };

                        #[cfg(target_os = "macos")]
                        {
                            let (t_y, t_cb_cr) = unsafe {
                                use core_foundation::base::TCFType as _;
                                use std::ptr;

                                assert_eq!(
                                        surface.image_buffer.get_pixel_format(),
                                        core_video::pixel_buffer::kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
                                    );

                                let y_texture = self
                                    .core_video_texture_cache
                                    .create_texture_from_image(
                                        surface.image_buffer.as_concrete_TypeRef(),
                                        ptr::null(),
                                        metal::MTLPixelFormat::R8Unorm,
                                        surface.image_buffer.get_width_of_plane(0),
                                        surface.image_buffer.get_height_of_plane(0),
                                        0,
                                    )
                                    .unwrap();
                                let cb_cr_texture = self
                                    .core_video_texture_cache
                                    .create_texture_from_image(
                                        surface.image_buffer.as_concrete_TypeRef(),
                                        ptr::null(),
                                        metal::MTLPixelFormat::RG8Unorm,
                                        surface.image_buffer.get_width_of_plane(1),
                                        surface.image_buffer.get_height_of_plane(1),
                                        1,
                                    )
                                    .unwrap();
                                (
                                    gpu::TextureView::from_metal_texture(
                                        &objc2::rc::Retained::retain(
                                            foreign_types::ForeignTypeRef::as_ptr(
                                                y_texture.as_texture_ref(),
                                            )
                                                as *mut objc2::runtime::ProtocolObject<
                                                    dyn objc2_metal::MTLTexture,
                                                >,
                                        )
                                        .unwrap(),
                                        gpu::TexelAspects::COLOR,
                                    ),
                                    gpu::TextureView::from_metal_texture(
                                        &objc2::rc::Retained::retain(
                                            foreign_types::ForeignTypeRef::as_ptr(
                                                cb_cr_texture.as_texture_ref(),
                                            )
                                                as *mut objc2::runtime::ProtocolObject<
                                                    dyn objc2_metal::MTLTexture,
                                                >,
                                        )
                                        .unwrap(),
                                        gpu::TexelAspects::COLOR,
                                    ),
                                )
                            };

                            _encoder.bind(
                                0,
                                &ShaderSurfacesData {
                                    globals,
                                    surface_locals: SurfaceParams {
                                        bounds: surface.bounds.into(),
                                        content_mask: surface.content_mask.bounds.into(),
                                    },
                                    t_y,
                                    t_cb_cr,
                                    s_surface: self.atlas_sampler,
                                },
                            );

                            _encoder.draw(0, 4, 0, 1);
                        }
                    }
                }
            }
        }
        drop(pass);
    }
}

/// Textures that hold antialiased paths until they are copied into place.
#[derive(Clone, Copy)]
struct PathTarget {
    texture: gpu::Texture,
    view: gpu::TextureView,
    msaa: Option<(gpu::Texture, gpu::TextureView)>,
    size: gpu::Extent,
}

impl PathTarget {
    fn new(
        gpu: &gpu::Context,
        format: gpu::TextureFormat,
        size: gpu::Extent,
        sample_count: u32,
    ) -> Self {
        let (texture, view) =
            create_window_texture(gpu, "path intermediate", format, size.width, size.height);
        let msaa =
            create_msaa_texture_if_needed(gpu, format, size.width, size.height, sample_count);
        Self {
            texture,
            view,
            msaa,
            size,
        }
    }

    fn viewport_size(&self) -> [f32; 2] {
        [self.size.width as f32, self.size.height as f32]
    }

    /// The GPU must have finished every frame that used the target.
    fn destroy(self, gpu: &gpu::Context) {
        for (texture, view) in [(self.texture, self.view)].into_iter().chain(self.msaa) {
            gpu.destroy_texture_view(view);
            gpu.destroy_texture(texture);
        }
    }
}

fn unmoved<'a>(
    scene: &'a Scene,
    pass: &'a PathPass,
) -> impl Iterator<Item = (&'a Path<ScaledPixels>, Point<ScaledPixels>)> {
    let paths = pass
        .paths
        .iter()
        .flat_map(|range| &scene.paths[range.clone()]);
    paths.map(|path| (path, Point::default()))
}

/// Pixels of a scene's retainable content, kept between frames.
#[derive(Clone, Copy)]
struct RetainedPicture {
    pixels: (gpu::Texture, gpu::TextureView),
    /// One pixel, copied over damaged areas before they are redrawn.
    transparent: (gpu::Texture, gpu::TextureView),
}

/// What a target shows before primitives are drawn.
#[derive(Clone, Copy)]
enum Backdrop<'a> {
    Transparent,
    /// A copy of a window-sized texture.
    Picture(gpu::TextureView),
    /// Its earlier pixels, except in the damaged areas, which are copied from
    /// `replacement`. Drawing is limited to those areas. They must not overlap.
    Kept {
        damage: &'a [PixelArea],
        replacement: gpu::TextureView,
    },
}

/// Draws rectangles, limited to the damaged areas if there are any.
fn draw_instances(
    encoder: &mut gpu::RenderPipelineContext<'_>,
    count: usize,
    damage: Option<&[PixelArea]>,
) {
    let Some(damage) = damage else {
        encoder.draw(0, 4, 0, count as u32);
        return;
    };
    for area in damage {
        encoder.set_scissor_rect(&gpu::ScissorRect {
            x: area.left as i32,
            y: area.top as i32,
            w: area.width() as u32,
            h: area.height() as u32,
        });
        encoder.draw(0, 4, 0, count as u32);
    }
}

fn create_window_texture(
    gpu: &gpu::Context,
    name: &'static str,
    format: gpu::TextureFormat,
    width: u32,
    height: u32,
) -> (gpu::Texture, gpu::TextureView) {
    let texture = gpu.create_texture(gpu::TextureDesc {
        name,
        format,
        size: gpu::Extent {
            width,
            height,
            depth: 1,
        },
        array_layer_count: 1,
        mip_level_count: 1,
        sample_count: 1,
        dimension: gpu::TextureDimension::D2,
        usage: gpu::TextureUsage::COPY | gpu::TextureUsage::RESOURCE | gpu::TextureUsage::TARGET,
        external: None,
    });
    let texture_view = gpu.create_texture_view(
        texture,
        gpu::TextureViewDesc {
            name,
            format,
            dimension: gpu::ViewDimension::D2,
            subresources: &Default::default(),
        },
    );
    (texture, texture_view)
}

fn create_msaa_texture_if_needed(
    gpu: &gpu::Context,
    format: gpu::TextureFormat,
    width: u32,
    height: u32,
    sample_count: u32,
) -> Option<(gpu::Texture, gpu::TextureView)> {
    if sample_count <= 1 {
        return None;
    }
    let texture_msaa = gpu.create_texture(gpu::TextureDesc {
        name: "path intermediate msaa",
        format,
        size: gpu::Extent {
            width,
            height,
            depth: 1,
        },
        array_layer_count: 1,
        mip_level_count: 1,
        sample_count,
        dimension: gpu::TextureDimension::D2,
        usage: gpu::TextureUsage::TARGET,
        external: None,
    });
    let texture_view_msaa = gpu.create_texture_view(
        texture_msaa,
        gpu::TextureViewDesc {
            name: "path intermediate msaa view",
            format,
            dimension: gpu::ViewDimension::D2,
            subresources: &Default::default(),
        },
    );

    Some((texture_msaa, texture_view_msaa))
}

/// A set of parameters that can be set using a corresponding environment variable.
struct RenderingParameters {
    // Env var: ZED_PATH_SAMPLE_COUNT
    // workaround for https://github.com/zed-industries/zed/issues/26143
    path_sample_count: u32,

    // Env var: ZED_FONTS_GAMMA
    // Allowed range [1.0, 2.2], other values are clipped
    // Default: 1.8
    gamma_ratios: [f32; 4],
    // Env var: ZED_FONTS_GRAYSCALE_ENHANCED_CONTRAST
    // Allowed range: [0.0, ..), other values are clipped
    // Default: 1.0
    grayscale_enhanced_contrast: f32,
}

impl RenderingParameters {
    fn from_env(context: &BladeContext) -> Self {
        use std::env;

        let path_sample_count = env::var("ZED_PATH_SAMPLE_COUNT")
            .ok()
            .and_then(|v| v.parse().ok())
            .or_else(|| {
                [4, 2, 1]
                    .into_iter()
                    .find(|&n| (context.gpu.capabilities().sample_count_mask & n) != 0)
            })
            .unwrap_or(1);
        let gamma = env::var("ZED_FONTS_GAMMA")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.8_f32)
            .clamp(1.0, 2.2);
        let gamma_ratios = Self::get_gamma_ratios(gamma);
        let grayscale_enhanced_contrast = env::var("ZED_FONTS_GRAYSCALE_ENHANCED_CONTRAST")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.0_f32)
            .max(0.0);

        Self {
            path_sample_count,
            gamma_ratios,
            grayscale_enhanced_contrast,
        }
    }

    // Gamma ratios for brightening/darkening edges for better contrast
    // https://github.com/microsoft/terminal/blob/1283c0f5b99a2961673249fa77c6b986efb5086c/src/renderer/atlas/dwrite.cpp#L50
    fn get_gamma_ratios(gamma: f32) -> [f32; 4] {
        const GAMMA_INCORRECT_TARGET_RATIOS: [[f32; 4]; 13] = [
            [0.0000 / 4.0, 0.0000 / 4.0, 0.0000 / 4.0, 0.0000 / 4.0], // gamma = 1.0
            [0.0166 / 4.0, -0.0807 / 4.0, 0.2227 / 4.0, -0.0751 / 4.0], // gamma = 1.1
            [0.0350 / 4.0, -0.1760 / 4.0, 0.4325 / 4.0, -0.1370 / 4.0], // gamma = 1.2
            [0.0543 / 4.0, -0.2821 / 4.0, 0.6302 / 4.0, -0.1876 / 4.0], // gamma = 1.3
            [0.0739 / 4.0, -0.3963 / 4.0, 0.8167 / 4.0, -0.2287 / 4.0], // gamma = 1.4
            [0.0933 / 4.0, -0.5161 / 4.0, 0.9926 / 4.0, -0.2616 / 4.0], // gamma = 1.5
            [0.1121 / 4.0, -0.6395 / 4.0, 1.1588 / 4.0, -0.2877 / 4.0], // gamma = 1.6
            [0.1300 / 4.0, -0.7649 / 4.0, 1.3159 / 4.0, -0.3080 / 4.0], // gamma = 1.7
            [0.1469 / 4.0, -0.8911 / 4.0, 1.4644 / 4.0, -0.3234 / 4.0], // gamma = 1.8
            [0.1627 / 4.0, -1.0170 / 4.0, 1.6051 / 4.0, -0.3347 / 4.0], // gamma = 1.9
            [0.1773 / 4.0, -1.1420 / 4.0, 1.7385 / 4.0, -0.3426 / 4.0], // gamma = 2.0
            [0.1908 / 4.0, -1.2652 / 4.0, 1.8650 / 4.0, -0.3476 / 4.0], // gamma = 2.1
            [0.2031 / 4.0, -1.3864 / 4.0, 1.9851 / 4.0, -0.3501 / 4.0], // gamma = 2.2
        ];

        const NORM13: f32 = ((0x10000 as f64) / (255.0 * 255.0) * 4.0) as f32;
        const NORM24: f32 = ((0x100 as f64) / (255.0) * 4.0) as f32;

        let index = ((gamma * 10.0).round() as usize).clamp(10, 22) - 10;
        let ratios = GAMMA_INCORRECT_TARGET_RATIOS[index];

        [
            ratios[0] * NORM13,
            ratios[1] * NORM24,
            ratios[2] * NORM13,
            ratios[3] * NORM24,
        ]
    }
}

#[cfg(all(feature = "test-support", target_os = "macos"))]
impl crate::TestAppContext {
    /// Draws a moving playhead, box, shadow and curve over unchanged content into
    /// the tiles of a view that is in no window. Every frame must have the same
    /// pixels as a complete drawing, and small changes must stay small.
    pub fn verify_window_tile_updates() -> anyhow::Result<()> {
        use crate::{ContentMask, Hsla, PathBuilder, PathStyle, Primitive, StrokeOptions};
        use crate::{hsla, point, px, size};
        use objc::{class, msg_send, rc::StrongPtr, sel, sel_impl};

        const WIDTH: f32 = 2000.0;
        const HEIGHT: f32 = 1100.0;
        let area = |x: f32, y: f32, width: f32, height: f32| Bounds {
            origin: point(ScaledPixels(x), ScaledPixels(y)),
            size: size(ScaledPixels(width), ScaledPixels(height)),
        };
        let window = area(0.0, 0.0, WIDTH, HEIGHT);
        let mask = ContentMask { bounds: window };
        let quad = |bounds, color: Hsla| {
            Primitive::Quad(Quad {
                bounds,
                content_mask: mask.clone(),
                background: color.into(),
                ..Default::default()
            })
        };
        let curve = |x: f32, y: f32| -> anyhow::Result<Primitive> {
            let mut path = PathBuilder::default().with_style(PathStyle::Stroke(
                StrokeOptions::default().with_line_width(3.0),
            ));
            path.move_to(point(px(x), px(y)));
            path.curve_to(
                point(px(x + 90.0), px(y + 7.0)),
                point(px(x + 40.0), px(y + 60.0)),
            );
            let mut path = path.build()?;
            path.content_mask = ContentMask {
                bounds: window.map(|value| px(value.0)),
            };
            path.color = hsla(0.6, 0.8, 0.6, 0.5).into();
            Ok(Primitive::Path(path.scale(1.0)))
        };
        // The content changes a little in some frames, and later drawing in all.
        let build = |frame: u64| -> anyhow::Result<Scene> {
            let step = frame as f32;
            let edit = frame / 4;
            let mut scene = Scene::default();
            scene.insert_primitive(quad(window, hsla(0.1, 0.3, 0.2, 1.0)));
            for row in 0..20 {
                let bounds = area(40.0, 30.0 + 45.0 * row as f32, 1400.0, 30.0);
                scene.insert_primitive(quad(bounds, hsla(row as f32 / 20.0, 0.6, 0.5, 0.7)));
            }
            scene.insert_primitive(quad(
                area(1450.0, 40.0 + 9.0 * edit as f32, 60.0, 12.0),
                hsla(0.9, 0.9, 0.5, 0.8),
            ));
            let id = UnchangedContentId {
                view: Some(crate::EntityId::from(1)),
                drawn: edit + 1,
            };
            scene.mark_unchanged_prefix(window, id);
            scene.insert_primitive(quad(
                area(300.0 + 3.5 * step, 0.0, 2.0, HEIGHT),
                hsla(0.0, 0.0, 1.0, 0.6),
            ));
            scene.insert_primitive(Primitive::Shadow(Shadow {
                order: 0,
                blur_radius: ScaledPixels(6.0),
                bounds: area(900.0, 700.0 + step, 80.0, 40.0),
                corner_radii: Default::default(),
                content_mask: mask.clone(),
                color: hsla(0.0, 0.0, 0.0, 0.5),
            }));
            // More separate changes than the retained picture redraws in parts.
            for meter in 0..12 {
                let height = 10.0 + ((frame * 7 + meter * 13) % 50) as f32;
                scene.insert_primitive(quad(
                    area(20.0 + 160.0 * meter as f32, HEIGHT - height, 6.0, height),
                    hsla(0.4, 0.9, 0.5, 0.9),
                ));
            }
            // One curve stays and one moves, both see-through.
            scene.insert_primitive(curve(100.0, 500.0)?);
            scene.insert_primitive(quad(
                area(120.0, 510.0, 30.0, 30.0),
                hsla(0.3, 0.9, 0.5, 0.4),
            ));
            scene.insert_primitive(curve(1000.0 + 5.0 * step, 300.0)?);
            scene.finish();
            Ok(scene)
        };
        let renderer = || {
            // SAFETY: the view stays alive through its pointer, and the renderer
            // retains it as well.
            unsafe {
                let view = StrongPtr::new(msg_send![class!(NSView), new]);
                let renderer = super::new_renderer(
                    Default::default(),
                    std::ptr::null_mut(),
                    *view as *mut std::ffi::c_void,
                    size(WIDTH, HEIGHT),
                    false,
                );
                (view, renderer)
            }
        };
        let (_view, mut partial) = renderer();
        let mut updates = Vec::new();
        for frame in 0..24 {
            let scene = build(frame)?;
            let before = partial.stats.updated_pixels;
            partial.draw(&scene);
            partial.wait_for_gpu();
            // Showing the same frame again changes nothing.
            let updated = partial.stats.updated_pixels;
            if frame >= 2 {
                partial.draw(&scene);
                partial.wait_for_gpu();
            }
            anyhow::ensure!(
                partial.stats.updated_pixels == updated,
                "frame {frame} was drawn twice"
            );
            updates.push(partial.stats.updated_pixels - before);
            let shown = partial
                .window_tiles
                .as_ref()
                .and_then(WindowTiles::presented_pixels)
                .ok_or_else(|| anyhow::anyhow!("frame {frame} was not shown in tiles"))?;
            let (_view, mut complete) = renderer();
            let (_, _, expected) = complete
                .render_to_rgba(&scene)
                .map_err(|error| anyhow::anyhow!(error))?;
            complete.destroy();
            let different = shown
                .chunks_exact(4)
                .zip(expected.chunks_exact(4))
                .position(|(shown, expected)| {
                    [shown[2], shown[1], shown[0]] != [expected[0], expected[1], expected[2]]
                });
            if let Some(index) = different {
                let (x, y) = (index % WIDTH as usize, index / WIDTH as usize);
                anyhow::bail!(
                    "frame {frame} differs at {x}, {y}: {:?} instead of {:?}",
                    &shown[index * 4..index * 4 + 4],
                    &expected[index * 4..index * 4 + 4]
                );
            }
        }
        partial.destroy();
        let window_pixels = (WIDTH * HEIGHT) as u64;
        // The first frames store the picture.
        let small = updates[2..]
            .iter()
            .all(|pixels| *pixels < window_pixels / 2);
        anyhow::ensure!(small, "small changes redrew the window: {updates:?}");
        Ok(())
    }
}
