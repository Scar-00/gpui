use std::{
    cell::RefCell,
    mem,
    path::PathBuf,
    rc::{Rc, Weak},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use futures::channel::oneshot;
use gpui::{
    AnyWindowHandle, Bounds, Capslock, Decorations, DevicePixels, DispatchEventResult,
    ExternalPaths, FileDropEvent, GpuSpecs, KeyDownEvent, KeyUpEvent, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    MouseUpEvent, PinchEvent, Pixels, PlatformAtlas, PlatformDisplay, PlatformInput,
    PlatformInputHandler, PlatformWindow, Point, PromptButton, PromptLevel, RequestFrameOptions,
    ResizeEdge, Scene, ScrollDelta, ScrollEvent, Size, Tiling, TouchEvent, TouchId,
    WindowAppearance, WindowBackgroundAppearance, WindowBounds, WindowControlArea, WindowKind,
    WindowParams, point, popup::PopupNotSupportedError, px, size,
};
use gpui_renderer_wgpu::{WgpuRenderer, WgpuSurfaceConfig};
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle, WindowHandle,
};
use winit::{
    dpi::{LogicalPosition, LogicalSize, PhysicalSize},
    event::{ElementState, Ime, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, OwnedDisplayHandle},
    window::{Fullscreen, Icon, UserAttentionType, WindowButtons, WindowLevel},
};

use crate::{
    display::WinitDisplay,
    events,
    platform::{PlatformInner, appearance},
};

/// Two clicks closer together than this, in time and space, count as a
/// multi-click.
const MULTI_CLICK_INTERVAL: Duration = Duration::from_millis(500);
const MULTI_CLICK_DISTANCE: f32 = 4.0;

/// A GPUI window backed by a winit window and a wgpu surface.
pub struct WinitWindow(Rc<WindowInner>);

pub(crate) struct WindowInner {
    handle: AnyWindowHandle,
    platform: Weak<PlatformInner>,
    callbacks: RefCell<Callbacks>,
    // Declared before `window` so the GPU surface is destroyed before the
    // native window it presents to.
    state: RefCell<WindowState>,
    pub(crate) window: Arc<winit::window::Window>,
}

struct WindowState {
    renderer: WgpuRenderer,
    surface_target: SurfaceTarget,
    input_handler: Option<PlatformInputHandler>,
    scale_factor: f32,
    physical_size: PhysicalSize<u32>,
    mouse_position: Point<Pixels>,
    modifiers: Modifiers,
    pressed_buttons: Vec<MouseButton>,
    last_click: Option<Click>,
    active: bool,
    hovered: bool,
    title: String,
    background_appearance: WindowBackgroundAppearance,
    ime_allowed: bool,
    ime_composing: bool,
    force_render: bool,
    pressed_control_area: Option<WindowControlArea>,
    hovered_files: Vec<PathBuf>,
    dropped_files: Vec<PathBuf>,
    file_drag_active: bool,
}

#[derive(Clone, Copy)]
struct Click {
    button: MouseButton,
    position: Point<Pixels>,
    time: Instant,
    count: usize,
}

#[derive(Default)]
struct Callbacks {
    request_frame: Option<Box<dyn FnMut(RequestFrameOptions)>>,
    input: Option<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>,
    active_status_change: Option<Box<dyn FnMut(bool)>>,
    hover_status_change: Option<Box<dyn FnMut(bool)>>,
    resize: Option<Box<dyn FnMut(Size<Pixels>, f32)>>,
    display_changed: Option<Box<dyn FnMut()>>,
    visibility_change: Option<Box<dyn FnMut(gpui::WindowVisibility)>>,
    moved: Option<Box<dyn FnMut()>>,
    should_close: Option<Box<dyn FnMut() -> bool>>,
    hit_test_window_control: Option<Box<dyn FnMut() -> Option<WindowControlArea>>>,
    close: Option<Box<dyn FnOnce()>>,
    appearance_changed: Option<Box<dyn FnMut()>>,
}

/// The handles wgpu needs to create surfaces for a window.
///
/// The renderer keeps a clone of this for its lifetime (for device
/// recovery), so it must not own the winit window: that would keep the
/// window alive after GPUI closes it.
#[derive(Clone, Debug)]
struct SurfaceTarget {
    display: OwnedDisplayHandle,
    window: RawWindowHandle,
}

// SAFETY: the raw handle is only used to create surfaces on the main thread
// while the window it refers to is alive; wgpu requires `Send + Sync` only
// because the instance stores the display handle.
unsafe impl Send for SurfaceTarget {}
unsafe impl Sync for SurfaceTarget {}

