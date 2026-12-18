use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    path::{Path, PathBuf},
    ptr,
    rc::{Rc, Weak},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow};
use futures::{
    StreamExt as _,
    channel::{mpsc, oneshot},
};
use gpui::{
    Action, AnyWindowHandle, ClipboardItem, CursorStyle, ForegroundExecutor, PathPromptOptions,
    Platform, PlatformDisplay, PlatformKeyboardLayout, PlatformTextSystem, PlatformWindow,
    PowerMode, PriorityQueueReceiver, RunnableVariant, Task, ThermalState, WindowAppearance,
    WindowParams,
};
#[cfg(any(target_os = "windows", target_os = "macos"))]
use gpui::{Keymap, Menu, MenuItem};
use gpui_renderer_wgpu::{CosmicTextSystem, GpuContext};
use std::collections::HashMap;
use winit::{
    application::ApplicationHandler,
    event::{StartCause, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::{Theme, WindowId},
};

use crate::{
    dispatcher::{MainThreadWaker, WakeUp, WinitDispatcher, run_runnable},
    display::WinitDisplay,
    window::{WindowInner, WinitWindow},
};

/// How long one pass may spend running main-thread tasks before yielding to
/// the event loop so input and redraws are not starved.
const MAIN_QUEUE_BUDGET: Duration = Duration::from_millis(8);

#[cfg(target_os = "windows")]
const SYSTEM_UI_FONT: &str = "Segoe UI";
#[cfg(target_vendor = "apple")]
const SYSTEM_UI_FONT: &str = "Helvetica Neue";
#[cfg(not(any(target_os = "windows", target_vendor = "apple")))]
const SYSTEM_UI_FONT: &str = "IBM Plex Sans";

thread_local! {
    /// The event loop currently dispatching to [`EventHandler`], valid only
    /// for the duration of that dispatch. winit 0.30 creates windows and
    /// enumerates monitors through `&ActiveEventLoop`, which GPUI code reaches
    /// only indirectly (runnables, input callbacks) while a dispatch is on the
    /// stack.
    static ACTIVE_EVENT_LOOP: Cell<*const ActiveEventLoop> = const { Cell::new(ptr::null()) };

    /// The platform on this thread, for OS callbacks that carry no context of
    /// their own, such as Objective-C methods and window subclasses.
    static CURRENT_PLATFORM: RefCell<Weak<PlatformInner>> = const { RefCell::new(Weak::new()) };
}

/// Publishes `event_loop` to [`with_active_event_loop`] until dropped.
struct ActiveEventLoopScope(*const ActiveEventLoop);

impl ActiveEventLoopScope {
    fn enter(event_loop: &ActiveEventLoop) -> Self {
        Self(ACTIVE_EVENT_LOOP.with(|active| active.replace(event_loop)))
    }
}

impl Drop for ActiveEventLoopScope {
    fn drop(&mut self) {
        ACTIVE_EVENT_LOOP.with(|active| active.set(self.0));
    }
}

/// Runs `f` with the event loop that is currently dispatching on this
/// thread, or returns `None` outside of [`Platform::run`].
pub(crate) fn with_active_event_loop<R>(f: impl FnOnce(&ActiveEventLoop) -> R) -> Option<R> {
    let event_loop = ACTIVE_EVENT_LOOP.with(Cell::get);
    // SAFETY: the pointer is only non-null while an `ActiveEventLoopScope`
    // borrowing the event loop is alive further up this thread's stack.
    unsafe { event_loop.as_ref() }.map(f)
}

/// The platform created on this thread, if it is still alive.
#[cfg_attr(
    not(any(target_os = "windows", target_os = "macos")),
    expect(dead_code, reason = "only Win32 and AppKit callbacks lack context")
)]
pub(crate) fn current_platform() -> Option<Rc<PlatformInner>> {
    CURRENT_PLATFORM.with_borrow(Weak::upgrade)
}

/// A system power transition, forwarded from an OS callback to the
/// foreground executor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PowerEvent {
    Sleep,
    Wake,
    #[cfg_attr(
        not(target_os = "windows"),
        expect(
            dead_code,
            reason = "macOS reads the mode directly; Linux can't report it"
        )
    )]
    PowerMode(PowerMode),
}

/// A GPUI [`Platform`] that runs on any OS supported by winit and wgpu.
///
/// Windows are rendered by [`gpui_renderer_wgpu::WgpuRenderer`] and text is shaped by
/// [`CosmicTextSystem`] using the system's fonts.
pub struct WinitPlatform {
    inner: Rc<PlatformInner>,
}

pub(crate) struct PlatformInner {
    pub(crate) foreground_executor: ForegroundExecutor,
    text_system: Arc<dyn PlatformTextSystem>,
    event_loop: RefCell<Option<EventLoop<WakeUp>>>,
    main_receiver: RefCell<PriorityQueueReceiver<RunnableVariant>>,
    waker: Arc<MainThreadWaker>,
    windows: RefCell<HashMap<WindowId, Weak<WindowInner>>>,
    pub(crate) active_window: Cell<Option<AnyWindowHandle>>,
    pub(crate) gpu_context: GpuContext,
    cursor_style: Cell<CursorStyle>,
    pub(crate) appearance: Cell<Option<WindowAppearance>>,
    cursor_hidden: Cell<bool>,
    quit_requested: Cell<bool>,
    callbacks: RefCell<PlatformCallbacks>,
    power_sender: mpsc::UnboundedSender<PowerEvent>,
    power_mode: Cell<PowerMode>,
    /// OS registrations and tasks that deliver events until the platform drops.
    listeners: RefCell<Vec<Box<dyn std::any::Any>>>,
    sleep_listener_started: Cell<bool>,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    menus: RefCell<Menus>,
    #[cfg(target_os = "windows")]
    window_menu_bars: Cell<bool>,
    #[cfg(target_os = "windows")]
    jump_list: RefCell<JumpList>,
    #[cfg(all(feature = "clipboard", desktop))]
    clipboard: RefCell<Option<clipboard::Clipboard>>,
}

#[derive(Default)]
struct PlatformCallbacks {
    displays_changed: Option<Box<dyn FnMut()>>,
    quit: Option<Box<dyn FnMut() -> bool>>,
    reopen: Option<Box<dyn FnMut()>>,
    open_urls: Option<Box<dyn FnMut(Vec<String>)>>,
    app_menu_action: Option<Box<dyn FnMut(&dyn Action)>>,
    will_open_app_menu: Option<Box<dyn FnMut()>>,
    validate_app_menu_command:
        Option<Box<dyn FnMut(&dyn Action) -> Option<gpui::MenuCommandState>>>,
    keyboard_layout_change: Option<Box<dyn FnMut()>>,
    system_sleep: Option<Box<dyn FnMut()>>,
    system_wake: Option<Box<dyn FnMut()>>,
    power_mode_change: Option<Box<dyn FnMut()>>,
    #[cfg(target_os = "macos")]
    thermal: Option<gpui_platform_apple::process_info::ProcessInfoObserver>,
    #[cfg(target_os = "macos")]
    power: Option<gpui_platform_apple::process_info::ProcessInfoObserver>,
}

/// The installed native menus. Their items dispatch through the
/// application's menu callbacks.
#[cfg(any(target_os = "windows", target_os = "macos"))]
#[derive(Default)]
struct Menus {
    bar: Option<crate::menus::NativeMenu>,
    #[cfg(target_os = "macos")]
    dock: Option<crate::menus::NativeMenu>,
    events: Option<Task<()>>,
}

