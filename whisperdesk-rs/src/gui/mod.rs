//! Interface gráfica (gpui) — réplica fiel da interface Qt original.

pub mod anim;
pub mod config_panel;
pub mod controllers;
pub mod dialog;
pub mod dropzone;
pub mod history;
pub mod icons;
pub mod live;
pub mod main_window;
pub mod menu;
pub mod player;
pub mod progress;
pub mod queue;
pub mod result_view;
pub mod text_input;
pub mod theme;
pub mod widgets;

use gpui::{prelude::*, px, size, App, Application, Bounds, SharedString, TitlebarOptions, WindowBounds, WindowOptions};

pub fn run() {
    Application::new().with_assets(icons::Assets).run(|cx: &mut App| {
        text_input::bind_keys(cx);
        main_window::bind_keys(cx);
        let th = std::env::var("WD_THEME")
            .ok()
            .or_else(|| crate::config::get_str("theme"))
            .unwrap_or_else(|| "dark".into());
        theme::apply(if th == "light" { "light" } else { "dark" });
        let w = crate::config::get_i64("window_width", 1320).max(1040) as f32;
        let h = crate::config::get_i64("window_height", 840).max(680) as f32;
        let bounds = Bounds::centered(None, size(px(w), px(h)), cx);
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some(SharedString::from("WhisperDesk")), ..Default::default() }),
            window_min_size: Some(size(px(1040.), px(680.))),
            ..Default::default()
        };
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.open_window(opts, |window, cx| {
            theme::style_window_chrome(window);
            cx.new(|cx| main_window::MainWindow::new(window, cx))
        })
        .unwrap();
        cx.activate(true);
    });
}
