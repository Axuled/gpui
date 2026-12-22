//! Shares textures and fences between two real Direct3D devices, like an app's own renderer would
//! with GPUI's.

use std::mem::ManuallyDrop;

use anyhow::{Context, Result, ensure};
use gpui::{
    BorderStyle, Bounds, ContentMask, Corners, DevicePixels, Edges, GpuSurfaceDesc,
    GpuSurfaceFormat, GpuSurfaceFrame, GpuSurfaceHandle, GpuSurfaceSlotDesc, HdrDisplayInfo, Hsla,
    PaintSurface, PaintSurfaceContent, PlatformHeadlessRenderer, Quad, RoundedClip, ScaledPixels,
    Scene, Size, SurfaceAlphaMode, SurfaceColorSpace, WindowColorMode, point, size,
};
use windows::Win32::{
    Foundation::{GENERIC_ALL, HANDLE, WAIT_OBJECT_0},
    Graphics::{
        Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_FENCE_FLAG_SHARED,
            D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT, ID3D11Device5, ID3D11DeviceContext4, ID3D11Fence, ID3D11Texture2D,
        },
        Dxgi::{
            Common::DXGI_SAMPLE_DESC, CreateDXGIFactory1, DXGI_SHARED_RESOURCE_READ, IDXGIFactory1,
            IDXGIResource1,
        },
    },
    System::Threading::{CreateEventW, WaitForSingleObject},
};
use windows::core::{GUID, IUnknown, Interface, Owned};

use super::{MAX_REGISTERED_SURFACES, dxgi_format};
use crate::D3D11HeadlessRenderer;
use crate::directx_devices::{DirectXDevices, adapter_luid};

pub(crate) const TARGET: Size<DevicePixels> = Size {
    width: DevicePixels(64),
    height: DevicePixels(64),
};
/// The width and height of every shared texture, which is drawn unscaled.
const SIDE: u32 = 32;
/// Where surfaces are drawn, on both axes.
const ORIGIN: f32 = 8.0;

pub(crate) const HDR_DISPLAY: HdrDisplayInfo = HdrDisplayInfo {
    is_hdr: true,
    sdr_white_nits: 200.0,
    max_luminance_nits: 1000.0,
};

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const WHITE: [f32; 4] = [1.0; 4];
const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// A device other than the renderer's that draws into textures it shares.
pub(crate) struct Producer {
    devices: DirectXDevices,
    format: GpuSurfaceFormat,
    textures: Vec<ID3D11Texture2D>,
    texture_handles: Vec<Owned<HANDLE>>,
    produced: ProducerFence,
    consumed: ProducerFence,
}

struct ProducerFence {
    fence: ID3D11Fence,
    handle: Owned<HANDLE>,
}

impl Producer {
    pub(crate) fn new(format: GpuSurfaceFormat, slots: usize) -> Result<Self> {
        let devices = DirectXDevices::new()?;
        let mut textures = Vec::new();
        let mut texture_handles = Vec::new();
        for _ in 0..slots {
            let (texture, handle) = shared_texture(&devices, format)?;
            textures.push(texture);
            texture_handles.push(handle);
        }
        Ok(Self {
            produced: ProducerFence::new(&devices)?,
            consumed: ProducerFence::new(&devices)?,
            devices,
            format,
            textures,
            texture_handles,
        })
    }

    pub(crate) fn desc(&self) -> GpuSurfaceDesc {
        GpuSurfaceDesc {
            width: SIDE,
            height: SIDE,
            format: self.format,
            color_space: SurfaceColorSpace::Srgb,
            alpha_mode: SurfaceAlphaMode::Opaque,
            slots: self
                .texture_handles
                .iter()
                .map(|handle| GpuSurfaceSlotDesc {
                    shared_nt_handle: handle.0 as isize,
                })
                .collect(),
            producer_fence_nt_handle: Some(self.produced.handle.0 as isize),
            consumer_fence_nt_handle: Some(self.consumed.handle.0 as isize),
        }
    }

