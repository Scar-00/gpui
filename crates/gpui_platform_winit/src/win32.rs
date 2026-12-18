//! Win32 integration that winit doesn't expose. The OS APIs and formats match
//! the native Windows backend.

use std::{ffi::c_void, path::PathBuf, sync::Arc};

use anyhow::{Context as _, Result};
use futures::channel::mpsc::UnboundedSender;
use gpui::{PowerMode, SharedString};
use gpui_util::ResultExt as _;
use smallvec::SmallVec;
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, LRESULT, PROPERTYKEY, WPARAM},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize, StructuredStorage::PROPVARIANT,
            },
            Power::{
                DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, HPOWERNOTIFY, POWERBROADCAST_SETTING,
                PowerRegisterSuspendResumeNotification, PowerSettingRegisterNotification,
                PowerSettingUnregisterNotification, PowerUnregisterSuspendResumeNotification,
            },
            Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
            SystemServices::GUID_POWER_SAVING_STATUS,
        },
        UI::{
            Controls::INFOTIPSIZE,
            Input::KeyboardAndMouse::GetKeyboardLayoutNameW,
            Shell::{
                Common::{IObjectArray, IObjectCollection},
                DefSubclassProc, DestinationList, EnumerableObjectCollection,
                ICustomDestinationList, IShellLinkW,
                PropertiesSystem::IPropertyStore,
                RemoveWindowSubclass, SetWindowSubclass, ShellLink,
            },
            WindowsAndMessaging::{
                DEVICE_NOTIFY_CALLBACK, EnumWindows, KL_NAMELENGTH, PBT_APMRESUMEAUTOMATIC,
                PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE, WM_INITMENU, WM_INPUTLANGCHANGE,
                WM_NCDESTROY,
            },
        },
    },
    core::{BOOL, GUID, HSTRING, Interface as _},
};

use crate::platform::{PowerEvent, current_platform};

/// Suspend, resume and battery saver notifications, delivered on a system
/// thread and forwarded to the foreground executor through `sender`.
pub(crate) struct PowerNotifications {
    suspend_resume: HPOWERNOTIFY,
    power_saving: HPOWERNOTIFY,
    // Windows reads both until the registrations are removed in `drop`.
    _parameters: Box<DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS>,
    _sender: Box<UnboundedSender<PowerEvent>>,
}

impl PowerNotifications {
    pub(crate) fn register(sender: UnboundedSender<PowerEvent>) -> Self {
        unsafe extern "system" fn callback(
            context: *const c_void,
            event: u32,
            setting: *const c_void,
        ) -> u32 {
            // SAFETY: the context is the sender owned by `PowerNotifications`,
            // which outlives the registrations.
            let Some(sender) = (unsafe { context.cast::<UnboundedSender<PowerEvent>>().as_ref() })
            else {
                return 0;
            };
            let event = match event {
                PBT_APMSUSPEND => Some(PowerEvent::Sleep),
                PBT_APMRESUMEAUTOMATIC => Some(PowerEvent::Wake),
                PBT_POWERSETTINGCHANGE => {
                    // SAFETY: Windows passes a setting that is valid for
                    // this call only, so it is read now.
                    unsafe { setting.cast::<POWERBROADCAST_SETTING>().as_ref() }
                        .filter(|setting| {
                            setting.PowerSetting == GUID_POWER_SAVING_STATUS
                                && setting.DataLength == 4
                        })
                        .and_then(|setting| {
                            // SAFETY: `DataLength` says the setting holds a DWORD.
                            match unsafe {
                                (&raw const setting.Data).cast::<u32>().read_unaligned()
                            } {
                                0 => Some(PowerEvent::PowerMode(PowerMode::Unknown)),
                                1 => Some(PowerEvent::PowerMode(PowerMode::LowPower)),
                                _ => None,
                            }
                        })
                }
                _ => None,
            };
            if let Some(event) = event {
                sender.unbounded_send(event).ok();
            }
            0
        }

        let sender = Box::new(sender);
        let mut parameters = Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
            Callback: Some(callback),
            Context: std::ptr::from_ref(sender.as_ref()).cast_mut().cast(),
        });
        let recipient = HANDLE(std::ptr::from_mut(parameters.as_mut()).cast());
        let mut suspend_resume = std::ptr::null_mut();
        let mut power_saving = std::ptr::null_mut();
        // SAFETY: the parameters and sender are boxed, so they keep their
        // addresses, and both live until `drop` unregisters.
        unsafe {
            PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                recipient,
                &mut suspend_resume,
            )
            .ok()
            .context("failed to register for suspend and resume notifications")
            .log_err();
            // Registering also reports the current battery saver state.
            PowerSettingRegisterNotification(
                &GUID_POWER_SAVING_STATUS,
                DEVICE_NOTIFY_CALLBACK,
                recipient,
                &mut power_saving,
            )
            .ok()
            .context("failed to register for battery saver notifications")
            .log_err();
        }
        Self {
            suspend_resume: HPOWERNOTIFY(suspend_resume as isize),
            power_saving: HPOWERNOTIFY(power_saving as isize),
            _parameters: parameters,
            _sender: sender,
        }
    }
}

