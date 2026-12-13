//! Luna — точка входу десктопного застосунку.

mod controller;
mod qr;
mod share;
mod texts;

#[cfg(test)]
mod language_tests;

use std::error::Error;

use tracing_subscriber::EnvFilter;

slint::include_modules!();

fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("luna-runtime")
        .build()?;

    let ui = MainWindow::new()?;
    // Єдиний медіаконвеєр: демонстрація → кодування → браузери учнів.
    let hub = luna_media::MediaHub::new(runtime.handle().clone(), luna_media::Settings::default());
    let controller =
        controller::Controller::new(runtime.handle().clone(), ui.as_weak(), hub.clone());

    let share = share::ShareController::new(
        runtime.handle().clone(),
        share::platform_provider(),
        std::sync::Arc::new(hub),
        share::publisher(ui.as_weak()),
    );
    share::bind(&ui, &share);

    ui.on_create_session({
        let controller = controller.clone();
        move || controller.create_session()
    });
    ui.on_end_session({
        let controller = controller.clone();
        let share = share.clone();
        move || {
            share.reset();
            controller.end_session()
        }
    });

    ui.run()?;
    share.shutdown();
    controller.shutdown();
    // Системний діалог вибору джерела неможливо перервати: не чекаємо його вічно.
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    Ok(())
}
