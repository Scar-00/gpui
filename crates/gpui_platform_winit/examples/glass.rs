//! A frosted-glass dashboard showing backdrop filters over sharp content.
//! Run with cargo run -p gpui_platform_winit --example glass.
use gpui::{
    App, Bounds, Context, FontWeight, GradientFill, Hsla, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, linear_color_stop, prelude::*, px, rgb, rgba, size,
};

struct Glass;

impl Render for Glass {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let (width, height) = (960., 620.);
        // Soft color fields that fade to their own hue at zero alpha, so edges never turn grey.
        let glow = |color: u32, x: f32, y: f32, diameter: f32| {
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .size(px(diameter))
                .bg(GradientFill::radial([
                    linear_color_stop(rgba(color << 8 | 0xd0), 0.),
                    linear_color_stop(rgba(color << 8), 0.7),
                ]))
        };
        // A fine grid gives the backdrop blur sharp detail to soften.
        let mut grid = div().absolute().size_full();
        for i in 0..(width / 40.) as usize {
            grid = grid.child(
                div()
                    .absolute()
                    .left(px(i as f32 * 40.))
                    .w(px(1.))
                    .h_full()
                    .bg(rgba(0xffffff0b)),
            );
        }
        for i in 0..(height / 40.) as usize {
            grid = grid.child(
                div()
                    .absolute()
                    .top(px(i as f32 * 40.))
                    .h(px(1.))
                    .w_full()
                    .bg(rgba(0xffffff0b)),
            );
        }
        let aurora = |angle: f32| {
            GradientFill::linear(
                angle,
                [
                    linear_color_stop(rgb(0x22d3ee), 0.),
                    linear_color_stop(rgb(0x818cf8), 0.5),
                    linear_color_stop(rgb(0xf472b6), 1.),
                ],
            )
        };
        let hairline = |alpha: u32| {
            div().h(px(1.)).w_full().bg(GradientFill::linear(
                90.,
                [
                    linear_color_stop(rgba(0xffffff00), 0.),
                    linear_color_stop(rgba(0xffffff00 | alpha), 0.5),
                    linear_color_stop(rgba(0xffffff00), 1.),
                ],
            ))
        };
        let muted: Hsla = rgba(0xffffff8c).into();

        let bars = [38., 52., 44., 70., 58., 86., 64., 92., 74., 60., 82., 97.];
        let chart =
            div()
                .h(px(128.))
                .flex()
                .items_end()
                .gap(px(10.))
                .children(bars.into_iter().map(|value| {
                    div()
                        .flex_1()
                        .h(px(128. * value / 100.))
                        .rounded_t(px(6.))
                        .rounded_b(px(2.))
                        .bg(aurora(0.))
                        .mask_image(GradientFill::linear(
                            180.,
                            [
                                linear_color_stop(rgba(0xffffffff), 0.),
                                linear_color_stop(rgba(0xffffff33), 1.),
                            ],
                        ))
                }));

        let stat = |label: &'static str, value: &'static str| {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap_1()
                .px_4()
                .py_3()
                .rounded_xl()
                .bg(rgba(0xffffff0d))
                .border_1()
                .border_color(rgba(0xffffff14))
                .child(div().text_xs().text_color(muted).child(label))
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(value),
                )
        };

        let card = div()
            .absolute()
            .left(px(396.))
            .top(px(96.))
            .w(px(460.))
            .rounded(px(28.))
            .backdrop_blur(px(56.))
            .backdrop_saturate(1.6)
            .bg(rgba(0xffffff12))
            .border_1()
            .border_color(rgba(0xffffff29))
            .shadow_2xl()
            .overflow_hidden()
            .text_color(rgb(0xf5f7ff))
            .child(hairline(0x90))
            .child(
                div()
                    .p_7()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                // A conic ring around a dark core.
                                div()
                                    .size(px(42.))
                                    .rounded_full()
                                    .bg(GradientFill::conic(
                                        0.,
                                        [
                                            linear_color_stop(rgb(0x22d3ee), 0.),
                                            linear_color_stop(rgb(0x818cf8), 0.33),
                                            linear_color_stop(rgb(0xf472b6), 0.66),
                                            linear_color_stop(rgb(0x22d3ee), 1.),
                                        ],
                                    ))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(div().size(px(34.)).rounded_full().bg(rgb(0x141729))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child("Frame timing"),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(muted)
                                            .child("wgpu · last 12 seconds"),
                                    ),
                            )
                            .child(
                                div()
                                    .px_3()
                                    .py_1()
                                    .rounded_full()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x0b0d17))
                                    .bg(aurora(90.))
                                    .child("LIVE"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(52.))
                                    .line_height(px(52.))
                                    .font_weight(FontWeight::BOLD)
                                    .child("143.8"),
                            )
                            .child(div().pb_1().text_color(muted).child("fps")),
                    )
                    .child(chart)
                    .child(hairline(0x30))
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .child(stat("Frame", "6.9 ms"))
                            .child(stat("GPU", "3.1 ms"))
                            .child(stat("Draws", "214")),
                    ),
            );

        // A small glass chip over the headline, so the blur is visible on text.
        let chip = div()
            .absolute()
            .left(px(64.))
            .top(px(300.))
            .px_5()
            .py_3()
            .rounded_2xl()
            .backdrop_blur(px(24.))
            .bg(rgba(0x0b0d1766))
            .border_1()
            .border_color(rgba(0xffffff24))
            .shadow_lg()
            .text_sm()
            .text_color(rgb(0xe2e8ff))
            .font_family("Consolas")
            .child("backdrop-filter: blur(24px)");

        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(0x0b0d17))
            .child(glow(0xf472b6, -120., -160., 560.))
            .child(glow(0x6366f1, 380., -220., 620.))
            .child(glow(0x22d3ee, 560., 300., 560.))
            .child(grid)
            .child(
                div()
                    .absolute()
                    .left(px(56.))
                    .top(px(120.))
                    .flex()
                    .flex_col()
                    .text_color(rgb(0xffffff))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x67e8f9))
                            .child("GPUI CE · EFFECTS"),
                    )
                    .child(
                        div()
                            .text_size(px(112.))
                            .line_height(px(112.))
                            .font_weight(FontWeight::BLACK)
                            .child("Frost"),
                    )
                    .child(
                        div()
                            .text_size(px(112.))
                            .line_height(px(112.))
                            .font_weight(FontWeight::BLACK)
                            .text_color(rgba(0xffffff40))
                            .child("& Glow"),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(px(56.))
                    .bottom(px(64.))
                    .w(px(320.))
                    .text_sm()
                    .text_color(muted)
                    .child(
                        "Backdrop blur, saturation, masks and gradients, rendered on the GPU by wgpu.",
                    ),
            )
            .child(chip)
            .child(card)
    }
}

fn main() {
    env_logger::init();
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(960.), px(620.)), cx);
        cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Glass".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Glass),
        )
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        cx.activate(true);
    });
}
