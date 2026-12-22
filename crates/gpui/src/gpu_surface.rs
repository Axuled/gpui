//! Types for HDR windows and for textures that another GPU API shares with a window.
//!
//! Nothing here depends on an operating system: native handles are plain integers,
//! and only the platform's renderer gives them meaning.

use anyhow::{Result, ensure};

/// How a window stores and presents its colors.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum WindowColorMode {
    /// 8 bits per channel, sRGB encoded.
    #[default]
    Sdr,
    /// 16-bit floating point linear scRGB, where `1.0` is 80 nits on an HDR display and
    /// brighter colors are above `1.0`.
    ///
    /// Platforms and GPUs that can't present it open the window as [`Self::Sdr`].
    HdrScRgb,
}

/// What the display a window is on can show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrDisplayInfo {
    /// Whether the display is currently in HDR mode.
    pub is_hdr: bool,
    /// The luminance the system shows SDR white at.
    pub sdr_white_nits: f32,
    /// The display's peak luminance.
    pub max_luminance_nits: f32,
}

impl HdrDisplayInfo {
    /// The luminance of `1.0` in scRGB, and of SDR white unless the user raised it.
    pub const REFERENCE_WHITE_NITS: f32 = 80.0;

    /// Linear scRGB scale factor for SDR UI content (`1.0` = 80 nits on HDR displays; `1.0` on
    /// SDR displays).
    pub fn sdr_white_scale(&self) -> f32 {
        if self.is_hdr && self.sdr_white_nits.is_finite() {
            // 40 to 1000 nits, beyond the 80 to 480 nits Windows offers.
            (self.sdr_white_nits / Self::REFERENCE_WHITE_NITS).clamp(0.5, 12.5)
        } else {
            1.0
        }
    }
}

impl Default for HdrDisplayInfo {
    fn default() -> Self {
        Self {
            is_hdr: false,
            sdr_white_nits: Self::REFERENCE_WHITE_NITS,
            max_luminance_nits: Self::REFERENCE_WHITE_NITS,
        }
    }
}

/// How a shared texture's color values are encoded.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum SurfaceColorSpace {
    /// sRGB encoded with Rec. 709 primaries, shown at the same brightness as the UI.
    #[default]
    Srgb,
    /// Linear light with Rec. 709 primaries, where `1.0` is 80 nits.
    LinearScRgb,
    /// SMPTE ST 2084 (PQ) encoded with Rec. 2020 primaries, as in HDR10.
    PqRec2020,
}

/// How a shared texture's alpha channel is used.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum SurfaceAlphaMode {
    /// The alpha channel is ignored.
    #[default]
    Opaque,
    /// Colors are already multiplied by alpha, in the texture's own encoding.
    Premultiplied,
}

/// The pixel format of a shared texture.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[expect(missing_docs)]
pub enum GpuSurfaceFormat {
    B8G8R8A8Unorm,
    R8G8B8A8Unorm,
    R16G16B16A16Float,
}

/// One texture in a shared surface's ring.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GpuSurfaceSlotDesc {
    /// Windows NT handle (`HANDLE` as `isize`) from `IDXGIResource1::CreateSharedHandle`
    /// or `vkGetMemoryWin32HandleKHR` (`VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT`).
    /// GPUI opens its own reference via `ID3D11Device1::OpenSharedResource1` and does NOT close
    /// the caller's handle.
    pub shared_nt_handle: isize,
}

