//! Общее состояние программы и переходы между экранами: привязка, работа, отвязка.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::{oneshot, Notify};
use tokio::time::Instant;

use crate::api::{Api, ApiError, PollResult, User};
use crate::catalog::{AiMode, AiTool, Platform};
use crate::config::{Config, ConfigStore};
use crate::discord::{self, Tokens};
use crate::presence::{self, Check, Cmd, Playing, PresenceHandle, Subscription};
use crate::tray;

pub const DOCS_URL: &str = "https://spoteez.cc/docs/presence";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Ru,
    En,
}

impl Lang {
    pub fn detect() -> Self {
        let loc = std::env::var("SPOTEEZ_LANG")
            .ok()
            .or_else(sys_locale::get_locale)
            .unwrap_or_default()
            .to_lowercase();
        if loc.starts_with("ru") {
            Lang::Ru
        } else {
            Lang::En
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Unpaired,
    Pairing,
    Paired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairingView {
    pub code: String,
    pub url: String,
    /// unix-время в миллисекундах
    pub expires_at: u64,
    pub net_error: bool,
}

/// То, что видит окно (событие `state`) и трей.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    pub version: &'static str,
    pub lang: Lang,
    pub os: &'static str,
    pub phase: Phase,
    pub pairing: Option<PairingView>,
    /// rejected | expired | network | rate_limited | server
    pub pair_error: Option<String>,
    pub retry_after: Option<u64>,
    pub user: Option<User>,
    pub game: Option<Playing>,
    /// Людей в звонке Discord.
    pub call: Option<u32>,
    /// Доступ к Discord есть: звонки показываются.
    pub show_calls: bool,
    pub paused: bool,
    pub start_minimized: bool,
    pub show_ai: bool,
    pub ai_mode: AiMode,
    /// Главный ИИ-инструмент; `None` — автоматически.
    pub primary_ai: Option<String>,
    pub ai_tools: Vec<AiTool>,
    pub updates_enabled: bool,
    pub net_error: bool,
    pub catalog_ready: bool,
    pub show_in_groups: bool,
    /// Сервер отвечает `403 subscription_required`: экран «Подпишитесь на канал».
    pub subscription: Option<Subscription>,
    /// Значок в трее виден. Нет (GNOME без AppIndicator) — окно само предлагает «Выход».
    pub tray_available: bool,
    /// Вышла новая версия программы.
    pub update: Option<crate::updater::UpdateView>,
}

#[derive(Default)]
struct Inner {
    cfg: Config,
    pairing: Option<PairingView>,
    pair_error: Option<String>,
    retry_after: Option<u64>,
    pair_task: Option<tauri::async_runtime::JoinHandle<()>>,
    presence: Option<PresenceHandle>,
    game: Option<Playing>,
    call: Option<u32>,
    net_error: bool,
    catalog_ready: bool,
    ai_tools: Vec<AiTool>,
    show_in_groups: bool,
    subscription: Option<Subscription>,
    tray_missing: bool,
    update: Option<crate::updater::UpdateView>,
    published: Option<Snapshot>,
}

pub struct AppState {
    pub lang: Lang,
    pub api: Api,
    pub cache_dir: PathBuf,
    /// Токены Discord изменились — опросить сейчас.
    pub discord_changed: Notify,
    device_name: String,
    config: ConfigStore,
    inner: Mutex<Inner>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn device_name() -> String {
    let name = sysinfo::System::host_name()
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Computer".into());
    name.chars().take(64).collect()
}

/// `subscribed` из `/me` противоречит последнему ответу на пульс — проверить пульсом сейчас.
fn needs_check(subscribed: Option<bool>, blocked: bool, paused: bool) -> bool {
    !paused && subscribed.is_some_and(|s| s == blocked)
}

/// Открыть ссылку в браузере или Telegram.
pub fn open_link(app: &AppHandle, url: &str) {
    #[cfg(target_os = "linux")]
    {
        let mut cmd = std::process::Command::new("xdg-open");
        cmd.arg(url);
        // AppRun подменяет LD_LIBRARY_PATH, GTK_*, GIO_MODULE_DIR на библиотеки из AppImage; браузер или
        // Telegram, запущенные с ними, могут не стартовать. xdg-open получает окружение системы.
        if let (Some(appdir), Some(_)) = (std::env::var_os("APPDIR"), std::env::var_os("APPIMAGE")) {
            for (key, value) in host_env(std::env::vars_os(), &appdir) {
                match value {
                    Some(v) => cmd.env(key, v),
                    None => cmd.env_remove(key),
                };
            }
        }
        for (key, value) in missing_session_env() {
            cmd.env(key, value);
        }
        match cmd.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
                return;
            }
            Err(e) => log::warn!("xdg-open: {e}"),
        }
    }
    if let Err(e) = app.opener().open_url(url, None::<&str>) {
        log::warn!("open url: {e}");
    }
}

/// Запущенная не из сеанса рабочего стола (сервис, терминал по ssh) программа не знает, где дисплей и
/// какой это рабочий стол, и xdg-open молча ничего не открывает. Недостающее берётся у `systemd --user`,
/// куда KDE и GNOME экспортируют окружение сеанса.
#[cfg(target_os = "linux")]
fn missing_session_env() -> Vec<(String, String)> {
    let has = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    if (has("WAYLAND_DISPLAY") || has("DISPLAY")) && has("XDG_CURRENT_DESKTOP") {
        return Vec::new();
    }
    let Ok(out) = std::process::Command::new("systemctl").args(["--user", "show-environment"]).output() else {
        return Vec::new();
    };
    session_env_from(&String::from_utf8_lossy(&out.stdout), has)
}

#[cfg(target_os = "linux")]
fn session_env_from(listing: &str, has: impl Fn(&str) -> bool) -> Vec<(String, String)> {
    const SESSION: [&str; 9] = [
        "WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY", "XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE",
        "XDG_SESSION_DESKTOP", "DESKTOP_SESSION", "KDE_FULL_SESSION", "KDE_SESSION_VERSION",
    ];
    listing
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, v)| SESSION.contains(k) && !has(k) && !v.is_empty() && !v.starts_with("$'"))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Переменные, которые AppRun (linuxdeploy и его GTK-плагин) поменял: списки путей — без каталогов
/// AppImage, остальное — удалить. `None` — удалить переменную.
#[cfg(target_os = "linux")]
pub(crate) fn host_env(
    vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    appdir: &std::ffi::OsStr,
) -> Vec<(std::ffi::OsString, Option<std::ffi::OsString>)> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    const LISTS: [&str; 3] = ["PATH", "LD_LIBRARY_PATH", "XDG_DATA_DIRS"];
    const APPRUN: [&str; 11] = [
        "APPDIR", "APPIMAGE", "ARGV0", "OWD", "GTK_DATA_PREFIX", "GTK_EXE_PREFIX", "GTK_PATH", "GTK_IM_MODULE_FILE",
        "GDK_PIXBUF_MODULE_FILE", "GIO_MODULE_DIR", "GSETTINGS_SCHEMA_DIR",
    ];
    // Ставит общий AppRun AppImage; у системы своих значений обычно нет.
    const APPRUN_PATHS: [&str; 7] = [
        "GI_TYPELIB_PATH", "PYTHONHOME", "PYTHONPATH", "PERLLIB", "QT_PLUGIN_PATH", "GST_PLUGIN_SYSTEM_PATH",
        "GST_PLUGIN_SYSTEM_PATH_1_0",
    ];
    let dir = appdir.as_bytes();
    let inside = |p: &[u8]| !dir.is_empty() && p.starts_with(dir);
    let mut out = Vec::new();
    for (key, value) in vars {
        let k = key.to_string_lossy();
        let v = value.as_bytes();
        if LISTS.contains(&k.as_ref()) {
            let kept: Vec<&[u8]> = v.split(|b| *b == b':').filter(|p| !p.is_empty() && !inside(p)).collect();
            if kept.len() != v.split(|b| *b == b':').filter(|p| !p.is_empty()).count() {
                let joined = kept.join(&b':');
                out.push((key, (!joined.is_empty()).then(|| std::ffi::OsString::from_vec(joined))));
            }
        } else if APPRUN.contains(&k.as_ref())
            || APPRUN_PATHS.contains(&k.as_ref()) && inside(v)
            || k == "GTK_THEME" && v.starts_with(b"Adwaita:")
        {
            out.push((key, None));
        }
    }
    out
}

