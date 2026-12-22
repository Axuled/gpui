//! Textures that another device shares with a renderer, sampled without copying them.

use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, ensure};
use gpui::{
    Bounds, Corners, GpuSurfaceDesc, GpuSurfaceFormat, GpuSurfaceFrame, GpuSurfaceHandle,
    GpuSurfaceSlotDesc, PaintSurface, PaintSurfaceContent, ScaledPixels, SurfaceAlphaMode,
    SurfaceColorSpace,
};
use gpui_util::{ResultExt, collections::FxHashMap};
use windows::Win32::{
    Foundation::HANDLE,
    Graphics::{
        Direct3D11::{
            D3D11_BIND_SHADER_RESOURCE, D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX,
            D3D11_TEXTURE2D_DESC, D3D11_VIEWPORT, ID3D11Device, ID3D11Device1, ID3D11Device5,
            ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence, ID3D11ShaderResourceView,
            ID3D11Texture2D,
        },
        Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
        },
    },
};
use windows::core::Interface;

/// Bounds the video memory that leaked registrations can keep alive.
const MAX_REGISTERED_SURFACES: usize = 64;

/// IDs are unique in the process, so a handle never matches a surface of another window, or one
/// registered after a device loss.
static NEXT_SURFACE_ID: AtomicU64 = AtomicU64::new(1);

/// One surface as the shader reads it. Matches `SurfaceInstance` in `shaders.hlsl`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(crate) struct SurfaceInstance {
    bounds: Bounds<ScaledPixels>,
    content_mask: Bounds<ScaledPixels>,
    corner_radii: Corners<ScaledPixels>,
    rounded_clip: u32,
    color_space: u32,
    alpha_mode: u32,
    opacity: f32,
}

const _: () = assert!(std::mem::size_of::<SurfaceInstance>() == 64);

impl SurfaceInstance {
    /// The pixels of `frame` that drawing this surface can touch, or `None` if there are none.
    /// Rounded corners aren't cut out.
    pub(crate) fn covered_area(&self, frame: &D3D11_VIEWPORT) -> Option<D3D11_VIEWPORT> {
        let visible = self.bounds.intersect(&self.content_mask);
        let corner = visible.bottom_right();
        let left = visible.origin.x.0.floor().max(0.0);
        let top = visible.origin.y.0.floor().max(0.0);
        let right = corner.x.0.ceil().min(frame.Width);
        let bottom = corner.y.0.ceil().min(frame.Height);
        (left < right && top < bottom).then_some(D3D11_VIEWPORT {
            TopLeftX: left,
            TopLeftY: top,
            Width: right - left,
            Height: bottom - top,
            ..*frame
        })
    }
}

/// What to draw for one batch: `views[i]` is the texture of `instances[i]`.
#[derive(Default)]
pub(crate) struct SurfaceDraws {
    pub(crate) instances: Vec<SurfaceInstance>,
    pub(crate) views: Vec<Option<ID3D11ShaderResourceView>>,
}

/// The shared surfaces registered with one renderer.
#[derive(Default)]
pub(crate) struct ExternalSurfaces {
    surfaces: FxHashMap<u64, RegisteredSurface>,
    /// Bumped for every registration and update, and when the device is lost.
    generation: u64,
}

struct RegisteredSurface {
    generation: u64,
    color_space: SurfaceColorSpace,
    alpha_mode: SurfaceAlphaMode,
    /// A view of each slot's texture, which it keeps open.
    slots: Vec<Option<ID3D11ShaderResourceView>>,
    producer_fence: Option<SharedFence>,
    consumer_fence: Option<SharedFence>,
    /// The frame that draws show, until a newer one is presented.
    active_frame: Option<GpuSurfaceFrame>,
    /// Whether the active frame was drawn since the last [`ExternalSurfaces::signal_sampled`].
    sampled: bool,
}