    /// Fills a slot with one color, and signals `value` once that's done.
    pub(crate) fn fill(&self, slot: usize, color: [f32; 4], value: u64) -> Result<()> {
        let mut view = None;
        // SAFETY: the texture is a render target of this device.
        unsafe {
            self.devices.device.CreateRenderTargetView(
                &self.textures[slot],
                None,
                Some(&mut view),
            )?;
            self.devices
                .device_context
                .ClearRenderTargetView(view.as_ref().context("no view")?, &color);
        }
        self.finish(value)
    }

    /// Writes a slot's pixels, and signals `value` once that's done.
    fn write(&self, slot: usize, pixel: impl Fn(u32, u32) -> [u8; 4], value: u64) -> Result<()> {
        let bytes: Vec<u8> = (0..SIDE)
            .flat_map(|y| (0..SIDE).map(move |x| (x, y)))
            .flat_map(|(x, y)| pixel(x, y))
            .collect();
        // SAFETY: `bytes` holds `SIDE` rows of `SIDE` 4-byte pixels.
        unsafe {
            self.devices.device_context.UpdateSubresource(
                &self.textures[slot],
                0,
                None,
                bytes.as_ptr().cast(),
                SIDE * 4,
                0,
            );
        }
        self.finish(value)
    }

    fn finish(&self, value: u64) -> Result<()> {
        let context: ID3D11DeviceContext4 = self.devices.device_context.cast()?;
        // SAFETY: the fence belongs to this context's device.
        unsafe {
            context.Signal(&self.produced.fence, value)?;
            context.Flush();
        }
        Ok(())
    }
}

impl ProducerFence {
    fn new(devices: &DirectXDevices) -> Result<Self> {
        let device: ID3D11Device5 = devices.device.cast()?;
        let mut fence: Option<ID3D11Fence> = None;
        // SAFETY: `fence` is a writable output slot, and the new handle is owned once.
        unsafe {
            device.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence)?;
            let fence = fence.context("no fence")?;
            let handle = Owned::new(fence.CreateSharedHandle(None, GENERIC_ALL.0, None)?);
            Ok(Self { fence, handle })
        }
    }

    fn wait_for(&self, value: u64) -> Result<()> {
        // SAFETY: the event outlives the wait for it.
        unsafe {
            let event = Owned::new(CreateEventW(None, true, false, None)?);
            self.fence.SetEventOnCompletion(value, *event)?;
            ensure!(
                WaitForSingleObject(*event, 10_000) == WAIT_OBJECT_0,
                "the fence is at {} and never reached {value}",
                self.fence.GetCompletedValue()
            );
        }
        Ok(())
    }

    fn value(&self) -> u64 {
        // SAFETY: the fence is alive.
        unsafe { self.fence.GetCompletedValue() }
    }
}

fn shared_texture(
    devices: &DirectXDevices,
    format: GpuSurfaceFormat,
) -> Result<(ID3D11Texture2D, Owned<HANDLE>)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: SIDE,
        Height: SIDE,
        MipLevels: 1,
        ArraySize: 1,
        Format: dxgi_format(format),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 | D3D11_RESOURCE_MISC_SHARED.0) as u32,
    };
    let mut texture = None;
    // SAFETY: the description is valid, and the new handle is owned once.
    unsafe {
        devices
            .device
            .CreateTexture2D(&desc, None, Some(&mut texture))?;
        let texture = texture.context("no texture")?;
        let handle = texture.cast::<IDXGIResource1>()?.CreateSharedHandle(
            None,
            DXGI_SHARED_RESOURCE_READ.0,
            None,
        )?;
        Ok((texture, Owned::new(handle)))
    }
}

pub(crate) fn frame(slot_index: usize, value: u64) -> GpuSurfaceFrame {
    GpuSurfaceFrame {
        slot_index,
        wait_fence_value: value,
        signal_fence_value: value,
    }
}

