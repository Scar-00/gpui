//! Runs a small interactive window on the winit platform.
//!
//! `cargo run -p gpui_platform_winit --example winit_hello`

use gpui::{
    App, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, SharedString, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};

struct Hello {
    focus_handle: FocusHandle,
    clicks: usize,
    last_key: SharedString,
}

impl Render for Hello {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let platform = cx.compositor_name();
        div()
            .id("root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.last_key = event.keystroke.unparse(cx.platform_info().os).into();
                cx.notify();
            }))
            .flex()
            .flex_col()
            .gap_3()
            .size_full()
            .justify_center()
            .items_center()
            .bg(rgb(0x1e1e2e))
            .text_xl()
            .text_color(rgb(0xcdd6f4))
            .child(format!("Hello from the {platform} platform!"))
            .child(format!(
                "scale factor {:.2}, window {} by {}",
                window.scale_factor(),
                window.viewport_size().width,
                window.viewport_size().height,
            ))
            .child(format!("last key: {}", self.last_key))
            .child(
                div()
                    .id("button")
                    .px_4()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(0x45475a))
                    .hover(|style| style.bg(rgb(0x585b70)))
                    .active(|style| style.bg(rgb(0x313244)))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.clicks += 1;
                        cx.notify();
                    }))
                    .child(format!("clicked {} times", self.clicks)),
            )
    }
}

fn main() {
    env_logger::init();
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(600.), px(400.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| {
                    let focus_handle = cx.focus_handle();
                    window.focus(&focus_handle, cx);
                    Hello {
                        focus_handle,
                        clicks: 0,
                        last_key: "none".into(),
                    }
                })
            },
        )
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        cx.activate(true);
    });
}
