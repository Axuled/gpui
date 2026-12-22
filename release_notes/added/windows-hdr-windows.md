gpui_platform_windows: Windows can present in HDR. Set
`WindowOptions::color_mode` to `WindowColorMode::HdrScRgb` for a 16-bit linear
scRGB swap chain. GPUI's own colors keep looking like other apps' at the
display's SDR brightness, and text is antialiased in grayscale. Windows that
can't present HDR use SDR; `Window::color_mode` returns the mode in use.
`Window::hdr_display_info` describes the window's display, and
`observe_hdr_display_change` reports changes to it.