fn square(origin: f32, side: f32) -> Bounds<ScaledPixels> {
    Bounds {
        origin: point(ScaledPixels(origin), ScaledPixels(origin)),
        size: size(ScaledPixels(side), ScaledPixels(side)),
    }
}

pub(crate) fn painted(handle: GpuSurfaceHandle) -> PaintSurface {
    let bounds = square(ORIGIN, SIDE as f32);
    PaintSurface {
        order: 0,
        bounds,
        content_mask: ContentMask { bounds },
        corner_radii: Corners::default(),
        rounded_clip: 0,
        opacity: 1.0,
        content: PaintSurfaceContent::Gpu(handle),
    }
}

pub(crate) fn solid_quad(bounds: Bounds<ScaledPixels>, color: Hsla) -> Quad {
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

fn scene_with(surface: PaintSurface) -> Scene {
    let mut scene = Scene::default();
    scene.insert_primitive(solid_quad(square(0.0, 64.0), gpui::black()));
    scene.insert_primitive(surface);
    scene.finish();
    scene
}

/// A rendered frame, as red, green, blue and alpha in the render target's own encoding.
pub(crate) struct Frame(pub(crate) Vec<[f32; 4]>);

impl Frame {
    #[track_caller]
    fn assert_pixel(&self, (x, y): (usize, usize), expected: [f32; 4]) {
        let actual = self.0[y * TARGET.width.0 as usize + x];
        let close = actual
            .iter()
            .zip(expected)
            .all(|(actual, expected)| (actual - expected).abs() <= 0.006 * expected.abs().max(1.0));
        assert!(
            close,
            "pixel ({x}, {y}) is {actual:?}, expected {expected:?}"
        );
    }
}

pub(crate) fn render(renderer: &mut D3D11HeadlessRenderer, scene: &Scene) -> Result<Frame> {
    renderer.render_scene(scene, TARGET)?;
    let color_mode = renderer.renderer().color_mode();
    let (_, _, bytes) = renderer.renderer().read_render_target_bytes()?;
    Ok(Frame(match color_mode {
        WindowColorMode::HdrScRgb => crate::hdr::scrgb_pixels(&bytes).collect(),
        WindowColorMode::Sdr => bytes
            .chunks_exact(4)
            .map(|bgra| [bgra[2], bgra[1], bgra[0], bgra[3]].map(|channel| channel as f32 / 255.0))
            .collect(),
    }))
}

pub(crate) fn hdr_renderer() -> Result<D3D11HeadlessRenderer> {
    D3D11HeadlessRenderer::with_color_mode(WindowColorMode::HdrScRgb, HDR_DISPLAY)
}

/// Draws a surface filled with one color over black, and returns the pixel in its center.
fn draw_color(
    renderer: &mut D3D11HeadlessRenderer,
    format: GpuSurfaceFormat,
    color_space: SurfaceColorSpace,
    alpha_mode: SurfaceAlphaMode,
    color: [f32; 4],
) -> Result<Frame> {
    let producer = Producer::new(format, 1)?;
    producer.fill(0, color, 1)?;
    let handle = renderer.register_gpu_surface(&GpuSurfaceDesc {
        color_space,
        alpha_mode,
        ..producer.desc()
    })?;
    renderer.present_gpu_surface(handle, frame(0, 1))?;
    let frame = render(renderer, &scene_with(painted(handle)))?;
    renderer.unregister_gpu_surface(handle);
    Ok(frame)
}

const CENTER: (usize, usize) = (24, 24);

#[test]
fn quads_draw_over_a_shared_texture() -> Result<()> {
    let mut renderer = D3D11HeadlessRenderer::new()?;
    let producer = Producer::new(GpuSurfaceFormat::B8G8R8A8Unorm, 2)?;
    // Red, green, blue and white from the top left, in BGRA order.
    let quadrants = |x, y| match (x < SIDE / 2, y < SIDE / 2) {
        (true, true) => [0, 0, 255, 255],
        (false, true) => [0, 255, 0, 255],
        (true, false) => [255, 0, 0, 255],
        (false, false) => [255; 4],
    };
    producer.write(0, quadrants, 1)?;
    producer.fill(1, GREEN, 2)?;
    let handle = renderer.register_gpu_surface(&producer.desc())?;

    let mut scene = Scene::default();
    scene.insert_primitive(solid_quad(square(0.0, 64.0), gpui::blue()));
    scene.insert_primitive(painted(handle));
    scene.insert_primitive(solid_quad(square(20.0, 8.0), gpui::black()));
    scene.finish();

    // Nothing was presented yet, so there is nothing to show.
    render(&mut renderer, &scene)?.assert_pixel((10, 10), BLUE);
    assert_eq!(producer.consumed.value(), 0);

    renderer.present_gpu_surface(handle, frame(0, 1))?;
    // Drawing the same frame again has to keep showing it.
    for _ in 0..2 {
        let image = render(&mut renderer, &scene)?;
        for (pixel, color) in [
            ((8, 8), RED),
            ((39, 8), GREEN),
            ((8, 39), BLUE),
            ((39, 39), WHITE),
            ((7, 24), BLUE),
            ((40, 10), BLUE),
            ((20, 20), BLACK),
            ((27, 27), BLACK),
            ((28, 28), WHITE),
        ] {
            image.assert_pixel(pixel, color);
        }
        producer.consumed.wait_for(1)?;
        assert_eq!(producer.consumed.value(), 1);
    }

    renderer.present_gpu_surface(handle, frame(1, 2))?;
    let image = render(&mut renderer, &scene)?;
    image.assert_pixel((8, 8), GREEN);
    image.assert_pixel(CENTER, BLACK);
    producer.consumed.wait_for(2)
}

#[test]
fn hdr_peaks_survive_under_scaled_ui_colors() -> Result<()> {
    let mut renderer = hdr_renderer()?;
    let producer = Producer::new(GpuSurfaceFormat::R16G16B16A16Float, 1)?;
    producer.fill(0, [6.0, 2.0, 0.25, 1.0], 1)?;
    let handle = renderer.register_gpu_surface(&GpuSurfaceDesc {
        color_space: SurfaceColorSpace::LinearScRgb,
        ..producer.desc()
    })?;
    renderer.present_gpu_surface(handle, frame(0, 1))?;

    let mut scene = Scene::default();
    scene.insert_primitive(painted(handle));
    scene.insert_primitive(solid_quad(square(20.0, 8.0), gpui::rgb(0x4080ff).into()));
    scene.finish();
    let image = render(&mut renderer, &scene)?;
    image.assert_pixel((10, 10), [6.0, 2.0, 0.25, 1.0]);
    // sRGB 0x40 and 0x80 are 0.0513 and 0.2159 in linear light, and SDR white is 2.5.
    image.assert_pixel(CENTER, [0.0513 * 2.5, 0.2159 * 2.5, 2.5, 1.0]);
    producer.consumed.wait_for(1)
}

#[test]
fn drawing_waits_for_the_producer() -> Result<()> {
    let mut renderer = D3D11HeadlessRenderer::new()?;
    let producer = Producer::new(GpuSurfaceFormat::B8G8R8A8Unorm, 1)?;
    producer.fill(0, RED, 1)?;
    let handle = renderer.register_gpu_surface(&producer.desc())?;
    let scene = scene_with(painted(handle));

    // The frame is submitted before the producer draws what it should show.
    renderer.present_gpu_surface(handle, frame(0, 2))?;
    renderer.render_scene(&scene, TARGET)?;
    assert_eq!(producer.consumed.value(), 0);
    producer.fill(0, GREEN, 2)?;
    producer.consumed.wait_for(2)?;

    // Whatever the slot holds by now, the finished frame has to show the awaited color.
    producer.fill(0, BLUE, 3)?;
    producer.produced.wait_for(3)?;
    let (_, _, bytes) = renderer.renderer().read_render_target_bytes()?;
    let center = (CENTER.1 * TARGET.width.0 as usize + CENTER.0) * 4;
    assert_eq!(bytes[center..center + 4], [0, 255, 0, 255]);
    Ok(())
}

#[test]
fn frames_that_are_never_drawn_are_handed_back() -> Result<()> {
    let mut renderer = D3D11HeadlessRenderer::new()?;
    let producer = Producer::new(GpuSurfaceFormat::B8G8R8A8Unorm, 2)?;
    let handle = renderer.register_gpu_surface(&producer.desc())?;
    renderer.present_gpu_surface(handle, frame(0, 1))?;
    renderer.present_gpu_surface(handle, frame(1, 2))?;
    producer.consumed.wait_for(1)?;
    assert_eq!(producer.consumed.value(), 1);

    let handle = renderer.update_gpu_surface(handle, &producer.desc())?;
    producer.consumed.wait_for(2)?;
    renderer.present_gpu_surface(handle, frame(0, 3))?;
    renderer.unregister_gpu_surface(handle);
    producer.consumed.wait_for(3)
}

#[test]
fn stale_handles_draw_nothing() -> Result<()> {
    let mut renderer = D3D11HeadlessRenderer::new()?;
    let old_producer = Producer::new(GpuSurfaceFormat::B8G8R8A8Unorm, 1)?;
    old_producer.fill(0, RED, 1)?;
    let old = renderer.register_gpu_surface(&old_producer.desc())?;
    renderer.present_gpu_surface(old, frame(0, 1))?;
    render(&mut renderer, &scene_with(painted(old)))?.assert_pixel(CENTER, RED);

    let producer = Producer::new(GpuSurfaceFormat::R16G16B16A16Float, 1)?;
    producer.fill(0, GREEN, 1)?;
    let new = renderer.update_gpu_surface(old, &producer.desc())?;
    assert_eq!(new.id, old.id);
    assert_ne!(new.generation, old.generation);
    // The renderer has its own references, so the producer may close its handles.
    let scene = scene_with(painted(new));
    renderer.present_gpu_surface(new, frame(0, 1))?;
    drop(producer);
    render(&mut renderer, &scene)?.assert_pixel(CENTER, GREEN);

    render(&mut renderer, &scene_with(painted(old)))?.assert_pixel(CENTER, BLACK);
    assert!(renderer.present_gpu_surface(old, frame(0, 1)).is_err());
    assert!(
        renderer
            .update_gpu_surface(old, &old_producer.desc())
            .is_err()
    );
    renderer.unregister_gpu_surface(old);
    render(&mut renderer, &scene)?.assert_pixel(CENTER, GREEN);

    renderer.unregister_gpu_surface(new);
    render(&mut renderer, &scene)?.assert_pixel(CENTER, BLACK);
    Ok(())
}

#[test]
fn replaced_and_unregistered_textures_are_released() -> Result<()> {
    const MARKER: GUID = GUID::from_u128(0x0f8a1d52_6b7e_4c39_8a55_21c4d9e07b36);

    // SAFETY: the call has no preconditions.
    let marker: IUnknown = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }?.cast()?;
    let reference_count = || {
        let reference = ManuallyDrop::new(marker.clone());
        // SAFETY: this releases the reference that `clone` just added.
        unsafe { (Interface::vtable(&*reference).Release)(Interface::as_raw(&*reference)) }
    };
    let unmarked = reference_count();

    let mut renderer = D3D11HeadlessRenderer::new()?;
    let producer = Producer::new(GpuSurfaceFormat::B8G8R8A8Unorm, 1)?;
    producer.fill(0, RED, 1)?;
    // The opened texture holds a reference to its private data until Direct3D destroys it.
    let show_and_mark = |renderer: &mut D3D11HeadlessRenderer, handle: GpuSurfaceHandle| {
        renderer.present_gpu_surface(handle, frame(0, 1))?;
        render(renderer, &scene_with(painted(handle)))?;
        let surfaces = renderer.renderer().external_surfaces();
        let view = surfaces.surfaces[&handle.id].slots[0]
            .as_ref()
            .context("no view")?;
        // SAFETY: the view is alive, and its texture retains the marker.
        unsafe {
            view.GetResource()?
                .SetPrivateDataInterface(&MARKER, &marker)?
        };
        assert!(reference_count() > unmarked);
        anyhow::Ok(())
    };

    let handle = renderer.register_gpu_surface(&producer.desc())?;
    show_and_mark(&mut renderer, handle)?;
    let handle = renderer.update_gpu_surface(handle, &producer.desc())?;
    assert_eq!(reference_count(), unmarked, "update kept the old texture");

    show_and_mark(&mut renderer, handle)?;
    renderer.unregister_gpu_surface(handle);
    assert_eq!(reference_count(), unmarked, "unregister kept the texture");
    Ok(())
}