/// Describes the shared textures behind a surface, for [`crate::Window::register_gpu_surface`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GpuSurfaceDesc {
    /// The width of every slot's texture.
    pub width: u32,
    /// The height of every slot's texture.
    pub height: u32,
    /// The pixel format of every slot's texture.
    pub format: GpuSurfaceFormat,
    /// How the textures' colors are encoded.
    pub color_space: SurfaceColorSpace,
    /// How the textures' alpha channel is used.
    pub alpha_mode: SurfaceAlphaMode,
    /// 1..=4 shared texture slots (typically 2 or 3 for lock-free 165 Hz pipelining).
    pub slots: Vec<GpuSurfaceSlotDesc>,
    /// Optional shared NT handle for an `ID3D11Fence` / Vulkan `D3D12_FENCE_BIT` timeline semaphore
    /// that GPUI waits on before sampling (`ID3D11DeviceContext4::Wait`).
    pub producer_fence_nt_handle: Option<isize>,
    /// Optional shared NT handle for an `ID3D11Fence` / Vulkan `D3D12_FENCE_BIT` timeline semaphore
    /// that GPUI signals after sampling (`ID3D11DeviceContext4::Signal`).
    pub consumer_fence_nt_handle: Option<isize>,
}

impl GpuSurfaceDesc {
    /// The most texture slots one surface can have.
    pub const MAX_SLOTS: usize = 4;

    /// Checks everything that can be checked without a GPU. Backends call this before they
    /// open any handle.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.width > 0 && self.height > 0,
            "GPU surface size must not be zero, got {}x{}",
            self.width,
            self.height
        );
        ensure!(
            !self.slots.is_empty(),
            "GPU surface needs at least one texture slot"
        );
        ensure!(
            self.slots.len() <= Self::MAX_SLOTS,
            "GPU surface has {} texture slots, more than the maximum of {}",
            self.slots.len(),
            Self::MAX_SLOTS
        );
        for (index, slot) in self.slots.iter().enumerate() {
            ensure!(
                is_valid_nt_handle(slot.shared_nt_handle),
                "GPU surface slot {index} has an invalid shared handle ({})",
                slot.shared_nt_handle
            );
        }
        let fences = [
            ("producer", self.producer_fence_nt_handle),
            ("consumer", self.consumer_fence_nt_handle),
        ];
        for (role, handle) in fences {
            ensure!(
                handle.is_none_or(is_valid_nt_handle),
                "GPU surface has an invalid {role} fence handle"
            );
        }
        Ok(())
    }
}

/// Rejects null and `INVALID_HANDLE_VALUE`.
fn is_valid_nt_handle(handle: isize) -> bool {
    handle != 0 && handle != -1
}

/// A finished frame in one of a surface's slots, for [`crate::Window::present_gpu_surface`].
///
/// GPUI keeps sampling the newest frame's slot whenever the window redraws. So the producer may
/// write to a slot again once the consumer fence reaches the `signal_fence_value` of the frame
/// presented *after* the one in that slot. GPUI signals every presented frame's value, including
/// frames that were replaced before the window could draw them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GpuSurfaceFrame {
    /// The index in [`GpuSurfaceDesc::slots`] of the texture holding this frame.
    pub slot_index: usize,
    /// Value on `producer_fence_nt_handle` to wait for before sampling (`0` skips wait).
    ///
    /// The window's GPU work stalls until the fence reaches it, so submit the work that signals
    /// it before presenting the frame.
    pub wait_fence_value: u64,
    /// Value on `consumer_fence_nt_handle` to signal after sampling (`0` skips signal).
    pub signal_fence_value: u64,
}

