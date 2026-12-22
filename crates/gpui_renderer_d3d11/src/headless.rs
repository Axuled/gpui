use std::rc::Rc;

use anyhow::{Context, Result};
use gpui::{
    DevicePixels, GpuSurfaceDesc, GpuSurfaceFrame, GpuSurfaceHandle, HdrDisplayInfo, PlatformAtlas,
    Scene, Size, WindowColorMode,
};
use windows::Win32::Graphics::Direct3D11::D3D11_REQ_TEXTURE2D_U_OR_V_DIMENSION;

use crate::FontRenderingParams;
use crate::directx_devices::DirectXDevices;
use crate::directx_renderer::D3D11Renderer;

/// Headless frames start from opaque black, like the Metal and wgpu headless renderers.
const CLEAR_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Renders scenes into an offscreen Direct3D 11 texture, with the same pipelines
/// that draw GPUI windows on Windows.
pub struct D3D11HeadlessRenderer {
    renderer: D3D11Renderer,
    #[cfg(feature = "bench-support")]
    gpu_frame_profiler: profiler::GpuFrameProfiler,
}

impl D3D11HeadlessRenderer {
    /// Creates a renderer on the first adapter that supports GPUI's feature level.
    /// Machines without a GPU get the WARP software adapter.
    pub fn new() -> Result<Self> {
        Self::with_color_mode(WindowColorMode::Sdr, HdrDisplayInfo::default())
    }

    /// Creates a renderer that draws like a window with `color_mode` on `hdr_display`.
    pub fn with_color_mode(
        color_mode: WindowColorMode,
        hdr_display: HdrDisplayInfo,
    ) -> Result<Self> {
        let devices = DirectXDevices::new().context("Creating DirectX devices")?;
        let renderer = D3D11Renderer::new_offscreen(
            &devices,
            headless_font_rendering_params(),
            color_mode,
            hdr_display,
        )
        .context("Creating headless DirectX renderer")?;
        Ok(Self {
            #[cfg(feature = "bench-support")]
            gpu_frame_profiler: profiler::GpuFrameProfiler::new(renderer.device_context().clone()),
            renderer,
        })
    }

    /// Identifies the adapter that draws, in the layout of Vulkan's `deviceLUID`.
    pub fn adapter_luid(&self) -> Option<[u8; 8]> {
        self.renderer.adapter_luid()
    }

    /// See [`gpui::Window::register_gpu_surface`].
    pub fn register_gpu_surface(&mut self, desc: &GpuSurfaceDesc) -> Result<GpuSurfaceHandle> {
        self.renderer.register_gpu_surface(desc)
    }

    /// See [`gpui::Window::update_gpu_surface`].
    pub fn update_gpu_surface(
        &mut self,
        handle: GpuSurfaceHandle,
        desc: &GpuSurfaceDesc,
    ) -> Result<GpuSurfaceHandle> {
        self.renderer.update_gpu_surface(handle, desc)
    }

    /// See [`gpui::Window::present_gpu_surface`].
    pub fn present_gpu_surface(
        &mut self,
        handle: GpuSurfaceHandle,
        frame: GpuSurfaceFrame,
    ) -> Result<()> {
        self.renderer.present_gpu_surface(handle, frame)
    }

    /// See [`gpui::Window::unregister_gpu_surface`].
    pub fn unregister_gpu_surface(&mut self, handle: GpuSurfaceHandle) {
        self.renderer.unregister_gpu_surface(handle);
    }

    fn render(&mut self, scene: &Scene, size: Size<DevicePixels>) -> Result<()> {
        anyhow::ensure!(
            size.width.0 > 0
                && size.height.0 > 0
                && size.width.0 as u32 <= D3D11_REQ_TEXTURE2D_U_OR_V_DIMENSION
                && size.height.0 as u32 <= D3D11_REQ_TEXTURE2D_U_OR_V_DIMENSION,
            "invalid headless render target size: {size:?}"
        );
        self.renderer.try_resize(size)?;
        self.renderer.render(scene, CLEAR_COLOR)?;
        self.renderer.check_device()
    }

    #[cfg(test)]
    pub(crate) fn renderer(&mut self) -> &mut D3D11Renderer {
        &mut self.renderer
    }

    #[cfg(test)]
    fn render_target(&self) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> {
        self.renderer.render_target()
    }
}