#[test]
fn surfaces_have_to_be_registered_again_after_a_device_loss() -> Result<()> {
    let mut renderer = D3D11HeadlessRenderer::new()?;
    let producer = Producer::new(GpuSurfaceFormat::B8G8R8A8Unorm, 1)?;
    producer.fill(0, RED, 1)?;
    let lost = renderer.register_gpu_surface(&producer.desc())?;
    renderer.present_gpu_surface(lost, frame(0, 1))?;

    renderer
        .renderer()
        .handle_device_lost(&DirectXDevices::new()?)?;
    render(&mut renderer, &scene_with(painted(lost)))?.assert_pixel(CENTER, BLACK);
    assert!(renderer.present_gpu_surface(lost, frame(0, 1)).is_err());

    let handle = renderer.register_gpu_surface(&producer.desc())?;
    assert_ne!(handle, lost);
    renderer.present_gpu_surface(handle, frame(0, 1))?;
    render(&mut renderer, &scene_with(painted(handle)))?.assert_pixel(CENTER, RED);
    Ok(())
}

#[test]
fn corners_clips_and_masks_cut_a_surface() -> Result<()> {
    let mut renderer = D3D11HeadlessRenderer::new()?;
    let producer = Producer::new(GpuSurfaceFormat::B8G8R8A8Unorm, 1)?;
    let left_is_red = |x, _| if x < 16 { [0, 0, 255, 255] } else { [255; 4] };
    producer.write(0, left_is_red, 1)?;
    let handle = renderer.register_gpu_surface(&producer.desc())?;
    renderer.present_gpu_surface(handle, frame(0, 1))?;

    let circle = Corners::all(ScaledPixels(SIDE as f32 / 2.0));
    let rounded = scene_with(PaintSurface {
        corner_radii: circle,
        ..painted(handle)
    });
    let mut clipped = Scene::default();
    let rounded_clip = clipped.push_rounded_clip(RoundedClip {
        bounds: square(ORIGIN, SIDE as f32),
        corner_radii: circle,
        parent: 0,
        _pad: [0; 3],
    });
    clipped.insert_primitive(solid_quad(square(0.0, 64.0), gpui::black()));
    clipped.insert_primitive(PaintSurface {
        rounded_clip,
        ..painted(handle)
    });
    clipped.finish();
    for scene in [rounded, clipped] {
        let image = render(&mut renderer, &scene)?;
        for corner in [(8, 8), (39, 8), (8, 39), (39, 39)] {
            image.assert_pixel(corner, BLACK);
        }
        image.assert_pixel((10, 24), RED);
        image.assert_pixel((37, 24), WHITE);
    }

    // A mask crops the surface without squeezing it.
    let masked = scene_with(PaintSurface {
        content_mask: ContentMask {
            bounds: square(ORIGIN + 8.0, 12.0),
        },
        ..painted(handle)
    });
    let image = render(&mut renderer, &masked)?;
    image.assert_pixel((15, 20), BLACK);
    image.assert_pixel((23, 20), RED);
    image.assert_pixel((24, 20), WHITE);
    image.assert_pixel((28, 20), BLACK);

    let faded = scene_with(PaintSurface {
        opacity: 0.5,
        ..painted(handle)
    });
    render(&mut renderer, &faded)?.assert_pixel((10, 10), [0.5, 0.0, 0.0, 1.0]);
    Ok(())
}

