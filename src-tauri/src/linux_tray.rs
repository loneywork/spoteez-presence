//! Linux: виден ли значок в трее. Tauri рисует его через libappindicator (StatusNotifierItem):
//! значок показывает хост SNI, которого нет в GNOME без расширения AppIndicator. Тогда программа
//! не должна исчезать: запуск с `--hidden` (автозапуск) показывает окно, а в окне есть «Выход».

use std::ffi::CStr;
use std::time::{Duration, Instant};

use gio::prelude::*;
use tauri::{AppHandle, Manager};

use crate::state::AppState;

/// Сколько ждать хост трея после входа в систему: автозапуск может опередить панель.
const HOST_WAIT: Duration = Duration::from_secs(20);
const RECHECK_EVERY: Duration = Duration::from_secs(30);

/// Есть ли libappindicator: без неё tray-icon падает при создании значка.
pub fn library_present() -> bool {
    const NAMES: [&CStr; 2] = [c"libayatana-appindicator3.so.1", c"libappindicator3.so.1"];
    NAMES.iter().any(|name| {
        // SAFETY: имя — корректная C-строка; библиотека остаётся загруженной (её всё равно загрузит tray-icon).
        !unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY) }.is_null()
    })
}

/// Зарегистрирован ли хост StatusNotifierItem (панель KDE, расширение AppIndicator в GNOME, waybar…).
pub fn host_registered() -> bool {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return false;
    };
    let reply = bus.call_sync(
        Some("org.kde.StatusNotifierWatcher"),
        "/StatusNotifierWatcher",
        "org.freedesktop.DBus.Properties",
        "Get",
        Some(&("org.kde.StatusNotifierWatcher", "IsStatusNotifierHostRegistered").to_variant()),
        Some(gio::glib::VariantTy::new("(v)").expect("type")),
        gio::DBusCallFlags::NO_AUTO_START,
        2000,
        gio::Cancellable::NONE,
    );
    reply
        .ok()
        .and_then(|v| v.child_value(0).as_variant())
        .and_then(|v| v.get::<bool>())
        .unwrap_or(false)
}

/// Следит за хостом трея. При запуске с `--hidden` без трея через [`HOST_WAIT`] показывает окно.
pub fn watch(app: &AppHandle, tray_created: bool, hidden: bool) {
    let app = app.clone();
    let started = Instant::now();
    let spawned = std::thread::Builder::new().name("tray-host".into()).spawn(move || {
        let mut window_shown = !hidden;
        let mut last = None;
        loop {
            let ok = tray_created && host_registered();
            if last != Some(ok) {
                log::info!("tray: {}", if ok { "visible" } else { "no StatusNotifierItem host" });
                app.state::<AppState>().set_tray_available(&app, ok);
                last = Some(ok);
            }
            let waiting = started.elapsed() < HOST_WAIT;
            if !ok && !waiting && !window_shown {
                log::info!("tray: not visible, showing the window");
                crate::show_window(&app);
                window_shown = true;
            }
            std::thread::sleep(if waiting && !ok { Duration::from_secs(1) } else { RECHECK_EVERY });
        }
    });
    if let Err(e) = spawned {
        log::warn!("tray watcher: {e}");
    }
}