/// A fence shared with the surface's producer, and how far this side got on it.
struct SharedFence {
    fence: ID3D11Fence,
    context: ID3D11DeviceContext4,
    last_value: u64,
}

impl ExternalSurfaces {
    pub(crate) fn register(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        desc: &GpuSurfaceDesc,
    ) -> Result<GpuSurfaceHandle> {
        ensure!(
            self.surfaces.len() < MAX_REGISTERED_SURFACES,
            "a window can have at most {MAX_REGISTERED_SURFACES} GPU surfaces; unregister unused ones"
        );
        let id = NEXT_SURFACE_ID.fetch_add(1, Ordering::Relaxed);
        self.insert(id, device, context, desc)
    }

    /// Replaces a surface's textures. The old ones stay registered if the new ones don't open.
    pub(crate) fn update(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        handle: GpuSurfaceHandle,
        desc: &GpuSurfaceDesc,
    ) -> Result<GpuSurfaceHandle> {
        self.get_mut(handle)?;
        self.insert(handle.id, device, context, desc)
    }

    /// Makes `frame` the one that later draws show.
    pub(crate) fn present(
        &mut self,
        handle: GpuSurfaceHandle,
        frame: GpuSurfaceFrame,
    ) -> Result<()> {
        let surface = self.get_mut(handle)?;
        ensure!(
            frame.slot_index < surface.slots.len(),
            "GPU surface frame uses slot {}, but the surface has {} slots",
            frame.slot_index,
            surface.slots.len()
        );
        ensure!(
            frame.wait_fence_value == 0 || surface.producer_fence.is_some(),
            "GPU surface frame waits for a fence value, but the surface has no producer fence"
        );
        ensure!(
            frame.signal_fence_value == 0 || surface.consumer_fence.is_some(),
            "GPU surface frame signals a fence value, but the surface has no consumer fence"
        );
        surface.finish_active_frame()?;
        surface.active_frame = Some(frame);
        surface.sampled = false;
        Ok(())
    }

    /// Closes a surface. Returns whether there was one to close.
    pub(crate) fn unregister(&mut self, handle: GpuSurfaceHandle) -> bool {
        if self.get_mut(handle).is_err() {
            return false;
        }
        if let Some(mut surface) = self.surfaces.remove(&handle.id) {
            surface.finish_active_frame().log_err();
        }
        true
    }

    /// Drops everything that belongs to the lost device, which makes every handle stale.
    pub(crate) fn handle_device_lost(&mut self) {
        self.surfaces.clear();
        self.generation += 1;
    }

    /// Queues the waits for the newest frames of `surfaces`, and returns what to draw for them.
    /// Skips surfaces with a stale handle or without a frame.
    pub(crate) fn prepare_draws(&mut self, surfaces: &[PaintSurface]) -> SurfaceDraws {
        let mut draws = SurfaceDraws::default();
        for painted in surfaces {
            let PaintSurfaceContent::Gpu(handle) = &painted.content;
            let Ok(surface) = self.get_mut(*handle) else {
                continue;
            };
            if let Some(view) = surface.begin_sampling().log_err().flatten() {
                draws.instances.push(surface.instance(painted));
                draws.views.push(Some(view));
            }
        }
        draws
    }

    /// Tells producers that this frame's draws of their surfaces are queued. Called once per
    /// window frame, since a scene can draw a surface more than once.
    pub(crate) fn signal_sampled(&mut self) {
        for surface in self.surfaces.values_mut() {
            if std::mem::take(&mut surface.sampled) {
                surface.signal_active_frame().log_err();
            }
        }
    }

    fn get_mut(&mut self, handle: GpuSurfaceHandle) -> Result<&mut RegisteredSurface> {
        self.surfaces
            .get_mut(&handle.id)
            .filter(|surface| surface.generation == handle.generation)
            .with_context(|| format!("GPU surface {} is stale or unregistered", handle.id))
    }