#[test]
fn color_spaces_convert_to_sdr() -> Result<()> {
    use GpuSurfaceFormat::{B8G8R8A8Unorm, R8G8B8A8Unorm, R16G16B16A16Float};
    use SurfaceAlphaMode::{Opaque, Premultiplied};
    use SurfaceColorSpace::{LinearScRgb, PqRec2020, Srgb};

    // The same grays in each encoding: 1.0 in scRGB is 80 nits.
    let gray = |value| [value, value, value, 1.0];
    for (format, color_space, alpha_mode, color, expected) in [
        (
            B8G8R8A8Unorm,
            Srgb,
            Opaque,
            [0.2, 0.4, 0.6, 1.0],
            [0.2, 0.4, 0.6, 1.0],
        ),
        (
            R8G8B8A8Unorm,
            Srgb,
            Opaque,
            [0.2, 0.4, 0.6, 1.0],
            [0.2, 0.4, 0.6, 1.0],
        ),
        // An opaque surface's alpha is ignored.
        (
            B8G8R8A8Unorm,
            Srgb,
            Opaque,
            [0.2, 0.4, 0.6, 0.0],
            [0.2, 0.4, 0.6, 1.0],
        ),
        (
            B8G8R8A8Unorm,
            Srgb,
            Premultiplied,
            [0.2, 0.4, 0.0, 0.4],
            [0.2, 0.4, 0.0, 1.0],
        ),
        // c / (1 + c), then encoded: 1.0 gives 0.5 and 4.0 gives 0.8.
        (
            R16G16B16A16Float,
            LinearScRgb,
            Opaque,
            gray(1.0),
            gray(0.7354),
        ),
        (
            R16G16B16A16Float,
            LinearScRgb,
            Opaque,
            gray(4.0),
            gray(0.9063),
        ),
        // Straight 1.0 at half coverage over black.
        (
            R16G16B16A16Float,
            LinearScRgb,
            Premultiplied,
            [0.5; 4],
            gray(0.3677),
        ),
        // PQ 0.4851 is 80 nits.
        (
            R16G16B16A16Float,
            PqRec2020,
            Opaque,
            gray(0.48514),
            gray(0.7354),
        ),
    ] {
        let mut renderer = D3D11HeadlessRenderer::new()?;
        draw_color(&mut renderer, format, color_space, alpha_mode, color)
            .with_context(|| format!("{format:?} {color_space:?} {alpha_mode:?}"))?
            .assert_pixel(CENTER, expected);
    }
    Ok(())
}