/// The taskbar jump list's dock menu actions and recent workspaces.
#[cfg(target_os = "windows")]
#[derive(Default)]
struct JumpList {
    actions: Vec<Box<dyn Action>>,
    recent_workspaces: Arc<[smallvec::SmallVec<[PathBuf; 2]>]>,
}

impl Default for WinitPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl WinitPlatform {
    /// Creates the platform and its winit event loop.
    ///
    /// Must be called on the main thread. Panics if the event loop cannot be
    /// created, for example when no display server is reachable; use
    /// [`WinitPlatform::try_new`] to handle that case.
    pub fn new() -> Self {
        Self::try_new().expect("failed to create the winit event loop")
    }

    /// Creates the platform and its winit event loop, returning an error when
    /// no display server is reachable.
    pub fn try_new() -> Result<Self> {
        let event_loop = EventLoop::<WakeUp>::with_user_event()
            .build()
            .context("failed to create the winit event loop")?;
        event_loop.set_control_flow(ControlFlow::Wait);
        let waker = Arc::new(MainThreadWaker::new(event_loop.create_proxy()));
        let (dispatcher, main_receiver) = WinitDispatcher::new(waker.clone());
        let dispatcher = Arc::new(dispatcher);
        let text_system: Arc<dyn PlatformTextSystem> =
            Arc::new(CosmicTextSystem::new(SYSTEM_UI_FONT));
        let (power_sender, mut power_events) = mpsc::unbounded();

        let inner = Rc::new(PlatformInner {
            foreground_executor: ForegroundExecutor::new(dispatcher),
            text_system,
            event_loop: RefCell::new(Some(event_loop)),
            main_receiver: RefCell::new(main_receiver),
            waker,
            windows: RefCell::default(),
            active_window: Cell::new(None),
            gpu_context: Rc::new(RefCell::new(None)),
            cursor_style: Cell::new(CursorStyle::Arrow),
            appearance: Cell::new(None),
            cursor_hidden: Cell::new(false),
            quit_requested: Cell::new(false),
            callbacks: RefCell::default(),
            power_sender,
            power_mode: Cell::new(PowerMode::Unknown),
            listeners: RefCell::default(),
            sleep_listener_started: Cell::new(false),
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            menus: RefCell::default(),
            #[cfg(target_os = "windows")]
            window_menu_bars: Cell::new(false),
            #[cfg(target_os = "windows")]
            jump_list: RefCell::default(),
            #[cfg(all(feature = "clipboard", desktop))]
            clipboard: RefCell::new(None),
        });
        CURRENT_PLATFORM.with_borrow_mut(|current| *current = Rc::downgrade(&inner));

        let weak = Rc::downgrade(&inner);
        let power_task = inner.foreground_executor.spawn(async move {
            while let Some(event) = power_events.next().await {
                let Some(platform) = weak.upgrade() else {
                    break;
                };
                match event {
                    PowerEvent::Sleep => platform.run_callback(|c| &mut c.system_sleep),
                    PowerEvent::Wake => platform.run_callback(|c| &mut c.system_wake),
                    PowerEvent::PowerMode(mode) => {
                        if platform.power_mode.replace(mode) != mode {
                            platform.run_callback(|c| &mut c.power_mode_change);
                        }
                    }
                }
            }
        });
        inner.listeners.borrow_mut().push(Box::new(power_task));
        // Windows reports the battery saver state as soon as this registers,
        // like the native backend, which also listens from startup.
        #[cfg(target_os = "windows")]
        {
            let notifications =
                crate::win32::PowerNotifications::register(inner.power_sender.clone());
            inner.listeners.borrow_mut().push(Box::new(notifications));
            inner.sleep_listener_started.set(true);
        }
        // winit installs its application delegate when the event loop is
        // built, so it can be extended now, before launch events arrive.
        #[cfg(target_os = "macos")]
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            crate::appkit::extend_application_delegate(mtm);
        }
        Ok(Self { inner })
    }

    /// Gives each normal window a native menu bar on Windows, built from the
    /// menus passed to `App::set_menus`.
    ///
    /// The native Windows backend has no menu bar, so applications draw
    /// their own and this is off by default. macOS always shows the
    /// application menu, and Linux has none, so other platforms ignore it.
    #[must_use]
    pub fn with_window_menu_bars(self) -> Self {
        #[cfg(target_os = "windows")]
        self.inner.window_menu_bars.set(true);
        self
    }
}

impl PlatformInner {
    fn window(&self, id: WindowId) -> Option<Rc<WindowInner>> {
        let mut windows = self.windows.borrow_mut();
        let window = windows.get(&id)?.upgrade();
        if window.is_none() {
            windows.remove(&id);
        }
        window
    }

    pub(crate) fn live_windows(&self) -> Vec<Rc<WindowInner>> {
        let mut windows = self.windows.borrow_mut();
        windows.retain(|_, window| window.strong_count() > 0);
        windows.values().filter_map(Weak::upgrade).collect()
    }

    fn active_window_inner(&self) -> Option<Rc<WindowInner>> {
        let active = self.active_window.get()?;
        self.live_windows()
            .into_iter()
            .find(|window| window.handle == active)
    }

    pub(crate) fn register_window(&self, id: WindowId, window: &Rc<WindowInner>) {
        self.windows.borrow_mut().insert(id, Rc::downgrade(window));
        #[cfg(target_os = "windows")]
        if let Some(hwnd) = window.hwnd() {
            crate::win32::subclass_window(hwnd);
            if self.window_menu_bars.get()
                && window.wants_menu_bar
                && let Some(bar) = self.menus.borrow().bar.as_ref()
            {
                // SAFETY: the live winit window owns this HWND on this thread.
                if let Err(error) = unsafe { bar.menu.init_for_hwnd(hwnd) } {
                    log::error!("failed to attach the menu bar: {error}");
                }
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(window) = window.ns_window() {
            crate::appkit::observe_tab_commands(&window);
        }
    }

    pub(crate) fn cursor_style(&self) -> CursorStyle {
        self.cursor_style.get()
    }

    /// Restores the cursor hidden by `hide_cursor_until_mouse_moves`.
    pub(crate) fn show_cursor(&self) {
        if self.cursor_hidden.replace(false) {
            for window in self.live_windows() {
                window.window.set_cursor_visible(true);
            }
        }
    }

    pub(crate) fn system_appearance(&self) -> WindowAppearance {
        if let Some(appearance) = self.appearance.get() {
            return appearance;
        }
        let theme = with_active_event_loop(|event_loop| event_loop.system_theme())
            .flatten()
            .or_else(|| {
                self.live_windows()
                    .first()
                    .and_then(|window| window.window.theme())
            });
        appearance(theme)
    }

    /// Takes the callback out of its slot while it runs, so it can call back
    /// into the platform (or replace itself) without a `RefCell` conflict.
    fn run_callback(&self, slot: impl Fn(&mut PlatformCallbacks) -> &mut Option<Box<dyn FnMut()>>) {
        let Some(mut callback) = slot(&mut self.callbacks.borrow_mut()).take() else {
            return;
        };
        callback();
        slot(&mut self.callbacks.borrow_mut()).get_or_insert(callback);
    }

    /// Runs a platform callback on the foreground executor, outside of the
    /// OS callback that reported the event.
    fn defer_callback(
        self: &Rc<Self>,
        slot: impl Fn(&mut PlatformCallbacks) -> &mut Option<Box<dyn FnMut()>> + 'static,
    ) {
        let weak = Rc::downgrade(self);
        self.foreground_executor
            .spawn(async move {
                if let Some(platform) = weak.upgrade() {
                    platform.run_callback(slot);
                }
            })
            .detach();
    }

    #[cfg_attr(
        not(target_os = "windows"),
        expect(dead_code, reason = "only Win32 reports layout changes")
    )]
    pub(crate) fn keyboard_layout_changed(self: &Rc<Self>) {
        self.defer_callback(|c| &mut c.keyboard_layout_change);
    }