impl HasWindowHandle for SurfaceTarget {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // SAFETY: the window outlives every surface created from this handle
        // (see the field order of `WindowInner`).
        Ok(unsafe { WindowHandle::borrow_raw(self.window) })
    }
}

impl HasDisplayHandle for SurfaceTarget {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.display.display_handle()
    }
}

impl WinitWindow {
    pub(crate) fn new(
        handle: AnyWindowHandle,
        params: WindowParams,
        event_loop: &ActiveEventLoop,
        platform: &Rc<PlatformInner>,
    ) -> Result<Self> {
        let attributes = window_attributes(&params)?;
        let window = Arc::new(
            event_loop
                .create_window(attributes)
                .context("failed to create a winit window")?,
        );

        let surface_target = SurfaceTarget {
            display: event_loop.owned_display_handle(),
            window: window.window_handle()?.as_raw(),
        };
        let scale_factor = window.scale_factor() as f32;
        let physical_size = window.inner_size();
        let renderer = WgpuRenderer::new(
            platform.gpu_context.clone(),
            &surface_target,
            WgpuSurfaceConfig {
                size: device_size(physical_size),
                transparent: false,
                preferred_present_mode: None,
            },
            None,
        )?;

        window.set_cursor(events::cursor_icon(platform.cursor_style()));
        let title = params
            .titlebar
            .as_ref()
            .and_then(|titlebar| titlebar.title.as_ref())
            .map(ToString::to_string)
            .unwrap_or_default();

        let inner = Rc::new(WindowInner {
            handle,
            platform: Rc::downgrade(platform),
            callbacks: RefCell::default(),
            state: RefCell::new(WindowState {
                renderer,
                surface_target,
                input_handler: None,
                scale_factor,
                physical_size,
                mouse_position: Point::default(),
                modifiers: Modifiers::default(),
                pressed_buttons: Vec::new(),
                last_click: None,
                active: params.focus && params.show,
                hovered: false,
                title,
                background_appearance: WindowBackgroundAppearance::Opaque,
                ime_allowed: false,
                ime_composing: false,
                force_render: false,
                pressed_control_area: None,
                hovered_files: Vec::new(),
                dropped_files: Vec::new(),
                file_drag_active: false,
            }),
            window,
        });
        platform.register_window(inner.window.id(), &inner);
        inner.window.request_redraw();
        Ok(Self(inner))
    }
}

fn window_attributes(params: &WindowParams) -> Result<winit::window::WindowAttributes> {
    let bounds = params.window_bounds.get_bounds();
    let titlebar = params.titlebar.as_ref();
    let mut attributes = winit::window::Window::default_attributes()
        .with_title(
            titlebar
                .and_then(|titlebar| titlebar.title.as_ref())
                .map(ToString::to_string)
                .unwrap_or_default(),
        )
        .with_inner_size(LogicalSize::new(
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
        ))
        .with_position(LogicalPosition::new(
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
        ))
        .with_resizable(params.is_resizable)
        .with_visible(params.show)
        .with_active(params.focus);

    match params.window_bounds {
        WindowBounds::Windowed(_) => {}
        WindowBounds::Maximized(_) => attributes = attributes.with_maximized(true),
        WindowBounds::Fullscreen(_) => {
            attributes =
                attributes.with_fullscreen(Some(winit::window::Fullscreen::Borderless(None)))
        }
    }
    let mut buttons = WindowButtons::CLOSE;
    if params.is_resizable {
        buttons |= WindowButtons::MAXIMIZE;
    }
    if params.is_minimizable {
        buttons |= WindowButtons::MINIMIZE;
    }
    attributes = attributes.with_enabled_buttons(buttons);

    if let Some(min_size) = params.window_min_size {
        attributes = attributes.with_min_inner_size(LogicalSize::new(
            f32::from(min_size.width),
            f32::from(min_size.height),
        ));
    }

    if let Some(icon) = &params.icon {
        match Icon::from_rgba(
            icon.pixels()
                .iter()
                .flat_map(|&[b, g, r, a]| [r, g, b, a])
                .collect(),
            icon.size().width.0 as u32,
            icon.size().height.0 as u32,
        ) {
            Ok(icon) => attributes = attributes.with_window_icon(Some(icon)),
            Err(error) => log::warn!("ignoring invalid window icon: {error}"),
        }
    }

    match &params.kind {
        WindowKind::Normal | WindowKind::Dialog => {}
        WindowKind::PopUp => {
            attributes = attributes
                .with_decorations(false)
                .with_window_level(WindowLevel::AlwaysOnTop);
        }
        WindowKind::Floating => {
            attributes = attributes.with_window_level(WindowLevel::AlwaysOnTop);
        }
        WindowKind::AnchoredPopup(_) => return Err(PopupNotSupportedError.into()),
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        WindowKind::LayerShell(_) => anyhow::bail!("winit does not expose layer-shell windows"),
    }

    // A transparent titlebar means the app draws its own. macOS can keep the
    // traffic lights over a full-size content view; elsewhere the native
    // frame is removed entirely.
    match titlebar {
        None => attributes = attributes.with_decorations(false),
        Some(titlebar) if titlebar.appears_transparent => {
            #[cfg(target_os = "macos")]
            {
                use winit::platform::macos::WindowAttributesExtMacOS as _;
                attributes = attributes
                    .with_titlebar_transparent(true)
                    .with_title_hidden(true)
                    .with_fullsize_content_view(true);
            }
            #[cfg(not(target_os = "macos"))]
            {
                attributes = attributes.with_decorations(false);
            }
        }
        Some(_) => {}
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd",
    ))]
    if let Some(app_id) = &params.app_id {
        attributes = winit::platform::wayland::WindowAttributesExtWayland::with_name(
            attributes, app_id, app_id,
        );
    }

    Ok(attributes)
}

