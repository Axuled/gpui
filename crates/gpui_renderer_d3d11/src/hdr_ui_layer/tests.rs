//! Compares HDR frames with the SDR frames of the same scenes on a real Direct3D device.

use anyhow::{Context as _, Result};
use gpui::{
    AtlasKey, BorderStyle, Bounds, ContentMask, Corners, DevicePixels, Edges, GpuSurfaceDesc,
    GpuSurfaceFormat, GpuSurfaceHandle, HdrDisplayInfo, Hsla, MonochromeSprite, PaintSurface,
    PlatformHeadlessRenderer as _, PrimitiveBatch, Quad, RenderSvgParams, ScaledPixels, Scene,
    Shadow, Size, SurfaceColorSpace, TransformationMatrix, WindowBackgroundAppearance,
    WindowColorMode, linear_color_stop, linear_gradient, point, rgb, rgba, size,
};

use crate::D3D11HeadlessRenderer;
use crate::external_surface::tests::{
    Frame, HDR_DISPLAY, Producer, TARGET, frame, hdr_renderer, painted, render, solid_quad,
};
use crate::hdr::clear_color;

const SIDE: usize = TARGET.width.0 as usize;
const PEAK: [f32; 4] = [4.0, 2.0, 0.5, 1.0];
const OTHER_PEAK: [f32; 4] = [0.25, 3.0, 6.0, 1.0];
/// SDR white on [`HDR_DISPLAY`].
const WHITE_SCALE: f32 = 2.5;

fn area(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
    Bounds {
        origin: point(ScaledPixels(x), ScaledPixels(y)),
        size: size(ScaledPixels(width), ScaledPixels(height)),
    }
}

fn hdr_renderer_at(sdr_white_nits: f32) -> Result<D3D11HeadlessRenderer> {
    D3D11HeadlessRenderer::with_color_mode(
        WindowColorMode::HdrScRgb,
        HdrDisplayInfo {
            sdr_white_nits,
            ..HDR_DISPLAY
        },
    )
}

fn base() -> Hsla {
    rgb(0x141518).into()
}

fn white(alpha: f32) -> Hsla {
    gpui::white().opacity(alpha)
}

fn scene_of(quads: impl IntoIterator<Item = (Bounds<ScaledPixels>, Hsla)>) -> Scene {
    let mut scene = Scene::default();
    insert_quads(&mut scene, quads);
    scene.finish();
    scene
}

fn insert_quads(scene: &mut Scene, quads: impl IntoIterator<Item = (Bounds<ScaledPixels>, Hsla)>) {
    for (bounds, color) in quads {
        scene.insert_primitive(solid_quad(bounds, color));
    }
}

/// A shared texture filled with one linear color.
struct Peak {
    _producer: Producer,
    handle: GpuSurfaceHandle,
}

impl Peak {
    fn new(renderer: &mut D3D11HeadlessRenderer, color: [f32; 4]) -> Result<Self> {
        let producer = Producer::new(GpuSurfaceFormat::R16G16B16A16Float, 1)?;
        producer.fill(0, color, 1)?;
        let handle = renderer.register_gpu_surface(&GpuSurfaceDesc {
            color_space: SurfaceColorSpace::LinearScRgb,
            ..producer.desc()
        })?;
        renderer.present_gpu_surface(handle, frame(0, 1))?;
        Ok(Self {
            _producer: producer,
            handle,
        })
    }

    fn at(&self, bounds: Bounds<ScaledPixels>) -> PaintSurface {
        PaintSurface {
            bounds,
            content_mask: ContentMask { bounds },
            ..painted(self.handle)
        }
    }
}

/// The exact sRGB transfer function, to scRGB.
fn scrgb(srgb: [f32; 3], scale: f32) -> [f32; 3] {
    srgb.map(|channel| {
        let linear = if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        };
        linear * scale
    })
}

/// What an opaque HDR pixel should hold to look like an SDR one.
fn like_sdr([red, green, blue, alpha]: [f32; 4], scale: f32) -> [f32; 4] {
    assert_eq!(alpha, 1.0);
    let [red, green, blue] = scrgb([red, green, blue], scale);
    [red, green, blue, 1.0]
}

/// What [`base`] should be on [`HDR_DISPLAY`].
fn base_in_hdr() -> [f32; 4] {
    let base = rgb(0x141518);
    like_sdr([base.r, base.g, base.b, 1.0], WHITE_SCALE)
}