    /// Prepares the native menus to show: revalidates every item now, so
    /// they show current state, and defers the application's will-open
    /// callback. Validation only reads app state and backs off while the app
    /// is busy, as it does for the native backend's AppKit hook.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub(crate) fn menu_will_open(self: &Rc<Self>) {
        self.defer_callback(|c| &mut c.will_open_app_menu);
        let Some(mut validate) = self.callbacks.borrow_mut().validate_app_menu_command.take()
        else {
            return;
        };
        if let Ok(menus) = self.menus.try_borrow() {
            if let Some(bar) = &menus.bar {
                bar.revalidate(&mut validate);
            }
            #[cfg(target_os = "macos")]
            if let Some(dock) = &menus.dock {
                dock.revalidate(&mut validate);
            }
        }
        self.callbacks
            .borrow_mut()
            .validate_app_menu_command
            .get_or_insert(validate);
    }

    /// Dispatches a menu or jump list action like the native backends:
    /// validated first, and dropped when the application can't handle it.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn dispatch_menu_action(&self, action: &dyn Action) {
        let mut validate = self.callbacks.borrow_mut().validate_app_menu_command.take();
        let enabled = validate
            .as_mut()
            .and_then(|validate| validate(action))
            .is_none_or(|state| state.enabled);
        if let Some(validate) = validate {
            self.callbacks
                .borrow_mut()
                .validate_app_menu_command
                .get_or_insert(validate);
        }
        if !enabled {
            return;
        }
        let callback = self.callbacks.borrow_mut().app_menu_action.take();
        if let Some(mut callback) = callback {
            callback(action);
            self.callbacks
                .borrow_mut()
                .app_menu_action
                .get_or_insert(callback);
        }
    }

    /// Starts delivering `muda` menu events to the foreground executor.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn listen_for_menu_events(self: &Rc<Self>) {
        if self.menus.borrow().events.is_some() {
            return;
        }
        let (sender, mut events) = mpsc::unbounded();
        muda::MenuEvent::set_event_handler(Some(Arc::new(move |event: muda::MenuEvent| {
            sender.unbounded_send(event.id).ok();
        })));
        let weak = Rc::downgrade(self);
        let task = self.foreground_executor.spawn(async move {
            while let Some(id) = events.next().await {
                let Some(platform) = weak.upgrade() else {
                    break;
                };
                let action = {
                    let menus = platform.menus.borrow();
                    let action = menus.bar.as_ref().and_then(|bar| bar.action(&id));
                    #[cfg(target_os = "macos")]
                    let action =
                        action.or_else(|| menus.dock.as_ref().and_then(|dock| dock.action(&id)));
                    action
                };
                if let Some(action) = action {
                    platform.dispatch_menu_action(action.as_ref());
                }
            }
        });
        self.menus.borrow_mut().events = Some(task);
        #[cfg(target_os = "macos")]
        {
            let center = objc2_foundation::NSNotificationCenter::defaultCenter();
            // SAFETY: AppKit's notification name is a valid static string.
            let name = unsafe { objc2_app_kit::NSMenuDidBeginTrackingNotification };
            let observer = crate::appkit::NotificationObserver::new(center, name, || {
                if let Some(platform) = current_platform() {
                    platform.menu_will_open();
                }
            });
            self.listeners.borrow_mut().push(Box::new(observer));
        }
    }

    /// The dock menu AppKit asks the application delegate for.
    #[cfg(target_os = "macos")]
    pub(crate) fn dock_menu(&self) -> Option<*mut std::ffi::c_void> {
        use muda::ContextMenu as _;
        let menus = self.menus.try_borrow().ok()?;
        Some(menus.dock.as_ref()?.menu.ns_menu())
    }

    /// Runs the reopen callback after AppKit asks the application to reopen,
    /// for example when its dock icon is clicked.
    #[cfg(target_os = "macos")]
    pub(crate) fn reopen(self: &Rc<Self>) {
        self.defer_callback(|c| &mut c.reopen);
    }

    /// Passes URLs AppKit asked the application to open to the app.
    #[cfg(target_os = "macos")]
    pub(crate) fn open_urls(self: &Rc<Self>, urls: Vec<String>) {
        let weak = Rc::downgrade(self);
        self.foreground_executor
            .spawn(async move {
                let Some(platform) = weak.upgrade() else {
                    return;
                };
                let callback = platform.callbacks.borrow_mut().open_urls.take();
                if let Some(mut callback) = callback {
                    callback(urls);
                    platform
                        .callbacks
                        .borrow_mut()
                        .open_urls
                        .get_or_insert(callback);
                }
            })
            .detach();
    }

    /// Delivers an AppKit tab command to the window it was sent to.
    #[cfg(target_os = "macos")]
    pub(crate) fn window_tab_command(
        &self,
        ns_window: *const objc2_app_kit::NSWindow,
        command: crate::window::TabCommand,
    ) {
        let window = self.live_windows().into_iter().find(|window| {
            window
                .ns_window()
                .is_some_and(|native| ptr::eq(&*native, ns_window))
        });
        if let Some(window) = window {
            window.defer_tab_command(command);
        }
    }

    /// Starts reporting system sleep and wake, once.
    fn listen_for_sleep(&self) {
        if self.sleep_listener_started.replace(true) {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            use objc2_app_kit::{
                NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceWillSleepNotification,
            };
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            // SAFETY: AppKit's notification names are valid static strings.
            let events = unsafe {
                [
                    (NSWorkspaceWillSleepNotification, PowerEvent::Sleep),
                    (NSWorkspaceDidWakeNotification, PowerEvent::Wake),
                ]
            };
            for (name, event) in events {
                let sender = self.power_sender.clone();
                let observer =
                    crate::appkit::NotificationObserver::new(center.clone(), name, move || {
                        sender.unbounded_send(event).ok();
                    });
                self.listeners.borrow_mut().push(Box::new(observer));
            }
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            let sender = self.power_sender.clone();
            let task = self
                .foreground_executor
                .background_executor()
                .spawn(async move {
                    if let Err(error) = crate::freedesktop::listen_for_sleep(sender).await {
                        log::debug!("failed to listen for system sleep and wake: {error:?}");
                    }
                });
            self.listeners.borrow_mut().push(Box::new(task));
        }
    }

    fn drain_main_queue(&self) {
        self.waker.clear();
        let deadline = Instant::now() + MAIN_QUEUE_BUDGET;
        loop {
            let next = self.main_receiver.borrow_mut().try_pop();
            let Ok(Some(runnable)) = next else {
                break;
            };
            run_runnable(runnable);
            if Instant::now() >= deadline {
                self.waker.wake();
                break;
            }
        }
    }
}

