//! Native menus through `muda`: the application menu and dock menu on macOS
//! and, when enabled, a menu bar per normal window on Windows.

use gpui::{Action, KeyBinding, Keymap, Menu, MenuCommandState, MenuItem};

/// A `muda` menu built from GPUI menu items, with the actions its items
/// dispatch.
pub(crate) struct NativeMenu {
    pub(crate) menu: muda::Menu,
    commands: Vec<Command>,
}

struct Command {
    id: muda::MenuId,
    item: CommandItem,
    action: Box<dyn Action>,
    /// Disabled by the application, whatever validation says.
    disabled: bool,
}

enum CommandItem {
    Plain(muda::MenuItem),
    Checked(muda::CheckMenuItem),
}

impl NativeMenu {
    /// Builds a menu bar with one submenu per GPUI menu.
    pub(crate) fn bar(menus: &[Menu], keymap: &Keymap) -> Self {
        let mut native = Self {
            menu: muda::Menu::new(),
            commands: Vec::new(),
        };
        for menu in menus {
            let submenu = native.submenu(menu, keymap);
            // AppKit lists open windows and its tab commands in this menu, as
            // it does for the native backend.
            #[cfg(target_os = "macos")]
            if menu.name.as_ref() == "Window" {
                submenu.set_as_windows_menu_for_nsapp();
            }
            if let Err(error) = native.menu.append(&submenu) {
                log::error!("failed to add the {} menu: {error}", menu.name);
            }
        }
        native
    }

    /// Builds a flat menu, such as the macOS dock menu.
    #[cfg(target_os = "macos")]
    pub(crate) fn flat(items: &[MenuItem], keymap: &Keymap) -> Self {
        let mut native = Self {
            menu: muda::Menu::new(),
            commands: Vec::new(),
        };
        for item in items {
            if let Some(item) = native.item(item, keymap)
                && let Err(error) = native.menu.append(item.as_ref())
            {
                log::error!("failed to add a dock menu item: {error}");
            }
        }
        native
    }

    fn submenu(&mut self, menu: &Menu, keymap: &Keymap) -> muda::Submenu {
        let submenu = muda::Submenu::new(menu.name.as_ref(), !menu.disabled);
        for item in &menu.items {
            if let Some(item) = self.item(item, keymap)
                && let Err(error) = submenu.append(item.as_ref())
            {
                log::error!("failed to add an item to the {} menu: {error}", menu.name);
            }
        }
        submenu
    }

    fn item(&mut self, item: &MenuItem, keymap: &Keymap) -> Option<Box<dyn muda::IsMenuItem>> {
        match item {
            MenuItem::Separator => Some(Box::new(muda::PredefinedMenuItem::separator())),
            MenuItem::Submenu(menu) => Some(Box::new(self.submenu(menu, keymap))),
            MenuItem::SystemMenu(os_menu) => match os_menu.menu_type {
                // AppKit fills the Services menu. Windows has none.
                gpui::SystemMenuType::Services => {
                    #[cfg(target_os = "macos")]
                    {
                        Some(Box::new(muda::PredefinedMenuItem::services(Some(
                            &os_menu.name,
                        ))))
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        None
                    }
                }
            },
            // The native backend routes cut, copy, paste and select all
            // through the AppKit responder chain, which ends in its own
            // view. winit's view doesn't handle those selectors, so every
            // item dispatches its GPUI action instead, as undo and redo do
            // natively.
            MenuItem::Action {
                name,
                action,
                os_action: _,
                checked,
                disabled,
            } => {
                let accelerator = keymap
                    .bindings_for_action_in_context(action.as_ref(), &[])
                    .next_back()
                    .and_then(accelerator);
                let (id, command_item, menu_item): (_, _, Box<dyn muda::IsMenuItem>) = if *checked {
                    let item =
                        muda::CheckMenuItem::new(name.as_ref(), !disabled, true, accelerator);
                    (
                        item.id().clone(),
                        CommandItem::Checked(item.clone()),
                        Box::new(item),
                    )
                } else {
                    let item = muda::MenuItem::new(name.as_ref(), !disabled, accelerator);
                    (
                        item.id().clone(),
                        CommandItem::Plain(item.clone()),
                        Box::new(item),
                    )
                };
                self.commands.push(Command {
                    id,
                    item: command_item,
                    action: action.boxed_clone(),
                    disabled: *disabled,
                });
                Some(menu_item)
            }
        }
    }

    pub(crate) fn action(&self, id: &muda::MenuId) -> Option<Box<dyn Action>> {
        self.commands
            .iter()
            .find(|command| &command.id == id)
            .map(|command| command.action.boxed_clone())
    }

    /// Updates each item's enabled state and shortcut from the application,
    /// as the native backend does when a menu opens.
    pub(crate) fn revalidate(
        &self,
        validate: &mut dyn FnMut(&dyn Action) -> Option<MenuCommandState>,
    ) {
        for command in &self.commands {
            if command.disabled {
                continue;
            }
            // `None` means the app is busy; keep the previous state.
            let Some(state) = validate(command.action.as_ref()) else {
                continue;
            };
            let accelerator = state.binding.as_ref().and_then(accelerator);
            let result = match &command.item {
                CommandItem::Plain(item) => {
                    item.set_enabled(state.enabled);
                    item.set_accelerator(accelerator)
                }
                CommandItem::Checked(item) => {
                    item.set_enabled(state.enabled);
                    item.set_accelerator(accelerator)
                }
            };
            if let Err(error) = result {
                log::warn!("failed to update a menu shortcut: {error}");
            }
        }
    }
}

/// The shortcut a menu item shows for a single-keystroke binding. Bindings of
/// several keystrokes, or keys `muda` can't name, show no shortcut.
fn accelerator(binding: &KeyBinding) -> Option<muda::accelerator::Accelerator> {
    let [keystroke] = binding.keystrokes() else {
        return None;
    };
    let modifiers = keystroke.modifiers();
    let mut shortcut = String::new();
    for (enabled, prefix) in [
        (modifiers.control, "Ctrl+"),
        (modifiers.alt, "Alt+"),
        (modifiers.shift, "Shift+"),
        (modifiers.platform, "Super+"),
    ] {
        if enabled {
            shortcut.push_str(prefix);
        }
    }
    shortcut.push_str(keystroke.key());
    shortcut.parse().ok()
}

#[cfg(test)]
mod tests {
    use gpui::{KeyBinding, NoAction};

    use super::accelerator;

    #[test]
    fn accelerators_follow_single_keystroke_bindings() {
        let binding = KeyBinding::new("ctrl-shift-s", NoAction, None);
        assert_eq!(accelerator(&binding), Some("Ctrl+Shift+S".parse().unwrap()));
        let binding = KeyBinding::new("cmd-,", NoAction, None);
        assert_eq!(accelerator(&binding), Some("Super+Comma".parse().unwrap()));
        let binding = KeyBinding::new("ctrl-k ctrl-s", NoAction, None);
        assert_eq!(accelerator(&binding), None);
    }
}