#[track_caller]
fn assert_close(actual: [f32; 4], expected: [f32; 4], what: &str) {
    let close = actual
        .iter()
        .zip(expected)
        .all(|(actual, expected)| (actual - expected).abs() <= 0.001 * expected.abs().max(1.0));
    assert!(close, "{what} is {actual:?}, expected {expected:?}");
}

/// Checks each pixel that `covers` accepts against the SDR frame of the same UI.
#[track_caller]
fn assert_ui_matches_sdr(
    hdr: &Frame,
    sdr: &Frame,
    scale: f32,
    covers: impl Fn(usize, usize) -> bool,
) {
    for y in 0..SIDE {
        for x in 0..SIDE {
            if covers(x, y) {
                let expected = like_sdr(pixel(sdr, x, y), scale);
                assert_close(pixel(hdr, x, y), expected, &format!("pixel ({x}, {y})"));
            }
        }
    }
}

fn pixel(frame: &Frame, x: usize, y: usize) -> [f32; 4] {
    frame.0[y * SIDE + x]
}

/// Renders into a window with `background`, rather than over the black of headless frames.
fn render_window(
    renderer: &mut D3D11HeadlessRenderer,
    scene: &Scene,
    background: WindowBackgroundAppearance,
) -> Result<Frame> {
    renderer.renderer().render(scene, clear_color(background))?;
    let (_, _, bytes) = renderer.renderer().read_render_target_bytes()?;
    Ok(Frame(crate::hdr::scrgb_pixels(&bytes).collect()))
}

fn insert_text(
    renderer: &D3D11HeadlessRenderer,
    scene: &mut Scene,
    bounds: Bounds<ScaledPixels>,
    color: Hsla,
) -> Result<()> {
    let tile_size = Size::new(DevicePixels(16), DevicePixels(16));
    // Every coverage a glyph's edge can have.
    let coverage: Vec<u8> = (0..=255).collect();
    let key = AtlasKey::Svg(RenderSvgParams {
        path: "glyph".into(),
        size: tile_size,
    });
    let tile = renderer
        .sprite_atlas()
        .get_or_insert_with(key, &mut || {
            Ok(Some((tile_size, coverage.as_slice().into())))
        })?
        .context("the glyph wasn't added to the atlas")?;
    scene.insert_primitive(MonochromeSprite {
        order: 0,
        animation: Default::default(),
        tile,
        bounds,
        content_mask: ContentMask { bounds },
        color,
        transformation: TransformationMatrix::unit(),
        rounded_clip: 0,
        is_text: 1,
    });
    Ok(())
}

/// A card with a shadow, a border and a highlight, a gradient, a scrubber and text, all of them
/// translucent, on a dark window.
fn dark_theme(renderer: &D3D11HeadlessRenderer) -> Result<Scene> {
    let mut scene = Scene::default();
    scene.insert_primitive(solid_quad(area(0.0, 0.0, 64.0, 64.0), base()));
    let card = area(6.0, 6.0, 40.0, 30.0);
    let corner_radii = Corners::all(ScaledPixels(6.0));
    let shadow_bounds = area(0.0, 0.0, 60.0, 50.0);
    scene.insert_primitive(Shadow {
        order: 0,
        blur_radius: ScaledPixels(4.0),
        bounds: shadow_bounds,
        corner_radii: Corners::default(),
        content_mask: ContentMask {
            bounds: shadow_bounds,
        },
        color: gpui::black().opacity(0.5),
        shape_bounds: card,
        shape_corner_radii: corner_radii,
        inset: false.into(),
        rounded_clip: 0,
    });
    scene.insert_primitive(Quad {
        border_style: BorderStyle::Solid,
        border_color: white(0.12),
        border_widths: Edges::all(ScaledPixels(1.0)),
        corner_radii,
        ..solid_quad(card, white(0.06))
    });
    insert_quads(
        &mut scene,
        [
            (area(10.0, 10.0, 16.0, 8.0), white(0.08)),
            (area(0.0, 50.0, 16.0, 4.0), white(0.08)),
            (area(0.0, 54.0, 40.0, 6.0), rgba(0x94a3b840).into()),
        ],
    );
    scene.insert_primitive(Quad {
        background: linear_gradient(
            90.0,
            linear_color_stop(rgba(0x3b82f6c0), 0.0),
            linear_color_stop(rgba(0x3b82f600), 1.0),
        ),
        ..solid_quad(area(44.0, 40.0, 20.0, 24.0), white(0.0))
    });
    let text = rgba(0xe5e7ebd9).into();
    insert_text(renderer, &mut scene, area(28.0, 14.0, 16.0, 16.0), text)?;
    scene.finish();
    Ok(scene)
}

