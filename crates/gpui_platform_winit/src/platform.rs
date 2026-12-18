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
use futures::channel::oneshot;
use gpui::{
    Action, AnyWindowHandle, ClipboardItem, CursorStyle, DummyKeyboardMapper, ForegroundExecutor,
    Keymap, Menu, MenuItem, PathPromptOptions, Platform, PlatformDisplay, PlatformKeyboardLayout,
    PlatformKeyboardMapper, PlatformTextSystem, PlatformWindow, PriorityQueueReceiver,
    RunnableVariant, Task, ThermalState, WindowAppearance, WindowParams,
};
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

/// A GPUI [`Platform`] that runs on any OS supported by winit and wgpu.
///
/// Windows are rendered by [`gpui_renderer_wgpu::WgpuRenderer`] and text is shaped by
/// [`CosmicTextSystem`] using the system's fonts.
pub struct WinitPlatform {
    inner: Rc<PlatformInner>,
}

pub(crate) struct PlatformInner {
    foreground_executor: ForegroundExecutor,
    text_system: Arc<dyn PlatformTextSystem>,
    event_loop: RefCell<Option<EventLoop<WakeUp>>>,
    main_receiver: RefCell<PriorityQueueReceiver<RunnableVariant>>,
    waker: Arc<MainThreadWaker>,
    windows: RefCell<HashMap<WindowId, Weak<WindowInner>>>,
    pub(crate) active_window: Cell<Option<AnyWindowHandle>>,
    pub(crate) gpu_context: GpuContext,
    cursor_style: Cell<CursorStyle>,
    cursor_hidden: Cell<bool>,
    quit_requested: Cell<bool>,
    callbacks: RefCell<PlatformCallbacks>,
    #[cfg(all(feature = "clipboard", desktop))]
    clipboard: RefCell<Option<clipboard::Clipboard>>,
}

#[derive(Default)]
struct PlatformCallbacks {
    quit: Option<Box<dyn FnMut() -> bool>>,
    reopen: Option<Box<dyn FnMut()>>,
    open_urls: Option<Box<dyn FnMut(Vec<String>)>>,
    app_menu_action: Option<Box<dyn FnMut(&dyn Action)>>,
    will_open_app_menu: Option<Box<dyn FnMut()>>,
    validate_app_menu_command:
        Option<Box<dyn FnMut(&dyn Action) -> Option<gpui::MenuCommandState>>>,
    keyboard_layout_change: Option<Box<dyn FnMut()>>,
    thermal_state_change: Option<Box<dyn FnMut()>>,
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

        Ok(Self {
            inner: Rc::new(PlatformInner {
                foreground_executor: ForegroundExecutor::new(dispatcher),
                text_system,
                event_loop: RefCell::new(Some(event_loop)),
                main_receiver: RefCell::new(main_receiver),
                waker,
                windows: RefCell::default(),
                active_window: Cell::new(None),
                gpu_context: Rc::new(RefCell::new(None)),
                cursor_style: Cell::new(CursorStyle::Arrow),
                cursor_hidden: Cell::new(false),
                quit_requested: Cell::new(false),
                callbacks: RefCell::default(),
                #[cfg(all(feature = "clipboard", desktop))]
                clipboard: RefCell::new(None),
            }),
        })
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

    fn live_windows(&self) -> Vec<Rc<WindowInner>> {
        let mut windows = self.windows.borrow_mut();
        windows.retain(|_, window| window.strong_count() > 0);
        windows.values().filter_map(Weak::upgrade).collect()
    }

