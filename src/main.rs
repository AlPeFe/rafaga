mod app;
mod cache;
mod decoder;
mod library;

use std::path::PathBuf;

use app::RafagaApp;

fn main() -> eframe::Result<()> {
    let mut target: Option<PathBuf> = None;

    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "rafaga {} — Visor ultrarrápido de JPEG, Fujifilm RAF (RAW real), PNG y WebP",
                    env!("CARGO_PKG_VERSION")
                );
                println!("Uso: rafaga [archivo | carpeta]");
                println!("\nAtajos:");
                println!("  ← / →, Espacio     Navegar entre fotos");
                println!("  R                  Alternar JPG <-> RAF en pares");
                println!("  D                  Modo RAF: RAW real rápido / RAW 1:1 / Preview Fuji");
                println!("  P                  Mostrar/ocultar receta Fujifilm (si el EXIF la incluye)");
                println!("  M                  Carpeta: Agrupados / Todos / Solo JPG / Solo RAF");
                println!("  [ / ]  o  , / .    Rotar 90° izq. / der. (solo visual)");
                println!("  Rueda / + / -      Zoom");
                println!("  0 / F              Ajustar a ventana");
                println!("  1                  Zoom 100%");
                println!("  F11 / Doble clic   Pantalla completa");
                println!("  I                  Mostrar/ocultar barra EXIF");
                println!("  H / ?              Mostrar/ocultar toda la interfaz (oculta por defecto)");
                println!("  Esc / Q            Salir");
                return Ok(());
            }
            "-v" | "--version" => {
                println!("rafaga {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ if target.is_none() => {
                target = Some(PathBuf::from(arg));
            }
            _ => {}
        }
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("rafaga")
        .with_app_id("rafaga")
        .with_inner_size([1280.0, 820.0])
        .with_min_inner_size([420.0, 300.0])
        .with_drag_and_drop(true);

    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };

    eframe::run_native(
        "rafaga",
        options,
        Box::new(move |cc| Ok(Box::new(RafagaApp::new(cc, target)))),
    )
}

fn load_app_icon() -> Option<egui::IconData> {
    let png_bytes = include_bytes!("../assets/icon_128.png");
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}