#[test]
fn color_spaces_convert_to_hdr() -> Result<()> {
    use GpuSurfaceFormat::{B8G8R8A8Unorm, R16G16B16A16Float};
    use SurfaceAlphaMode::{Opaque, Premultiplied};
    use SurfaceColorSpace::{LinearScRgb, PqRec2020, Srgb};

    let gray = |value| [value, value, value, 1.0];
    for (format, color_space, alpha_mode, color, expected) in [
        // sRGB white is as bright as the UI's white, not as 80 nits.
        (B8G8R8A8Unorm, Srgb, Opaque, WHITE, gray(2.5)),
        (
            B8G8R8A8Unorm,
            Srgb,
            Premultiplied,
            [0.4, 0.0, 0.0, 0.4],
            [1.0, 0.0, 0.0, 1.0],
        ),
        (
            R16G16B16A16Float,
            LinearScRgb,
            Premultiplied,
            [3.0, 0.5, 0.0, 0.5],
            [3.0, 0.5, 0.0, 1.0],
        ),
        // PQ 0.58069 is 203 nits, and scRGB counts in units of 80.
        (
            R16G16B16A16Float,
            PqRec2020,
            Opaque,
            gray(0.58069),
            gray(2.5375),
        ),
        // The reddest Rec. 2020 color at 203 nits lies outside Rec. 709.
        (
            R16G16B16A16Float,
            PqRec2020,
            Opaque,
            [0.58069, 0.0, 0.0, 1.0],
            [
                1.660491 * 2.5375,
                -0.124550 * 2.5375,
                -0.018151 * 2.5375,
                1.0,
            ],
        ),
    ] {
        draw_color(&mut hdr_renderer()?, format, color_space, alpha_mode, color)
            .with_context(|| format!("{format:?} {color_space:?} {alpha_mode:?}"))?
            .assert_pixel(CENTER, expected);
    }
    Ok(())
}