/// Fixed text rendering parameters, so output doesn't depend on the machine's
/// ClearType settings. These match the wgpu renderer's defaults.
fn headless_font_rendering_params() -> FontRenderingParams {
    FontRenderingParams {
        gamma_ratios: gpui::get_gamma_correction_ratios(1.8),
        grayscale_enhanced_contrast: 1.0,
        subpixel_enhanced_contrast: 0.5,
        is_bgr: false,
    }
}

impl gpui::PlatformHeadlessRenderer for D3D11HeadlessRenderer {
    fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> Result<gpui::BgraImage> {
        self.render(scene, size)?;
        self.renderer
            .read_render_target(gpui::WindowBackgroundAppearance::Opaque)
    }

    fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> Result<()> {
        #[cfg(feature = "bench-support")]
        let frame = self.gpu_frame_profiler.begin_frame()?;
        self.render(scene, size)?;
        #[cfg(feature = "bench-support")]
        self.gpu_frame_profiler.end_frame(frame)?;
        // Submit the frame without waiting for it, like presenting a window would.
        self.renderer.flush();
        Ok(())
    }

    fn sprite_atlas(&self) -> Rc<dyn PlatformAtlas> {
        self.renderer.sprite_atlas()
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        // Subpixel text has no single alpha, so it can't be blended into the transparent parts of
        // an HDR frame's UI layer, such as those above a surface.
        self.renderer.color_mode() == WindowColorMode::Sdr
    }

    #[cfg(feature = "bench-support")]
    fn take_gpu_stats(&mut self) -> Result<gpui::GpuStats> {
        let stats = self.gpu_frame_profiler.take_stats()?;
        self.renderer.check_device()?;
        Ok(stats)
    }
}