pub(crate) fn allowed_link(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("tg://")
}

impl AppState {
    pub fn new(config_dir: PathBuf, cache_dir: PathBuf) -> Self {
        let config = ConfigStore::new(config_dir);
        let cfg = config.load();
        AppState {
            lang: Lang::detect(),
            api: Api::new(VERSION, Platform::current().api_name()),
            cache_dir,
            discord_changed: Notify::new(),
            device_name: device_name(),
            config,
            inner: Mutex::new(Inner {
                cfg,
                show_in_groups: true,
                ..Default::default()
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, cfg: &Config) {
        if let Err(e) = self.config.save(cfg) {
            log::error!("config save: {e}");
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        Self::snapshot_of(self.lang, &self.lock())
    }

    fn snapshot_of(lang: Lang, i: &Inner) -> Snapshot {
        let phase = if i.cfg.token.is_some() {
            Phase::Paired
        } else if i.pairing.is_some() {
            Phase::Pairing
        } else {
            Phase::Unpaired
        };
        let paired = phase == Phase::Paired;
        Snapshot {
            version: VERSION,
            lang,
            os: Platform::current().api_name(),
            phase,
            pairing: i.pairing.clone(),
            pair_error: i.pair_error.clone(),
            retry_after: i.retry_after,
            user: i.cfg.user.clone().filter(|_| paired),
            game: i.game.clone().filter(|_| paired),
            call: i.call.filter(|_| paired),
            show_calls: !i.cfg.discord_tokens.is_empty(),
            paused: i.cfg.paused,
            start_minimized: !i.cfg.show_window_on_autostart,
            show_ai: !i.cfg.hide_ai,
            ai_mode: i.cfg.ai_mode,
            primary_ai: i.cfg.primary_ai.clone(),
            ai_tools: i.ai_tools.clone(),
            updates_enabled: !i.cfg.disable_updates,
            net_error: i.net_error && paired,
            catalog_ready: i.catalog_ready,
            show_in_groups: i.show_in_groups,
            subscription: i.subscription.clone().filter(|_| paired),
            tray_available: !i.tray_missing,
            update: i.update.clone(),
        }
    }

    /// Отправляет состояние в окно и трей, если оно изменилось.
    pub fn publish(&self, app: &AppHandle) {
        let snap = {
            let mut i = self.lock();
            let snap = Self::snapshot_of(self.lang, &i);
            if i.published.as_ref() == Some(&snap) {
                return;
            }
            i.published = Some(snap.clone());
            snap
        };
        tray::update(app, &snap);
        crate::window::send_state(app, &snap);
    }

    pub fn set_presence(
        &self,
        app: &AppHandle,
        game: Option<Playing>,
        call: Option<u32>,
        net_error: bool,
        catalog_ready: bool,
        subscription: Option<Subscription>,
    ) {
        {
            let mut i = self.lock();
            i.game = game;
            i.call = call;
            i.net_error = net_error;
            i.catalog_ready = catalog_ready;
            i.subscription = subscription;
        }
        self.publish(app);
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn set_tray_available(&self, app: &AppHandle, available: bool) {
        self.lock().tray_missing = !available;
        self.publish(app);
    }

    /// «Я подписался»: пульс сразу, ответ — когда сервер ответил.
    pub async fn check_subscription(&self) -> Check {
        let (tx, rx) = oneshot::channel();
        let sent = self
            .lock()
            .presence
            .as_ref()
            .is_some_and(|p| p.tx.send(Cmd::Retry(Some(tx))).is_ok());
        if !sent {
            return Check::Failed;
        }
        match tokio::time::timeout(Duration::from_secs(30), rx).await {
            Ok(Ok(c)) => c,
            _ => Check::Failed,
        }
    }

    pub fn open_channel(&self, app: &AppHandle) {
        let url = self.lock().subscription.as_ref().and_then(|s| s.url.clone());
        if let Some(url) = url {
            open_link(app, &url);
        }
    }

    /// Команды окна, которых нет в `window::handle`.
    pub async fn ui_command(&self, app: &AppHandle, cmd: &str, args: &Value) -> Result<Value, String> {
        match cmd {
            "check_subscription" => serde_json::to_value(self.check_subscription().await).map_err(|e| e.to_string()),
            "open_channel" => {
                self.open_channel(app);
                Ok(Value::Null)
            }
            "set_show_calls" => {
                let tokens = if args.get("show").and_then(Value::as_bool).ok_or("missing show")? {
                    discord::request_access(&self.api).await?
                } else {
                    Tokens::new()
                };
                self.edit_discord_tokens(|t| *t = tokens);
                self.publish(app);
                Ok(Value::Null)
            }
            "quit" => {
                crate::quit(app);
                Ok(Value::Null)
            }
            _ => Err(format!("unknown command {cmd}")),
        }
    }

    /// Запуск цикла присутствия, если устройство привязано.
    pub fn start_presence(&self, app: &AppHandle) {
        let mut i = self.lock();
        if let Some(old) = i.presence.take() {
            old.stop();
        }
        if let Some(token) = i.cfg.token.clone() {
            i.presence = Some(presence::start(app, token, i.cfg.paused, i.cfg.ai()));
        }
    }

    /// Устройство отвязано (401 или кнопка «Отвязать»): забыть токен и вернуться к привязке.
    pub fn forget_device(&self, app: &AppHandle) {
        {
            let mut i = self.lock();
            if let Some(p) = i.presence.take() {
                p.stop();
            }
            i.cfg.token = None;
            i.cfg.user = None;
            i.cfg.discord_tokens.clear();
            i.game = None;
            i.call = None;
            i.net_error = false;
            i.show_in_groups = true;
            i.subscription = None;
            let cfg = i.cfg.clone();
            drop(i);
            self.save(&cfg);
        }
        self.publish(app);
    }

    pub fn updates_enabled(&self) -> bool {
        !self.lock().cfg.disable_updates
    }

    pub fn set_updates_enabled(&self, app: &AppHandle, enabled: bool) {
        let cfg = {
            let mut i = self.lock();
            i.cfg.disable_updates = !enabled;
            i.update = None;
            i.cfg.clone()
        };
        self.save(&cfg);
        self.publish(app);
    }

    pub fn set_update(&self, app: &AppHandle, update: Option<crate::updater::UpdateView>) {
        self.lock().update = update;
        self.publish(app);
    }

    /// Запущена игра (ИИ-инструмент не мешает обновлению).
    pub fn in_game(&self) -> bool {
        self.lock().game.as_ref().is_some_and(|g| !g.ai)
    }

    pub fn set_hidden_after_update(&self, on: bool) {
        let cfg = {
            let mut i = self.lock();
            i.cfg.hidden_after_update = on;
            i.cfg.clone()
        };
        self.save(&cfg);
    }

    /// Флаг «перезапущена обновлением» — один раз.
    pub fn take_hidden_after_update(&self) -> bool {
        let on = self.lock().cfg.hidden_after_update;
        if on {
            self.set_hidden_after_update(false);
        }
        on
    }

    pub fn start_minimized(&self) -> bool {
        !self.lock().cfg.show_window_on_autostart
    }

    pub fn set_start_minimized(&self, app: &AppHandle, minimized: bool) {
        let cfg = {
            let mut i = self.lock();
            i.cfg.show_window_on_autostart = !minimized;
            i.cfg.clone()
        };
        self.save(&cfg);
        self.publish(app);
    }

    pub fn set_show_ai(&self, app: &AppHandle, show: bool) {
        let cfg = {
            let mut i = self.lock();
            i.cfg.hide_ai = !show;
            if let Some(p) = &i.presence {
                let _ = p.tx.send(Cmd::Ai(i.cfg.ai()));
            }
            i.cfg.clone()
        };
        self.save(&cfg);
        self.publish(app);
    }

    pub fn discord_tokens(&self) -> Tokens {
        self.lock().cfg.discord_tokens.clone()
    }

    fn edit_discord_tokens(&self, edit: impl FnOnce(&mut Tokens)) {
        let cfg = {
            let mut i = self.lock();
            edit(&mut i.cfg.discord_tokens);
            i.cfg.clone()
        };
        self.save(&cfg);
        self.discord_changed.notify_one();
    }

    /// Новый токен вместо просроченного, если звонки не выключили, пока он продлевался.
    pub fn renew_discord_token(&self, account: &str, token: String) {
        self.edit_discord_tokens(|t| {
            if let Some(old) = t.get_mut(account) {
                *old = token;
            }
        });
    }

    /// Доступ отозван в настройках Discord.
    pub fn forget_discord_account(&self, app: &AppHandle, account: &str) {
        self.edit_discord_tokens(|t| {
            t.remove(account);
        });
        self.publish(app);
    }

    /// Окно узнает о списке из ближайшего `set_presence`.
    pub fn set_ai_tools(&self, tools: Vec<AiTool>) {
        self.lock().ai_tools = tools;
    }

    pub fn set_primary_ai(&self, app: &AppHandle, id: Option<String>) {
        let cfg = {
            let mut i = self.lock();
            i.cfg.primary_ai = id;
            if let Some(p) = &i.presence {
                let _ = p.tx.send(Cmd::Ai(i.cfg.ai()));
            }
            i.cfg.clone()
        };
        self.save(&cfg);
        self.publish(app);
    }

    pub fn set_ai_mode(&self, app: &AppHandle, mode: AiMode) {
        let cfg = {
            let mut i = self.lock();
            i.cfg.ai_mode = mode;
            if let Some(p) = &i.presence {
                let _ = p.tx.send(Cmd::Ai(i.cfg.ai()));
            }
            i.cfg.clone()
        };
        self.save(&cfg);
        self.publish(app);
    }

    pub fn set_paused(&self, app: &AppHandle, paused: bool) {
        {
            let mut i = self.lock();
            i.cfg.paused = paused;
            if let Some(p) = &i.presence {
                let _ = p.tx.send(Cmd::Pause(paused));
            }
            let cfg = i.cfg.clone();
            drop(i);
            self.save(&cfg);
        }
        self.publish(app);
    }

    pub fn paused(&self) -> bool {
        self.lock().cfg.paused
    }

    pub fn is_paired(&self) -> bool {
        self.lock().cfg.token.is_some()
    }

    fn pair_failed(&self, app: &AppHandle, error: &str, retry_after: Option<u64>) {
        {
            let mut i = self.lock();
            i.pairing = None;
            i.pair_task = None;
            i.pair_error = Some(error.into());
            i.retry_after = retry_after;
        }
        self.publish(app);
    }

    pub async fn start_pairing(&self, app: &AppHandle) {
        self.cancel_pairing(app);
        let os = Platform::current().api_name();
        let start = match self.api.pair(&self.device_name, os, VERSION).await {
            Ok(s) if allowed_link(&s.url) => s,
            Ok(s) => {
                log::error!("pair: unexpected url scheme {}", s.url);
                return self.pair_failed(app, "server", None);
            }
            Err(ApiError::RateLimited(s)) => return self.pair_failed(app, "rate_limited", Some(s)),
            Err(e) => {
                log::warn!("pair: {e}");
                let code = if matches!(e, ApiError::Network(_)) { "network" } else { "server" };
                return self.pair_failed(app, code, None);
            }
        };
        let expires_in = start.expires_in.clamp(10, 3600);
        let view = PairingView {
            code: start.code.clone(),
            url: start.url.clone(),
            expires_at: now_ms() + expires_in * 1000,
            net_error: false,
        };
        let deadline = Instant::now() + Duration::from_secs(expires_in);
        let task = tauri::async_runtime::spawn(poll_pairing(
            app.clone(),
            start.code,
            start.secret,
            Duration::from_secs(start.interval.clamp(1, 30)),
            deadline,
        ));
        {
            let mut i = self.lock();
            i.pair_error = None;
            i.retry_after = None;
            i.pairing = Some(view);
            i.pair_task = Some(task);
        }
        self.publish(app);
        self.open_pair_link(app);
    }

    pub fn open_pair_link(&self, app: &AppHandle) {
        let url = self.lock().pairing.as_ref().map(|p| p.url.clone());
        if let Some(url) = url {
            open_link(app, &url);
        }
    }

    pub fn cancel_pairing(&self, app: &AppHandle) {
        {
            let mut i = self.lock();
            if let Some(t) = i.pair_task.take() {
                t.abort();
            }
            i.pairing = None;
            i.pair_error = None;
            i.retry_after = None;
        }
        self.publish(app);
    }

    fn set_pair_net_error(&self, app: &AppHandle, net_error: bool) {
        {
            let mut i = self.lock();
            match i.pairing.as_mut() {
                Some(p) if p.net_error != net_error => p.net_error = net_error,
                _ => return,
            }
        }
        self.publish(app);
    }

    fn paired(&self, app: &AppHandle, token: String, user: User) {
        {
            let mut i = self.lock();
            i.pairing = None;
            i.pair_task = None;
            i.pair_error = None;
            i.cfg.token = Some(token);
            i.cfg.user = Some(user);
            let cfg = i.cfg.clone();
            drop(i);
            self.save(&cfg);
        }
        log::info!("paired");
        self.start_presence(app);
        self.publish(app);
    }

    /// Имя пользователя и настройки показа с сервера; 401 — устройство отвязано.
    pub async fn refresh_me(&self, app: &AppHandle) {
        let Some(token) = self.lock().cfg.token.clone() else {
            return;
        };
        match self.api.me(&token).await {
            Ok(me) => {
                {
                    let mut i = self.lock();
                    if i.cfg.token.as_deref() != Some(&token) {
                        return;
                    }
                    i.show_in_groups = me.show_in_groups;
                    // Канал и ссылку знает только ответ на пульс: если `/me` расходится с тем, что мы
                    // знаем, — пульс сразу (но не на паузе).
                    if needs_check(me.subscribed, i.subscription.is_some(), i.cfg.paused) {
                        if let Some(p) = &i.presence {
                            let _ = p.tx.send(Cmd::Retry(None));
                        }
                    }
                    if i.cfg.user.as_ref() != Some(&me.user) {
                        i.cfg.user = Some(me.user);
                        let cfg = i.cfg.clone();
                        drop(i);
                        self.save(&cfg);
                    }
                }
                self.publish(app);
            }
            Err(ApiError::Unauthorized) => self.forget_device(app),
            Err(e) => log::warn!("me: {e}"),
        }
    }

    pub async fn unlink(&self, app: &AppHandle) -> Result<(), String> {
        let Some(token) = self.lock().cfg.token.clone() else {
            return Ok(());
        };
        match self.api.unlink(&token).await {
            Ok(()) | Err(ApiError::Unauthorized) => {
                self.forget_device(app);
                Ok(())
            }
            Err(e) => {
                log::warn!("unlink: {e}");
                Err(if matches!(e, ApiError::Network(_)) { "network" } else { "server" }.into())
            }
        }
    }

    /// Перед выходом: последний пульс `null`, если игра была на сервере.
    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        let sent = self
            .lock()
            .presence
            .as_ref()
            .is_some_and(|p| p.tx.send(Cmd::Shutdown(tx)).is_ok());
        if sent {
            let _ = tokio::time::timeout(Duration::from_secs(4), rx).await;
        }
    }
}

async fn poll_pairing(app: AppHandle, code: String, secret: String, interval: Duration, deadline: Instant) {
    let state = app.state::<AppState>();
    loop {
        tokio::time::sleep(interval).await;
        if Instant::now() >= deadline {
            return state.pair_failed(&app, "expired", None);
        }
        match state.api.poll(&code, &secret).await {
            Ok(PollResult::Pending) => state.set_pair_net_error(&app, false),
            Ok(PollResult::Approved { token, user }) => return state.paired(&app, token, user),
            Ok(PollResult::Rejected) => return state.pair_failed(&app, "rejected", None),
            Ok(PollResult::Expired) => return state.pair_failed(&app, "expired", None),
            Err(ApiError::RateLimited(s)) => {
                tokio::time::sleep(Duration::from_secs(s.min(60))).await;
            }
            Err(e) => {
                log::warn!("pair poll: {e}");
                state.set_pair_net_error(&app, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn me_subscribed_triggers_check_only_on_mismatch() {
        assert!(needs_check(Some(false), false, false), "/me says not subscribed, pulses still pass");
        assert!(needs_check(Some(true), true, false), "subscribed while the screen is shown");
        assert!(!needs_check(Some(true), false, false));
        assert!(!needs_check(Some(false), true, false), "already on the screen, minute retry is enough");
        assert!(!needs_check(None, true, false), "old server without the field");
        assert!(!needs_check(Some(false), false, true), "nothing is sent while paused");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn appimage_env_is_stripped_for_xdg_open() {
        use std::ffi::OsString;
        let vars = [
            ("PATH", "/tmp/.mount_X/usr/bin/:/tmp/.mount_X/usr/sbin/:/usr/local/bin:/usr/bin"),
            ("LD_LIBRARY_PATH", "/tmp/.mount_X/usr/lib/:/tmp/.mount_X/lib/"),
            ("XDG_DATA_DIRS", "/tmp/.mount_X/usr/share:/usr/share:/usr/local/share"),
            ("GIO_MODULE_DIR", "/tmp/.mount_X//usr/lib/gio/modules"),
            ("GI_TYPELIB_PATH", "/tmp/.mount_X//usr/lib/girepository-1.0"),
            ("GTK_THEME", "Adwaita:dark"),
            ("PYTHONHOME", "/tmp/.mount_X/usr/"),
            ("QT_PLUGIN_PATH", "/tmp/.mount_X/usr/lib/qt5/plugins/:"),
            ("PERLLIB", "/tmp/.mount_X/usr/share/perl5/:"),
            ("GST_PLUGIN_SYSTEM_PATH_1_0", "/tmp/.mount_X/usr/lib/gstreamer-1.0:"),
            ("APPIMAGE", "/home/u/SpoTEEZ.AppImage"),
            ("HOME", "/home/u"),
            ("WAYLAND_DISPLAY", "wayland-0"),
        ]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let mut got: Vec<(String, Option<String>)> = host_env(vars.into_iter(), "/tmp/.mount_X".as_ref())
            .into_iter()
            .map(|(k, v)| (k.into_string().unwrap(), v.map(|v| v.into_string().unwrap())))
            .collect();
        got.sort();
        let want = [
            ("APPIMAGE", None),
            ("GIO_MODULE_DIR", None),
            ("GI_TYPELIB_PATH", None),
            ("GST_PLUGIN_SYSTEM_PATH_1_0", None),
            ("GTK_THEME", None),
            ("LD_LIBRARY_PATH", None),
            ("PATH", Some("/usr/local/bin:/usr/bin")),
            ("PERLLIB", None),
            ("PYTHONHOME", None),
            ("QT_PLUGIN_PATH", None),
            ("XDG_DATA_DIRS", Some("/usr/share:/usr/local/share")),
        ]
        .map(|(k, v)| (k.to_string(), v.map(str::to_string)));
        assert_eq!(got, want);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn session_env_from_systemd_user() {
        let listing = "HOME=/home/u\nDISPLAY=:0\nWAYLAND_DISPLAY=wayland-0\nXDG_CURRENT_DESKTOP=KDE\n\
                       KDE_FULL_SESSION=true\nXAUTHORITY=$'/run/user/1000/x\\nauth'\nPATH=/usr/bin\n";
        let got = session_env_from(listing, |k| k == "DISPLAY");
        let want = [("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "KDE"), ("KDE_FULL_SESSION", "true")]
            .map(|(k, v)| (k.to_string(), v.to_string()));
        assert_eq!(got, want);
    }

    #[test]
    fn links() {
        assert!(allowed_link("https://t.me/spoteezy"));
        assert!(allowed_link("tg://resolve?domain=spoteezy"));
        assert!(!allowed_link("http://t.me/spoteezy"));
        assert!(!allowed_link("file:///etc/passwd"));
    }
}
