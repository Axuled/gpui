//! How a render target stores its colors: 8-bit sRGB, or 16-bit linear scRGB for HDR.

use anyhow::{Context, Result, ensure};
use gpui::{WindowBackgroundAppearance, WindowColorMode};
use windows::Win32::Graphics::Dxgi::{
    Common::{
        DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
    },
    DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT, IDXGISwapChain1, IDXGISwapChain3,
};
use windows::core::Interface;

pub(crate) fn render_target_format(mode: WindowColorMode) -> DXGI_FORMAT {
    match mode {
        WindowColorMode::Sdr => DXGI_FORMAT_B8G8R8A8_UNORM,
        WindowColorMode::HdrScRgb => DXGI_FORMAT_R16G16B16A16_FLOAT,
    }
}

/// Creates a swap chain in the `requested` mode, or an SDR one if that can't be presented.
/// Returns the mode it ended up in.
///
/// `before_retry` runs once the rejected swap chain was released, since a window can only have
/// one at a time.
pub(crate) fn create_swap_chain_with_fallback(
    requested: WindowColorMode,
    create: impl Fn(DXGI_FORMAT) -> Result<IDXGISwapChain1>,
    before_retry: impl FnOnce(),
) -> Result<(IDXGISwapChain1, WindowColorMode)> {
    if requested == WindowColorMode::HdrScRgb {
        let hdr = create(render_target_format(requested)).and_then(|swap_chain| {
            set_scrgb_color_space(&swap_chain)?;
            Ok(swap_chain)
        });
        match hdr {
            Ok(swap_chain) => return Ok((swap_chain, requested)),
            Err(error) => {
                log::warn!("HDR isn't available, presenting the window in SDR: {error:#}")
            }
        }
        before_retry();
    }
    let mode = WindowColorMode::Sdr;
    Ok((create(render_target_format(mode))?, mode))
}

fn set_scrgb_color_space(swap_chain: &IDXGISwapChain1) -> Result<()> {
    let color_space = DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709;
    let swap_chain: IDXGISwapChain3 = swap_chain
        .cast()
        .context("scRGB swap chains need Windows 10")?;
    // SAFETY: the swap chain is alive, and neither call has other requirements.
    unsafe {
        let support = swap_chain.CheckColorSpaceSupport(color_space)?;
        ensure!(
            support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 != 0,
            "the swap chain can't present linear scRGB"
        );
        swap_chain.SetColorSpace1(color_space)?;
    }
    Ok(())
}

/// The color a window's frame starts from before the scene is drawn.
pub(crate) fn clear_color(
    background_appearance: WindowBackgroundAppearance,
    is_hdr: bool,
    sdr_white_scale: f32,
) -> [f32; 4] {
    match background_appearance {
        WindowBackgroundAppearance::Opaque => {
            let white = if is_hdr { sdr_white_scale } else { 1.0 };
            [white, white, white, 1.0]
        }
        _ => [0.0; 4],
    }
}

/// Converts pixels of an scRGB render target to 8-bit sRGB in BGRA order, the way they'd look on
/// an SDR display: SDR white becomes 255 and anything brighter is clipped. Alpha stays
/// premultiplied.
#[cfg(any(test, feature = "headless-renderer"))]
pub(crate) fn scrgb_to_bgra8(pixels: &[u8], sdr_white_scale: f32) -> Vec<u8> {
    scrgb_pixels(pixels)
        .flat_map(|[red, green, blue, alpha]| {
            let encode = |linear: f32| {
                if alpha <= 0.0 {
                    return 0;
                }
                let encoded = linear_to_srgb((linear / alpha / sdr_white_scale).clamp(0.0, 1.0));
                unorm8(encoded * alpha)
            };
            [encode(blue), encode(green), encode(red), unorm8(alpha)]
        })
        .collect()
}

/// Reads tightly packed `R16G16B16A16_FLOAT` pixels.
#[cfg(any(test, feature = "headless-renderer"))]
pub(crate) fn scrgb_pixels(pixels: &[u8]) -> impl Iterator<Item = [f32; 4]> + '_ {
    pixels.chunks_exact(8).map(|pixel| {
        std::array::from_fn(|channel| {
            half_to_f32(u16::from_le_bytes([
                pixel[channel * 2],
                pixel[channel * 2 + 1],
            ]))
        })
    })
}

