//! AppKit integration that winit doesn't expose, matching the native macOS
//! backend.

use std::{cell::RefCell, ptr::NonNull};

use block2::RcBlock;
use objc2::{
    ClassType as _, MainThreadMarker, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool, Imp, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::{NSApplication, NSWindow};
use objc2_foundation::{
    NSArray, NSNotification, NSNotificationCenter, NSNotificationName, NSObjectProtocol, NSURL,
};

use crate::{platform::current_platform, window::TabCommand};

/// Runs a closure for each posting of a notification until dropped.
pub(crate) struct NotificationObserver {
    center: Retained<NSNotificationCenter>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl NotificationObserver {
    /// Observes `name` on `center`. Only for notifications AppKit posts on
    /// the main thread, since `on_post` runs on the posting thread.
    pub(crate) fn new(
        center: Retained<NSNotificationCenter>,
        name: &NSNotificationName,
        on_post: impl Fn() + 'static,
    ) -> Self {
        let block = RcBlock::new(move |_: NonNull<NSNotification>| on_post());
        // SAFETY: with no queue the block runs synchronously where the
        // notification is posted, which is the main thread for every name
        // this module observes, so it never crosses threads.
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
        };
        Self { center, observer }
    }
}

impl Drop for NotificationObserver {
    fn drop(&mut self) {
        let observer: &AnyObject = (*self.observer).as_ref();
        // SAFETY: the observer was registered on this center.
        unsafe { self.center.removeObserver(observer) };
    }
}

/// Adds methods to an Objective-C class that winit defined, unless it
/// already has them. Classes are only extended once per process.
///
/// # Safety
///
/// Each `Imp` must have the signature its type encoding describes.
unsafe fn add_methods(class: &AnyClass, methods: &[(Sel, Imp, &std::ffi::CStr)]) {
    thread_local! {
        static EXTENDED: RefCell<Vec<(*const AnyClass, Sel)>> = const { RefCell::new(Vec::new()) };
    }
    EXTENDED.with_borrow_mut(|extended| {
        for &(selector, imp, types) in methods {
            let key = (std::ptr::from_ref(class), selector);
            if extended.contains(&key) {
                continue;
            }
            extended.push(key);
            // SAFETY: guaranteed by the caller. class_addMethod doesn't
            // replace a method the class itself implements.
            unsafe {
                objc2::ffi::class_addMethod(
                    std::ptr::from_ref(class).cast_mut(),
                    selector,
                    imp,
                    types.as_ptr(),
                );
            }
        }
    });
}

/// Reports AppKit's window tab commands, which the native backend receives
/// by overriding them on its window class.
pub(crate) fn observe_tab_commands(window: &NSWindow) {
    macro_rules! tab_command {
        ($name:ident, $selector:ident, $command:expr, call_super: $call_super:literal) => {
            unsafe extern "C-unwind" fn $name(this: &AnyObject, _: Sel, sender: *mut AnyObject) {
                if $call_super {
                    // SAFETY: `this` is a window, and NSWindow implements the
                    // selector with this signature.
                    let () = unsafe {
                        msg_send![super(this, NSWindow::class()), $selector: sender]
                    };
                }
                if let Some(platform) = current_platform() {
                    platform.window_tab_command(std::ptr::from_ref(this).cast(), $command);
                }
            }
        };
    }
    tab_command!(move_tab_to_new_window, moveTabToNewWindow, TabCommand::MoveToNewWindow, call_super: true);
    tab_command!(merge_all_windows, mergeAllWindows, TabCommand::MergeAllWindows, call_super: true);
    tab_command!(toggle_tab_bar, toggleTabBar, TabCommand::ToggleTabBar, call_super: true);
    // Like the native backend, GPUI picks the tab to select.
    tab_command!(select_next_tab, selectNextTab, TabCommand::SelectNext, call_super: false);
    tab_command!(select_previous_tab, selectPreviousTab, TabCommand::SelectPrevious, call_super: false);

    type Command = unsafe extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject);
    let methods = [
        (sel!(moveTabToNewWindow:), move_tab_to_new_window as Command),
        (sel!(mergeAllWindows:), merge_all_windows),
        (sel!(toggleTabBar:), toggle_tab_bar),
        (sel!(selectNextTab:), select_next_tab),
        (sel!(selectPreviousTab:), select_previous_tab),
    ]
    // SAFETY: the transmute only erases the signature, which `v@:@` describes.
    .map(|(selector, imp)| {
        (
            selector,
            unsafe { std::mem::transmute::<Command, Imp>(imp) },
            c"v@:@",
        )
    });
    // SAFETY: every method matches its encoding.
    unsafe { add_methods(window.class(), &methods) };
}