    fn insert(
        &mut self,
        id: u64,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        desc: &GpuSurfaceDesc,
    ) -> Result<GpuSurfaceHandle> {
        desc.validate()?;
        let generation = self.generation + 1;
        let surface = RegisteredSurface::open(device, context, desc, generation)?;
        self.generation = generation;
        if let Some(mut replaced) = self.surfaces.insert(id, surface) {
            replaced.finish_active_frame().log_err();
        }
        Ok(GpuSurfaceHandle {
            id,
            width: desc.width,
            height: desc.height,
            generation,
        })
    }
}

impl RegisteredSurface {
    fn open(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        desc: &GpuSurfaceDesc,
        generation: u64,
    ) -> Result<Self> {
        let device1: ID3D11Device1 = device
            .cast()
            .context("shared GPU surfaces need Direct3D 11.1")?;
        let slots = desc
            .slots
            .iter()
            .enumerate()
            .map(|(index, slot)| {
                open_slot(device, &device1, desc, slot)
                    .with_context(|| format!("opening GPU surface slot {index}"))
            })
            .collect::<Result<_>>()?;
        let open_fence = |handle: Option<isize>, role| {
            handle
                .map(|handle| SharedFence::open(device, context, handle))
                .transpose()
                .with_context(|| format!("opening the GPU surface's {role} fence"))
        };
        Ok(Self {
            generation,
            color_space: desc.color_space,
            alpha_mode: desc.alpha_mode,
            slots,
            producer_fence: open_fence(desc.producer_fence_nt_handle, "producer")?,
            consumer_fence: open_fence(desc.consumer_fence_nt_handle, "consumer")?,
            active_frame: None,
            sampled: false,
        })
    }

    /// Queues a GPU wait for the active frame, once, and returns its texture.
    fn begin_sampling(&mut self) -> Result<Option<ID3D11ShaderResourceView>> {
        let Some(frame) = self.active_frame else {
            return Ok(None);
        };
        if let Some(fence) = &mut self.producer_fence {
            fence
                .wait(frame.wait_fence_value)
                .context("waiting for a GPU surface's producer")?;
        }
        self.sampled = true;
        Ok(self.slots.get(frame.slot_index).cloned().flatten())
    }

    /// Queues the active frame's signal unless that already happened. Returns whether it did now.
    fn signal_active_frame(&mut self) -> Result<bool> {
        let (Some(frame), Some(fence)) = (self.active_frame, &mut self.consumer_fence) else {
            return Ok(false);
        };
        fence
            .signal(frame.signal_fence_value)
            .context("signaling a GPU surface's producer")
    }

    /// Signals a frame that won't be drawn again, in case it never was. A producer waiting for it
    /// would otherwise hang while the window is minimized or doesn't show the surface.
    fn finish_active_frame(&mut self) -> Result<()> {
        if self.signal_active_frame()?
            && let Some(fence) = &self.consumer_fence
        {
            // No present may follow to submit the signal.
            // SAFETY: the context is alive, and flushing it has no other requirements.
            unsafe { fence.context.Flush() };
        }
        Ok(())
    }

    fn instance(&self, painted: &PaintSurface) -> SurfaceInstance {
        SurfaceInstance {
            bounds: painted.bounds,
            content_mask: painted.content_mask.bounds,
            corner_radii: painted.corner_radii,
            rounded_clip: painted.rounded_clip,
            color_space: match self.color_space {
                SurfaceColorSpace::Srgb => 0,
                SurfaceColorSpace::LinearScRgb => 1,
                SurfaceColorSpace::PqRec2020 => 2,
            },
            alpha_mode: match self.alpha_mode {
                SurfaceAlphaMode::Opaque => 0,
                SurfaceAlphaMode::Premultiplied => 1,
            },
            opacity: painted.opacity,
        }
    }
}

