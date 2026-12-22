# Grove Standalone GPUI Fork (`zed-industries/gpui`)

**Upstream base:** `edf25d5` (`https://github.com/zed-industries/gpui`, 18 Dec 2026, PR #812)
**Branches:**
- `upstream`: untouched mirror of `zed-industries/gpui`
- `grove`: thin topical commits maintained by Grove Kit on top of `upstream`

## Hard Freeze Policy (Effective 18 Dec 2026)

1. **No new Windows-only HLSL, DirectWrite, or Win32 patches** may land on this fork without an explicit cross-platform design covering `gpui_renderer_d3d11`, `gpui_renderer_metal`, `gpui_renderer_wgpu` (including WebGL2), and target OS platform crates.
2. **No vendored `taffy` fork:** upstream `taffy 0.16.1` + `LayoutCache` + native `LeafMeasurement.first_baseline` is the single layout engine.
3. **No framework-layer design policy:** cursor policies (old Patch 64) and app-specific art shaders (old Patch 25) belong in Grove Kit or app crates, never GPUI core.
4. **All patches stay topical, small, and unit-tested inside this repository** (`cargo test -p gpui`, `cargo test -p gpui_platform --test renderer`, `gpui_visual_tests`).

## Topical Patches Active on `grove` (Stage 1 Base)

1. **Patch 88 (Win32 test hygiene):** `crates/gpui_platform_windows/src/platform.rs` marks `test_read_credential_with_username` and `test_read_credential_without_username` `#[ignore]` so local test runs never mutate the host Windows Credential Manager (upstream already ignores `isolated_clipboard_round_trips`).
2. **HDR windows and shared GPU surfaces:** `WindowOptions::color_mode` and `Window::register_gpu_surface`. Cross-platform design, per policy rule 1:
   - `crates/gpui` owns the whole API (`gpu_surface.rs`, `window/gpu_surface.rs`) without OS types. Every new `PlatformWindow` method has a default, so other platforms stay SDR and refuse to register surfaces.
   - **Windows / D3D11:** implemented. scRGB swap chain (`hdr.rs`), NT-handle textures and `ID3D11Fence` (`external_surface.rs`), monitor queries (`gpui_platform_windows/src/hdr.rs`).
     HDR frames blend their UI in an 8-bit sRGB layer, so it looks the same as in SDR, and convert it to scRGB last (`hdr_ui_layer.rs`). Surfaces are drawn straight into the scRGB frame, and only the UI beneath one moves there first.
   - **macOS / iOS / Metal:** `CVPixelBuffer` surfaces work as before, without corner radii. The same API maps to an extended linear sRGB `CAMetalLayer`, `IOSurface` textures and `MTLSharedEvent`.
   - **Linux / wgpu:** maps to dma-buf import with timeline semaphores, and Wayland `color-management-v1`.
   - **WebGL2:** has no way to share textures between contexts, so surfaces stay unsupported there.
3. **Pointer lock:** `Window::request_pointer_lock` and `MouseDeltaEvent`. Cross-platform design, per policy rule 1:
   - `crates/gpui` owns the whole API (`window/pointer_lock.rs`, `interactive.rs`) without OS types. Every new `PlatformWindow` method has a default, so other platforms refuse the lock.
   - **Windows:** implemented with Raw Input and `ClipCursor` (`gpui_platform_windows/src/window/pointer_lock.rs`).
   - **macOS:** maps to `CGAssociateMouseAndMouseCursorPosition` and `NSEvent` deltas.
   - **Linux:** maps to Wayland `pointer-constraints` with `relative-pointer`, and XInput2 raw motion with a pointer grab on X11.
   - **Web:** maps to the Pointer Lock API with `unadjustedMovement`.
   - **iOS:** maps to `prefersPointerLocked` with `GCMouse` deltas.

## Disposition Ledger of Historical `gpui-pre 0.3.8` Patches (121 + 3 Unnumbered)

### Dropped at Stage 1 (53 full entries + 7 upstreamed halves + 3 unnumbered)
- **Fully superseded / upstreamed (15 + 3 unnumbered):**
  `26` (`PlatformHeadlessRenderer`), `33` (DirectWrite `kern`), `44` (Slug analytic paths, 0 MSAA VRAM), `50` (`WM_MOUSELEAVE`), `51` (`round_stroke_to_device_pixel`), `83` (`HangMonitor`), `84` (`icu_segmenter` UAX #14), `89` (`icu_segmenter` UAX #14), `92` (`CacheKey::max_lines`), `95` (`ForegroundJournal`), `110` (`taffy 0.16.1` + `LayoutCache`), `114` (`regex` removed), `115` (`ForegroundJournal`), plus unnumbered `e18de65`, `e462f87`, `hot-reload`.
- **Partially upstreamed halves dropped (7):**
  `21a` (demand-driven Windows vsync #757), `43a` (`ClearState`/`Flush`), `72a` (`WM_SYSCHAR`), `79a` (`InteractiveText::on_click` left-button guard), `81a` (`FrameRecords` cached hitboxes + `CaptionButton`), `106a` (deferred prepaint content mask), `120a` (`LeafMeasurement.first_baseline`).
- **Self-superseded by later Grove patches (4):**
  `8a` (wheel notch half), `12`, `13`, `14`.
- **Not GPUI patches (Kit widget changelog notes, 6):**
  `73`, `74`, `75`, `77`, `78`, `80`.
- **Policy moved out of GPUI core to `crates/widgets` + `crates/ui-lab` in Stage 0 (1):**
  `64` (auto `PointingHand` on clickable `div`).
- **Windows-only lock-in / dead debt chains dropped (27):**
  - App-specific shader & click-through proxy (0 calls in Kit/Grove 2): `25`, `27`, `42`, `61`, `86`.
  - Off-screen Win32 HWND test hacks (replaced by `PlatformHeadlessRenderer`): `28`, `38`, `87`, `90`.
  - WARP hot-switch & `thread_local!` D3D11 shader cache chain: `22`, `23`, `24`, `49`, `96`, `98`, `99`, `100`, `101`.
  - DComp compositor spinner swap-chain tree: `69`, `85`.
  - Other Windows-only debt / unported hacks: `17` (unless separate flag needed), `19` (13x13 HLSL-only monochrome blur), `45`, `46`, `47`, `58`, `59b`, `102` (698-line COM drop thread).

### Queued for Stage 2 (Core Cross-Platform Port into `crates/gpui`)
1. **Browser-exact layout, rounding & CSS parity:** `1`, `2`, `3`, `4`, `29`, `30`, `31`, `34`, `35`, `36`, `41` (core `with_exact_geometry`), `62`, `63`, `93`, `120b` (`line-height: normal`).
2. **Typography & CSS Grid:** `56` (`letter_spacing`), `76` (`TextRun::keep_whole`), `57` (full CSS Grid track lists + `justify_items`/`justify_self`).
3. **Document Selection (`SelectScope`, refactored onto `Window`/`Frame` with zero `thread_local!`s and `< 600` lines/file):** `9`, `68`, `91`, `107`.
4. **Interaction & Windowing Core:** `5` (`has_focused_input`), `7 + 81b` (topmost + point-exact window-control hit test), `11 + 65 + 94` (wheel glide + autoscroll + `ScrollHandle::wheel`), `15` (`home_window_by_entity`), `18` (`with_element_transform`), `20` (`bounds_changed` skip on move), `48` (64 KB arena chunks), `59a` (`Weak<TextSystem>` cycle fix), `60` (`on_window_destroyed`), `66 + 108` (`float.rs` + `Anchored::around` + tooltip align), `70` (`ListState::hold_offset`), `71` (per-link tooltip ranges), `79b` (`on_secondary_click`), `97` (`RenderImage::release_after_upload`), `104` (ignore `is_held` repeats), `106b` (`pub element_opacity`), `113` (`unregistered_families`), `116` (`image-extra-formats` split), `117` (`HitTest::through` ancestor hover), `119` (overlay Escape key scopes via `FrameRecords`).
5. **Paced frames & partial marks:** `21b` (`schedule_frame_after`), `67 + 109` (`paint_mark` / `draw_part` with full-present fallback).
6. **Feature-gated `lab` (`feature = "lab"`):** `52`, `53`, `103`, `111`, `112` (backed by `PlatformHeadlessRenderer` + `window/a11y/debug.rs`).

### Queued for Stage 3 (Cross-Renderer HLSL + Metal + WGSL & Multi-OS Seams)
1. **Cross-renderer shaders:** `121` (GPU rounded clipping across D3D11/Metal/WGSL), `6 + 40` (clean radial + multi-stop gradients across all 3 renderers), `41` (shader premultiplied border inner-edge blend), `55` (premultiplied image sampling / atlas upload).
2. **Multi-OS platform seams:** `32` (`strikeout_metrics` via DWrite/CoreText/`skrifa`), `39` (`set_zoom` across all OSes), `54` (`opsz` across DWrite/CoreText/cosmic-text), `105` (`reduce_motion` across Windows/macOS/iOS/Linux/Web), small Win32 bugfixes (`10`, `16`, `72b`, `82`, optional `43b` `Trim`), and documented Windows-only `118` (`text_stroke_firmness` with dedicated non-colliding flag).
