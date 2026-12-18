//! Run with cargo run -p gpui_platform_winit --example effects.
use gpui::{
    App, Bounds, Context, Window, WindowBounds, WindowOptions, div, linear_color_stop, point,
    prelude::*, px, rgb, size,
};
use gpui_renderer_wgpu::{Filter, GradientFill, filtered};
struct Effects;
impl Render for Effects {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let stops = [0xff6548, 0xffc45d, 0x55caad, 0x596dea, 0xff6548]
            .into_iter()
            .enumerate()
            .map(|(i, c)| linear_color_stop(rgb(c), i as f32 / 4.))
            .collect::<Vec<_>>();
        let mut row = div()
            .flex()
            .gap_6()
            .items_center()
            .justify_center()
            .size_full()
            .bg(rgb(0x171727));
        for (label, gradient) in [
            ("Linear", GradientFill::linear(125., stops.clone())),
            ("Radial", GradientFill::radial(stops.clone()).at(0.35, 0.3)),
            ("Conic", GradientFill::conic(45., stops)),
        ] {
            let card = filtered(
                div().size(px(175.)).rounded_2xl().bg(gpui::white()),
                [
                    Filter::Fill(gradient),
                    Filter::Saturate(1.2),
                    Filter::Grain {
                        amount: 0.06,
                        seed: 42,
                        cell_size: 1,
                    },
                    Filter::DropShadow {
                        offset: point(0., 8.),
                        sigma: 6.,
                        color: rgb(0x080811),
                    },
                ],
            );
            row = row.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_4()
                    .text_color(gpui::white())
                    .child(card)
                    .child(label),
            );
        }
        row
    }
}
fn main() {
    env_logger::init();
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(700.), px(340.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Effects),
        )
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        cx.activate(true);
    });
}
