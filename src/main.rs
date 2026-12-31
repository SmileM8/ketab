// Ketab - a light and fast reader for PDF, CBZ, EPUB and images.
//
// Rendering is done on the CPU (text is drawn from real glyph outlines, so it
// stays sharp at any zoom) and only the OpenGL (glow) backend is used, which
// keeps the program small and lets it run on old graphics hardware.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod annotations;
mod app;
mod book;
mod controls;
mod decode;
mod dialogs;
mod doc_panel;
mod epub;
mod font_download;
mod fonts;
mod help_ui;
mod highlighter;
mod library;
mod library_ui;
mod logo;
mod pdf;
mod prefs_ui;
mod raster;
mod search;
mod settings;
mod text;
mod text_settings;
mod theme;
mod tiles;
mod title_bar;
mod toc;
mod ui_kit;
mod util;
mod view_state;
mod zip;

use std::path::PathBuf;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.first().map(|s| s.as_str()) == Some("--render") && args.len() >= 5 {
        let path = PathBuf::from(&args[1]);
        let page: usize = args[2].parse::<usize>().unwrap_or(1).saturating_sub(1);
        let scale: f32 = args[3].parse().unwrap_or(1.0);
        match render_page(&path, page, scale, &args[4]) {
            Ok(msg) => println!("{msg}"),
            Err(e) => println!("error: {e}"),
        }
        return Ok(());
    }

    if args.first().map(|s| s.as_str()) == Some("--icon") && args.len() >= 2 {
        // Packaging helper: writes the multi-size Windows icon next to the exe.
        let out = PathBuf::from(&args[1]);
        let bytes = logo::ico_bytes(&[16, 24, 32, 48, 64, 128, 256]);
        match std::fs::write(&out, bytes) {
            Ok(_) => println!("wrote {}", out.display()),
            Err(e) => println!("error: {e}"),
        }
        return Ok(());
    }

    if args.first().map(|s| s.as_str()) == Some("--tile") && args.len() >= 9 {
        let path = PathBuf::from(&args[1]);
        let page: usize = args[2].parse::<usize>().unwrap_or(1).saturating_sub(1);
        let x: f32 = args[3].parse().unwrap_or(0.0);
        let y: f32 = args[4].parse().unwrap_or(0.0);
        let w: f32 = args[5].parse().unwrap_or(256.0);
        let h: f32 = args[6].parse().unwrap_or(256.0);
        let scale: f32 = args[7].parse().unwrap_or(1.0);
        match book::Document::open(&path) {
            Ok(doc) => {
                let canvas = doc.render_tile(
                    page,
                    raster::Rect::new(x, y, x + w, y + h),
                    scale,
                    (w * scale).round().max(1.0) as usize,
                    (h * scale).round().max(1.0) as usize,
                );
                match save_canvas(&canvas, &args[8]) {
                    Ok(_) => println!("wrote {} {}x{}", args[8], canvas.w, canvas.h),
                    Err(e) => println!("save error: {e}"),
                }
            }
            Err(e) => println!("error: {e}"),
        }
        return Ok(());
    }

    if args.first().map(|s| s.as_str()) == Some("--info") && args.len() >= 2 {
        match book::Document::open(&PathBuf::from(&args[1])) {
            Ok(doc) => {
                println!(
                    "{} ({}): {} pages",
                    doc.title,
                    doc.kind.label(),
                    doc.page_count()
                );
                if let Some(author) = &doc.author {
                    println!("  author: {author}");
                }
                println!("  table of contents: {} entries", doc.toc().len());
                for i in 0..doc.page_count().min(10) {
                    let (w, h) = doc.page_size(i);
                    println!("  page {} {:.0} x {:.0}", i + 1, w, h);
                }
            }
            Err(e) => println!("error: {e}"),
        }
        return Ok(());
    }

    if args.first().map(|s| s.as_str()) == Some("--search") && args.len() >= 3 {
        let query = args[2..].join(" ");
        match book::Document::open(&PathBuf::from(&args[1])) {
            Ok(doc) => {
                let hits = doc.search(&query);
                println!(
                    "{} hit(s) for \"{}\" in {} ({} pages)",
                    hits.len(),
                    query,
                    doc.title,
                    doc.page_count()
                );
                for hit in hits.iter().take(12) {
                    println!("  page {}: {}", hit.page + 1, hit.preview);
                }
            }
            Err(e) => println!("error: {e}"),
        }
        return Ok(());
    }

    let safe_mode = args.iter().any(|a| a == "--safe-mode")
        || std::env::var_os("KETAB_SAFE_MODE").is_some()
        || std::env::var_os("KETAB_SOFTWARE_GL").is_some();
    if safe_mode {
        // The reader reads this once at startup to pick the low-memory profile.
        // OpenGL selection stays on eframe's "prefer hardware, fall back to
        // software" path: eframe requires OpenGL 3.1, and forcing a non-
        // accelerated WGL pixel format on Windows only yields the legacy GDI
        // OpenGL 1.1 implementation. With Mesa's opengl32.dll beside the exe
        // the preferred path picks it up automatically.
        std::env::set_var("KETAB_SAFE_MODE", "1");
    }
    let path = args.iter().find(|a| !a.starts_with('-')).map(PathBuf::from);

    // The title bar is part of the app: src/title_bar.rs paints the themed
    // client-side chrome and provides the invisible edge/corner resize grips
    // that winit's undecorated Windows windows would otherwise lack. The
    // window stays opaque (no transparent-window artifacts) and keeps its
    // size limits, icon, resizability and taskbar identity.
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1150.0, 880.0])
        .with_min_inner_size([560.0, 420.0])
        .with_icon(logo::icon(256))
        .with_title("Ketab")
        .with_app_id("ketab")
        .with_decorations(false)
        .with_resizable(true);
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        vsync: true,
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        // Prefer hardware OpenGL and let the driver fall back to a software
        // OpenGL 3.1+ implementation when one is available.
        hardware_acceleration: eframe::HardwareAcceleration::Preferred,
        ..Default::default()
    };

    let result = eframe::run_native(
        "Ketab",
        options,
        Box::new(move |cc| {
            setup_style(&cc.egui_ctx);
            Ok(Box::new(app::Ketab::new(path)))
        }),
    );
    if let Err(e) = &result {
        show_fatal(
            &format!(
                "Ketab could not start its OpenGL window.\n\n{e}\n\nKetab needs OpenGL 3.1 or newer. \
             Update the graphics driver, try running ketab.exe --safe-mode (or set KETAB_SAFE_MODE=1) \
             for the low-memory / compatibility profile, or put Mesa's software OpenGL (opengl32.dll) \
             next to ketab.exe to run without a capable GPU. Settings > Performance also offers a Low memory profile."
            ),
        );
    }
    result
}

