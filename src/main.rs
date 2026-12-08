#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autoconfig;
mod backend;
mod config;
mod gui;
mod html;
mod images;
mod mime;
mod rules;
mod smtp;
mod theme;
mod web;

fn main() -> eframe::Result {
    // Hilfsprozess für die HTML-Darstellung (siehe web.rs)
    match std::env::args().nth(1).as_deref() {
        Some(web::ARG) => web::child_main(),
        Some(web::ARG_LIVE) => web::live_main(),
        _ => {}
    }
    // eine einzige Krypto-Implementierung (ring) für IMAP, SMTP und externe Bilder
    // (ring kennt keine Post-Quanten-Verfahren – wie bisher schon für IMAP/SMTP)
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/rivet-icon-256.png")).ok();
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("Rivet")
        .with_app_id("rivet")
        // keine Fensterleiste des Systems – Rivet zeichnet Logo und Fensterknöpfe selbst
        .with_decorations(false)
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([760.0, 480.0]);
    if let Some(i) = icon {
        viewport = viewport.with_icon(i);
    }
    let mut opts = eframe::NativeOptions { viewport, ..Default::default() };
    // Unter Wayland über XWayland laufen: die eingebettete HTML-Ansicht (markieren, kopieren,
    // Kontextmenü) braucht ein X11-Fenster. Abschalten mit RIVET_WAYLAND=1.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some() && std::env::var_os("DISPLAY").is_some() && std::env::var_os("RIVET_WAYLAND").is_none() {
        use winit::platform::x11::EventLoopBuilderExtX11;
        opts.event_loop_builder = Some(Box::new(|b| {
            b.with_x11();
        }));
    }
    eframe::run_native("rivet", opts, Box::new(|cc| Ok(Box::new(gui::RivetApp::new(cc)))))
}