pub(crate) fn appearance(theme: Option<Theme>) -> WindowAppearance {
    match theme {
        Some(Theme::Dark) => WindowAppearance::Dark,
        Some(Theme::Light) | None => WindowAppearance::Light,
    }
}

/// Receives winit events and forwards them to the platform and its windows.
struct EventHandler {
    monitors: Option<
        Vec<(
            Option<String>,
            winit::dpi::PhysicalPosition<i32>,
            winit::dpi::PhysicalSize<u32>,
            f64,
        )>,
    >,
    platform: Rc<PlatformInner>,
    on_finish_launching: Option<Box<dyn FnOnce()>>,
}

impl EventHandler {
    fn finish_launching(&mut self) {
        if let Some(on_finish_launching) = self.on_finish_launching.take() {
            on_finish_launching();
        }
    }
}

impl ApplicationHandler<WakeUp> for EventHandler {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        // Desktop platforms deliver `Init` before `resumed`; launching here
        // lets the app open windows as early as possible.
        if cause == StartCause::Init && !cfg!(target_os = "android") {
            let _scope = ActiveEventLoopScope::enter(event_loop);
            self.finish_launching();
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let _scope = ActiveEventLoopScope::enter(event_loop);
        self.finish_launching();
        self.platform.drain_main_queue();
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _event: WakeUp) {
        let _scope = ActiveEventLoopScope::enter(event_loop);
        self.platform.drain_main_queue();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let _scope = ActiveEventLoopScope::enter(event_loop);
        if let Some(window) = self.platform.window(id) {
            if matches!(event, WindowEvent::CursorMoved { .. }) {
                self.platform.show_cursor();
            }
            let window = Rc::downgrade(&window);
            self.platform
                .foreground_executor
                .spawn(async move {
                    if let Some(window) = window.upgrade() {
                        window.handle_event(event);
                    }
                })
                .detach();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let _scope = ActiveEventLoopScope::enter(event_loop);
        self.platform.drain_main_queue();
        if self.platform.callbacks.borrow().displays_changed.is_some() {
            let monitors = event_loop
                .available_monitors()
                .map(|m| (m.name(), m.position(), m.size(), m.scale_factor()))
                .collect::<Vec<_>>();
            if self.monitors.as_ref().is_some_and(|last| last != &monitors) {
                self.platform.defer_callback(|c| &mut c.displays_changed);
            }
            self.monitors = Some(monitors);
        }
        for window in self.platform.live_windows() {
            window.flush_file_drag();
        }
        if self.platform.quit_requested.get() {
            event_loop.exit();
        }
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        let _scope = ActiveEventLoopScope::enter(event_loop);
        let quit = self.platform.callbacks.borrow_mut().quit.take();
        if let Some(mut quit) = quit {
            quit();
        }
    }
}

impl Platform for WinitPlatform {
    fn platform_info(&self) -> gpui::PlatformInfo {
        use gpui::OperatingSystem;
        let os = cfg_select! {
            target_os = "windows" => OperatingSystem::Windows,
            target_os = "linux" => OperatingSystem::Linux,
            target_os = "freebsd" => OperatingSystem::FreeBsd,
            target_os = "macos" => OperatingSystem::Mac,
            target_os = "ios" => OperatingSystem::Ios,
            target_os = "android" => OperatingSystem::Android,
            _ => OperatingSystem::Unknown,
        };
        gpui::PlatformInfo {
            os,
            target: gpui::PlatformTarget::Native,
        }
    }

    fn foreground_executor(&self) -> ForegroundExecutor {
        self.inner.foreground_executor.clone()
    }

    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.inner.text_system.clone()
    }

    fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
        let event_loop = self
            .inner
            .event_loop
            .borrow_mut()
            .take()
            .expect("WinitPlatform::run can only be called once");
        let mut handler = EventHandler {
            monitors: None,
            platform: self.inner.clone(),
            on_finish_launching: Some(on_finish_launching),
        };
        if let Err(error) = event_loop.run_app(&mut handler) {
            log::error!("winit event loop failed: {error}");
        }
    }

    fn quit(&self) {
        self.inner.quit_requested.set(true);
        if with_active_event_loop(ActiveEventLoop::exit).is_none() {
            self.inner.waker.wake();
        }
    }

    fn restart(&self, binary_path: Option<PathBuf>, arguments: Vec<OsString>) {
        let binary_path = match binary_path.map_or_else(std::env::current_exe, Ok) {
            Ok(path) => path,
            Err(error) => {
                log::error!("failed to resolve the executable to restart: {error}");
                return;
            }
        };
        if let Err(error) = async_process::Command::new(&binary_path)
            .args(arguments)
            .spawn()
        {
            log::error!("failed to restart {}: {error}", binary_path.display());
            return;
        }
        self.quit();
    }

    fn activate(&self, _ignoring_other_apps: bool) {
        let window = self
            .inner
            .active_window_inner()
            .or_else(|| self.inner.live_windows().into_iter().next());
        if let Some(window) = window {
            window.window.focus_window();
        }
    }

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        with_active_event_loop(|event_loop| {
            event_loop
                .available_monitors()
                .map(|monitor| Rc::new(WinitDisplay::new(monitor)) as Rc<dyn PlatformDisplay>)
                .collect()
        })
        .unwrap_or_default()
    }

    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        with_active_event_loop(|event_loop| {
            event_loop
                .primary_monitor()
                .or_else(|| event_loop.available_monitors().next())
        })
        .flatten()
        .map(|monitor| Rc::new(WinitDisplay::new(monitor)) as Rc<dyn PlatformDisplay>)
    }

    fn on_displays_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().displays_changed = Some(callback);
    }

    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.inner.active_window.get()
    }

    #[cfg(target_os = "windows")]
    fn window_stack(&self) -> Option<Vec<AnyWindowHandle>> {
        let windows = self.inner.live_windows();
        Some(
            crate::win32::window_stack()
                .into_iter()
                .filter_map(|hwnd| {
                    windows
                        .iter()
                        .find(|window| window.hwnd() == Some(hwnd))
                        .map(|window| window.handle)
                })
                .collect(),
        )
    }

    #[cfg(target_os = "macos")]
    fn window_stack(&self) -> Option<Vec<AnyWindowHandle>> {
        let mtm = objc2::MainThreadMarker::new()?;
        let application = objc2_app_kit::NSApplication::sharedApplication(mtm);
        // SAFETY: `orderedWindows` returns the application's windows front to back.
        let ordered: objc2::rc::Retained<objc2_foundation::NSArray<objc2_app_kit::NSWindow>> =
            unsafe { objc2::msg_send![&application, orderedWindows] };
        let windows = self.inner.live_windows();
        Some(
            ordered
                .iter()
                .filter_map(|native| {
                    windows
                        .iter()
                        .find(|window| {
                            window
                                .ns_window()
                                .is_some_and(|ours| ptr::eq(&*ours, &*native))
                        })
                        .map(|window| window.handle)
                })
                .collect(),
        )
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        let window = with_active_event_loop(|event_loop| {
            WinitWindow::new(handle, params, event_loop, &self.inner)
        })
        .ok_or_else(|| anyhow!("windows can only be opened while the application is running"))??;
        Ok(Box::new(window))
    }

    fn window_appearance(&self) -> WindowAppearance {
        self.inner.system_appearance()
    }

    fn set_window_appearance(&self, appearance: Option<WindowAppearance>) {
        self.inner.appearance.set(appearance);
        let theme = appearance.map(|appearance| match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Theme::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => Theme::Light,
        });
        for window in self.inner.live_windows() {
            window.window.set_theme(theme);
            window.window.request_redraw();
        }
    }

    #[cfg(target_os = "windows")]
    fn text_scale_factor(&self) -> f32 {
        windows::UI::ViewManagement::UISettings::new()
            .and_then(|settings| settings.TextScaleFactor())
            .map_or(1.0, |factor| factor as f32)
    }

    #[cfg(target_os = "windows")]
    fn on_text_scale_factor_change(&self, mut callback: Box<dyn FnMut()>) {
        use windows::{Foundation::TypedEventHandler, UI::ViewManagement::UISettings};
        let Ok(settings) = UISettings::new() else {
            return;
        };
        let (sender, mut changes) = mpsc::unbounded();
        let handler = TypedEventHandler::new(move |_, _| {
            sender.unbounded_send(()).ok();
            Ok(())
        });
        let Ok(token) = settings.TextScaleFactorChanged(&handler) else {
            return;
        };
        let task = self.inner.foreground_executor.spawn(async move {
            while changes.next().await.is_some() {
                callback();
            }
        });
        // The settings object raises the event only while it is alive.
        let registration = gpui_util::defer(move || {
            settings.RemoveTextScaleFactorChanged(token).ok();
        });
        self.inner.listeners.borrow_mut().extend([
            Box::new(task) as Box<dyn std::any::Any>,
            Box::new(registration),
        ]);
    }

    fn open_url(&self, url: &str) {
        if !url.is_empty() {
            open_with_system(url);
        }
    }

    fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>) {
        self.inner.callbacks.borrow_mut().open_urls = Some(callback);
    }

    #[cfg(target_os = "macos")]
    fn register_url_scheme(&self, scheme: &str) -> Task<Result<()>> {
        use block2::RcBlock;
        use objc2_app_kit::NSWorkspace;
        use objc2_foundation::{NSBundle, NSError, NSObjectProtocol as _, NSString};

        let workspace = NSWorkspace::sharedWorkspace();
        if !workspace.respondsToSelector(objc2::sel!(
            setDefaultApplicationAtURL:toOpenURLsWithScheme:completionHandler:
        )) {
            return Task::ready(Err(anyhow!(
                "macOS 12.0 or later is required to register URL schemes"
            )));
        }
        let Some(bundle_id) = NSBundle::mainBundle().bundleIdentifier() else {
            return Task::ready(Err(anyhow!("Can only register URL scheme in bundled apps")));
        };
        let Some(app) = workspace.URLForApplicationWithBundleIdentifier(&bundle_id) else {
            return Task::ready(Err(anyhow!(
                "Cannot register URL scheme until app is installed"
            )));
        };
        let (done_tx, done_rx) = oneshot::channel();
        let done_tx = Cell::new(Some(done_tx));
        let handler = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: AppKit passes a valid error or null.
            let result = match unsafe { error.as_ref() } {
                Some(error) => Err(anyhow!(
                    "Failed to register: {}",
                    error.localizedDescription()
                )),
                None => Ok(()),
            };
            if let Some(done_tx) = done_tx.take() {
                done_tx.send(result).ok();
            }
        });
        workspace.setDefaultApplicationAtURL_toOpenURLsWithScheme_completionHandler(
            &app,
            &NSString::from_str(scheme),
            Some(&handler),
        );
        self.inner
            .foreground_executor
            .spawn(async move { done_rx.await? })
    }

    #[cfg(not(target_os = "macos"))]
    fn register_url_scheme(&self, _url: &str) -> Task<Result<()>> {
        // Neither native backend registers schemes on Windows or Linux.
        Task::ready(Err(anyhow!("register_url_scheme unimplemented")))
    }

    fn prompt_for_paths(
        &self,
        options: PathPromptOptions,
    ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        let (tx, rx) = oneshot::channel();
        #[cfg(all(feature = "file-dialogs", desktop))]
        {
            let mut dialog = rfd::AsyncFileDialog::new();
            if let Some(prompt) = &options.prompt {
                dialog = dialog.set_title(prompt.to_string());
            }
            // Modal to the active window, like the native backends.
            if let Some(window) = self.inner.active_window_inner() {
                dialog = dialog.set_parent(&*window.window);
            }
            self.inner
                .foreground_executor
                .spawn(async move {
                    let pick_directories = options.directories && !options.files;
                    let handles = match (pick_directories, options.multiple) {
                        (true, true) => dialog.pick_folders().await,
                        (true, false) => dialog.pick_folder().await.map(|handle| vec![handle]),
                        (false, true) => dialog.pick_files().await,
                        (false, false) => dialog.pick_file().await.map(|handle| vec![handle]),
                    };
                    let paths = handles.map(|handles| {
                        handles
                            .into_iter()
                            .map(|handle| handle.path().to_path_buf())
                            .collect()
                    });
                    tx.send(Ok(paths)).ok();
                })
                .detach();
        }
        #[cfg(not(all(feature = "file-dialogs", desktop)))]
        {
            let _ = options;
            tx.send(Err(anyhow!(
                "file dialogs require the `file-dialogs` feature of gpui_winit"
            )))
            .ok();
        }
        rx
    }

    fn prompt_for_new_path(
        &self,
        directory: &Path,
        suggested_name: Option<&str>,
    ) -> oneshot::Receiver<Result<Option<PathBuf>>> {
        let (tx, rx) = oneshot::channel();
        #[cfg(all(feature = "file-dialogs", desktop))]
        {
            let mut dialog = rfd::AsyncFileDialog::new().set_directory(directory);
            if let Some(name) = suggested_name {
                dialog = dialog.set_file_name(name);
            }
            if let Some(window) = self.inner.active_window_inner() {
                dialog = dialog.set_parent(&*window.window);
            }
            self.inner
                .foreground_executor
                .spawn(async move {
                    let path = dialog
                        .save_file()
                        .await
                        .map(|handle| handle.path().to_path_buf());
                    tx.send(Ok(path)).ok();
                })
                .detach();
        }
        #[cfg(not(all(feature = "file-dialogs", desktop)))]
        {
            let _ = (directory, suggested_name);
            tx.send(Err(anyhow!(
                "file dialogs require the `file-dialogs` feature of gpui_winit"
            )))
            .ok();
        }
        rx
    }

    fn can_select_mixed_files_and_dirs(&self) -> bool {
        false
    }

    fn reveal_path(&self, path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        let path = path.to_path_buf();
        // Selects the item in Explorer or Finder, as the native backends do.
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            #[cfg(target_os = "windows")]
            let mut command = {
                let mut select = OsString::from("/select,");
                select.push(&path);
                let mut command = async_process::Command::new("explorer.exe");
                command.arg(select);
                command
            };
            #[cfg(target_os = "macos")]
            let mut command = {
                let mut command = async_process::Command::new("open");
                command.arg("-R").arg(&path);
                command
            };
            if let Err(error) = command.spawn() {
                log::error!("failed to reveal {}: {error}", path.display());
            }
        }
        // The OpenURI portal selects the item where the file manager supports
        // it. Otherwise open the containing directory.
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        self.inner
            .foreground_executor
            .background_executor()
            .spawn(async move {
                if !crate::freedesktop::reveal_path(path.clone()).await {
                    open_with_system(if path.is_dir() {
                        &path
                    } else {
                        path.parent().unwrap_or(&path)
                    });
                }
            })
            .detach();
        #[cfg(not(any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        open_with_system(path.parent().unwrap_or(&path));
    }

    fn open_with_system(&self, path: &Path) {
        if !path.as_os_str().is_empty() {
            open_with_system(path);
        }
    }

    fn add_recent_document(&self, path: &Path) {
        #[cfg(target_os = "windows")]
        {
            if path.as_os_str().is_empty() || path.as_os_str().as_encoded_bytes().contains(&0) {
                return;
            }
            let path = path.to_owned();
            self.inner
                .foreground_executor
                .background_executor()
                .spawn_blocking(move || {
                    use gpui_util::ResultExt as _;
                    use windows::Win32::UI::Shell::{SHARD_PATHW, SHAddToRecentDocs};
                    let Some(path) = std::path::absolute(path).log_err() else {
                        return;
                    };
                    let path = windows::core::HSTRING::from(path.as_os_str());
                    // SAFETY: SHARD_PATHW takes a NUL-terminated UTF-16 path,
                    // which the HSTRING owns for the call. A null pointer
                    // would clear the history.
                    unsafe { SHAddToRecentDocs(SHARD_PATHW.0 as u32, Some(path.as_ptr().cast())) }
                })
                .detach();
        }
        #[cfg(target_os = "macos")]
        if let (Some(path), Some(mtm)) = (path.to_str(), objc2::MainThreadMarker::new()) {
            use objc2_app_kit::NSDocumentController;
            use objc2_foundation::{NSString, NSURL};
            NSDocumentController::sharedDocumentController(mtm)
                .noteNewRecentDocumentURL(&NSURL::fileURLWithPath(&NSString::from_str(path)));
        }
        // The native Linux backend keeps no recent documents either.
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let _ = path;
    }

    fn on_quit(&self, callback: Box<dyn FnMut() -> bool>) {
        self.inner.callbacks.borrow_mut().quit = Some(callback);
    }

    fn on_reopen(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().reopen = Some(callback);
    }

    fn on_system_sleep(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().system_sleep = Some(callback);
        self.inner.listen_for_sleep();
    }

    fn on_system_wake(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().system_wake = Some(callback);
        self.inner.listen_for_sleep();
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn install_menus(&self, menus: &[Menu], keymap: &Keymap) {
        let bar = (!menus.is_empty()).then(|| crate::menus::NativeMenu::bar(menus, keymap));
        #[cfg(target_os = "windows")]
        if self.inner.window_menu_bars.get() {
            let previous = self.inner.menus.borrow_mut().bar.take();
            for window in self.inner.live_windows() {
                let Some(hwnd) = window.hwnd().filter(|_| window.wants_menu_bar) else {
                    continue;
                };
                // SAFETY: the live winit window owns this HWND on this thread.
                unsafe {
                    if let Some(previous) = &previous {
                        previous.menu.remove_for_hwnd(hwnd).ok();
                    }
                    if let Some(bar) = &bar
                        && let Err(error) = bar.menu.init_for_hwnd(hwnd)
                    {
                        log::error!("failed to attach the menu bar: {error}");
                    }
                }
            }
        }
        #[cfg(target_os = "macos")]
        match &bar {
            Some(bar) => bar.menu.init_for_nsapp(),
            None => {
                if let Some(previous) = &self.inner.menus.borrow().bar {
                    previous.menu.remove_for_nsapp();
                }
            }
        }
        self.inner.menus.borrow_mut().bar = bar;
        self.inner.listen_for_menu_events();
    }

    #[cfg(target_os = "macos")]
    fn set_dock_menu(&self, menu: Vec<MenuItem>, keymap: &Keymap) {
        self.inner.menus.borrow_mut().dock = Some(crate::menus::NativeMenu::flat(&menu, keymap));
        self.inner.listen_for_menu_events();
    }

    #[cfg(target_os = "windows")]
    fn set_dock_menu(&self, menu: Vec<MenuItem>, _keymap: &Keymap) {
        self.rewrite_jump_list(menu, None).detach();
    }

    fn on_app_menu_action(&self, callback: Box<dyn FnMut(&dyn Action)>) {
        self.inner.callbacks.borrow_mut().app_menu_action = Some(callback);
    }

    fn on_will_open_app_menu(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().will_open_app_menu = Some(callback);
    }

    fn on_validate_app_menu_command(
        &self,
        callback: Box<dyn FnMut(&dyn Action) -> Option<gpui::MenuCommandState>>,
    ) {
        self.inner.callbacks.borrow_mut().validate_app_menu_command = Some(callback);
    }

    #[cfg(target_os = "macos")]
    fn thermal_state(&self) -> ThermalState {
        gpui_platform_apple::process_info::thermal_state()
    }

    #[cfg(target_os = "macos")]
    fn on_thermal_state_change(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().thermal =
            Some(gpui_platform_apple::process_info::observe_thermal_state(
                &self.inner.foreground_executor,
                callback,
            ));
    }

    // Like the native backends, only macOS reports thermal pressure.
    #[cfg(not(target_os = "macos"))]
    fn thermal_state(&self) -> ThermalState {
        ThermalState::Nominal
    }

    #[cfg(target_os = "macos")]
    fn prevent_app_nap(&self, reason: &str) -> gpui::ActivityGuard {
        gpui_platform_apple::AppleActivity::prevent_app_nap(reason)
    }

    #[cfg(not(target_os = "macos"))]
    fn prevent_app_nap(&self, _reason: &str) -> gpui::ActivityGuard {
        gpui::ActivityGuard::noop()
    }

    #[cfg(target_os = "macos")]
    fn prevent_idle_sleep(&self, reason: &str) -> Task<Result<gpui::ActivityGuard>> {
        Task::ready(Ok(gpui_platform_apple::AppleActivity::begin(
            reason,
            objc2_foundation::NSActivityOptions::UserInitiated,
        )))
    }

    #[cfg(target_os = "windows")]
    fn prevent_idle_sleep(&self, reason: &str) -> Task<Result<gpui::ActivityGuard>> {
        use windows::{
            Win32::{
                Foundation::CloseHandle,
                System::{
                    Power::{
                        PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired,
                        PowerSetRequest,
                    },
                    SystemServices::POWER_REQUEST_CONTEXT_VERSION,
                    Threading::{
                        POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
                    },
                },
            },
            core::PWSTR,
        };

        /// Clears the request when the guard drops.
        struct PowerRequest {
            handle: windows::Win32::Foundation::HANDLE,
            // Windows keeps a pointer to the reason until the handle closes.
            _reason: Vec<u16>,
        }
        // SAFETY: the handle is a process-wide kernel object, usable from any thread.
        unsafe impl Send for PowerRequest {}
        impl Drop for PowerRequest {
            fn drop(&mut self) {
                // SAFETY: the request exclusively owns the handle.
                unsafe {
                    PowerClearRequest(self.handle, PowerRequestSystemRequired).ok();
                    CloseHandle(self.handle).ok();
                }
            }
        }

        let mut reason = reason.encode_utf16().chain([0]).collect::<Vec<_>>();
        let context = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(reason.as_mut_ptr()),
            },
        };
        // SAFETY: the reason outlives the request, which `PowerRequest` closes.
        let request = unsafe { PowerCreateRequest(&context) }
            .context("Failed to create a Windows power request")
            .and_then(|handle| {
                let request = PowerRequest {
                    handle,
                    _reason: reason,
                };
                // SAFETY: the handle is a live power request.
                unsafe { PowerSetRequest(request.handle, PowerRequestSystemRequired) }
                    .context("Failed to set the Windows power request")?;
                Ok(request)
            });
        Task::ready(request.map(|request| gpui::ActivityGuard::new(move || drop(request))))
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn prevent_idle_sleep(&self, reason: &str) -> Task<Result<gpui::ActivityGuard>> {
        let executor = self.inner.foreground_executor.background_executor();
        executor.spawn(crate::freedesktop::inhibit_idle_sleep(
            reason.to_owned(),
            executor.clone(),
        ))
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd"
    )))]
    fn prevent_idle_sleep(&self, _reason: &str) -> Task<Result<gpui::ActivityGuard>> {
        Task::ready(Err(anyhow!("sleep inhibition unavailable on winit")))
    }

    #[cfg(target_os = "macos")]
    fn power_mode(&self) -> PowerMode {
        gpui_platform_apple::process_info::power_mode()
    }

    #[cfg(target_os = "macos")]
    fn on_power_mode_change(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().power =
            Some(gpui_platform_apple::process_info::observe_power_mode(
                &self.inner.foreground_executor,
                callback,
            ));
    }

    #[cfg(not(target_os = "macos"))]
    fn power_mode(&self) -> PowerMode {
        self.inner.power_mode.get()
    }

    #[cfg(not(target_os = "macos"))]
    fn on_power_mode_change(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().power_mode_change = Some(callback);
    }

    #[cfg(target_os = "windows")]
    fn set_app_identity(&self, identifier: &str, _name: &str) {
        let identifier = windows::core::HSTRING::from(identifier);
        // SAFETY: the HSTRING is NUL-terminated and outlives the call.
        if let Err(error) = unsafe {
            windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(
                windows::core::PCWSTR(identifier.as_ptr()),
            )
        } {
            log::warn!("failed to set the process AppUserModelID: {error}");
        }
    }

    fn compositor_name(&self) -> &'static str {
        "winit"
    }

    fn graphical_environment(&self) -> Option<gpui::GraphicalEnvironment> {
        Some(gpui::GraphicalEnvironment::detect())
    }

    fn app_path(&self) -> Result<PathBuf> {
        Ok(std::env::current_exe()?)
    }

    fn path_for_auxiliary_executable(&self, name: &str) -> Result<PathBuf> {
        gpui_util::sibling_executable(name)
    }

    fn set_cursor_style(&self, style: CursorStyle) {
        if self.inner.cursor_style.replace(style) == style {
            return;
        }
        let icon = crate::events::cursor_icon(style);
        for window in self.inner.live_windows() {
            window.window.set_cursor(icon);
        }
    }

    fn hide_cursor_until_mouse_moves(&self) {
        if self.inner.cursor_hidden.replace(true) {
            return;
        }
        for window in self.inner.live_windows() {
            window.window.set_cursor_visible(false);
        }
    }

    fn is_cursor_visible(&self) -> bool {
        !self.inner.cursor_hidden.get()
    }

    fn should_auto_hide_scrollbars(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            windows::UI::ViewManagement::UISettings::new()
                .and_then(|settings| settings.AutoHideScrollBars())
                .unwrap_or(false)
        }
        #[cfg(not(target_os = "windows"))]
        {
            cfg!(target_vendor = "apple")
        }
    }

    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        #[cfg(all(feature = "clipboard", desktop))]
        {
            clipboard::read(&self.inner.clipboard, clipboard::Kind::Clipboard)
        }
        #[cfg(not(all(feature = "clipboard", desktop)))]
        {
            None
        }
    }

    fn write_to_clipboard(&self, item: ClipboardItem) {
        #[cfg(all(feature = "clipboard", desktop))]
        clipboard::write(&self.inner.clipboard, clipboard::Kind::Clipboard, item);
        #[cfg(not(all(feature = "clipboard", desktop)))]
        let _ = item;
    }

    fn write_credentials(&self, key: &str, username: &str, password: &[u8]) -> Task<Result<()>> {
        self.inner
            .foreground_executor
            .background_executor()
            .spawn(crate::credentials::write(
                key.to_owned(),
                username.to_owned(),
                password.to_vec(),
            ))
    }

    fn write_credentials_if_not_exists(
        &self,
        key: &str,
        username: &str,
        password: &[u8],
    ) -> Task<Result<bool>> {
        self.inner.foreground_executor.background_executor().spawn(
            crate::credentials::write_if_not_exists(
                key.to_owned(),
                username.to_owned(),
                password.to_vec(),
            ),
        )
    }

    fn read_credentials(&self, key: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        self.inner
            .foreground_executor
            .background_executor()
            .spawn(crate::credentials::read(key.to_owned()))
    }

    fn delete_credentials(&self, key: &str) -> Task<Result<()>> {
        self.inner
            .foreground_executor
            .background_executor()
            .spawn(crate::credentials::delete(key.to_owned()))
    }

    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        #[cfg(target_os = "windows")]
        if let Some((id, name)) = crate::win32::keyboard_layout() {
            return Box::new(WinitKeyboardLayout { id, name });
        }
        Box::new(WinitKeyboardLayout {
            id: "unknown".into(),
            name: "Unknown".into(),
        })
    }

    fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().keyboard_layout_change = Some(callback);
    }

    #[cfg(target_os = "macos")]
    fn set_activation_policy(&self, policy: gpui::ActivationPolicy) {
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy as Policy};
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).setActivationPolicy(match policy {
                gpui::ActivationPolicy::Regular => Policy::Regular,
                gpui::ActivationPolicy::Accessory => Policy::Accessory,
            });
        }
    }

    #[cfg(target_os = "macos")]
    fn hide(&self) {
        use winit::platform::macos::ActiveEventLoopExtMacOS as _;
        with_active_event_loop(|event_loop| event_loop.hide_application());
    }

    #[cfg(target_os = "macos")]
    fn hide_other_apps(&self) {
        use winit::platform::macos::ActiveEventLoopExtMacOS as _;
        with_active_event_loop(|event_loop| event_loop.hide_other_applications());
    }

    #[cfg(target_os = "macos")]
    fn unhide_other_apps(&self) {
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            objc2_app_kit::NSApplication::sharedApplication(mtm).unhideAllApplications(None);
        }
    }

    #[cfg(target_os = "macos")]
    fn read_from_find_pasteboard(&self) -> Option<ClipboardItem> {
        use objc2_app_kit::{NSPasteboard, NSPasteboardNameFind, NSPasteboardTypeString};
        // SAFETY: AppKit's pasteboard names and types are valid static strings.
        let text = unsafe {
            NSPasteboard::pasteboardWithName(NSPasteboardNameFind)
                .stringForType(NSPasteboardTypeString)
        }?;
        Some(ClipboardItem::new_string(text.to_string()))
    }

    #[cfg(target_os = "macos")]
    fn write_to_find_pasteboard(&self, item: ClipboardItem) {
        use objc2_app_kit::{NSPasteboard, NSPasteboardNameFind, NSPasteboardTypeString};
        let Some(text) = item.text() else {
            return;
        };
        // SAFETY: AppKit's pasteboard names and types are valid static strings.
        unsafe {
            let pasteboard = NSPasteboard::pasteboardWithName(NSPasteboardNameFind);
            pasteboard.clearContents();
            pasteboard.setString_forType(
                &objc2_foundation::NSString::from_str(&text),
                NSPasteboardTypeString,
            );
        }
    }

    #[cfg(target_os = "windows")]
    fn perform_dock_menu_action(&self, action: usize) {
        let weak = Rc::downgrade(&self.inner);
        self.inner
            .foreground_executor
            .spawn(async move {
                let Some(platform) = weak.upgrade() else {
                    return;
                };
                let action = platform
                    .jump_list
                    .borrow()
                    .actions
                    .get(action)
                    .map(|action| action.boxed_clone());
                if let Some(action) = action {
                    platform.dispatch_menu_action(action.as_ref());
                }
            })
            .detach();
    }

    #[cfg(target_os = "windows")]
    fn update_jump_list(
        &self,
        menus: Vec<MenuItem>,
        entries: Vec<smallvec::SmallVec<[PathBuf; 2]>>,
    ) -> Task<Vec<smallvec::SmallVec<[PathBuf; 2]>>> {
        self.rewrite_jump_list(menus, Some(entries))
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn read_from_primary(&self) -> Option<ClipboardItem> {
        #[cfg(all(feature = "clipboard", desktop))]
        {
            clipboard::read(&self.inner.clipboard, clipboard::Kind::Primary)
        }
        #[cfg(not(all(feature = "clipboard", desktop)))]
        {
            None
        }
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn write_to_primary(&self, item: ClipboardItem) {
        #[cfg(all(feature = "clipboard", desktop))]
        clipboard::write(&self.inner.clipboard, clipboard::Kind::Primary, item);
        #[cfg(not(all(feature = "clipboard", desktop)))]
        let _ = item;
    }
}

#[cfg(target_os = "windows")]
impl WinitPlatform {
    /// Records the dock actions and, when given, the recent workspaces, then
    /// rewrites the jump list in the background.
    fn rewrite_jump_list(
        &self,
        menus: Vec<MenuItem>,
        entries: Option<Vec<smallvec::SmallVec<[PathBuf; 2]>>>,
    ) -> Task<Vec<smallvec::SmallVec<[PathBuf; 2]>>> {
        let mut jump_list = self.inner.jump_list.borrow_mut();
        if let Some(entries) = entries {
            jump_list.recent_workspaces = entries.into();
        }
        let (names, actions) = menus
            .into_iter()
            .filter_map(|item| match item {
                MenuItem::Action { name, action, .. } => Some((name, action)),
                MenuItem::Separator | MenuItem::Submenu(_) | MenuItem::SystemMenu(_) => {
                    log::error!("Only `MenuItem::Action` is supported for dock menu on Windows.");
                    None
                }
            })
            .unzip();
        jump_list.actions = actions;
        let recent_workspaces = jump_list.recent_workspaces.clone();
        self.inner
            .foreground_executor
            .background_executor()
            .spawn(async move {
                use gpui_util::ResultExt as _;
                crate::win32::update_jump_list(recent_workspaces, names)
                    .log_err()
                    .unwrap_or_default()
            })
    }
}

/// The active keyboard layout. winit reports layouts only on Windows.
struct WinitKeyboardLayout {
    id: String,
    name: String,
}

impl PlatformKeyboardLayout for WinitKeyboardLayout {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }
}