#[cfg(feature = "bench-support")]
mod profiler {
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result};
    use windows::Win32::Foundation::S_OK;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_QUERY_DATA_PIPELINE_STATISTICS,
        D3D11_QUERY_DATA_TIMESTAMP_DISJOINT, D3D11_QUERY_DESC, D3D11_QUERY_PIPELINE_STATISTICS,
        D3D11_QUERY_TIMESTAMP, D3D11_QUERY_TIMESTAMP_DISJOINT, ID3D11Asynchronous,
        ID3D11DeviceContext, ID3D11Query,
    };
    use windows::core::Interface;

    /// How long `take_stats` waits for the GPU to finish the pending frames.
    const READ_TIMEOUT: Duration = Duration::from_secs(30);

    /// The queries recorded around one frame.
    pub(super) struct FrameQueries {
        /// Makes the timestamps comparable and reports their frequency.
        disjoint: ID3D11Query,
        start: ID3D11Query,
        end: ID3D11Query,
        statistics: ID3D11Query,
    }

    /// One frame's results.
    struct FrameStats {
        frame_time: Option<Duration>,
        vertex_shader_invocations: u64,
        fragment_shader_invocations: u64,
    }

    /// Measures frames submitted by `render_scene` with GPU queries: a start and
    /// end timestamp and the pipeline statistics of each frame.
    ///
    /// Rendering never waits on the GPU. Finished frames are read as later frames
    /// are submitted, and the rest are waited for when stats are taken.
    pub(super) struct GpuFrameProfiler {
        device_context: ID3D11DeviceContext,
        /// Frames whose queries haven't been read yet, in submission order.
        pending: VecDeque<FrameQueries>,
        /// Read queries, reused by later frames.
        free: Vec<FrameQueries>,
        stats: gpui::GpuStats,
    }

    impl GpuFrameProfiler {
        pub(super) fn new(device_context: ID3D11DeviceContext) -> Self {
            Self {
                device_context,
                pending: VecDeque::new(),
                free: Vec::new(),
                stats: gpui::GpuStats::default(),
            }
        }

        pub(super) fn begin_frame(&mut self) -> Result<FrameQueries> {
            let frame = match self.free.pop() {
                Some(frame) => frame,
                None => self.create_frame_queries()?,
            };
            // SAFETY: the queries were created on this context's device, and every
            // `Begin` is paired with an `End` in `end_frame`.
            unsafe {
                self.device_context.Begin(&frame.disjoint);
                self.device_context.End(&frame.start);
                self.device_context.Begin(&frame.statistics);
            }
            Ok(frame)
        }

        pub(super) fn end_frame(&mut self, frame: FrameQueries) -> Result<()> {
            // SAFETY: `begin_frame` began these queries on this context.
            unsafe {
                self.device_context.End(&frame.statistics);
                self.device_context.End(&frame.end);
                self.device_context.End(&frame.disjoint);
            }
            self.pending.push_back(frame);
            // Read what has finished so a long measurement doesn't keep every
            // frame's queries alive.
            while let Some(frame) = self.pending.front() {
                let Some(stats) = self.read_frame(frame, false)? else {
                    break;
                };
                self.record(stats);
            }
            Ok(())
        }

        pub(super) fn take_stats(&mut self) -> Result<gpui::GpuStats> {
            let deadline = Instant::now() + READ_TIMEOUT;
            while let Some(frame) = self.pending.front() {
                // The first wait flushes the context, so the GPU has every frame.
                let stats = loop {
                    if let Some(stats) = self.read_frame(frame, true)? {
                        break stats;
                    }
                    anyhow::ensure!(
                        Instant::now() < deadline,
                        "timed out waiting for GPU frame queries"
                    );
                    std::thread::yield_now();
                };
                self.record(stats);
            }
            Ok(std::mem::take(&mut self.stats))
        }

        fn create_frame_queries(&self) -> Result<FrameQueries> {
            // SAFETY: every device context belongs to a device.
            let device = unsafe { self.device_context.GetDevice() }?;
            let create = |query| -> Result<ID3D11Query> {
                let desc = D3D11_QUERY_DESC {
                    Query: query,
                    MiscFlags: 0,
                };
                let mut query = None;
                // SAFETY: `desc` is a valid query description, and `CreateQuery`
                // writes the new query to `query`.
                unsafe { device.CreateQuery(&desc, Some(&mut query))? };
                query.context("creating GPU frame query")
            };
            Ok(FrameQueries {
                disjoint: create(D3D11_QUERY_TIMESTAMP_DISJOINT)?,
                start: create(D3D11_QUERY_TIMESTAMP)?,
                end: create(D3D11_QUERY_TIMESTAMP)?,
                statistics: create(D3D11_QUERY_PIPELINE_STATISTICS)?,
            })
        }

        /// Adds the oldest pending frame's stats and recycles its queries.
        fn record(&mut self, stats: FrameStats) {
            if let Some(frame_time) = stats.frame_time {
                self.stats.frame_times.push(frame_time);
            }
            self.stats
                .vertex_shader_invocations
                .push(stats.vertex_shader_invocations);
            self.stats
                .fragment_shader_invocations
                .push(stats.fragment_shader_invocations);
            let frame = self.pending.pop_front().unwrap();
            self.free.push(frame);
        }

        /// Returns a frame's stats, or `None` if the GPU hasn't finished the frame
        /// yet. `flush` submits pending work to the GPU so that a frame being
        /// waited on can finish.
        fn read_frame(&self, frame: &FrameQueries, flush: bool) -> Result<Option<FrameStats>> {
            // The disjoint query ends last, so once it's ready the others are too.
            let Some(disjoint) =
                self.query_data::<D3D11_QUERY_DATA_TIMESTAMP_DISJOINT>(&frame.disjoint, flush)?
            else {
                return Ok(None);
            };
            let start = self.query_data::<u64>(&frame.start, flush)?;
            let end = self.query_data::<u64>(&frame.end, flush)?;
            let statistics =
                self.query_data::<D3D11_QUERY_DATA_PIPELINE_STATISTICS>(&frame.statistics, flush)?;
            let (Some(start), Some(end), Some(statistics)) = (start, end, statistics) else {
                return Ok(None);
            };

            // A disjoint frame's timestamps aren't comparable, for example because
            // the GPU clock changed, so only its invocation counts are kept.
            let frame_time = (!disjoint.Disjoint.as_bool()
                && disjoint.Frequency > 0
                && end >= start)
                .then(|| Duration::from_secs_f64((end - start) as f64 / disjoint.Frequency as f64));
            Ok(Some(FrameStats {
                frame_time,
                vertex_shader_invocations: statistics.VSInvocations,
                fragment_shader_invocations: statistics.PSInvocations,
            }))
        }

        /// Returns a query's result, or `None` while the GPU is still working on it.
        fn query_data<T: Default>(&self, query: &ID3D11Query, flush: bool) -> Result<Option<T>> {
            let mut data = T::default();
            let flags = if flush {
                0
            } else {
                D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32
            };
            let query: ID3D11Asynchronous = query.cast()?;
            // SAFETY: `data` is a `T`, the result type of this query, and lives
            // for the whole call. The wrapper in `windows` maps `S_FALSE` (not
            // ready yet) to `Ok`, so this calls through the vtable to see it.
            let result = unsafe {
                (Interface::vtable(&self.device_context).GetData)(
                    Interface::as_raw(&self.device_context),
                    query.as_raw(),
                    (&raw mut data).cast(),
                    std::mem::size_of::<T>() as u32,
                    flags,
                )
            };
            result.ok().context("reading GPU frame query")?;
            Ok((result == S_OK).then_some(data))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        AtlasKey, AtlasTile, Bounds, ContentMask, Corners, MonochromeSprite, PaintedPath,
        PathBuilder, PlatformHeadlessRenderer, Point, PolychromeSprite, RenderImageParams,
        RenderSvgParams, ScaledPixels, Shadow, TransformationMatrix, Underline, px,
    };
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    use windows::core::{GUID, IUnknown, Interface};

    fn device_size(width: i32, height: i32) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(width),
            height: DevicePixels(height),
        }
    }

    fn sdr_renderer(devices: &DirectXDevices) -> Result<D3D11Renderer> {
        D3D11Renderer::new_offscreen(
            devices,
            headless_font_rendering_params(),
            WindowColorMode::Sdr,
            HdrDisplayInfo::default(),
        )
    }

    fn solid_quad(x: f32, y: f32, width: f32, height: f32, color: gpui::Hsla) -> gpui::Quad {
        use gpui::{BorderStyle, Edges, Quad};

        let bounds = Bounds {
            origin: Point {
                x: x.into(),
                y: y.into(),
            },
            size: Size {
                width: width.into(),
                height: height.into(),
            },
        };
        Quad {
            order: 0,
            border_style: BorderStyle::Solid,
            bounds,
            content_mask: ContentMask { bounds },
            background: color.into(),
            border_color: color,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
            rounded_clip: 0,
            pad: 0,
        }
    }

    /// Adds a 16 pixel wide tile filled with `pixel` to the renderer's atlas.
    fn insert_tile(
        renderer: &D3D11HeadlessRenderer,
        key: AtlasKey,
        pixel: &[u8],
    ) -> Result<AtlasTile> {
        let bytes = pixel.repeat(16 * 16);
        renderer
            .sprite_atlas()
            .get_or_insert_with(key, &mut || {
                Ok(Some((device_size(16, 16), bytes.as_slice().into())))
            })?
            .context("the tile wasn't added to the atlas")
    }

    /// Draws one primitive of each kind in the same color, side by side in 16 pixel wide cells.
    fn insert_every_primitive(
        renderer: &D3D11HeadlessRenderer,
        scene: &mut Scene,
        color: gpui::Rgba,
    ) -> Result<usize> {
        let cell = |index: usize| Bounds {
            origin: Point::new(ScaledPixels(index as f32 * 16.0), ScaledPixels(0.0)),
            size: Size::new(ScaledPixels(16.0), ScaledPixels(16.0)),
        };
        let masked = |index| {
            (
                cell(index),
                ContentMask {
                    bounds: cell(index),
                },
            )
        };
        let [red, green, blue] = [color.r, color.g, color.b].map(|value| (value * 255.0) as u8);
        let color = gpui::Hsla::from(color);

        // Opaque quads are drawn by another shader than translucent or rounded ones.
        scene.insert_primitive(solid_quad(0.0, 0.0, 16.0, 16.0, color));
        let mut rounded = solid_quad(16.0, 0.0, 16.0, 16.0, color);
        rounded.corner_radii = Corners::all(ScaledPixels(4.0));
        scene.insert_primitive(rounded);

        let (bounds, content_mask) = masked(2);
        scene.insert_primitive(Shadow {
            order: 0,
            blur_radius: ScaledPixels(0.0),
            bounds,
            corner_radii: Corners::default(),
            content_mask,
            color,
            shape_bounds: bounds,
            shape_corner_radii: Corners::default(),
            inset: false.into(),
            rounded_clip: 0,
        });

        let mut path = PathBuilder::fill();
        path.move_to(gpui::point(px(48.0), px(0.0)));
        for (x, y) in [(64.0, 0.0), (64.0, 16.0), (48.0, 16.0)] {
            path.line_to(gpui::point(px(x), px(y)));
        }
        let content_mask = ContentMask {
            bounds: Bounds::new(
                gpui::point(px(48.0), px(0.0)),
                gpui::size(px(16.0), px(16.0)),
            ),
        };
        scene.insert_primitive(PaintedPath::new(
            path.build()?,
            1.0,
            content_mask,
            color.into(),
        ));

        let (bounds, content_mask) = masked(4);
        scene.insert_primitive(Underline {
            order: 0,
            wave_thickness: ScaledPixels(16.0),
            bounds,
            content_mask,
            color,
            thickness: ScaledPixels(16.0),
            wavy: false.into(),
            rounded_clip: 0,
            pad: 0,
        });

        let (bounds, content_mask) = masked(5);
        let icon = AtlasKey::Svg(RenderSvgParams {
            path: "icon".into(),
            size: device_size(16, 16),
        });
        scene.insert_primitive(MonochromeSprite {
            order: 0,
            animation: Default::default(),
            tile: insert_tile(renderer, icon, &[255])?,
            bounds,
            content_mask,
            color,
            transformation: TransformationMatrix::unit(),
            rounded_clip: 0,
            is_text: 0,
        });

        let (bounds, content_mask) = masked(6);
        let image = AtlasKey::Image(RenderImageParams {
            image_id: gpui::ImageId(1),
            frame_index: 0,
        });
        scene.insert_primitive(PolychromeSprite {
            order: 0,
            rounded_clip: 0,
            tile: insert_tile(renderer, image, &[blue, green, red, 255])?,
            grayscale: false.into(),
            opacity: 1.0,
            bounds,
            content_mask,
            corner_radii: Corners::default(),
        });
        Ok(7)
    }

    #[test]
    fn every_primitive_is_scaled_to_the_displays_sdr_white() -> Result<()> {
        let color = gpui::rgb(0x4080ff);
        for (display, scale) in [(200.0, 2.5), (400.0, 5.0)] {
            let mut renderer = D3D11HeadlessRenderer::with_color_mode(
                WindowColorMode::HdrScRgb,
                HdrDisplayInfo::default(),
            )?;
            assert!(!renderer.is_subpixel_rendering_supported());
            // The window moved to another display since the renderer was created.
            renderer.renderer.set_hdr_display_info(HdrDisplayInfo {
                is_hdr: true,
                sdr_white_nits: display,
                max_luminance_nits: 1000.0,
            });
            let mut scene = Scene::default();
            let count = insert_every_primitive(&renderer, &mut scene, color)?;
            scene.finish();
            let size = device_size(count as i32 * 16, 16);

            renderer.render_scene(&scene, size)?;
            let (width, _, bytes) = renderer.renderer.read_render_target_bytes()?;
            let pixels: Vec<_> = crate::hdr::scrgb_pixels(&bytes).collect();
            // 0x40 and 0x80 in linear light, by the exact sRGB transfer function.
            let expected = [0.0513 * scale, 0.2159 * scale, scale, 1.0];
            for index in 0..count {
                let actual = pixels[8 * width as usize + index * 16 + 8];
                let close = actual
                    .iter()
                    .zip(expected)
                    .all(|(actual, expected)| (actual - expected).abs() < 0.01 * scale);
                assert!(
                    close,
                    "primitive {index}: {actual:?}, expected {expected:?}"
                );
            }

            // Captures are in sRGB whatever the display is.
            let image = renderer.render_scene_to_image(&scene, size)?;
            for index in 0..count {
                let pixel = image.pixels()[8 * width as usize + index * 16 + 8];
                for (actual, expected) in pixel.into_iter().zip([0xff, 0x80, 0x40, 0xff]) {
                    assert!(
                        actual.abs_diff(expected) <= 1,
                        "primitive {index}: {pixel:?}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn renderer_restores_rasterizer_after_another_renderer_drops() -> Result<()> {
        let devices = DirectXDevices::new()?;
        let mut renderer = sdr_renderer(&devices)?;
        let mut other = sdr_renderer(&devices)?;
        let scene = Scene::default();
        renderer.render(&scene, CLEAR_COLOR)?;
        // SAFETY: both renderers share this live immediate context on the test thread.
        let rasterizer = || unsafe { devices.device_context.RSGetState() };
        let expected = rasterizer().expect("first frame should bind a rasterizer");

        other.render(&scene, CLEAR_COLOR)?;
        drop(other);
        assert!(rasterizer().is_err(), "expected the default rasterizer");

        renderer.render(&scene, CLEAR_COLOR)?;
        assert_eq!(
            rasterizer().expect("next frame should rebind the rasterizer"),
            expected
        );
        Ok(())
    }

    #[test]
    fn dropping_a_renderer_destroys_its_target_view_without_another_frame() -> Result<()> {
        const MARKER: GUID = GUID::from_u128(0x6d0f4b0e_39d5_4a53_9d0c_0b7f0f6a3920);

        let devices = DirectXDevices::new()?;
        let mut renderer = sdr_renderer(&devices)?;
        renderer.render(&Scene::default(), CLEAR_COLOR)?;

        // The view holds a reference to its private data until D3D11 destroys it.
        // SAFETY: the call has no preconditions.
        let marker: IUnknown = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }?.cast()?;
        let reference_count = || {
            let reference = std::mem::ManuallyDrop::new(marker.clone());
            // SAFETY: this releases the reference that `clone` just added.
            unsafe { (Interface::vtable(&*reference).Release)(Interface::as_raw(&*reference)) }
        };
        let unmarked = reference_count();
        // SAFETY: the slice provides one output slot and the view retains the marker.
        unsafe {
            let mut targets = [None];
            devices
                .device_context
                .OMGetRenderTargets(Some(&mut targets), None);
            let [target] = targets;
            let target = target.expect("render should bind a target view");
            target.SetPrivateDataInterface(&MARKER, &marker)?;
        }
        assert!(reference_count() > unmarked);

        drop(renderer);
        assert_eq!(reference_count(), unmarked);
        Ok(())
    }

    #[test]
    fn headless_renderer_reuses_target_for_same_size() -> Result<()> {
        let mut renderer = D3D11HeadlessRenderer::new()?;

        renderer.render_scene(&Scene::default(), device_size(16, 16))?;
        let first = renderer.render_target();
        assert!(first.is_some());

        renderer.render_scene(&Scene::default(), device_size(16, 16))?;
        assert_eq!(renderer.render_target(), first);

        renderer.render_scene(&Scene::default(), device_size(16, 17))?;
        assert_ne!(renderer.render_target(), first);
        Ok(())
    }

    #[test]
    fn trim_gpu_memory_releases_depth_target_and_redraws_cleanly() -> Result<()> {
        let mut renderer = D3D11HeadlessRenderer::new()?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0.0, 0.0, 16.0, 16.0, gpui::red()));
        scene.finish();

        let before = renderer.render_scene_to_image(&scene, device_size(16, 16))?;
        renderer.renderer.trim_gpu_memory();
        let after = renderer.render_scene_to_image(&scene, device_size(16, 16))?;
        assert_eq!(before.as_bytes(), after.as_bytes());
        Ok(())
    }

    #[cfg(feature = "bench-support")]
    #[test]
    fn headless_renderer_measures_each_rendered_frame_on_the_gpu() -> Result<()> {
        let mut renderer = D3D11HeadlessRenderer::new()?;

        let mut quad_scene = Scene::default();
        quad_scene.insert_primitive(solid_quad(0.0, 0.0, 32.0, 32.0, gpui::red()));
        quad_scene.finish();

        let mut two_quad_scene = Scene::default();
        two_quad_scene.insert_primitive(solid_quad(0.0, 0.0, 32.0, 32.0, gpui::red()));
        two_quad_scene.insert_primitive(solid_quad(0.0, 0.0, 16.0, 16.0, gpui::blue()));
        two_quad_scene.finish();

        let frame_count = 9;
        for frame in 0..frame_count {
            let scene = if frame % 2 == 0 {
                &quad_scene
            } else {
                &two_quad_scene
            };
            renderer.render_scene(scene, device_size(32, 32))?;
        }
        // Readback frames aren't measured.
        renderer.render_scene_to_image(&quad_scene, device_size(32, 32))?;

        let stats = renderer.take_gpu_stats()?;
        // Frames whose timestamps were disjoint have no time.
        assert!(stats.frame_times.len() <= frame_count);
        assert_eq!(stats.vertex_shader_invocations.len(), frame_count);
        assert_eq!(stats.fragment_shader_invocations.len(), frame_count);
        // Invocations are deterministic, and drawing another quad runs more shaders.
        for (frame, invocations) in stats.vertex_shader_invocations.iter().enumerate() {
            assert_eq!(invocations, &stats.vertex_shader_invocations[frame % 2]);
        }
        if let [quad_frame, two_quad_frame, ..] = stats.vertex_shader_invocations.as_slice() {
            assert!(two_quad_frame > quad_frame && *quad_frame > 0);
        }

        let stats = renderer.take_gpu_stats()?;
        assert!(stats.frame_times.is_empty());
        assert!(stats.vertex_shader_invocations.is_empty());
        Ok(())
    }
}
