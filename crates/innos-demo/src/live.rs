use anyhow::Result;
use gpui::{App, AppContext, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowBounds, WindowOptions, actions, px, size};
use gpui_platform::application;
use ui::Assets;

use crate::{
    fake::Fake,
    panel::{MARGIN, Panel, WIDTH, smallest},
    scene::{Scene, setup},
};

actions!(innos_demo, [Quit, ToggleControls]);

pub fn run(scene: Scene) -> Result<()> {
    let fake = Fake::new(&scene, false)?;
    application().with_http_client(fake.clone()).with_assets(Assets).run(move |cx: &mut App| {
        setup(&scene, &fake, cx).expect("fonts load");
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None), KeyBinding::new("cmd-/", ToggleControls, None)]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.set_menus([
            Menu::new("innos demo").items([MenuItem::action("Quit", Quit)]),
            Menu::new("View").items([MenuItem::action("Show or hide the controls", ToggleControls)]),
        ]);

        let (width, height) = scene.sizes[0];
        let mut bounds = Bounds::centered(None, size(px(width + WIDTH + MARGIN * 2.), px(height + MARGIN * 2.)), cx);
        if let Some(display) = cx.primary_display() {
            bounds = bounds.intersect(&display.visible_bounds());
        }
        let shown = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(smallest()),
            titlebar: Some(TitlebarOptions { title: Some("innos demo".into()), ..Default::default() }),
            ..Default::default()
        };
        let window = cx.open_window(shown, move |window, cx| cx.new(|cx| Panel::new(scene, fake, window, cx)));
        cx.spawn(async move |cx| {
            let window = window.await.expect("the demo's window opens");
            cx.update(|cx| {
                cx.on_window_closed(move |cx, closed| {
                    if closed == window.window_id() {
                        cx.quit();
                    }
                })
                .detach();
                cx.on_action(move |_: &ToggleControls, cx| {
                    let _ = window.update(cx, |panel, _, cx| panel.toggle(cx));
                });
                cx.activate(true);
            });
        })
        .detach();
    });
    Ok(())
}
