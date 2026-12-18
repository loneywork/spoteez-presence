//! Автообновление: проверка через минуту после запуска и раз в 6 часов, загрузка в фоне, установка, когда не
//! запущена игра (установщик Windows не должен выкинуть из полноэкранной игры), перезапуск в трей.
//! Сами обновляются установщик Windows (NSIS), `.app` на macOS и AppImage; `.deb`/`.rpm` и portable `.exe`
//! только сообщают о новой версии.

use std::time::Duration;

use serde::Serialize;
use tauri::utils::config::BundleType;
use tauri::{AppHandle, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::state::AppState;

const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const IDLE_RETRY: Duration = Duration::from_secs(5 * 60);


#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateView {
    pub version: String,
    /// Сборка не обновляется сама (deb/rpm, portable): только ссылка на скачивание.
    pub manual: bool,
}

fn self_updating() -> bool {
    matches!(
        tauri::utils::platform::bundle_type(),
        Some(BundleType::AppImage | BundleType::Nsis | BundleType::App)
    )
}

pub fn spawn(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            if let Err(e) = check_and_install(&app).await {
                log::warn!("update: {e}");
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

async fn check(app: &AppHandle) -> Result<Option<Update>, String> {
    let updater = app
        .updater_builder()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())?;
    updater.check().await.map_err(|e| e.to_string())
}

async fn check_and_install(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    if !state.updates_enabled() {
        return Ok(());
    }
    let Some(update) = check(app).await? else {
        state.set_update(app, None);
        return Ok(());
    };
    if !state.updates_enabled() {
        return Ok(());
    }
    let manual = !self_updating();
    log::info!("update: {} available (manual: {manual})", update.version);
    state.set_update(app, Some(UpdateView { version: update.version.clone(), manual }));
    if manual {
        return Ok(());
    }
    // Не держим весь AppImage в памяти на протяжении игры.
    while state.updates_enabled() && state.in_game() {
        tokio::time::sleep(IDLE_RETRY).await;
    }
    if !state.updates_enabled() {
        return Ok(());
    }
    let bytes = match update.download(|_, _| {}, || {}).await {
        Ok(bytes) => bytes,
        Err(e) => {
            state.set_update(app, None);
            return Err(e.to_string());
        }
    };
    if !state.updates_enabled() || state.in_game() {
        return Ok(());
    }
    log::info!("update: installing {}", update.version);
    state.set_hidden_after_update(true);
    crate::window::close(app);
    if let Err(e) = update.install(&bytes) {
        state.set_hidden_after_update(false);
        // Например, .app запущен из образа диска или перенесён Gatekeeper — тогда обновлять вручную.
        state.set_update(app, Some(UpdateView { version: update.version.clone(), manual: true }));
        return Err(e.to_string());
    }
    relaunch();
    app.exit(0);
    Ok(())
}

/// Windows перезапускает программу сам (установщик с `/R`); здесь — после выхода этого процесса.
fn relaunch() {
    #[cfg(target_os = "linux")]
    if let (Some(appimage), Some(appdir)) = (std::env::var_os("APPIMAGE"), std::env::var_os("APPDIR")) {
        // Окружение без путей старого образа (LD_LIBRARY_PATH и пр. от AppRun), иначе новый процесс держит
        // его смонтированным. Отдельная служба не наследует дескрипторы и библиотеки AppRun.
        let script = "sleep 2; exec \"$0\"";
        let command = |program: &str, args: &[&str]| {
            let mut cmd = std::process::Command::new(program);
            cmd.current_dir("/").args(args).arg(&appimage);
            for (key, value) in crate::state::host_env(std::env::vars_os(), &appdir) {
                match value {
                    Some(v) => cmd.env(key, v),
                    None => cmd.env_remove(key),
                };
            }
            cmd
        };
        let scheduled = command("systemd-run", &["--user", "--quiet", "--collect", "--expand-environment=no", "sh", "-c", script])
            .status()
            .is_ok_and(|s| s.success());
        if scheduled {
            return;
        }
        if let Err(e) = command("sh", &["-c", script]).spawn() {
            log::warn!("update: relaunch: {e}");
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(bundle) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).map(|p| p.to_path_buf()))
    {
        let spawned = std::process::Command::new("sh")
            .args(["-c", "sleep 2; open \"$0\""])
            .arg(&bundle)
            .spawn();
        if let Err(e) = spawned {
            log::warn!("update: relaunch: {e}");
        }
    }
}