impl SharedFence {
    fn open(device: &ID3D11Device, context: &ID3D11DeviceContext, handle: isize) -> Result<Self> {
        let device5: ID3D11Device5 = device
            .cast()
            .context("shared fences need Windows 10 version 1703")?;
        let mut fence = None;
        // SAFETY: Direct3D checks that the handle refers to a shared fence and takes its own
        // reference, and `fence` is a writable output slot.
        unsafe { device5.OpenSharedFence(nt_handle(handle), &mut fence) }?;
        Ok(Self {
            fence: fence.context("Direct3D returned no fence")?,
            context: context
                .cast()
                .context("shared fences need Windows 10 version 1703")?,
            last_value: 0,
        })
    }

    /// Makes later GPU work wait until the fence reaches `value`.
    fn wait(&mut self, value: u64) -> Result<()> {
        if value > self.last_value {
            // SAFETY: the fence was opened on this context's device.
            unsafe { self.context.Wait(&self.fence, value) }?;
            self.last_value = value;
        }
        Ok(())
    }

    /// Sets the fence to `value` after earlier GPU work, unless it's already there.
    fn signal(&mut self, value: u64) -> Result<bool> {
        if value <= self.last_value {
            return Ok(false);
        }
        // SAFETY: the fence was opened on this context's device.
        unsafe { self.context.Signal(&self.fence, value) }?;
        self.last_value = value;
        Ok(true)
    }
}

fn open_slot(
    device: &ID3D11Device,
    device1: &ID3D11Device1,
    desc: &GpuSurfaceDesc,
    slot: &GpuSurfaceSlotDesc,
) -> Result<Option<ID3D11ShaderResourceView>> {
    // SAFETY: Direct3D checks that the handle refers to a shared resource and takes its own
    // reference to it.
    let texture: ID3D11Texture2D =
        unsafe { device1.OpenSharedResource1(nt_handle(slot.shared_nt_handle)) }.context(
            "the handle isn't a shared 2D texture, or its adapter isn't the one drawing the window",
        )?;
    let mut actual = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `actual` is a writable description.
    unsafe { texture.GetDesc(&mut actual) };
    check_texture(desc, &actual)?;

    let mut view = None;
    // SAFETY: the texture belongs to this device and `view` is a writable output slot.
    unsafe { device.CreateShaderResourceView(&texture, None, Some(&mut view)) }?;
    ensure!(view.is_some(), "Direct3D returned no texture view");
    Ok(view)
}

fn check_texture(desc: &GpuSurfaceDesc, actual: &D3D11_TEXTURE2D_DESC) -> Result<()> {
    ensure!(
        (actual.Width, actual.Height) == (desc.width, desc.height),
        "the texture is {}x{}, not {}x{}",
        actual.Width,
        actual.Height,
        desc.width,
        desc.height
    );
    let format = dxgi_format(desc.format);
    ensure!(
        actual.Format == format,
        "the texture's DXGI format is {}, not {} ({:?})",
        actual.Format.0,
        format.0,
        desc.format
    );
    ensure!(
        actual.ArraySize == 1 && actual.SampleDesc.Count == 1,
        "the texture must not be an array or multisampled"
    );
    ensure!(
        actual.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0,
        "the texture can't be sampled; create it as a shader resource"
    );
    // Reads without acquiring the mutex are undefined, and this API synchronizes with fences.
    ensure!(
        actual.MiscFlags & D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0 as u32 == 0,
        "the texture uses a keyed mutex; share it without one and use fences"
    );
    Ok(())
}

fn dxgi_format(format: GpuSurfaceFormat) -> DXGI_FORMAT {
    match format {
        GpuSurfaceFormat::B8G8R8A8Unorm => DXGI_FORMAT_B8G8R8A8_UNORM,
        GpuSurfaceFormat::R8G8B8A8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
        GpuSurfaceFormat::R16G16B16A16Float => DXGI_FORMAT_R16G16B16A16_FLOAT,
    }
}

fn nt_handle(handle: isize) -> HANDLE {
    HANDLE(handle as *mut std::ffi::c_void)
}

#[cfg(test)]
pub(crate) mod tests;