impl Drop for PowerNotifications {
    fn drop(&mut self) {
        // SAFETY: each handle came from a successful registration, which is
        // removed before the parameters it reads are freed.
        unsafe {
            if !self.suspend_resume.is_invalid() {
                PowerUnregisterSuspendResumeNotification(self.suspend_resume)
                    .ok()
                    .log_err();
            }
            if !self.power_saving.is_invalid() {
                PowerSettingUnregisterNotification(self.power_saving)
                    .ok()
                    .log_err();
            }
        }
    }
}

const SUBCLASS_ID: usize = 0x6770_7569;

/// Observes messages winit doesn't report: a menu bar opening and keyboard
/// layout changes.
pub(crate) fn subclass_window(hwnd: isize) {
    unsafe extern "system" fn subclass(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        match message {
            // Sent once before a menu bar shows. Like the native backend's
            // AppKit hook, this revalidates items synchronously so they show
            // current state, and defers everything that updates the app.
            WM_INITMENU => {
                if let Some(platform) = current_platform() {
                    platform.menu_will_open();
                }
            }
            WM_INPUTLANGCHANGE => {
                if let Some(platform) = current_platform() {
                    platform.keyboard_layout_changed();
                }
            }
            WM_NCDESTROY => {
                // SAFETY: removes this subclass from the window being destroyed.
                unsafe { RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID) }
                    .ok()
                    .log_err();
            }
            _ => {}
        }
        // SAFETY: forwards to the next procedure in the subclass chain.
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    // SAFETY: the HWND belongs to a live winit window on this thread, and the
    // subclass removes itself before the window is destroyed.
    if !unsafe { SetWindowSubclass(HWND(hwnd as *mut _), Some(subclass), SUBCLASS_ID, 0) }.as_bool()
    {
        log::warn!("failed to subclass a window; menu validation and layout changes are lost");
    }
}

/// Top-level windows of this process from front to back.
pub(crate) fn window_stack() -> Vec<isize> {
    unsafe extern "system" fn push(hwnd: HWND, windows: LPARAM) -> BOOL {
        // SAFETY: `windows` points to the vector below for the whole enumeration.
        unsafe { &mut *(windows.0 as *mut Vec<isize>) }.push(hwnd.0 as isize);
        true.into()
    }
    let mut windows = Vec::new();
    // SAFETY: the callback only writes to `windows`, which outlives the call.
    unsafe {
        EnumWindows(
            Some(push),
            LPARAM(std::ptr::from_mut(&mut windows) as isize),
        )
    }
    .log_err();
    windows
}

/// The active keyboard layout's identifier and display name, as the native
/// backend reports them.
pub(crate) fn keyboard_layout() -> Option<(String, String)> {
    let mut id = [0u16; KL_NAMELENGTH as usize];
    // SAFETY: the buffer holds KL_NAMELENGTH characters, including the NUL.
    unsafe { GetKeyboardLayoutNameW(&mut id) }.log_err()?;
    let id = String::from_utf16_lossy(&id[..id.len() - 1]);
    let key = HSTRING::from(format!(
        "System\\CurrentControlSet\\Control\\Keyboard Layouts\\{id}"
    ));
    let mut name = [0u16; 256];
    let mut size = size_of_val(&name) as u32;
    // SAFETY: `size` is the byte size of `name`, which outlives the call.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &key,
            &HSTRING::from("Layout Text"),
            RRF_RT_REG_SZ,
            None,
            Some(name.as_mut_ptr().cast()),
            Some(&mut size),
        )
    }
    .ok()
    .log_err()?;
    let length = name
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(name.len());
    Some((id, String::from_utf16_lossy(&name[..length])))
}

