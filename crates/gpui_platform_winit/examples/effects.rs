//! Run with cargo run -p gpui_platform_winit --example effects.
use gpui::{
    App, BlendMode, Bounds, Context, Window, WindowBounds, WindowOptions, conic_gradient, div,
    linear_color_stop, linear_gradient, noise, point, prelude::*, px, radial_gradient, rgb, rgba,
    size,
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
        let mut row = div().flex().gap_6().items_center().justify_center();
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
        // The fluent styles below match the older GPUI CE fork's API.
        let tile = |label: &'static str, body: gpui::Div| {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .text_color(gpui::white())
                .child(body.size(px(90.)).rounded_xl())
                .child(label)
        };
        let fluent = div()
            .flex()
            .gap_6()
            .justify_center()
            .child(tile(
                "radial_gradient",
                div().bg(radial_gradient(
                    linear_color_stop(rgb(0xffc45d), 0.),
                    linear_color_stop(rgb(0x596dea), 1.),
                )
                .at(0.3, 0.3)),
            ))
            .child(tile(
                "conic + noise",
                div()
                    .bg(conic_gradient(
                        0.,
                        linear_color_stop(rgb(0x55caad), 0.7),
                        linear_color_stop(rgb(0x2a2a40), 0.7),
                    ))
                    .child(
                        div()
                            .size_full()
                            .rounded_xl()
                            .bg(noise(rgba(0xffffff40), 1., 7)),
                    ),
            ))
            .child(tile(
                "multiply + mask",
                div().bg(rgb(0x38bdf8)).child(
                    div()
                        .size_full()
                        .rounded_xl()
                        .bg(rgb(0xf472b6))
                        .mix_blend_mode(BlendMode::Multiply)
                        .mask_image(linear_gradient(
                            90.,
                            linear_color_stop(rgba(0xffffff00), 0.),
                            linear_color_stop(rgba(0xffffffff), 1.),
                        )),
                ),
            ))
            .child(tile(
                "drop_shadow + invert",
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_3xl()
                    .text_color(rgb(0xffffff))
                    .drop_shadow(point(px(4.), px(4.)), px(3.), rgb(0xff0000))
                    .invert(1.)
                    .child("CE"),
            ));
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap_8()
            .bg(rgb(0x171727))
            .child(row)
            .child(fluent)
            .child(
                div()
                    .absolute()
                    .left(px(60.))
                    .top(px(110.))
                    .w(px(580.))
                    .h(px(64.))
                    .rounded_2xl()
                    .backdrop_blur(px(20.))
                    .backdrop_saturate(1.6)
                    .bg(gpui::white().opacity(0.18))
                    .flex()
                    .justify_center()
                    .items_center()
                    .text_color(gpui::white())
                    .child("Backdrop blur"),
            )
    }
}
fn main() {
    env_logger::init();
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(700.), px(480.)), cx);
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
