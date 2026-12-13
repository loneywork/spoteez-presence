//! Общее состояние программы и переходы между экранами: привязка, работа, отвязка.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::api::{Api, ApiError, PollResult, User};
use crate::catalog::Platform;
use crate::config::{Config, ConfigStore};
use crate::presence::{self, Cmd, Playing, PresenceHandle};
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
    pub paused: bool,
    pub net_error: bool,
    pub catalog_ready: bool,
    pub show_in_groups: bool,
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
    net_error: bool,
    catalog_ready: bool,
    show_in_groups: bool,
    published: Option<Snapshot>,
}

pub struct AppState {
    pub lang: Lang,
    pub api: Api,
    pub cache_dir: PathBuf,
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

fn allowed_link(url: &str) -> bool {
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
            paused: i.cfg.paused,
            net_error: i.net_error && paired,
            catalog_ready: i.catalog_ready,
            show_in_groups: i.show_in_groups,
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

    pub fn set_presence(&self, app: &AppHandle, game: Option<Playing>, net_error: bool, catalog_ready: bool) {
        {
            let mut i = self.lock();
            i.game = game;
            i.net_error = net_error;
            i.catalog_ready = catalog_ready;
        }
        self.publish(app);
    }

    /// Запуск цикла присутствия, если устройство привязано.
    pub fn start_presence(&self, app: &AppHandle) {
        let mut i = self.lock();
        if let Some(old) = i.presence.take() {
            old.stop();
        }
        if let Some(token) = i.cfg.token.clone() {
            i.presence = Some(presence::start(app, token, i.cfg.paused));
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
            i.game = None;
            i.net_error = false;
            i.show_in_groups = true;
            let cfg = i.cfg.clone();
            drop(i);
            self.save(&cfg);
        }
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
            if let Err(e) = app.opener().open_url(url, None::<&str>) {
                log::warn!("open url: {e}");
            }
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