#[cfg(any(test, feature = "headless-renderer"))]
fn unorm8(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// The IEC 61966-2-1 transfer function.
#[cfg(any(test, feature = "headless-renderer"))]
fn linear_to_srgb(linear: f32) -> f32 {
    if linear <= 0.0031308 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

/// Converts an IEEE 754 half to a single, which can represent every half exactly.
#[cfg(any(test, feature = "headless-renderer"))]
fn half_to_f32(half: u16) -> f32 {
    let sign = if half & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((half >> 10) & 0x1f);
    let mantissa = f32::from(half & 0x3ff);
    match exponent {
        0 => sign * mantissa * 2f32.powi(-24),
        31 if mantissa == 0.0 => sign * f32::INFINITY,
        31 => f32::NAN,
        _ => sign * (1024.0 + mantissa) * 2f32.powi(exponent - 25),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[test]
    fn halves_convert_exactly() {
        for (half, expected) in [
            (0x0000, 0.0),
            (0x3c00, 1.0),
            (0xc000, -2.0),
            (0x3555, 0.333_251_95),
            (0x4500, 5.0),
            (0x7bff, 65504.0),
            (0x0001, 5.960_464_5e-8),
            (0x7c00, f32::INFINITY),
        ] {
            assert_eq!(half_to_f32(half), expected, "{half:#06x}");
        }
        assert!(half_to_f32(0x7e00).is_nan());
    }

    #[test]
    fn hdr_captures_show_sdr_white_as_white() {
        let pixel = |channels: [u16; 4]| channels.map(u16::to_le_bytes).concat();
        // 2.5 is SDR white at 200 nits, and 5.0 is brighter than it.
        let (two_and_a_half, five, half, one) = (0x4100, 0x4500, 0x3800, 0x3c00);
        assert_eq!(
            scrgb_to_bgra8(&pixel([five, two_and_a_half, 0, one]), 2.5),
            [0, 255, 255, 255]
        );
        // Straight 0.5 linear is 188 in sRGB, which is then multiplied by its alpha again.
        assert_eq!(
            scrgb_to_bgra8(&pixel([0x3400, 0, 0, half]), 1.0),
            [0, 0, 94, 128]
        );
        assert_eq!(scrgb_to_bgra8(&pixel([0; 4]), 1.0), [0; 4]);
    }

    #[test]
    fn opaque_windows_clear_to_the_ui_white() {
        let opaque = WindowBackgroundAppearance::Opaque;
        assert_eq!(clear_color(opaque, false, 2.5), [1.0; 4]);
        assert_eq!(clear_color(opaque, true, 2.5), [2.5, 2.5, 2.5, 1.0]);
        for see_through in [
            WindowBackgroundAppearance::Transparent,
            WindowBackgroundAppearance::Blurred,
        ] {
            assert_eq!(clear_color(see_through, true, 2.5), [0.0; 4]);
        }
    }

    #[test]
    fn rejected_hdr_falls_back_to_an_sdr_format() {
        let formats = RefCell::new(Vec::new());
        let retried = Cell::new(false);
        let result = create_swap_chain_with_fallback(
            WindowColorMode::HdrScRgb,
            |format| {
                formats.borrow_mut().push(format);
                anyhow::bail!("rejected")
            },
            || retried.set(true),
        );
        assert!(result.is_err(), "SDR errors must still be reported");
        assert!(retried.get());
        assert_eq!(
            *formats.borrow(),
            [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM]
        );
    }

    #[test]
    fn sdr_windows_never_try_hdr() {
        let formats = RefCell::new(Vec::new());
        let result = create_swap_chain_with_fallback(
            WindowColorMode::Sdr,
            |format| {
                formats.borrow_mut().push(format);
                anyhow::bail!("rejected")
            },
            || panic!("nothing to retry"),
        );
        assert!(result.is_err());
        assert_eq!(*formats.borrow(), [DXGI_FORMAT_B8G8R8A8_UNORM]);
    }
}
