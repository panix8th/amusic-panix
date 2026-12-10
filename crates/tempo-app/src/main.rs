//! Tempo: a RAM-light Apple Music player for Windows.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod art;
mod sys;

use tempo_core::{log_error, log_info, log_warn, paths};

slint::include_modules!();

fn main() {
    tempo_core::log::init(&paths::log_file());
    std::panic::set_hook(Box::new(|info| {
        let msg = info.to_string();
        log_error!("panic: {msg}");
        sys::message_box(
            "Tempo stopped",
            &format!(
                "Tempo ran into a problem and has to close.\n\n{msg}\n\nThe log file has details:\n{}",
                paths::log_file().display()
            ),
        );
    }));
    log_info!("Tempo {} starting ({} {})", tempo_core::VERSION, std::env::consts::OS, std::env::consts::ARCH);

    // The software renderer needs the least memory; SLINT_BACKEND overrides it.
    if std::env::var_os("SLINT_BACKEND").is_none()
        && let Err(e) = slint::BackendSelector::new().backend_name("winit-software".into()).select()
    {
        log_warn!("software renderer unavailable ({e}); using Slint's default");
    }

    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            log_error!("window: {e}");
            sys::message_box("Tempo", &format!("Tempo could not open its window.\n\n{e}"));
            return;
        }
    };
    let app = app::App::new(&ui);
    if let Err(e) = ui.run() {
        log_error!("event loop: {e}");
    }
    app.shutdown();
    log_info!("Tempo closed");
}
