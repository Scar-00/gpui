gpui_platform_winit: Support menus, anchored popups, accessibility, credentials,
macOS window tabs, dock menus, Windows jump lists, system sleep and power events,
and native file reveal on the winit backend. Credentials use the same storage
format as the native backends. Call `WinitPlatform::with_window_menu_bars` to
show the application menus as a menu bar in each window on Windows.
