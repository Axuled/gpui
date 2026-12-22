//! Blends the UI of HDR frames in 8-bit sRGB, like SDR frames do, before it joins the linear frame.
//!
//! Blending in linear light would wash out translucent colors and change the weight of text. So the
//! UI is drawn into a layer of its own, which is converted and added to the frame last. Surfaces
//! skip the layer to keep their HDR peaks: right before one is drawn, the UI beneath it moves from
//! the layer into the frame. The UI everywhere else stays in the layer, and later UI still blends
//! with it in sRGB.

use anyhow::{Context as _, Result};
use gpui::WindowColorMode;
use windows::Win32::Graphics::{
    Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT, D3D11_VIEWPORT, ID3D11BlendState, ID3D11Device, ID3D11DeviceContext,
        ID3D11PixelShader, ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11VertexShader,
    },
    Dxgi::Common::DXGI_SAMPLE_DESC,
};

use crate::directx_renderer::{
    create_fragment_shader, create_opaque_blend_state, create_premultiplied_blend_state,
    create_vertex_shader,
    shader_resources::{ShaderModule, ShaderStage, shader_bytes},
};
use crate::hdr::render_target_format;

/// A texture as big as the frame, holding UI with premultiplied alpha.
pub(crate) struct HdrUiLayer {
    render_target_view: ID3D11RenderTargetView,
    shader_resource_view: ID3D11ShaderResourceView,
}

impl HdrUiLayer {
    /// Returns `None` in SDR, where the UI is drawn straight into the frame.
    pub(crate) fn for_mode(
        color_mode: WindowColorMode,
        device: &ID3D11Device,
        width: u32,
        height: u32,
    ) -> Result<Option<Self>> {
        match color_mode {
            WindowColorMode::Sdr => Ok(None),
            WindowColorMode::HdrScRgb => Self::new(device, width, height)
                .context("creating the UI layer of HDR frames")
                .map(Some),
        }
    }

    fn new(device: &ID3D11Device, width: u32, height: u32) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            // UI only looks the same in both modes if it's blended in the same format.
            Format: render_target_format(WindowColorMode::Sdr),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        let mut render_target_view = None;
        let mut shader_resource_view = None;
        // SAFETY: the description is valid, the views match its bind flags, and every output slot
        // is writable.
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture.context("Direct3D returned no texture")?;
            device.CreateRenderTargetView(&texture, None, Some(&mut render_target_view))?;
            device.CreateShaderResourceView(&texture, None, Some(&mut shader_resource_view))?;
        }
        Ok(Self {
            render_target_view: render_target_view.context("Direct3D returned no target view")?,
            shader_resource_view: shader_resource_view
                .context("Direct3D returned no texture view")?,
        })
    }

    pub(crate) fn render_target_view(&self) -> &ID3D11RenderTargetView {
        &self.render_target_view
    }
}

/// How the UI layer joins the frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CompositeMode {
    /// Replaces what the frame held, which may be undefined.
    Replace,
    /// Goes over what the frame already shows.
    Over,
}

/// The passes that move UI from an [`HdrUiLayer`] into the frame.
///
/// They run without a depth buffer, so the depth state doesn't matter, and read the global shader
/// parameters that are bound for the whole frame.
pub(crate) struct HdrUiPipeline {
    composite: FullscreenShaders,
    erase: FullscreenShaders,
    replace_blend_state: ID3D11BlendState,
    over_blend_state: ID3D11BlendState,
}

impl HdrUiPipeline {
    /// Returns `None` in SDR, which has no UI layer.
    pub(crate) fn for_mode(
        color_mode: WindowColorMode,
        device: &ID3D11Device,
    ) -> Result<Option<Self>> {
        match color_mode {
            WindowColorMode::Sdr => Ok(None),
            WindowColorMode::HdrScRgb => Ok(Some(Self {
                composite: FullscreenShaders::new(device, ShaderModule::UiComposite)?,
                erase: FullscreenShaders::new(device, ShaderModule::UiErase)?,
                replace_blend_state: create_opaque_blend_state(device)?,
                over_blend_state: create_premultiplied_blend_state(device)?,
            })),
        }
    }

    /// Converts an area of the layer to linear scRGB and draws it into `frame`.
    ///
    /// Leaves `frame` bound without a depth buffer, and the viewport set to `area`.
    pub(crate) fn composite(
        &self,
        context: &ID3D11DeviceContext,
        layer: &HdrUiLayer,
        frame: &ID3D11RenderTargetView,
        area: &D3D11_VIEWPORT,
        mode: CompositeMode,
    ) {
        let blend_state = match mode {
            CompositeMode::Replace => &self.replace_blend_state,
            CompositeMode::Over => &self.over_blend_state,
        };
        // SAFETY: everything bound here belongs to the context's device.
        unsafe {
            // The layer has to stop being the render target before it can be read, and stop being
            // readable before it can be the render target again.
            context.OMSetRenderTargets(Some(&[Some(frame.clone())]), None);
            context.PSSetShaderResources(0, Some(&[Some(layer.shader_resource_view.clone())]));
            self.composite.draw(context, area, blend_state);
            context.PSSetShaderResources(0, Some(&[None]));
        }
    }

    /// Makes an area of the layer fully transparent.
    ///
    /// Leaves the layer bound without a depth buffer, and the viewport set to `area`.
    pub(crate) fn erase(
        &self,
        context: &ID3D11DeviceContext,
        layer: &HdrUiLayer,
        area: &D3D11_VIEWPORT,
    ) {
        // SAFETY: everything bound here belongs to the context's device.
        unsafe {
            context.OMSetRenderTargets(Some(&[Some(layer.render_target_view.clone())]), None);
            self.erase.draw(context, area, &self.replace_blend_state);
        }
    }
}

/// Shaders that draw one triangle over the whole viewport.
struct FullscreenShaders {
    vertex: ID3D11VertexShader,
    fragment: ID3D11PixelShader,
}

impl FullscreenShaders {
    fn new(device: &ID3D11Device, module: ShaderModule) -> Result<Self> {
        Ok(Self {
            vertex: create_vertex_shader(device, shader_bytes(module, ShaderStage::Vertex)?)?,
            fragment: create_fragment_shader(device, shader_bytes(module, ShaderStage::Fragment)?)?,
        })
    }

    /// # Safety
    ///
    /// The shaders, `blend_state` and everything bound to `context` must belong to its device.
    unsafe fn draw(
        &self,
        context: &ID3D11DeviceContext,
        area: &D3D11_VIEWPORT,
        blend_state: &ID3D11BlendState,
    ) {
        // SAFETY: the caller guarantees that all of these belong to the same device.
        unsafe {
            context.RSSetViewports(Some(std::slice::from_ref(area)));
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex, None);
            context.PSSetShader(&self.fragment, None);
            context.OMSetBlendState(blend_state, None, u32::MAX);
            context.Draw(3, 0);
        }
    }
}

#[cfg(test)]
mod tests;