/// Identifies a shared surface registered with a window.
///
/// A handle stops drawing anything once its surface is updated or unregistered, or the GPU device
/// is lost.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct GpuSurfaceHandle {
    /// Stays the same when the surface is updated.
    pub id: u64,
    /// The width of the surface's textures.
    pub width: u32,
    /// The height of the surface's textures.
    pub height: u32,
    /// Changes when the surface is updated.
    pub generation: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdr(sdr_white_nits: f32) -> HdrDisplayInfo {
        HdrDisplayInfo {
            is_hdr: true,
            sdr_white_nits,
            max_luminance_nits: 1000.0,
        }
    }

    fn desc() -> GpuSurfaceDesc {
        GpuSurfaceDesc {
            width: 64,
            height: 32,
            format: GpuSurfaceFormat::B8G8R8A8Unorm,
            color_space: SurfaceColorSpace::default(),
            alpha_mode: SurfaceAlphaMode::default(),
            slots: vec![
                GpuSurfaceSlotDesc {
                    shared_nt_handle: 0x40
                };
                2
            ],
            producer_fence_nt_handle: None,
            consumer_fence_nt_handle: None,
        }
    }

    #[track_caller]
    fn assert_rejected(desc: GpuSurfaceDesc, reason: &str) {
        let error = desc.validate().unwrap_err().to_string();
        assert!(error.contains(reason), "unexpected error: {error}");
    }

    #[test]
    fn windows_are_sdr_unless_asked() {
        assert_eq!(WindowColorMode::default(), WindowColorMode::Sdr);
        assert_eq!(
            crate::WindowOptions::default().color_mode,
            WindowColorMode::Sdr
        );
    }

    #[test]
    fn sdr_white_scale_follows_the_hdr_white_level() {
        assert_eq!(HdrDisplayInfo::default().sdr_white_scale(), 1.0);
        assert_eq!(hdr(80.0).sdr_white_scale(), 1.0);
        assert_eq!(hdr(200.0).sdr_white_scale(), 2.5);
        assert_eq!(hdr(400.0).sdr_white_scale(), 5.0);
        // An SDR display has no scRGB headroom, whatever level is reported.
        let sdr = HdrDisplayInfo {
            is_hdr: false,
            ..hdr(400.0)
        };
        assert_eq!(sdr.sdr_white_scale(), 1.0);
    }

    #[test]
    fn sdr_white_scale_survives_nonsense_levels() {
        assert_eq!(hdr(f32::NAN).sdr_white_scale(), 1.0);
        assert_eq!(hdr(f32::INFINITY).sdr_white_scale(), 1.0);
        assert_eq!(hdr(-200.0).sdr_white_scale(), 0.5);
        assert_eq!(hdr(0.0).sdr_white_scale(), 0.5);
        assert_eq!(hdr(1.0e9).sdr_white_scale(), 12.5);
    }

    #[test]
    fn valid_descriptions_are_accepted() {
        desc().validate().unwrap();
        let mut full = desc();
        full.slots = vec![full.slots[0]; GpuSurfaceDesc::MAX_SLOTS];
        full.producer_fence_nt_handle = Some(0x44);
        full.consumer_fence_nt_handle = Some(0x48);
        full.validate().unwrap();
    }

    #[test]
    fn empty_sizes_are_rejected() {
        assert_rejected(GpuSurfaceDesc { width: 0, ..desc() }, "size");
        assert_rejected(
            GpuSurfaceDesc {
                height: 0,
                ..desc()
            },
            "size",
        );
    }

    #[test]
    fn slot_counts_outside_the_ring_are_rejected() {
        let slot = desc().slots[0];
        assert_rejected(
            GpuSurfaceDesc {
                slots: Vec::new(),
                ..desc()
            },
            "at least one",
        );
        assert_rejected(
            GpuSurfaceDesc {
                slots: vec![slot; GpuSurfaceDesc::MAX_SLOTS + 1],
                ..desc()
            },
            "more than the maximum",
        );
    }

    #[test]
    fn null_and_invalid_handles_are_rejected() {
        for handle in [0, -1] {
            let mut bad_slot = desc();
            bad_slot.slots[1].shared_nt_handle = handle;
            assert_rejected(bad_slot, "slot 1");
            assert_rejected(
                GpuSurfaceDesc {
                    producer_fence_nt_handle: Some(handle),
                    ..desc()
                },
                "producer fence",
            );
            assert_rejected(
                GpuSurfaceDesc {
                    consumer_fence_nt_handle: Some(handle),
                    ..desc()
                },
                "consumer fence",
            );
        }
    }
}