#[test]
fn a_dark_theme_looks_the_same_as_in_sdr() -> Result<()> {
    let mut sdr = D3D11HeadlessRenderer::new()?;
    let sdr_scene = dark_theme(&sdr)?;
    let sdr_frame = render(&mut sdr, &sdr_scene)?;
    let sdr_image = sdr.render_scene_to_image(&sdr_scene, TARGET)?;
    assert_eq!(sdr_image.pixels()[63 * SIDE + 1], [0x18, 0x15, 0x14, 0xff]);

    for (nits, scale) in [(80.0, 1.0), (200.0, 2.5)] {
        let mut hdr = hdr_renderer_at(nits)?;
        let scene = dark_theme(&hdr)?;
        let hdr_frame = render(&mut hdr, &scene)?;
        assert_ui_matches_sdr(&hdr_frame, &sdr_frame, scale, |_, _| true);

        let image = hdr.render_scene_to_image(&scene, TARGET)?;
        for (index, (actual, expected)) in image.pixels().iter().zip(sdr_image.pixels()).enumerate()
        {
            let (x, y) = (index % SIDE, index / SIDE);
            assert_eq!(actual, expected, "pixel ({x}, {y}) at {nits} nits");
        }
        // White at 8% over the window is a slightly lighter charcoal, not a mid-gray.
        let [blue, green, red, _] = image.pixels()[52 * SIDE + 8];
        for (channel, expected) in [(red, 0x27), (green, 0x28), (blue, 0x2b)] {
            assert!(
                channel.abs_diff(expected) <= 1,
                "#{red:02x}{green:02x}{blue:02x}"
            );
        }
    }
    Ok(())
}

#[test]
fn overlays_blend_above_an_hdr_surface() -> Result<()> {
    let mut hdr = hdr_renderer()?;
    let peak = Peak::new(&mut hdr, PEAK)?;
    let behind = [
        (area(0.0, 0.0, 64.0, 64.0), base()),
        (area(4.0, 4.0, 40.0, 40.0), white(0.06)),
    ];
    let badge = rgba(0x3366cc80);
    let above = [
        (area(4.0, 12.0, 20.0, 10.0), base()),
        (area(6.0, 14.0, 10.0, 6.0), white(0.08)),
        (area(28.0, 28.0, 8.0, 8.0), badge.into()),
    ];
    let mut scene = Scene::default();
    insert_quads(&mut scene, behind);
    scene.insert_primitive(peak.at(area(8.0, 8.0, 32.0, 32.0)));
    insert_quads(&mut scene, above);
    scene.finish();
    let image = render(&mut hdr, &scene)?;

    let sdr = render(
        &mut D3D11HeadlessRenderer::new()?,
        &scene_of(behind.into_iter().chain(above)),
    )?;
    // The pill hides the surface, so it has to match SDR just like the UI around the surface.
    assert_ui_matches_sdr(&image, &sdr, WHITE_SCALE, |x, y| {
        let on_surface = (8..40).contains(&x) && (8..40).contains(&y);
        let on_pill = (4..24).contains(&x) && (12..22).contains(&y);
        !on_surface || on_pill
    });
    for (x, y) in [(8, 8), (39, 8), (24, 21), (27, 30), (39, 39)] {
        assert_eq!(pixel(&image, x, y), PEAK, "({x}, {y})");
    }
    // The badge covers the surface by its alpha, in the frame's linear light.
    let [red, green, blue] = scrgb([badge.r, badge.g, badge.b], WHITE_SCALE);
    let over = |color: f32, beneath: f32| color * badge.a + beneath * (1.0 - badge.a);
    let expected = [over(red, 4.0), over(green, 2.0), over(blue, 0.5), 1.0];
    for (actual, expected) in pixel(&image, 32, 32).into_iter().zip(expected) {
        // Half of the badge's color in 8 bits is less exact than an opaque color.
        assert!((actual - expected).abs() < 0.02, "{actual} {expected}");
    }
    Ok(())
}