/// Report a startup failure. Release builds have no console, so on Windows the
/// message is shown in a message box instead of being lost on stderr.
fn show_fatal(message: &str) {
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let text = HSTRING::from(message);
        let title = HSTRING::from("Ketab");
        unsafe {
            MessageBoxW(None, &text, &title, MB_OK | MB_ICONERROR);
        }
    }
    #[cfg(not(windows))]
    eprintln!("{message}");
}

fn setup_style(ctx: &eframe::egui::Context) {
    use eframe::egui;
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.visuals.panel_fill = egui::Color32::from_rgb(30, 30, 33);
    style.text_styles = [
        (egui::TextStyle::Body, egui::FontId::proportional(14.0)),
        (egui::TextStyle::Button, egui::FontId::proportional(14.0)),
        (egui::TextStyle::Small, egui::FontId::proportional(12.0)),
        (egui::TextStyle::Heading, egui::FontId::proportional(18.0)),
        (egui::TextStyle::Monospace, egui::FontId::monospace(13.0)),
    ]
    .into();
    ctx.set_style(style);
}

fn render_page(
    path: &std::path::Path,
    page: usize,
    scale: f32,
    out: &str,
) -> Result<String, String> {
    let doc = book::Document::open(path)?;
    if page >= doc.page_count() {
        return Err("page out of range".into());
    }
    let (w, h) = doc.page_size(page);
    let dw = ((w * scale).round() as usize).max(1);
    let dh = ((h * scale).round() as usize).max(1);
    let canvas = doc.render_tile(page, raster::Rect::new(0.0, 0.0, w, h), scale, dw, dh);
    save_canvas(&canvas, out)?;
    Ok(format!("wrote {out} {dw}x{dh}"))
}

fn save_canvas(canvas: &raster::Canvas, out: &str) -> Result<(), String> {
    let mut buf = Vec::with_capacity(canvas.w * canvas.h * 4);
    for &p in &canvas.px {
        let a = (p >> 24) & 0xFF;
        let alpha = a.max(1);
        let r = (((p & 0xFF) * 255) / alpha).min(255);
        let g = ((((p >> 8) & 0xFF) * 255) / alpha).min(255);
        let b = ((((p >> 16) & 0xFF) * 255) / alpha).min(255);
        buf.extend_from_slice(&[r as u8, g as u8, b as u8, a as u8]);
    }
    let img = image::RgbaImage::from_raw(canvas.w as u32, canvas.h as u32, buf)
        .ok_or("bad image size")?;
    img.save(out).map_err(|e| e.to_string())?;
    Ok(())
}