/// Adds the application delegate methods the native backend implements and
/// winit's delegate lacks: the dock menu, reopening and opening URLs.
pub(crate) fn extend_application_delegate(mtm: MainThreadMarker) {
    unsafe extern "C-unwind" fn dock_menu(
        _this: &AnyObject,
        _: Sel,
        _application: *mut AnyObject,
    ) -> *mut AnyObject {
        // The platform keeps the menu alive while AppKit shows it.
        current_platform()
            .and_then(|platform| platform.dock_menu())
            .unwrap_or(std::ptr::null_mut())
            .cast()
    }

    unsafe extern "C-unwind" fn should_handle_reopen(
        _this: &AnyObject,
        _: Sel,
        _application: *mut AnyObject,
        _has_visible_windows: Bool,
    ) -> Bool {
        if let Some(platform) = current_platform() {
            platform.reopen();
        }
        Bool::YES
    }

    unsafe extern "C-unwind" fn open_urls(
        _this: &AnyObject,
        _: Sel,
        _application: *mut AnyObject,
        urls: *mut NSArray<NSURL>,
    ) {
        // SAFETY: AppKit passes a valid array of URLs, or null.
        let Some(urls) = (unsafe { urls.as_ref() }) else {
            return;
        };
        let urls = urls
            .iter()
            .filter_map(|url| url.absoluteString())
            .map(|url| url.to_string())
            .collect();
        if let Some(platform) = current_platform() {
            platform.open_urls(urls);
        }
    }

    let application = NSApplication::sharedApplication(mtm);
    let Some(delegate) = application.delegate() else {
        log::warn!(
            "winit installed no application delegate; dock menus, reopening and URLs are unavailable"
        );
        return;
    };
    type DockMenu = unsafe extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> *mut AnyObject;
    type Reopen = unsafe extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject, Bool) -> Bool;
    type OpenUrls =
        unsafe extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject, *mut NSArray<NSURL>);
    // `BOOL` is a `bool` on Apple silicon and a `signed char` on Intel.
    let reopen_types = if cfg!(target_arch = "aarch64") {
        c"B@:@B"
    } else {
        c"c@:@c"
    };
    // SAFETY: each transmute only erases a signature, which its encoding describes.
    let methods = unsafe {
        [
            (
                sel!(applicationDockMenu:),
                std::mem::transmute::<DockMenu, Imp>(dock_menu as DockMenu),
                c"@@:@",
            ),
            (
                sel!(applicationShouldHandleReopen:hasVisibleWindows:),
                std::mem::transmute::<Reopen, Imp>(should_handle_reopen as Reopen),
                reopen_types,
            ),
            (
                sel!(application:openURLs:),
                std::mem::transmute::<OpenUrls, Imp>(open_urls as OpenUrls),
                c"v@:@@",
            ),
        ]
    };
    let object: &AnyObject = (*delegate).as_ref();
    // SAFETY: every method matches its encoding.
    unsafe { add_methods(object.class(), &methods) };
    // AppKit caches which optional methods a delegate implements when it is
    // set, so set it again to pick up the new ones.
    application.setDelegate(Some(&delegate));
}