#[test]
fn ui_beside_a_surface_blends_like_in_sdr() -> Result<()> {
    let build = |renderer: &D3D11HeadlessRenderer, surface: Option<PaintSurface>| {
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(area(0.0, 0.0, 64.0, 64.0), base()));
        if let Some(surface) = surface {
            scene.insert_primitive(surface);
        }
        // A toolbar with a hovered button and its label, then a menu that hangs over the surface.
        insert_quads(
            &mut scene,
            [
                (area(0.0, 44.0, 64.0, 20.0), white(0.06)),
                (area(4.0, 46.0, 30.0, 16.0), white(0.08)),
            ],
        );
        let label = area(8.0, 46.0, 16.0, 16.0);
        insert_text(renderer, &mut scene, label, white(0.9))?;
        insert_quads(&mut scene, [(area(30.0, 30.0, 30.0, 30.0), white(0.08))]);
        scene.finish();
        anyhow::Ok(scene)
    };

    let mut hdr = hdr_renderer()?;
    let peak = Peak::new(&mut hdr, PEAK)?;
    let scene = build(&hdr, Some(peak.at(area(8.0, 8.0, 32.0, 32.0))))?;
    let last_batch = scene.batches().last();
    assert!(
        matches!(last_batch, Some(PrimitiveBatch::Quads(_))),
        "the menu has to be drawn after the surface"
    );
    let image = render(&mut hdr, &scene)?;

    let mut sdr = D3D11HeadlessRenderer::new()?;
    let sdr_scene = build(&sdr, None)?;
    let sdr_frame = render(&mut sdr, &sdr_scene)?;
    assert_ui_matches_sdr(&image, &sdr_frame, WHITE_SCALE, |x, y| {
        !((8..40).contains(&x) && (8..40).contains(&y))
    });
    assert_eq!(pixel(&image, 20, 20), PEAK);
    Ok(())
}

#[test]
fn a_surface_can_come_first() -> Result<()> {
    let mut hdr = hdr_renderer()?;
    let peak = Peak::new(&mut hdr, PEAK)?;
    let mut scene = Scene::default();
    scene.insert_primitive(peak.at(area(8.0, 8.0, 32.0, 32.0)));
    insert_quads(&mut scene, [(area(20.0, 20.0, 8.0, 8.0), base())]);
    scene.finish();
    let image = render(&mut hdr, &scene)?;
    assert_eq!(pixel(&image, 10, 10), PEAK);
    assert_close(pixel(&image, 24, 24), base_in_hdr(), "the overlay");
    // Headless frames start from opaque black.
    assert_eq!(pixel(&image, 50, 50), [0.0, 0.0, 0.0, 1.0]);

    for (background, expected) in [
        (WindowBackgroundAppearance::Opaque, [2.5, 2.5, 2.5, 1.0]),
        (WindowBackgroundAppearance::Transparent, [0.0; 4]),
    ] {
        let image = render_window(&mut hdr, &scene, background)?;
        assert_close(pixel(&image, 50, 50), expected, "the window's background");
        assert_eq!(pixel(&image, 10, 10), PEAK);
    }
    Ok(())
}

#[test]
fn empty_scenes_show_the_windows_background() -> Result<()> {
    let mut hdr = hdr_renderer()?;
    let peak = Peak::new(&mut hdr, PEAK)?;
    let mut scene = Scene::default();
    scene.insert_primitive(peak.at(area(0.0, 0.0, 64.0, 64.0)));
    scene.finish();
    for (background, expected) in [
        (WindowBackgroundAppearance::Opaque, [2.5, 2.5, 2.5, 1.0]),
        (WindowBackgroundAppearance::Transparent, [0.0; 4]),
        (WindowBackgroundAppearance::Blurred, [0.0; 4]),
    ] {
        // Nothing of the frame before may stay behind.
        assert_eq!(pixel(&render(&mut hdr, &scene)?, 32, 32), PEAK);
        for actual in render_window(&mut hdr, &Scene::default(), background)?.0 {
            assert_close(actual, expected, &format!("{background:?}"));
        }
    }
    Ok(())
}

#[test]
fn see_through_windows_keep_their_alpha() -> Result<()> {
    let background = WindowBackgroundAppearance::Transparent;
    let scene = scene_of([
        (area(0.0, 0.0, 40.0, 40.0), rgba(0x141518cc).into()),
        (area(20.0, 20.0, 40.0, 40.0), white(0.08)),
    ]);
    let capture = |mut renderer: D3D11HeadlessRenderer| {
        renderer.renderer().try_resize(TARGET)?;
        renderer
            .renderer()
            .render(&scene, clear_color(background))?;
        renderer.renderer().read_render_target(background)
    };
    let hdr = capture(hdr_renderer()?)?;
    let sdr = capture(D3D11HeadlessRenderer::new()?)?;
    for (actual, expected) in hdr.as_bytes().iter().zip(sdr.as_bytes()) {
        assert!(actual.abs_diff(*expected) <= 1, "{actual} {expected}");
    }
    assert_eq!(hdr.pixels()[63 * SIDE + 1], [0; 4]);
    Ok(())
}

