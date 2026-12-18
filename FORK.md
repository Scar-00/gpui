# GPUI CE

The `ce` branch tracks standalone GPUI. Native backends remain the default.
Enable `gpui_platform/custom-gpu` (or `winit`) for winit windows, cosmic text
and wgpu on desktop. Web keeps GPUI's existing wgpu backend. Headless callers
can construct `gpui_renderer_wgpu::WgpuHeadlessRenderer` with `headless-renderer`.

```sh
cargo run -p gpui_platform_winit --example winit_hello
cargo run -p gpui_platform_winit --example custom_gpu
cargo run -p gpui_platform_winit --example effects
cargo run -p gpui_platform_winit --example desktop
```

Use `WgpuContextHandle::from_window` and `WgpuRenderTarget::surface` for
straight-alpha content. Recreate resources when the device changes. Install
optional `WgpuDeviceRequirements` once before the first device is created.
`filtered(child, filters)` isolates a subtree on wgpu. Other renderers draw
the original child. `WgpuEffects::apply` also accepts an explicit backdrop
for blending. Distances are device pixels. Each isolated group uses full
viewport textures. Gradients support up to 256 float stops and blur sigma
is limited to 128.

On winit, menus, accessibility, anchored popups and credentials work on
Windows, macOS and Linux where the native backend supports them. macOS also
gets window tabs, dock menus and NSAlert prompts. Windows gets jump lists, an
opt-in per-window menu bar (`WinitPlatform::with_window_menu_bars`) and power
events. Menu accelerators on Windows are labels only, because GPUI's keymap
handles the keys. These remain unsupported on winit: Wayland popups (they
render inside the parent window), layer shell, a Linux menu bar, native
Windows prompts, system notifications, outbound drags, native views,
QuickLook, window restoration, keyboard layout events off Windows, and power
mode and text scale on Linux.

## Styled effects

`StyledEffects` (in the prelude) adds the older fork's fluent methods to every
`Styled` element. `.blur(...)`, `.brightness(...)`, `.contrast(...)`,
`.filter_grayscale(...)`, `.hue_rotate(...)`, `.invert(...)`, `.saturate(...)`,
`.sepia(...)`, `.drop_shadow(...)`, `.grain(...)` and `.mask_image(...)` append
to the filter chain. The `backdrop_*` methods append to the backdrop chain.
`.filter(...)` and `.backdrop_filter(...)` replace a chain, and
`.mix_blend_mode(...)` blends the result. Fill with `.bg(GradientFill::...)`,
`.bg(radial_gradient(...))`, `.bg(conic_gradient(...))` or
`.bg(noise(color, grain_size, seed))`. Native renderers skip effect-only fills
and draw subtrees unchanged.

Styled lengths are logical pixels, except grain and noise cells. Styled blur
and shadow radii are twice the standard deviation, as in the older fork.
`Filter::Blur` and `Filter::DropShadow` hold standard deviations, in device
pixels for `filtered(...)` and logical pixels in `.filter(...)`.

A backdrop filter renders the earlier batches of the current isolation group
into a viewport-sized texture on each frame, then replaces that paint inside
the element's rounded bounds. Cached views replay the group, so the backdrop
is captured again without rerendering the view. `backdrop_filtered(child,
filters)` does the same for any element, with square corners. Each capture
renders the preceding batches again.

Differences from the older fork:

- `Filter::Blur` and `DropShadow` hold float standard deviations, and
  `DropShadow` names its blur `sigma`.
- Blending is a style. There is no `Filter::Blend`.
- `mask_image` accepts a `GradientFill` or a `Background`, not a plain color.
- `radial_gradient`, `conic_gradient` and `noise` return wgpu fills rather
  than a `Background`. There is no `Background::at` or `with_stops` on linear
  backgrounds.
- `opacity(...)` doesn't fade a backdrop filter, and the composite is drawn
  source-over, so translucent window backgrounds can gain opacity. Prefer
  opaque backdrops.

## Upstream integration points

- Workspace manifests and lockfile register winit. The gpui_platform manifest
  and selector opt into it.
- GPUI context exposes construction. PlatformAtlas supports downcasting.
  Window, frame_records and scene retain resources and replay isolated paint.
- GPUI gpui.rs and prelude.rs export effects. style.rs adds their style
  fields and fills, and window/style.rs paints them. platform.rs lets
  supporting atlases reserve an effect sprite. The wgpu atlas opts in, and its
  manifest enables headless GPUI test contexts for pixel comparisons.
- The wgpu crate root exports extensions. Its context selects native drivers,
  the atlas resolves external textures, and the renderer draws isolated groups
  and captures their backdrops.
  The quad and subpixel shaders preserve edge and glyph coverage.
- Windows window creation suppresses popup captions. Native renderers are unchanged.
- The winit backend reuses `gpui_platform_apple::keychain` for macOS
  credentials. It adds muda and accesskit_winit to the lockfile.

## Updating

```sh
git switch ce
git fetch upstream
git rebase upstream/main
cargo check --workspace
cargo clippy --workspace
cargo test -p gpui_renderer_wgpu --lib
cargo test -p gpui --lib scene::tests
node script/release-notes check
```

Use `git merge upstream/main` instead of rebasing a shared branch to preserve
published commit IDs. Check the examples after renderer or platform changes.