#[test]
fn unusable_surfaces_are_refused() -> Result<()> {
    let mut renderer = D3D11HeadlessRenderer::new()?;
    let producer = Producer::new(GpuSurfaceFormat::B8G8R8A8Unorm, 1)?;
    let desc = producer.desc();
    for (problem, desc) in [
        (
            "wrong size",
            GpuSurfaceDesc {
                width: SIDE + 1,
                ..desc.clone()
            },
        ),
        (
            "wrong format",
            GpuSurfaceDesc {
                format: GpuSurfaceFormat::R16G16B16A16Float,
                ..desc.clone()
            },
        ),
        (
            "no slots",
            GpuSurfaceDesc {
                slots: Vec::new(),
                ..desc.clone()
            },
        ),
        (
            "a fence as a texture",
            GpuSurfaceDesc {
                slots: vec![GpuSurfaceSlotDesc {
                    shared_nt_handle: producer.produced.handle.0 as isize,
                }],
                ..desc.clone()
            },
        ),
        (
            "a texture as a fence",
            GpuSurfaceDesc {
                producer_fence_nt_handle: Some(desc.slots[0].shared_nt_handle),
                ..desc.clone()
            },
        ),
    ] {
        assert!(renderer.register_gpu_surface(&desc).is_err(), "{problem}");
    }

    let handle = renderer.register_gpu_surface(&GpuSurfaceDesc {
        producer_fence_nt_handle: None,
        consumer_fence_nt_handle: None,
        ..desc.clone()
    })?;
    for (slot_index, wait_fence_value, signal_fence_value) in [(1, 0, 0), (0, 1, 0), (0, 0, 1)] {
        let frame = GpuSurfaceFrame {
            slot_index,
            wait_fence_value,
            signal_fence_value,
        };
        assert!(
            renderer.present_gpu_surface(handle, frame).is_err(),
            "{frame:?}"
        );
    }
    renderer.present_gpu_surface(handle, frame(0, 0))?;

    for _ in 1..MAX_REGISTERED_SURFACES {
        renderer.register_gpu_surface(&desc)?;
    }
    assert!(renderer.register_gpu_surface(&desc).is_err());
    renderer.unregister_gpu_surface(handle);
    renderer.register_gpu_surface(&desc)?;
    Ok(())
}

#[test]
fn the_adapter_has_a_luid() -> Result<()> {
    let renderer = D3D11HeadlessRenderer::new()?;
    let luid = renderer.adapter_luid().context("no LUID")?;
    assert_ne!(luid, [0; 8]);
    let devices = DirectXDevices::new()?;
    assert_eq!(adapter_luid(&devices.adapter), Some(luid));
    // SAFETY: the adapter is alive.
    let expected = unsafe { devices.adapter.GetDesc1() }?.AdapterLuid;
    assert_eq!(
        i64::from_le_bytes(luid),
        i64::from(expected.HighPart) << 32 | i64::from(expected.LowPart)
    );
    Ok(())
}