fn device_size(size: PhysicalSize<u32>) -> Size<DevicePixels> {
    Size {
        width: DevicePixels(size.width.max(1) as i32),
        height: DevicePixels(size.height.max(1) as i32),
    }
}

impl WindowInner {
    /// Takes the callback out of its slot while it runs, so it can call back
    /// into the window (or replace itself) without a `RefCell` conflict.
    fn with_callback<T: ?Sized, R>(
        &self,
        slot: impl Fn(&mut Callbacks) -> &mut Option<Box<T>>,
        f: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        let mut callback = slot(&mut self.callbacks.borrow_mut()).take()?;
        let result = f(&mut callback);
        let mut callbacks = self.callbacks.borrow_mut();
        let slot = slot(&mut callbacks);
        if slot.is_none() {
            *slot = Some(callback);
        }
        Some(result)
    }

    fn with_input_handler<R>(&self, f: impl FnOnce(&mut PlatformInputHandler) -> R) -> Option<R> {
        let mut handler = self.state.borrow_mut().input_handler.take()?;
        let result = f(&mut handler);
        let mut state = self.state.borrow_mut();
        if state.input_handler.is_none() {
            state.input_handler = Some(handler);
        }
        Some(result)
    }

    fn dispatch_input(&self, input: PlatformInput) -> DispatchEventResult {
        self.with_callback(|callbacks| &mut callbacks.input, |callback| callback(input))
            .unwrap_or_default()
    }

    fn content_size(&self) -> Size<Pixels> {
        let state = self.state.borrow();
        size(
            px(state.physical_size.width as f32 / state.scale_factor),
            px(state.physical_size.height as f32 / state.scale_factor),
        )
    }

    fn notify_resize(&self) {
        let content_size = self.content_size();
        let scale_factor = self.state.borrow().scale_factor;
        self.with_callback(
            |callbacks| &mut callbacks.resize,
            |callback| callback(content_size, scale_factor),
        );
        self.window.request_redraw();
    }

    fn request_close(&self) {
        let should_close = self
            .with_callback(
                |callbacks| &mut callbacks.should_close,
                |callback| callback(),
            )
            .unwrap_or(true);
        if !should_close {
            return;
        }
        let close = self.callbacks.borrow_mut().close.take();
        if let Some(close) = close {
            // GPUI drops the platform window shortly after; hide it now so
            // closing feels immediate.
            self.window.set_visible(false);
            close();
        }
    }