fn open_with_system(target: impl AsRef<std::ffi::OsStr>) {
    #[cfg(desktop)]
    if let Err(error) = open::that_detached(target.as_ref()) {
        log::error!("failed to open {:?}: {error}", target.as_ref());
    }

    #[cfg(not(desktop))]
    log::warn!(
        "opening {:?} is not supported on this platform",
        target.as_ref()
    );
}

#[cfg(all(feature = "clipboard", desktop))]
mod clipboard {
    use std::cell::RefCell;

    use gpui::ClipboardItem;

    pub(super) use arboard::Clipboard;

    #[derive(Clone, Copy)]
    pub(super) enum Kind {
        Clipboard,
        /// The X11/Wayland primary selection.
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        Primary,
    }

    fn with_clipboard<R>(
        slot: &RefCell<Option<Clipboard>>,
        f: impl FnOnce(&mut Clipboard) -> Result<R, arboard::Error>,
    ) -> Option<R> {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            match Clipboard::new() {
                Ok(clipboard) => *slot = Some(clipboard),
                Err(error) => {
                    log::warn!("failed to access the system clipboard: {error}");
                    return None;
                }
            }
        }
        match f(slot.as_mut()?) {
            Ok(value) => Some(value),
            Err(arboard::Error::ContentNotAvailable) => None,
            Err(error) => {
                log::warn!("clipboard operation failed: {error}");
                None
            }
        }
    }

    pub(super) fn read(slot: &RefCell<Option<Clipboard>>, kind: Kind) -> Option<ClipboardItem> {
        match kind {
            Kind::Clipboard => {
                if let Some(paths) =
                    with_clipboard(slot, |c| c.get().file_list()).filter(|paths| !paths.is_empty())
                {
                    return Some(
                        gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(paths.into()))
                            .into(),
                    );
                }
                if let Some(text) = with_clipboard(slot, |c| c.get_text()) {
                    return Some(text.into());
                }
                let data = with_clipboard(slot, |c| c.get_image())?;
                let rgba = image::RgbaImage::from_raw(
                    data.width.try_into().ok()?,
                    data.height.try_into().ok()?,
                    data.bytes.into_owned(),
                )?;
                let mut png = std::io::Cursor::new(Vec::new());
                rgba.write_to(&mut png, image::ImageFormat::Png).ok()?;
                return Some(
                    gpui::Image::from_bytes(gpui::ImageFormat::PNG, png.into_inner()).into(),
                );
            }
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            Kind::Primary => primary::read(slot).map(ClipboardItem::new_string),
        }
    }

    pub(super) fn write(slot: &RefCell<Option<Clipboard>>, kind: Kind, item: ClipboardItem) {
        if matches!(kind, Kind::Clipboard) {
            match item.entries().first() {
                Some(gpui::ClipboardEntry::Image(img)) => {
                    if let Ok(image) = image::load_from_memory(img.bytes()) {
                        let rgba = image.to_rgba8();
                        with_clipboard(slot, |c| {
                            c.set_image(arboard::ImageData {
                                width: rgba.width() as usize,
                                height: rgba.height() as usize,
                                bytes: rgba.into_raw().into(),
                            })
                        });
                    }
                    return;
                }
                Some(gpui::ClipboardEntry::ExternalPaths(paths)) => {
                    with_clipboard(slot, |c| c.set().file_list(paths.paths()));
                    return;
                }
                Some(gpui::ClipboardEntry::String(_)) | None => {}
            }
        }
        let Some(text) = item.text() else {
            return;
        };
        match kind {
            Kind::Clipboard => {
                with_clipboard(slot, |clipboard| clipboard.set_text(text));
            }
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            Kind::Primary => primary::write(slot, text),
        }
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    mod primary {
        use super::*;
        use arboard::{GetExtLinux as _, LinuxClipboardKind, SetExtLinux as _};

        pub(super) fn read(slot: &RefCell<Option<Clipboard>>) -> Option<String> {
            with_clipboard(slot, |clipboard| {
                clipboard
                    .get()
                    .clipboard(LinuxClipboardKind::Primary)
                    .text()
            })
        }

        pub(super) fn write(slot: &RefCell<Option<Clipboard>>, text: String) {
            with_clipboard(slot, |clipboard| {
                clipboard
                    .set()
                    .clipboard(LinuxClipboardKind::Primary)
                    .text(text)
            });
        }
    }
}
