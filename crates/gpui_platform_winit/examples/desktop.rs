//! Desktop smoke test. Choose File > Finish after the credential check.
use std::rc::Rc;

use gpui::{popup::*, prelude::*, *};
use gpui_platform_winit::WinitPlatform;

actions!(desktop, [Finish]);

struct Label(&'static str);
impl Render for Label {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(rgb(0x203040))
            .text_color(rgb(0xffffff))
            .p_4()
            .child(self.0)
    }
}

fn main() {
    env_logger::init();
    Application::with_platform(Rc::new(WinitPlatform::new().with_window_menu_bars())).run(|cx| {
        cx.on_action(|_: &Finish, cx| {
            println!("menu dispatched");
            cx.quit();
        });
        cx.bind_keys([KeyBinding::new("ctrl-q", Finish, None)]);
        cx.set_menus([Menu::new("File").items([MenuItem::action("Finish", Finish)])]);
        cx.spawn(async move |cx| {
            let parent = cx
                .update(|cx| {
                    cx.open_window(
                        WindowOptions {
                            titlebar: Some(TitlebarOptions {
                                title: Some("Winit desktop check".into()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        |_, cx| cx.new(|_| Label("File > Finish to exit")),
                    )
                })
                .await?;
            let key = format!(
                "gpui-winit-smoke-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos()
            );
            let password = b"binary\0\xff";
            cx.update(|cx| cx.write_credentials(&key, "test", password))
                .await?;
            let read = cx.update(|cx| cx.read_credentials(&key)).await;
            cx.update(|cx| cx.delete_credentials(&key)).await?;
            anyhow::ensure!(read? == Some(("test".into(), password.to_vec())));
            anyhow::ensure!(cx.update(|cx| cx.read_credentials(&key)).await?.is_none());
            println!("credentials passed");
            cx.update(|cx| {
                cx.open_window(
                    WindowOptions {
                        kind: WindowKind::AnchoredPopup(PopupOptions {
                            parent: parent.into(),
                            anchor_rect: Bounds::new(
                                point(px(30.), px(50.)),
                                size(px(80.), px(20.)),
                            ),
                            anchor: PopupAnchor::BottomLeft,
                            gravity: PopupGravity::BottomRight,
                            constraint_adjustment: PopupConstraintAdjustment::SLIDE_X
                                | PopupConstraintAdjustment::SLIDE_Y,
                            offset: Point::default(),
                            grab: false,
                        }),
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            Point::default(),
                            size(px(260.), px(80.)),
                        ))),
                        focus: false,
                        titlebar: None,
                        ..Default::default()
                    },
                    |_, cx| cx.new(|_| Label("Credentials passed")),
                )
            })
            .await?;
            println!("popup opened");
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
    });
}