    pub(crate) fn handle_event(&self, event: WindowEvent) {
        match event {
            WindowEvent::RedrawRequested => {
                let force_render = mem::take(&mut self.state.borrow_mut().force_render);
                self.with_callback(
                    |callbacks| &mut callbacks.request_frame,
                    |callback| {
                        callback(RequestFrameOptions {
                            require_presentation: false,
                            force_render,
                            ..Default::default()
                        })
                    },
                );
            }
            WindowEvent::Resized(physical_size) => {
                if physical_size.width == 0 || physical_size.height == 0 {
                    // Minimized; keep the last real size.
                    return;
                }
                {
                    let mut state = self.state.borrow_mut();
                    if state.physical_size == physical_size {
                        return;
                    }
                    state.physical_size = physical_size;
                    state
                        .renderer
                        .update_drawable_size(device_size(physical_size));
                }
                self.notify_resize();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.state.borrow_mut().scale_factor = scale_factor as f32;
                self.notify_resize();
            }
            WindowEvent::Occluded(hidden) => {
                self.with_callback(
                    |c| &mut c.visibility_change,
                    |f| {
                        f(if hidden {
                            gpui::WindowVisibility::Hidden
                        } else {
                            gpui::WindowVisibility::Visible
                        })
                    },
                );
            }
            WindowEvent::Moved(_) => {
                self.with_callback(|c| &mut c.display_changed, |f| f());
                self.with_callback(|callbacks| &mut callbacks.moved, |callback| callback());
            }
            WindowEvent::CloseRequested => self.request_close(),
            WindowEvent::Focused(active) => {
                self.state.borrow_mut().active = active;
                if let Some(platform) = self.platform.upgrade() {
                    if active {
                        platform.active_window.set(Some(self.handle));
                    } else if platform.active_window.get() == Some(self.handle) {
                        platform.active_window.set(None);
                    }
                }
                self.with_callback(
                    |callbacks| &mut callbacks.active_status_change,
                    |callback| callback(active),
                );
            }
            WindowEvent::ThemeChanged(_) => {
                self.with_callback(
                    |callbacks| &mut callbacks.appearance_changed,
                    |callback| callback(),
                );
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                let modifiers = events::modifiers(modifiers.state());
                self.state.borrow_mut().modifiers = modifiers;
                self.dispatch_input(PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers,
                    capslock: Capslock::default(),
                }));
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if is_synthetic {
                    return;
                }
                let modifiers = self.state.borrow().modifiers;
                let Some(keystroke) = events::keystroke(&event, modifiers) else {
                    return;
                };
                match event.state {
                    ElementState::Pressed => self.handle_key_down(KeyDownEvent {
                        prefer_character_input: cfg!(target_os = "windows")
                            && modifiers.control
                            && modifiers.alt
                            && keystroke.key_char.is_some(),
                        keystroke,
                        is_held: event.repeat,
                    }),
                    ElementState::Released => {
                        self.dispatch_input(PlatformInput::KeyUp(KeyUpEvent { keystroke }));
                    }
                }
            }
            WindowEvent::Ime(ime) => self.handle_ime(ime),
            WindowEvent::CursorMoved { position, .. } => {
                let position = {
                    let mut state = self.state.borrow_mut();
                    state.mouse_position = point(
                        px(position.x as f32 / state.scale_factor),
                        px(position.y as f32 / state.scale_factor),
                    );
                    state.mouse_position
                };
                if self.state.borrow().file_drag_active {
                    self.dispatch_input(PlatformInput::FileDrop(FileDropEvent::Pending {
                        position,
                    }));
                    return;
                }
                let (pressed_button, modifiers) = {
                    let state = self.state.borrow();
                    (state.pressed_buttons.last().copied(), state.modifiers)
                };
                self.dispatch_input(PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button,
                    modifiers,
                }));
            }
            WindowEvent::CursorEntered { .. } => self.set_hovered(true),
            WindowEvent::CursorLeft { .. } => {
                let (position, pressed_button, modifiers) = {
                    let state = self.state.borrow();
                    (
                        state.mouse_position,
                        state.pressed_buttons.last().copied(),
                        state.modifiers,
                    )
                };
                self.dispatch_input(PlatformInput::MouseExited(MouseExitEvent {
                    position,
                    pressed_button,
                    modifiers,
                }));
                self.set_hovered(false);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(button) = events::mouse_button(button) {
                    match state {
                        ElementState::Pressed => self.handle_mouse_down(button),
                        ElementState::Released => self.handle_mouse_up(button),
                    }
                }
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                let (position, modifiers, scale_factor) = {
                    let state = self.state.borrow();
                    (state.mouse_position, state.modifiers, state.scale_factor)
                };
                let delta = match delta {
                    MouseScrollDelta::LineDelta(x, y) => ScrollDelta::Lines(point(x, y)),
                    MouseScrollDelta::PixelDelta(delta) => ScrollDelta::Pixels(point(
                        px(delta.x as f32 / scale_factor),
                        px(delta.y as f32 / scale_factor),
                    )),
                };
                self.dispatch_input(PlatformInput::Scroll(ScrollEvent {
                    source: gpui::ScrollSource::Pointer,
                    position,
                    delta,
                    modifiers,
                    touch_phase: events::touch_phase(phase),
                }));
            }
            WindowEvent::PinchGesture { delta, phase, .. } => {
                let (position, modifiers) = {
                    let state = self.state.borrow();
                    (state.mouse_position, state.modifiers)
                };
                self.dispatch_input(PlatformInput::Pinch(PinchEvent {
                    position,
                    delta: delta as f32,
                    modifiers,
                    phase: events::touch_phase(phase),
                }));
            }
            WindowEvent::Touch(touch) => {
                let scale_factor = self.state.borrow().scale_factor;
                self.dispatch_input(PlatformInput::Touch(TouchEvent {
                    timestamp: None,
                    id: TouchId(touch.id),
                    phase: events::touch_phase(touch.phase),
                    position: point(
                        px(touch.location.x as f32 / scale_factor),
                        px(touch.location.y as f32 / scale_factor),
                    ),
                    predicted_position: None,
                    force: touch.force.map(|force| force.normalized() as f32),
                }));
            }
            WindowEvent::HoveredFile(path) => self.state.borrow_mut().hovered_files.push(path),
            WindowEvent::DroppedFile(path) => self.state.borrow_mut().dropped_files.push(path),
            WindowEvent::HoveredFileCancelled => {
                let was_active = {
                    let mut state = self.state.borrow_mut();
                    state.hovered_files.clear();
                    mem::take(&mut state.file_drag_active)
                };
                if was_active {
                    self.dispatch_input(PlatformInput::FileDrop(FileDropEvent::Exited));
                }
            }
            _ => {}
        }
    }

    /// winit reports one event per dragged file; batches them into GPUI's
    /// single enter/drop events once the event loop goes idle.
    pub(crate) fn flush_file_drag(&self) {
        let (hovered, dropped, was_active, position) = {
            let mut state = self.state.borrow_mut();
            if state.hovered_files.is_empty() && state.dropped_files.is_empty() {
                return;
            }
            (
                mem::take(&mut state.hovered_files),
                mem::take(&mut state.dropped_files),
                state.file_drag_active,
                state.mouse_position,
            )
        };

        let entered = if !was_active && !hovered.is_empty() {
            Some(hovered)
        } else if !was_active && !dropped.is_empty() {
            Some(dropped.clone())
        } else {
            None
        };
        if let Some(paths) = entered {
            self.state.borrow_mut().file_drag_active = true;
            self.dispatch_input(PlatformInput::FileDrop(FileDropEvent::Entered {
                position,
                paths: ExternalPaths(paths.into()),
            }));
        }
        if !dropped.is_empty() {
            self.state.borrow_mut().file_drag_active = false;
            self.dispatch_input(PlatformInput::FileDrop(FileDropEvent::Submit { position }));
        }
    }

    fn set_hovered(&self, hovered: bool) {
        if mem::replace(&mut self.state.borrow_mut().hovered, hovered) == hovered {
            return;
        }
        self.with_callback(
            |callbacks| &mut callbacks.hover_status_change,
            |callback| callback(hovered),
        );
    }

    fn handle_key_down(&self, event: KeyDownEvent) {
        let result = self.dispatch_input(PlatformInput::KeyDown(event.clone()));
        if !result.propagate || self.state.borrow().ime_composing {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        if !modifiers.is_subset_of(&Modifiers::shift()) && !event.prefer_character_input {
            return;
        }
        if let Some(text) = event.keystroke.key_char {
            self.with_input_handler(|handler| handler.replace_text_in_range(None, &text));
        }
    }

    fn handle_ime(&self, ime: Ime) {
        match ime {
            Ime::Enabled => {}
            Ime::Preedit(text, _cursor) => {
                self.state.borrow_mut().ime_composing = !text.is_empty();
                self.with_input_handler(|handler| {
                    if text.is_empty() {
                        if let Some(marked) = handler.marked_text_range() {
                            handler.replace_text_in_range(Some(marked), "");
                        }
                    } else {
                        handler.replace_and_mark_text_in_range(None, &text, None);
                    }
                });
            }
            Ime::Commit(text) => {
                self.state.borrow_mut().ime_composing = false;
                self.with_input_handler(|handler| handler.replace_text_in_range(None, &text));
            }
            Ime::Disabled => {
                self.state.borrow_mut().ime_composing = false;
                self.with_input_handler(|handler| handler.unmark_text());
            }
        }
    }

    fn hit_test_window_control(&self) -> Option<WindowControlArea> {
        self.with_callback(
            |callbacks| &mut callbacks.hit_test_window_control,
            |callback| callback(),
        )
        .flatten()
    }

    fn handle_mouse_down(&self, button: MouseButton) {
        // Emulate the non-client hit testing native platforms do for
        // app-drawn titlebars.
        if button == MouseButton::Left
            && let Some(area) = self.hit_test_window_control()
        {
            if area == WindowControlArea::Drag {
                self.window.drag_window().ok();
            } else {
                self.state.borrow_mut().pressed_control_area = Some(area);
            }
            return;
        }

        let now = Instant::now();
        let (position, modifiers, click_count) = {
            let mut state = self.state.borrow_mut();
            let position = state.mouse_position;
            let count = match state.last_click {
                Some(last)
                    if last.button == button
                        && now.duration_since(last.time) <= MULTI_CLICK_INTERVAL
                        && (last.position.x - position.x).abs() <= px(MULTI_CLICK_DISTANCE)
                        && (last.position.y - position.y).abs() <= px(MULTI_CLICK_DISTANCE) =>
                {
                    last.count + 1
                }
                _ => 1,
            };
            state.last_click = Some(Click {
                button,
                position,
                time: now,
                count,
            });
            state.pressed_buttons.retain(|pressed| *pressed != button);
            state.pressed_buttons.push(button);
            (position, state.modifiers, count)
        };
        self.dispatch_input(PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            modifiers,
            click_count,
            first_mouse: false,
        }));
    }

    fn handle_mouse_up(&self, button: MouseButton) {
        if button == MouseButton::Left {
            let pressed_area = self.state.borrow_mut().pressed_control_area.take();
            if let Some(area) = pressed_area {
                if self.hit_test_window_control() == Some(area) {
                    match area {
                        WindowControlArea::Close => self.request_close(),
                        WindowControlArea::Max => self.toggle_maximized(),
                        WindowControlArea::Min => self.window.set_minimized(true),
                        WindowControlArea::Drag => {}
                    }
                }
                return;
            }
        }

        let (position, modifiers, click_count) = {
            let mut state = self.state.borrow_mut();
            state.pressed_buttons.retain(|pressed| *pressed != button);
            let click_count = state
                .last_click
                .filter(|click| click.button == button)
                .map_or(1, |click| click.count);
            (state.mouse_position, state.modifiers, click_count)
        };
        self.dispatch_input(PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            modifiers,
            click_count,
        }));
    }

    fn toggle_maximized(&self) {
        self.window.set_maximized(!self.window.is_maximized());
    }

    fn system_appearance(&self) -> WindowAppearance {
        match self.window.theme() {
            Some(theme) => appearance(Some(theme)),
            None => self
                .platform
                .upgrade()
                .map_or(WindowAppearance::Light, |platform| {
                    platform.system_appearance()
                }),
        }
    }
}