    pub(crate) fn register_window(&self, id: WindowId, window: &Rc<WindowInner>) {
        self.windows.borrow_mut().insert(id, Rc::downgrade(window));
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
        let theme = with_active_event_loop(|event_loop| event_loop.system_theme())
            .flatten()
            .or_else(|| {
                self.live_windows()
                    .first()
                    .and_then(|window| window.window.theme())
            });
        appearance(theme)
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
            target_os="windows"=>OperatingSystem::Windows,
            target_os="linux"=>OperatingSystem::Linux,
            target_os="freebsd"=>OperatingSystem::FreeBsd,
            target_os="macos"=>OperatingSystem::Mac,
            target_os="ios"=>OperatingSystem::Ios,
            target_os="android"=>OperatingSystem::Android,
            _=>OperatingSystem::Unknown,
        };
        gpui::PlatformInfo {
            os,
            target: gpui::PlatformTarget::Native,
        }
    }
    fn on_displays_changed(&self, _callback: Box<dyn FnMut()>) {}
    fn prevent_app_nap(&self, _reason: &str) -> gpui::ActivityGuard {
        gpui::ActivityGuard::noop()
    }
    fn prevent_idle_sleep(&self, _reason: &str) -> Task<Result<gpui::ActivityGuard>> {
        Task::ready(Err(anyhow!("sleep inhibition unavailable on winit")))
    }
    #[cfg(target_os = "windows")]
    fn perform_dock_menu_action(&self, _action: usize) {}
    #[cfg(target_os = "windows")]
    fn update_jump_list(
        &self,
        _menus: Vec<gpui::MenuItem>,
        _entries: Vec<smallvec::SmallVec<[PathBuf; 2]>>,
    ) -> Task<Vec<smallvec::SmallVec<[PathBuf; 2]>>> {
        Task::ready(Vec::new())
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
        if let Some(window) = self.inner.live_windows().first() {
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

    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.inner.active_window.get()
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

    fn open_url(&self, url: &str) {
        open_with_system(url);
    }

    fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>) {
        self.inner.callbacks.borrow_mut().open_urls = Some(callback);
    }

    fn register_url_scheme(&self, _url: &str) -> Task<Result<()>> {
        Task::ready(Err(anyhow!(
            "registering URL schemes is not supported by the winit platform"
        )))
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
        let target = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        open_with_system(target);
    }

    fn open_with_system(&self, path: &Path) {
        open_with_system(path);
    }

    fn on_quit(&self, callback: Box<dyn FnMut() -> bool>) {
        self.inner.callbacks.borrow_mut().quit = Some(callback);
    }

    fn on_reopen(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().reopen = Some(callback);
    }

    fn on_system_wake(&self, _callback: Box<dyn FnMut()>) {}

    fn set_menus(&self, _menus: Vec<Menu>, _keymap: &Keymap) {}

    fn set_dock_menu(&self, _menu: Vec<MenuItem>, _keymap: &Keymap) {}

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

    fn thermal_state(&self) -> ThermalState {
        ThermalState::Nominal
    }

    fn on_thermal_state_change(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().thermal_state_change = Some(callback);
    }

    fn compositor_name(&self) -> &'static str {
        "winit"
    }

    fn app_path(&self) -> Result<PathBuf> {
        Ok(std::env::current_exe()?)
    }

    fn path_for_auxiliary_executable(&self, name: &str) -> Result<PathBuf> {
        let exe = std::env::current_exe()?;
        let dir = exe
            .parent()
            .context("the executable has no parent directory")?;
        Ok(dir.join(name))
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
        cfg!(target_vendor = "apple")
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

    #[cfg(target_os = "macos")]
    fn set_activation_policy(&self, _policy: gpui::ActivationPolicy) {}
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
    fn unhide_other_apps(&self) {}
    #[cfg(target_os = "macos")]
    fn read_from_find_pasteboard(&self) -> Option<ClipboardItem> {
        None
    }

    #[cfg(target_os = "macos")]
    fn write_to_find_pasteboard(&self, _item: ClipboardItem) {}

    fn write_credentials(&self, _url: &str, _username: &str, _password: &[u8]) -> Task<Result<()>> {
        Task::ready(Err(anyhow!(
            "credential storage is not supported by the winit platform"
        )))
    }

    fn read_credentials(&self, _url: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        Task::ready(Ok(None))
    }

    fn delete_credentials(&self, _url: &str) -> Task<Result<()>> {
        Task::ready(Err(anyhow!(
            "credential storage is not supported by the winit platform"
        )))
    }

    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        Box::new(WinitKeyboardLayout)
    }

    fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
        Rc::new(DummyKeyboardMapper)
    }

    fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().keyboard_layout_change = Some(callback);
    }
}

/// winit does not expose the active keyboard layout.
struct WinitKeyboardLayout;

impl PlatformKeyboardLayout for WinitKeyboardLayout {
    fn id(&self) -> &str {
        "unknown"
    }

    fn name(&self) -> &str {
        "Unknown"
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
        let text = match kind {
            Kind::Clipboard => with_clipboard(slot, |clipboard| clipboard.get_text())?,
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            Kind::Primary => primary::read(slot)?,
        };
        Some(ClipboardItem::new_string(text))
    }

    pub(super) fn write(slot: &RefCell<Option<Clipboard>>, kind: Kind, item: ClipboardItem) {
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