#[test]
fn the_ui_layer_comes_back_after_a_trim_a_resize_and_a_device_loss() -> Result<()> {
    let mut hdr = hdr_renderer()?;
    let mut sdr = D3D11HeadlessRenderer::new()?;
    let scene = scene_of([
        (area(0.0, 0.0, 64.0, 64.0), base()),
        (area(8.0, 8.0, 32.0, 32.0), white(0.08)),
    ]);
    let expected = render(&mut sdr, &scene)?;
    let check = |hdr: &mut D3D11HeadlessRenderer| {
        assert_ui_matches_sdr(&render(hdr, &scene)?, &expected, WHITE_SCALE, |_, _| true);
        anyhow::Ok(())
    };
    check(&mut hdr)?;

    hdr.renderer().trim_gpu_memory();
    assert!(!hdr.renderer().has_ui_layer(), "trimming kept the UI layer");
    check(&mut hdr)?;

    for (width, height) in [(17, 90), (128, 16)] {
        let size = Size::new(DevicePixels(width), DevicePixels(height));
        let actual = hdr.render_scene_to_image(&scene, size)?;
        let expected = sdr.render_scene_to_image(&scene, size)?;
        assert_eq!(actual.as_bytes(), expected.as_bytes(), "{width}x{height}");
    }
    check(&mut hdr)?;

    let devices = crate::directx_devices::DirectXDevices::new()?;
    hdr.renderer().handle_device_lost(&devices)?;
    check(&mut hdr)
}

#[test]
fn sdr_has_no_ui_layer() -> Result<()> {
    let mut sdr = D3D11HeadlessRenderer::new()?;
    render(&mut sdr, &scene_of([(area(0.0, 0.0, 64.0, 64.0), base())]))?;
    assert!(!sdr.renderer().has_ui_layer());
    Ok(())
}

#[test]
fn ui_between_two_surfaces_keeps_its_place() -> Result<()> {
    let mut hdr = hdr_renderer()?;
    let lower = Peak::new(&mut hdr, PEAK)?;
    let upper = Peak::new(&mut hdr, OTHER_PEAK)?;
    let quad = |bounds, color| solid_quad(bounds, rgb(color).into());
    let mut scene = Scene::default();
    scene.insert_primitive(solid_quad(area(0.0, 0.0, 64.0, 64.0), base()));
    scene.insert_primitive(lower.at(area(4.0, 4.0, 40.0, 40.0)));
    scene.insert_primitive(quad(area(16.0, 8.0, 20.0, 20.0), 0xff0000));
    // Round enough for the corners to show what's beneath.
    scene.insert_primitive(PaintSurface {
        corner_radii: Corners::all(ScaledPixels(12.0)),
        ..upper.at(area(24.0, 16.0, 32.0, 32.0))
    });
    scene.insert_primitive(quad(area(30.0, 24.0, 8.0, 20.0), 0x0000ff));
    scene.finish();
    let surface_batches = scene
        .batches()
        .filter(|batch| matches!(batch, PrimitiveBatch::Surfaces(_)));
    assert_eq!(surface_batches.count(), 2);

    let image = render(&mut hdr, &scene)?;
    let red = [WHITE_SCALE, 0.0, 0.0, 1.0];
    let blue = [0.0, 0.0, WHITE_SCALE, 1.0];
    for (x, y, expected, what) in [
        (60, 60, base_in_hdr(), "the window"),
        (6, 6, PEAK, "the lower surface"),
        (18, 10, red, "the UI between them"),
        (24, 16, red, "the UI under the upper surface's corner"),
        (55, 47, base_in_hdr(), "the window under its other corner"),
        (28, 26, OTHER_PEAK, "the upper surface over the UI"),
        (48, 30, OTHER_PEAK, "the upper surface"),
        (34, 26, blue, "the UI on top"),
    ] {
        assert_close(pixel(&image, x, y), expected, what);
    }
    Ok(())
}
