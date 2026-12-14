//! foobar 2001 - a Music Odyssey

mod app;
mod radio;
mod fingerprinting;
mod identify;
mod retro;
mod rsn;
mod art;
mod audio;
mod desktop;
mod model;
mod mpris;
mod vis;
mod wayland_dnd;

use std::path::PathBuf;
use std::sync::Arc;

fn usage() {
    println!(
        "{} - {} {}\n\n\
Usage: foobar2001 [OPTIONS] [FILES/FOLDERS...]\n\n\
Options:\n  \
--install-desktop     Add to the application menu and create a desktop shortcut\n  \
--install-menu        Add to the application menu only\n  \
--uninstall-desktop   Remove the menu entry, desktop shortcut and icons\n  \
--visualizer          Start in the full-screen visualizer\n  \
-h, --help            Show this help\n  \
-V, --version         Show version",
        app::APP_TITLE,
        app::APP_SUBTITLE,
        env!("CARGO_PKG_VERSION")
    );
}

fn main() -> eframe::Result {
    let mut files = Vec::new();
    let mut start_vis = false;
    for a in std::env::args_os().skip(1) {
        match a.to_str() {
            Some("--install-desktop") | Some("--install-menu") => {
                let desk = a == "--install-desktop";
                match desktop::install(desk) {
                    Ok(m) => println!("{m}"),
                    Err(e) => {
                        eprintln!("error: {e}");
                        std::process::exit(1);
                    }
                }
                return Ok(());
            }
            Some("--visualizer") => start_vis = true,
            Some("--uninstall-desktop") => {
                println!("{}", desktop::uninstall());
                return Ok(());
            }
            Some("-h") | Some("--help") => {
                usage();
                return Ok(());
            }
            Some("-V") | Some("--version") => {
                println!("foobar2001 {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Some(s) if s.starts_with("file://") => files.push(PathBuf::from(&s[7..])),
            _ => files.push(PathBuf::from(a)),
        }
    }

    let icon = image::load_from_memory(desktop::ICON_PNG).ok().map(|img| {
        let img = img.resize(256, 256, image::imageops::FilterType::Lanczos3).to_rgba8();
        let (w, h) = img.dimensions();
        Arc::new(egui::IconData { rgba: img.into_raw(), width: w, height: h })
    });
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("{} - {}", app::APP_TITLE, app::APP_SUBTITLE))
        .with_app_id(desktop::APP_ID)
        .with_inner_size([1180.0, 720.0])
        .with_min_inner_size([640.0, 380.0])
        .with_drag_and_drop(true);
    if start_vis {
        viewport = viewport.with_fullscreen(true);
    }
    if let Some(icon) = icon {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        multisampling: 4,
        ..Default::default()
    };
    eframe::run_native(
        desktop::APP_ID,
        options,
        Box::new(move |cc| {
            setup_fonts(&cc.egui_ctx);
            setup_style(&cc.egui_ctx);
            Ok(Box::new(app::App::new(cc, files, start_vis)))
        }),
    )
}

/// Use the desktop's own UI font (via fontconfig) so text looks native and smooth;
/// fall back to the bundled font if none is found.
fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut added = false;
    for pattern in ["sans-serif:weight=regular", "Noto Sans", "Cantarell", "DejaVu Sans"] {
        let Ok(out) = std::process::Command::new("fc-match").args(["-f", "%{file}", pattern]).output() else {
            break;
        };
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let lower = path.to_lowercase();
        // egui can only use TrueType/OpenType outlines.
        if !(lower.ends_with(".ttf") || lower.ends_with(".otf")) {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            fonts.font_data.insert("system-ui".into(), Arc::new(egui::FontData::from_owned(bytes)));
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "system-ui".into());
            added = true;
            break;
        }
    }
    if added {
        ctx.set_fonts(fonts);
    }
}

fn setup_style(ctx: &egui::Context) {
    use egui::{CornerRadius, FontFamily, FontId, TextStyle};
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, FontId::new(17.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 4.0);
        style.spacing.button_padding = egui::vec2(8.0, 3.0);
        style.spacing.menu_margin = egui::Margin::same(6);
        style.spacing.scroll.floating = true;
        let v = &mut style.visuals;
        v.selection.bg_fill = app::ACCENT.gamma_multiply(if v.dark_mode { 0.45 } else { 0.35 });
        v.selection.stroke.color = if v.dark_mode { egui::Color32::WHITE } else { egui::Color32::BLACK };
        v.hyperlink_color = app::ACCENT;
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = CornerRadius::same(5);
        }
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(8);
        style.animation_time = 0.12;
    });
}