impl HasWindowHandle for WinitWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        self.0.window.window_handle()
    }
}

impl HasDisplayHandle for WinitWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.0.window.display_handle()
    }
}

impl PlatformWindow for WinitWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        let scale_factor = self.0.state.borrow().scale_factor;
        let origin = self
            .0
            .window
            .outer_position()
            .map(|position| {
                point(
                    px(position.x as f32 / scale_factor),
                    px(position.y as f32 / scale_factor),
                )
            })
            .unwrap_or_default();
        Bounds {
            origin,
            size: self.0.content_size(),
        }
    }

    fn is_maximized(&self) -> bool {
        self.0.window.is_maximized()
    }

    fn window_bounds(&self) -> WindowBounds {
        let bounds = self.bounds();
        if self.is_fullscreen() {
            WindowBounds::Fullscreen(bounds)
        } else if self.is_maximized() {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }
    }

    fn content_size(&self) -> Size<Pixels> {
        self.0.content_size()
    }

    fn resize(&mut self, size: Size<Pixels>) {
        let _ = self.0.window.request_inner_size(LogicalSize::new(
            f32::from(size.width),
            f32::from(size.height),
        ));
    }

    fn scale_factor(&self) -> f32 {
        self.0.state.borrow().scale_factor
    }

    fn appearance(&self) -> WindowAppearance {
        self.0.system_appearance()
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        self.0
            .window
            .current_monitor()
            .map(|monitor| Rc::new(WinitDisplay::new(monitor)) as Rc<dyn PlatformDisplay>)
    }

    fn mouse_position(&self) -> Point<Pixels> {
        self.0.state.borrow().mouse_position
    }

    fn modifiers(&self) -> Modifiers {
        self.0.state.borrow().modifiers
    }

    fn capslock(&self) -> Capslock {
        Capslock::default()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.0.state.borrow_mut().input_handler = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.0.state.borrow_mut().input_handler.take()
    }

    fn prompt(
        &self,
        _level: PromptLevel,
        _msg: &str,
        _detail: Option<&str>,
        _answers: &[PromptButton],
    ) -> Option<oneshot::Receiver<usize>> {
        // Fall back to GPUI's in-window prompts.
        None
    }

    fn activate(&self) {
        self.0.window.focus_window();
    }

    fn request_attention(&self) {
        self.0
            .window
            .request_user_attention(Some(UserAttentionType::Informational));
    }

    fn is_active(&self) -> bool {
        self.0.state.borrow().active
    }

    fn is_hovered(&self) -> bool {
        self.0.state.borrow().hovered
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.0.state.borrow().background_appearance
    }

    fn set_title(&mut self, title: &str) {
        self.0.window.set_title(title);
        self.0.state.borrow_mut().title = title.to_owned();
    }

    fn get_title(&self) -> String {
        self.0.state.borrow().title.clone()
    }

    fn set_background_appearance(&self, background_appearance: WindowBackgroundAppearance) {
        let transparent = background_appearance != WindowBackgroundAppearance::Opaque;
        self.0.window.set_transparent(transparent);
        self.0
            .window
            .set_blur(background_appearance == WindowBackgroundAppearance::Blurred);
        let mut state = self.0.state.borrow_mut();
        state.background_appearance = background_appearance;
        state.renderer.update_transparency(transparent);
    }

    fn minimize(&self) {
        self.0.window.set_minimized(true);
    }

    fn zoom(&self) {
        self.0.toggle_maximized();
    }

    fn toggle_fullscreen(&self) {
        let fullscreen = match self.0.window.fullscreen() {
            Some(_) => None,
            None => Some(Fullscreen::Borderless(None)),
        };
        self.0.window.set_fullscreen(fullscreen);
    }

    fn is_fullscreen(&self) -> bool {
        self.0.window.fullscreen().is_some()
    }

    fn frame_waker(&self) -> Option<Rc<dyn Fn()>> {
        // Weak: the waker lives in the window's invalidator, which the frame
        // callback stored on this window captures.
        let inner = Rc::downgrade(&self.0);
        Some(Rc::new(move || {
            if let Some(inner) = inner.upgrade() {
                inner.window.request_redraw();
            }
        }))
    }

    fn schedule_frame(&self) {
        self.0.window.request_redraw();
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.0.callbacks.borrow_mut().request_frame = Some(callback);
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.0.callbacks.borrow_mut().input = Some(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.callbacks.borrow_mut().active_status_change = Some(callback);
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.callbacks.borrow_mut().hover_status_change = Some(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.0.callbacks.borrow_mut().resize = Some(callback);
    }

    fn visibility(&self) -> gpui::WindowVisibility {
        if self.0.window.is_minimized() == Some(true) || self.0.window.is_visible() == Some(false) {
            gpui::WindowVisibility::Hidden
        } else {
            gpui::WindowVisibility::Visible
        }
    }
    fn on_visibility_change(&self, callback: Box<dyn FnMut(gpui::WindowVisibility)>) {
        self.0.callbacks.borrow_mut().visibility_change = Some(callback)
    }
    fn on_display_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.borrow_mut().display_changed = Some(callback)
    }
    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.borrow_mut().moved = Some(callback);
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.0.callbacks.borrow_mut().should_close = Some(callback);
    }

    #[cfg(target_os = "windows")]
    fn on_hit_test_window_control(&self, callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
        self.0.callbacks.borrow_mut().hit_test_window_control = Some(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.0.callbacks.borrow_mut().close = Some(callback);
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.borrow_mut().appearance_changed = Some(callback);
    }

    fn draw(&self, scene: &Scene) -> gpui::DrawOutcome {
        let mut state = self.0.state.borrow_mut();
        if state.renderer.device_lost() {
            let surface_target = state.surface_target.clone();
            if let Err(error) = state.renderer.recover(&surface_target) {
                log::warn!("GPU recovery failed, retrying on the next frame: {error:#}");
            }
            state.force_render = true;
            self.0.window.request_redraw();
            return gpui::DrawOutcome::Deferred;
        }

        self.0.window.pre_present_notify();
        let presented = state.renderer.draw(scene);
        if state.renderer.needs_redraw() {
            state.force_render = true;
            self.0.window.request_redraw();
        }

        // The focused element installs an input handler while painting, so
        // after a frame we know whether text input (and thus IME) is wanted.
        let wants_ime = state.input_handler.is_some();
        if state.ime_allowed != wants_ime {
            state.ime_allowed = wants_ime;
            drop(state);
            self.0.window.set_ime_allowed(wants_ime);
        }
        if presented {
            gpui::DrawOutcome::Presented
        } else {
            gpui::DrawOutcome::Deferred
        }
    }

    fn sprite_atlas(&self) -> Rc<dyn PlatformAtlas> {
        self.0.state.borrow().renderer.sprite_atlas().clone()
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        self.0
            .state
            .borrow()
            .renderer
            .supports_dual_source_blending()
    }

    #[cfg(target_os = "windows")]
    fn get_raw_handle(&self) -> windows::Win32::Foundation::HWND {
        match self.0.window.window_handle().map(|handle| handle.as_raw()) {
            Ok(RawWindowHandle::Win32(handle)) => {
                windows::Win32::Foundation::HWND(handle.hwnd.get() as *mut _)
            }
            _ => windows::Win32::Foundation::HWND::default(),
        }
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn request_decorations(&self, decorations: gpui::WindowDecorations) {
        self.0
            .window
            .set_decorations(decorations == gpui::WindowDecorations::Server);
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn map_window(&mut self) -> Result<()> {
        self.0.window.set_visible(true);
        Ok(())
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn set_exclusive_zone(&self, _zone: Pixels) {}
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn set_exclusive_edge(&self, _edge: gpui::layer_shell::Anchor) {}
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn set_client_corner_radii(&self, _radii: gpui::Corners<Pixels>) {}

    #[cfg(target_os = "macos")]
    fn set_edited(&mut self, edited: bool) {
        use winit::platform::macos::WindowExtMacOS as _;
        self.0.window.set_document_edited(edited)
    }
    #[cfg(target_os = "macos")]
    fn set_document_path(&self, _path: Option<&std::path::Path>) {}
    #[cfg(target_os = "macos")]
    fn toggle_simple_fullscreen(&self) {
        use winit::platform::macos::WindowExtMacOS as _;
        self.0
            .window
            .set_simple_fullscreen(!self.is_simple_fullscreen());
    }
    #[cfg(target_os = "macos")]
    fn is_simple_fullscreen(&self) -> bool {
        use winit::platform::macos::WindowExtMacOS as _;
        self.0.window.simple_fullscreen()
    }
    #[cfg(target_os = "macos")]
    fn set_traffic_light_position(&self, _position: Point<Pixels>) {}
    #[cfg(target_os = "macos")]
    fn show_character_palette(&self) {}
    #[cfg(target_os = "macos")]
    fn tabbed_windows(&self) -> Option<Vec<gpui::SystemWindowTab>> {
        None
    }
    #[cfg(target_os = "macos")]
    fn tab_bar_visible(&self) -> bool {
        false
    }
    #[cfg(target_os = "macos")]
    fn on_move_tab_to_new_window(&self, _callback: Box<dyn FnMut()>) {}
    #[cfg(target_os = "macos")]
    fn on_merge_all_windows(&self, _callback: Box<dyn FnMut()>) {}
    #[cfg(target_os = "macos")]
    fn on_select_previous_tab(&self, _callback: Box<dyn FnMut()>) {}
    #[cfg(target_os = "macos")]
    fn on_select_next_tab(&self, _callback: Box<dyn FnMut()>) {}
    #[cfg(target_os = "macos")]
    fn on_toggle_tab_bar(&self, _callback: Box<dyn FnMut()>) {}
    #[cfg(target_os = "macos")]
    fn merge_all_windows(&self) {}
    #[cfg(target_os = "macos")]
    fn move_tab_to_new_window(&self) {}
    #[cfg(target_os = "macos")]
    fn toggle_window_tab_overview(&self) {}
    #[cfg(target_os = "macos")]
    fn set_tabbing_identifier(&self, identifier: Option<String>) {
        use winit::platform::macos::WindowExtMacOS as _;
        self.0
            .window
            .set_tabbing_identifier(identifier.as_deref().unwrap_or_default());
    }

    fn window_decorations(&self) -> Decorations {
        if self.0.window.is_decorated() {
            Decorations::Server
        } else {
            Decorations::Client {
                tiling: Tiling::default(),
            }
        }
    }

    fn show_window_menu(&self, position: Point<Pixels>) {
        self.0.window.show_window_menu(LogicalPosition::new(
            f32::from(position.x),
            f32::from(position.y),
        ));
    }

    fn start_window_move(&self) {
        self.0.window.drag_window().ok();
    }

    fn start_window_resize(&self, edge: ResizeEdge) {
        self.0
            .window
            .drag_resize_window(events::resize_direction(edge))
            .ok();
    }

    fn update_ime_position(&self, bounds: Bounds<Pixels>) {
        self.0.window.set_ime_cursor_area(
            LogicalPosition::new(f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
            LogicalSize::new(f32::from(bounds.size.width), f32::from(bounds.size.height)),
        );
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.0.state.borrow().renderer.gpu_specs()
    }
}