// Copied from:
// https://github.com/microsoft/windows-rs/blob/0fc3c2e5a13d4316d242bdeb0a52af611eba8bd4/crates/libs/windows/src/Windows/Win32/Storage/EnhancedStorage/mod.rs#L1881
const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9),
    pid: 2,
};

/// Replaces the taskbar jump list, as the native backend does: dock menu
/// items become tasks that relaunch the app with `--dock-action <index>`, and
/// recent workspaces form a "Recent Folders" category. Returns the entries
/// the user removed. Blocks on COM, so it runs on the background executor.
pub(crate) fn update_jump_list(
    recent_workspaces: Arc<[SmallVec<[PathBuf; 2]>]>,
    dock_menus: Vec<SharedString>,
) -> Result<Vec<SmallVec<[PathBuf; 2]>>> {
    // SAFETY: balanced below. Background threads may not have COM yet.
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let result = (|| {
        // SAFETY: COM is initialized on this thread, and every interface
        // below is used only within it.
        unsafe {
            let list: ICustomDestinationList =
                CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
            let mut slots = 0;
            let user_removed: IObjectArray = list.BeginList(&mut slots)?;
            let mut removed: Vec<SmallVec<[PathBuf; 2]>> = Vec::new();
            for index in 0..user_removed.GetCount()? {
                let link: IShellLinkW = user_removed.GetAt(index)?;
                let mut buffer = [0u16; INFOTIPSIZE as usize];
                link.GetDescription(&mut buffer)?;
                let length = buffer
                    .iter()
                    .position(|&unit| unit == 0)
                    .unwrap_or(buffer.len());
                removed.push(
                    String::from_utf16_lossy(&buffer[..length])
                        .split('\n')
                        .map(PathBuf::from)
                        .collect(),
                );
            }

            let exe_path = HSTRING::from(std::env::current_exe()?.as_os_str());
            let link = |argument: String, description: String, icon: Option<&str>, title: &str| {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                link.SetPath(&exe_path)?;
                link.SetArguments(&HSTRING::from(argument))?;
                link.SetDescription(&HSTRING::from(description))?;
                if let Some(icon) = icon {
                    link.SetIconLocation(&HSTRING::from(icon), 0)?;
                }
                let store: IPropertyStore = link.cast()?;
                store.SetValue(&PKEY_TITLE, &PROPVARIANT::from(title))?;
                store.Commit()?;
                anyhow::Ok(link)
            };

            let folders: IObjectCollection =
                CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
            for paths in recent_workspaces
                .iter()
                .filter(|paths| !removed.contains(paths))
            {
                let argument = paths
                    .iter()
                    .map(|path| format!("\"{}\"", path.display()))
                    .collect::<Vec<_>>()
                    .join(" ");
                let description = paths
                    .iter()
                    .map(|path| path.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("\n");
                let title = paths
                    .iter()
                    .map(|path| {
                        path.file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy()
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                // Explorer's icon stands in for a folder icon, as in VS Code.
                folders.AddObject(&link(argument, description, Some("explorer.exe"), &title)?)?;
            }
            if folders.GetCount().unwrap_or(0) > 0 {
                list.AppendCategory(&HSTRING::from("Recent Folders"), &folders)?;
            }

            let tasks: IObjectCollection =
                CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
            for (index, name) in dock_menus.iter().enumerate() {
                let description = match name.as_ref() {
                    "New Window" => "Opens a new window",
                    name => name,
                };
                tasks.AddObject(&link(
                    format!("--dock-action {index}"),
                    description.to_owned(),
                    None,
                    name,
                )?)?;
            }
            list.AddUserTasks(&tasks)?;
            list.CommitList()?;
            Ok(removed)
        }
    })();
    if initialized {
        // SAFETY: balances the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    result
}
