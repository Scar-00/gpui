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

## Upstream integration points

- Workspace manifests and lockfile register winit. The gpui_platform manifest
  and selector opt into it.
- GPUI context exposes construction. PlatformAtlas supports downcasting.
  Window, frame_records and scene retain resources and replay isolated paint.
- The wgpu crate root exports extensions. Its context selects native drivers,
  the atlas resolves external textures, and the renderer draws isolated groups.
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
