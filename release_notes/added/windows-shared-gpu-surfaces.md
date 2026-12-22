gpui_platform_windows: Draw textures from another Direct3D or Vulkan device
without copying them. Create them on the adapter in `Window::gpu_adapter_luid`,
share them as NT handles, and pass those to `Window::register_gpu_surface`
along with fences that keep both devices in step. Show the returned handle
with `surface(handle)`, which now exists on every platform, and call
`Window::present_gpu_surface` for each frame. Surfaces take part in normal
layout, clipping and stacking, and can be sRGB, linear scRGB or PQ. Register
them again in `Window::observe_gpu_device_lost`. Other platforms return an
error from `register_gpu_surface`.
