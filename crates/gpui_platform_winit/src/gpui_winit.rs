#![cfg(not(target_family = "wasm"))]

//! A portable GPUI platform built on [`winit`] for windowing and input and on
//! [`gpui_renderer_wgpu`] for rendering and text.
//!
//! Every OS winit and wgpu support can run GPUI through this backend, trading
//! some native integration (menus, native prompts, credential storage,
//! accessibility, outbound drags) for portability. Enable it through the
//! `winit` feature of `gpui_platform`, or construct a [`WinitPlatform`]
//! directly and pass it to [`gpui::Application::with_platform`].

mod dispatcher;
mod display;
mod events;
mod platform;
mod window;

pub use dispatcher::WinitDispatcher;
pub use display::WinitDisplay;
pub use platform::WinitPlatform;
pub use window::WinitWindow;
