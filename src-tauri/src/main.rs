#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
#[cfg(windows)]
mod autostart_windows;
mod catalog;
mod config;
mod detect;
mod discord;
#[cfg(target_os = "linux")]
mod linux_tray;
mod presence;
mod state;
mod tray;
mod updater;
mod window;

use tauri::{AppHandle, Manager, RunEvent};
use tauri_plugin_autostart::MacosLauncher;

use state::AppState;

const HIDDEN_ARG: &str = "--hidden";

pub fn show_window(app: &AppHandle) {
    window::show(app);
}

pub fn quit(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        window::close(&app);
        app.state::<AppState>().shutdown().await;
        app.exit(0);
    });
}

struct StderrLogger;

impl log::Log for StderrLogger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::max_level() && m.target().starts_with("spoteez")
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("[{}] {}", r.level(), r.args());
        }
    }
    fn flush(&self) {}
}

fn init_logging() {
    let level = match std::env::var("SPOTEEZ_LOG").as_deref() {
        Ok("debug") => log::LevelFilter::Debug,
        Ok("warn") => log::LevelFilter::Warn,
        Ok("off") => log::LevelFilter::Off,
        _ => log::LevelFilter::Info,
    };
    static LOGGER: StderrLogger = StderrLogger;
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(level);
    }
}

fn main() {
    init_logging();
    // WebKitGTK с DMA-BUF рендерером падает на части драйверов (NVIDIA, Wayland: «Error 71»).
    // Окно маленькое и статичное, программный путь ничего не стоит.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    // ring вместо aws-lc-rs: меньше бинарник и проще кросс-сборка; без постквантового обмена ключами.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let context = tauri::generate_context!();
    if std::env::args().any(|a| a == window::UI_ARG) {
        return window::run_ui(context);
    }
    let autostarted = std::env::args().any(|a| a == HIDDEN_ARG);

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if !argv.iter().any(|a| a == HIDDEN_ARG) {
                show_window(app);
            }
        }))
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, Some(vec![HIDDEN_ARG])))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(window::UiProcess::default())
        .setup(move |app| {
            // Только строка меню, без Dock (как и LSUIElement в Info.plist); окно — отдельный процесс.
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let paths = app.path();
            let state = AppState::new(paths.app_config_dir()?, paths.app_cache_dir()?);
            let hidden = state.take_hidden_after_update() || (autostarted && state.start_minimized());
            app.manage(state);
            let handle = app.handle().clone();
            #[cfg(target_os = "linux")]
            let tray_ok = linux_tray::library_present();
            #[cfg(not(target_os = "linux"))]
            let tray_ok = true;
            if tray_ok {
                tray::create(&handle)?;
            }
            #[cfg(target_os = "linux")]
            linux_tray::watch(&handle, tray_ok, hidden);
            let state = handle.state::<AppState>();
            if state.is_paired() {
                state.start_presence(&handle);
            }
            if hidden {
                let h = handle.clone();
                tauri::async_runtime::spawn(async move {
                    h.state::<AppState>().refresh_me(&h).await;
                });
            } else {
                show_window(&handle);
            }
            updater::spawn(handle.clone());
            Ok(())
        })
        .build(context)
        .expect("failed to build app");

    app.run(|_app, event| {
        // Повторный запуск из Finder/Launchpad: LaunchServices не стартует второй процесс, а шлёт reopen.
        #[cfg(target_os = "macos")]
        if let RunEvent::Reopen { .. } = event {
            show_window(_app);
        }
        if let RunEvent::ExitRequested { code: None, api, .. } = event {
            api.prevent_exit();
        }
    });
}
