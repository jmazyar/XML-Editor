#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod chrome;
mod compare_view;
mod grid;
mod scroll;
mod tools_view;

use eframe::egui;
use std::ffi::OsStr;

fn main() -> eframe::Result {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/app_icon.png"))
        .expect("the icon is a PNG file");
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("XML Editor")
        .with_app_id("xml-editor")
        .with_icon(icon)
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([560.0, 360.0])
        .with_drag_and_drop(true);
    viewport = if chrome::OWN_BUTTONS {
        viewport.with_decorations(false)
    } else {
        viewport
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false)
    };
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "XML Editor",
        options,
        Box::new(move |cc| {
            let mut app = app::App::new(&cc.egui_ctx);
            match &args[..] {
                [flag, left, right] if flag == OsStr::new("--compare") => {
                    app.compare(left.as_ref(), right.as_ref());
                }
                [file, ..] => app.open(file.as_ref()),
                [] => {}
            }
            Ok(Box::new(app))
        }),
    )
}
