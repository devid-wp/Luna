//! Luna — точка входу десктопного застосунку.

mod connection;
mod controller;
mod qr;
mod share;
mod texts;

#[cfg(test)]
mod language_tests;

#[cfg(test)]
mod cli_tests;

use std::error::Error;

use tracing_subscriber::EnvFilter;

slint::include_modules!();

/// Ідентифікатор застосунку для Wayland/X11: збігається з назвою `luna.desktop`,
/// щоб оточення показувало іконку й назву з ярлика.
const APP_ID: &str = "luna";
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Що робити з параметрами командного рядка.
#[derive(Debug, PartialEq, Eq)]
enum Cli {
    Run,
    Print(String),
    Fail(String),
}

fn parse_args(args: impl IntoIterator<Item = std::ffi::OsString>) -> Cli {
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Cli::Run;
    };
    let first = first.to_string_lossy();
    match (first.as_ref(), args.next()) {
        ("--version" | "-V" | "--help" | "-h", Some(extra)) => {
            Cli::Fail(texts::unknown_argument(&extra.to_string_lossy()))
        }
        ("--version" | "-V", None) => Cli::Print(texts::version(VERSION)),
        ("--help" | "-h", None) => Cli::Print(texts::help()),
        (other, _) => Cli::Fail(texts::unknown_argument(other)),
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    match parse_args(std::env::args_os().skip(1)) {
        Cli::Run => {}
        Cli::Print(text) => {
            println!("{text}");
            return Ok(());
        }
        Cli::Fail(text) => {
            eprintln!("{text}");
            std::process::exit(2);
        }
    }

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
    // До показу вікна: інакше композитор уже отримав вікно без ідентифікатора.
    slint::set_xdg_app_id(APP_ID)?;
    tracing::info!(version = VERSION, "Luna запущено");
    // Єдиний медіаконвеєр: демонстрація → кодування → браузери учнів.
    let hub = luna_media::MediaHub::new(runtime.handle().clone(), luna_media::Settings::default());
    let controller = controller::Controller::new(
        runtime.handle().clone(),
        ui.as_weak(),
        hub.clone(),
        luna_network::NetworkManager::new(luna_network::platform()),
    );

    let share = share::ShareController::new(
        runtime.handle().clone(),
        share::platform_provider(),
        std::sync::Arc::new(hub),
        share::publisher(ui.as_weak()),
    );
    share::bind(&ui, &share);
    ui.on_reset_share({
        let share = share.clone();
        move || share.reset()
    });

    ui.on_check_connection({
        let controller = controller.clone();
        move || controller.check_connection()
    });
    let interfaces = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    ui.on_refresh_interfaces({
        let interfaces = interfaces.clone();
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let mut names = interfaces.borrow_mut();
                names.clear();
                let mut labels = vec![slint::SharedString::from("Автоматичний вибір мережі")];
                match luna_network::NetworkDiscovery::candidates(None, None) {
                    Ok(items) => {
                        for i in items {
                            if !names.contains(&i.name) {
                                labels.push(format!("{} · {}", i.name, i.network.ip).into());
                                names.push(i.name);
                            }
                        }
                    }
                    Err(error) => tracing::warn!(%error,"Немає активної локальної мережі"),
                }
                ui.set_selected_interface(0);
                ui.set_interfaces(slint::ModelRc::new(slint::VecModel::from(labels)));
            }
        }
    });
    ui.invoke_refresh_interfaces();
    ui.on_cancel_start({
        let controller = controller.clone();
        move || controller.cancel_start()
    });
    ui.on_create_session({
        let weak = ui.as_weak();
        let controller = controller.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let selected = usize::try_from(ui.get_selected_interface() - 1)
                    .ok()
                    .and_then(|i| interfaces.borrow().get(i).cloned());
                controller.create_session(selected)
            }
        }
    });
    ui.on_create_network({
        let controller = controller.clone();
        move || controller.create_network()
    });
    ui.on_create_network_confirmed({
        let controller = controller.clone();
        move || controller.start_network()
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
