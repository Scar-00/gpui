#![cfg(not(target_family = "wasm"))]

//! A portable GPUI platform built on [`winit`] for windowing and input and on
//! [`gpui_renderer_wgpu`] for rendering and text.
//!
//! Every OS winit and wgpu support can run GPUI through this backend. On
//! Windows, macOS and Linux it integrates with the same OS services as the
//! native backends (menus, credentials, accessibility, power events), with
//! the gaps listed in the fork's `FORK.md`. Enable it through the
//! `winit` feature of `gpui_platform`, or construct a [`WinitPlatform`]
//! directly and pass it to [`gpui::Application::with_platform`].

#[cfg(target_os = "macos")]
mod appkit;
mod credentials;
mod dispatcher;
mod display;
mod events;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
mod freedesktop;
#[cfg(any(target_os = "windows", target_os = "macos"))]
mod menus;
mod platform;
#[cfg(target_os = "windows")]
mod win32;
mod window;

pub use dispatcher::WinitDispatcher;
pub use display::WinitDisplay;
pub use platform::WinitPlatform;
pub use window::WinitWindow;
