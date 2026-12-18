//! Conversions from winit input types to GPUI's.

use gpui::{
    CursorStyle, Keystroke, Modifiers, MouseButton, NavigationDirection, ResizeEdge, TouchPhase,
};
use winit::{
    event::{self, KeyEvent},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorIcon, ResizeDirection},
};

pub(crate) fn modifiers(state: ModifiersState) -> Modifiers {
    Modifiers {
        control: state.control_key(),
        alt: state.alt_key(),
        shift: state.shift_key(),
        platform: state.super_key(),
        function: false,
    }
}

pub(crate) fn mouse_button(button: event::MouseButton) -> Option<MouseButton> {
    Some(match button {
        event::MouseButton::Left => MouseButton::Left,
        event::MouseButton::Right => MouseButton::Right,
        event::MouseButton::Middle => MouseButton::Middle,
        event::MouseButton::Back => MouseButton::Navigate(NavigationDirection::Back),
        event::MouseButton::Forward => MouseButton::Navigate(NavigationDirection::Forward),
        event::MouseButton::Other(_) => return None,
    })
}

pub(crate) fn touch_phase(phase: event::TouchPhase) -> TouchPhase {
    match phase {
        event::TouchPhase::Started => TouchPhase::Started,
        event::TouchPhase::Moved => TouchPhase::Moved,
        event::TouchPhase::Ended => TouchPhase::Ended,
        event::TouchPhase::Cancelled => TouchPhase::Cancelled,
    }
}

pub(crate) fn resize_direction(edge: ResizeEdge) -> ResizeDirection {
    match edge {
        ResizeEdge::Top => ResizeDirection::North,
        ResizeEdge::TopRight => ResizeDirection::NorthEast,
        ResizeEdge::Right => ResizeDirection::East,
        ResizeEdge::BottomRight => ResizeDirection::SouthEast,
        ResizeEdge::Bottom => ResizeDirection::South,
        ResizeEdge::BottomLeft => ResizeDirection::SouthWest,
        ResizeEdge::Left => ResizeDirection::West,
        ResizeEdge::TopLeft => ResizeDirection::NorthWest,
    }
}

pub(crate) fn cursor_icon(style: CursorStyle) -> CursorIcon {
    match style {
        CursorStyle::Arrow => CursorIcon::Default,
        CursorStyle::IBeam => CursorIcon::Text,
        CursorStyle::Crosshair => CursorIcon::Crosshair,
        CursorStyle::ClosedHand => CursorIcon::Grabbing,
        CursorStyle::OpenHand => CursorIcon::Grab,
        CursorStyle::PointingHand => CursorIcon::Pointer,
        CursorStyle::ResizeLeft => CursorIcon::WResize,
        CursorStyle::ResizeRight => CursorIcon::EResize,
        CursorStyle::ResizeLeftRight => CursorIcon::EwResize,
        CursorStyle::ResizeUp => CursorIcon::NResize,
        CursorStyle::ResizeDown => CursorIcon::SResize,
        CursorStyle::ResizeUpDown => CursorIcon::NsResize,
        CursorStyle::ResizeUpLeftDownRight => CursorIcon::NwseResize,
        CursorStyle::ResizeUpRightDownLeft => CursorIcon::NeswResize,
        CursorStyle::ResizeColumn => CursorIcon::ColResize,
        CursorStyle::ResizeRow => CursorIcon::RowResize,
        CursorStyle::IBeamCursorForVerticalLayout => CursorIcon::VerticalText,
        CursorStyle::OperationNotAllowed => CursorIcon::NotAllowed,
        CursorStyle::DragLink => CursorIcon::Alias,
        CursorStyle::DragCopy => CursorIcon::Copy,
        CursorStyle::ContextualMenu => CursorIcon::ContextMenu,
    }
}

/// Converts a winit key event into a GPUI keystroke, returning `None` for
/// keys GPUI does not bind (modifier keys, unidentified keys, dead keys).
pub(crate) fn keystroke(event: &KeyEvent, modifiers: Modifiers) -> Option<Keystroke> {
    let key = match base_key(event) {
        Key::Named(named) => named_key(named)?.to_owned(),
        Key::Character(text) => text.to_lowercase(),
        Key::Unidentified(_) | Key::Dead(_) => return None,
    };

    // Text typed with control or the platform key held is a shortcut, not
    // input. Control+Alt is AltGr on Windows, which does produce characters.
    let is_altgr = cfg!(target_os = "windows") && modifiers.control && modifiers.alt;
    let key_char = if (modifiers.control || modifiers.platform) && !is_altgr {
        None
    } else {
        event
            .text
            .as_ref()
            .filter(|text| !text.chars().any(char::is_control))
            .map(|text| text.to_string())
    };

    Some(Keystroke {
        modifiers,
        key,
        key_char,
    })
}

/// The key as printed on the keyboard, ignoring modifiers where the
/// platform can tell us that.
fn base_key(event: &KeyEvent) -> Key {
    #[cfg(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd",
    ))]
    {
        use winit::platform::modifier_supplement::KeyEventExtModifierSupplement as _;
        event.key_without_modifiers()
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd",
    )))]
    {
        event.logical_key.clone()
    }
}

fn named_key(key: NamedKey) -> Option<&'static str> {
    Some(match key {
        NamedKey::Space => "space",
        NamedKey::Backspace => "backspace",
        NamedKey::Enter => "enter",
        NamedKey::Tab => "tab",
        NamedKey::ArrowUp => "up",
        NamedKey::ArrowDown => "down",
        NamedKey::ArrowLeft => "left",
        NamedKey::ArrowRight => "right",
        NamedKey::Home => "home",
        NamedKey::End => "end",
        NamedKey::PageUp => "pageup",
        NamedKey::PageDown => "pagedown",
        NamedKey::BrowserBack => "back",
        NamedKey::BrowserForward => "forward",
        NamedKey::Escape => "escape",
        NamedKey::Insert => "insert",
        NamedKey::Delete => "delete",
        NamedKey::ContextMenu => "menu",
        NamedKey::F1 => "f1",
        NamedKey::F2 => "f2",
        NamedKey::F3 => "f3",
        NamedKey::F4 => "f4",
        NamedKey::F5 => "f5",
        NamedKey::F6 => "f6",
        NamedKey::F7 => "f7",
        NamedKey::F8 => "f8",
        NamedKey::F9 => "f9",
        NamedKey::F10 => "f10",
        NamedKey::F11 => "f11",
        NamedKey::F12 => "f12",
        NamedKey::F13 => "f13",
        NamedKey::F14 => "f14",
        NamedKey::F15 => "f15",
        NamedKey::F16 => "f16",
        NamedKey::F17 => "f17",
        NamedKey::F18 => "f18",
        NamedKey::F19 => "f19",
        NamedKey::F20 => "f20",
        NamedKey::F21 => "f21",
        NamedKey::F22 => "f22",
        NamedKey::F23 => "f23",
        NamedKey::F24 => "f24",
        _ => return None,
    })
}
