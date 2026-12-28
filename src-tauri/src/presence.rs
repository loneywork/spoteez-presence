//! Цикл присутствия: опрос процессов, пульс (PROTOCOL.md §2), фоновое обновление каталога.

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Manager};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep_until, timeout, Instant};

use crate::api::{ApiError, HeartbeatGame};
use crate::catalog::{AiPrefs, CatalogStore, Matcher, Platform, Refresh, Source};
use crate::detect::Detector;
use crate::state::AppState;

pub const SCAN_EVERY: Duration = Duration::from_secs(15);
const CATALOG_CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
const DEFAULT_INTERVAL: u64 = 30;
const BACKOFF_CAP_SECS: u64 = 60;
/// Повтор пульса, пока сервер отвечает `403 subscription_required`.
pub const SUBSCRIPTION_RETRY: Duration = Duration::from_secs(60);

/// Сервер не принимает пульсы, пока пользователь не подпишется на канал (PROTOCOL.md §2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Subscription {
    /// `@spoteezy`; если сервер не прислал имя — из ссылки `t.me/…`.
    pub channel: Option<String>,
    /// Только `https://` или `tg://`.
    pub url: Option<String>,
}

impl Subscription {
    pub fn new(channel: Option<String>, url: Option<String>) -> Self {
        let url = url.map(|u| u.trim().to_string()).filter(|u| crate::state::allowed_link(u));
        let channel = channel
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .or_else(|| url.as_deref().and_then(channel_from_url));
        Subscription { channel, url }
    }
}

/// `https://t.me/spoteezy` → `@spoteezy`; ссылки-приглашения (`+…`, `joinchat`) имени не дают.
fn channel_from_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://t.me/").or_else(|| url.strip_prefix("https://telegram.me/"))?;
    let name = rest.split(['/', '?', '#']).next()?;
    let ok = name.len() >= 4 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && name != "joinchat";
    ok.then(|| format!("@{name}"))
}

/// Результат кнопки «Я подписался».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    Subscribed,
    Required,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Playing {
    pub id: String,
    pub name: String,
    pub icon_hash: Option<String>,
    pub started_at: u64,
    /// ИИ-инструмент («вайбкодит в …»), а не игра.
    pub ai: bool,
    pub source: Source,
    /// ИИ-инструмент, открытый одновременно с игрой.
    pub also: Option<Box<Playing>>,
}

impl Playing {
    fn same(&self, other: &Playing) -> bool {
        self.id == other.id
            && self.started_at == other.started_at
            && same(self.also.as_deref(), other.also.as_deref(), Playing::same)
    }

    fn of(d: crate::catalog::Detected<'_>) -> Self {
        Playing {
            id: d.game.id.clone(),
            name: d.game.name.clone(),
            icon_hash: d.game.icon_hash.clone(),
            started_at: d.started_at,
            ai: d.game.ai,
            source: d.source,
            also: None,
        }
    }
}

/// Всё, что уходит в одном пульсе.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    pub playing: Option<Playing>,
    /// Людей в звонке Discord вместе с пользователем.
    pub call: Option<u32>,
}

impl Activity {
    /// `None` — ничего не запущено и звонка нет.
    fn new(playing: Option<Playing>, call: Option<u32>) -> Option<Self> {
        (playing.is_some() || call.is_some()).then_some(Activity { playing, call })
    }

    fn same(&self, other: &Activity) -> bool {
        self.call == other.call && same(self.playing.as_ref(), other.playing.as_ref(), Playing::same)
    }
}

fn same<T>(a: Option<&T>, b: Option<&T>, eq: impl Fn(&T, &T) -> bool) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => eq(a, b),
        _ => false,
    }
}

/// Когда и что отправлять. Без ввода-вывода, чтобы логику можно было проверить тестами.
#[derive(Debug)]
pub struct Planner {
    /// То, что сервер знает после последнего успешного пульса.
    reported: Option<Activity>,
    last_ok: Option<Instant>,
    interval: Duration,
    retry_at: Option<Instant>,
    failures: u32,
    /// Последний ответ — `403 subscription_required`: повтор раз в минуту, даже когда игры нет.
    blocked: bool,
    /// Отправить сейчас, мимо ожидания («Я подписался», проверка по `subscribed` из `/me`).
    force: bool,
    /// На паузе подписка сама не перепроверяется — только по кнопке.
    paused: bool,
}

impl Default for Planner {
    fn default() -> Self {
        Planner {
            reported: None,
            last_ok: None,
            interval: Duration::from_secs(DEFAULT_INTERVAL),
            retry_at: None,
            failures: 0,
            blocked: false,
            force: false,
            paused: false,
        }
    }
}

impl Planner {
    fn pending(&self, want: Option<&Activity>) -> bool {
        if self.force {
            return true;
        }
        if self.blocked {
            return !self.paused;
        }
        !same(want, self.reported.as_ref(), Activity::same) || want.is_some()
    }

    /// `Some(x)` — отправить пульс `x` (`None` внутри — «ничего не запущено»).
    pub fn decide(&self, now: Instant, want: Option<&Activity>) -> Option<Option<Activity>> {
        if !self.pending(want) {
            return None;
        }
        if self.force {
            return Some(want.cloned());
        }
        if self.retry_at.is_some_and(|t| now < t) {
            return None;
        }
        if self.blocked {
            return Some(want.cloned());
        }
        if !same(want, self.reported.as_ref(), Activity::same) {
            return Some(want.cloned());
        }
        let due = self.last_ok.is_none_or(|t| now >= t + self.interval);
        due.then(|| want.cloned())
    }

    /// Ближайший момент, когда `decide` может вернуть отправку.
    pub fn next_due(&self, now: Instant, want: Option<&Activity>) -> Option<Instant> {
        if !self.pending(want) {
            return None;
        }
        if self.force {
            return Some(now);
        }
        if let Some(t) = self.retry_at.filter(|t| *t > now) {
            return Some(t);
        }
        if self.blocked || !same(want, self.reported.as_ref(), Activity::same) {
            return Some(now);
        }
        Some(self.last_ok.map_or(now, |t| t + self.interval))
    }

    pub fn on_success(&mut self, now: Instant, sent: Option<Activity>, interval_secs: u64) {
        self.reported = sent;
        self.last_ok = Some(now);
        self.interval = Duration::from_secs(interval_secs.clamp(5, 300));
        self.retry_at = None;
        self.failures = 0;
        self.blocked = false;
        self.force = false;
    }

    /// `403 subscription_required`: сервер закрыл сессию, следующая попытка — через минуту.
    pub fn on_subscription_required(&mut self, now: Instant) {
        self.reported = None;
        self.blocked = true;
        self.force = false;
        self.failures = 0;
        self.retry_at = Some(now + SUBSCRIPTION_RETRY);
    }

    /// Повторить пульс сразу, не дожидаясь минуты или бэкоффа.
    pub fn retry_now(&mut self) {
        self.force = true;
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    pub fn on_failure(&mut self, now: Instant, retry_after: Option<u64>) {
        self.force = false;
        self.failures += 1;
        let backoff = 5u64.saturating_mul(1 << (self.failures - 1).min(6)).min(BACKOFF_CAP_SECS);
        let secs = retry_after.map_or(backoff, |s| s.clamp(1, 600));
        self.retry_at = Some(now + Duration::from_secs(secs));
    }

    /// Есть неотправленный пульс после ошибки сети.
    pub fn failing(&self, want: Option<&Activity>) -> bool {
        self.failures > 0 && self.pending(want)
    }

    pub fn reported(&self) -> Option<&Activity> {
        self.reported.as_ref()
    }
}

pub enum Cmd {
    Pause(bool),
    /// Настройки ИИ-инструментов; `None` — не показывать.
    Ai(Option<AiPrefs>),
    Catalog(Arc<Matcher>),
    /// Людей в звонке Discord; `None` — звонка нет.
    Call(Option<u32>),
    /// Повторить пульс сразу (проверка подписки); результат — в канал, если он есть.
    Retry(Option<oneshot::Sender<Check>>),
    /// Выход из программы: один `null`, если сервер считает, что игра идёт.
    Shutdown(oneshot::Sender<()>),
}

pub struct PresenceHandle {
    pub tx: mpsc::UnboundedSender<Cmd>,
    tasks: [tauri::async_runtime::JoinHandle<()>; 3],
}

impl PresenceHandle {
    pub fn stop(self) {
        for t in self.tasks {
            t.abort();
        }
    }
}

pub fn start(app: &AppHandle, token: String, paused: bool, ai: Option<AiPrefs>) -> PresenceHandle {
    let (tx, rx) = mpsc::unbounded_channel();
    let main = tauri::async_runtime::spawn(run(app.clone(), token, paused, ai, rx));
    let catalog = tauri::async_runtime::spawn(catalog_task(app.clone(), tx.clone()));
    let call = tauri::async_runtime::spawn(crate::discord::watch(app.clone(), tx.clone()));
    PresenceHandle {
        tx,
        tasks: [main, catalog, call],
    }
}

async fn catalog_task(app: AppHandle, tx: mpsc::UnboundedSender<Cmd>) {
    let state = app.state::<AppState>();
    let mut store = CatalogStore::new(state.cache_dir.clone());
    let cached = tauri::async_runtime::spawn_blocking({
        let dir = state.cache_dir.clone();
        move || CatalogStore::new(dir).load_cached().map(|c| Matcher::new(&c, Platform::current()))
    })
    .await
    .ok()
    .flatten();
    let mut have = cached.is_some();
    if let Some(m) = cached {
        log::info!("catalog: {} games from cache", m.len());
        let _ = tx.send(Cmd::Catalog(Arc::new(m)));
        trim_heap();
    }
    loop {
        if store.is_due(have) {
            match store.refresh(&state.api, have).await {
                Ok(Refresh::Updated(c)) => {
                    let m = Matcher::new(&c, Platform::current());
                    log::info!("catalog: updated {} ({} games for this OS)", c.version, m.len());
                    drop(c);
                    have = true;
                    let _ = tx.send(Cmd::Catalog(Arc::new(m)));
                    trim_heap();
                }
                Ok(Refresh::NotModified) => log::info!("catalog: not modified"),
                Err(e) => log::warn!("catalog: {e}"),
            }
        }
        tokio::time::sleep(if have { CATALOG_CHECK_EVERY } else { Duration::from_secs(60) }).await;
    }
}

fn reply(checks: &mut Vec<oneshot::Sender<Check>>, result: Check) {
    for c in checks.drain(..) {
        let _ = c.send(result);
    }
}

/// glibc не возвращает освобождённую после разбора каталога память сама.
fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

async fn run(app: AppHandle, token: String, mut paused: bool, mut ai_prefs: Option<AiPrefs>, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    let state = app.state::<AppState>();
    let api = state.api.clone();
    let self_pid = std::process::id();
    let mut detector: Option<Detector> = None;
    let mut matcher: Option<Arc<Matcher>> = None;
    let mut planner = Planner::default();
    planner.set_paused(paused);
    let mut detected: Option<Playing> = None;
    let mut call: Option<u32> = None;
    let mut subscription: Option<Subscription> = None;
    let mut checks: Vec<oneshot::Sender<Check>> = Vec::new();
    let mut next_scan = Instant::now();

    loop {
        let now = Instant::now();
        if let Some(m) = matcher.as_ref().filter(|_| now >= next_scan) {
            let d = detector.get_or_insert_with(Detector::new);
            let t = std::time::Instant::now();
            let procs = d.processes();
            log::debug!("scan: {} processes in {:?}", procs.len(), t.elapsed());
            let (game, ai) = m.detect_both(&procs, self_pid, ai_prefs.as_ref());
            let found = match (game, ai) {
                (Some(g), ai) => Some(Playing { also: ai.map(|a| Box::new(Playing::of(a))), ..Playing::of(g) }),
                (None, ai) => ai.map(Playing::of),
            };
            if !same(found.as_ref(), detected.as_ref(), Playing::same) {
                log::info!("detected: {:?}", found.as_ref().map(|g| (&g.name, &g.source)));
            }
            detected = found;
            next_scan = now + SCAN_EVERY;
        }

        let want = if paused { None } else { Activity::new(detected.clone(), call) };
        if let Some(send) = planner.decide(now, want.as_ref()) {
            fn item(g: &Playing) -> HeartbeatGame<'_> {
                HeartbeatGame {
                    id: &g.id,
                    name: &g.name,
                    icon_hash: g.icon_hash.as_deref(),
                }
            }
            let playing = send.as_ref().and_then(|a| a.playing.as_ref());
            let people = send.as_ref().and_then(|a| a.call);
            let ai = playing.and_then(|g| g.also.as_deref()).map(|a| (item(a), a.started_at));
            match api.heartbeat(&token, playing.map(item), playing.map(|g| g.started_at), ai, people).await {
                Ok(interval) => {
                    log::info!("heartbeat ok: {:?}, call {people:?}", playing.map(|g| &g.name));
                    planner.on_success(Instant::now(), send, interval);
                    subscription = None;
                    reply(&mut checks, Check::Subscribed);
                }
                Err(ApiError::Unauthorized) => {
                    log::warn!("heartbeat: token revoked");
                    state.forget_device(&app);
                    return;
                }
                Err(ApiError::SubscriptionRequired { channel, url }) => {
                    log::warn!("heartbeat: subscription required ({channel:?})");
                    planner.on_subscription_required(Instant::now());
                    subscription = Some(Subscription::new(channel, url));
                    reply(&mut checks, Check::Required);
                }
                Err(e) => {
                    let retry = match e {
                        ApiError::RateLimited(s) => Some(s),
                        _ => None,
                    };
                    log::warn!("heartbeat failed: {e}");
                    planner.on_failure(Instant::now(), retry);
                    reply(&mut checks, Check::Failed);
                }
            }
        }

        state.set_presence(
            &app,
            detected.clone(),
            call,
            planner.failing(want.as_ref()),
            matcher.is_some(),
            subscription.clone(),
        );

        let now = Instant::now();
        let mut wake = if matcher.is_some() { next_scan } else { now + Duration::from_secs(3600) };
        if let Some(t) = planner.next_due(now, want.as_ref()) {
            wake = wake.min(t);
        }
        tokio::select! {
            _ = sleep_until(wake) => {}
            cmd = rx.recv() => match cmd {
                None => return,
                Some(Cmd::Pause(p)) => {
                    paused = p;
                    planner.set_paused(p);
                }
                Some(Cmd::Ai(v)) => {
                    ai_prefs = v;
                    next_scan = Instant::now();
                }
                Some(Cmd::Call(people)) => call = people,
                Some(Cmd::Retry(done)) => {
                    planner.retry_now();
                    checks.extend(done);
                }
                Some(Cmd::Catalog(m)) => {
                    state.set_ai_tools(m.ai_tools());
                    matcher = Some(m);
                    next_scan = Instant::now();
                }
                Some(Cmd::Shutdown(done)) => {
                    if planner.reported().is_some() {
                        let _ = timeout(Duration::from_secs(3), api.heartbeat(&token, None, None, None, None)).await;
                    }
                    let _ = done.send(());
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(id: &str, started: u64) -> Activity {
        let playing = Playing {
            id: id.into(),
            name: id.to_uppercase(),
            icon_hash: None,
            started_at: started,
            ai: false,
            source: Source::default(),
            also: None,
        };
        Activity { playing: Some(playing), call: None }
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn nothing_running_sends_nothing() {
        let p = Planner::default();
        let t = Instant::now();
        assert_eq!(p.decide(t, None), None);
        assert_eq!(p.next_due(t, None), None);
    }

    #[test]
    fn game_start_is_sent_immediately_then_every_interval() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        let cs = g("cs", 100);
        assert_eq!(p.decide(t0, Some(&cs)), Some(Some(cs.clone())));
        p.on_success(t0, Some(cs.clone()), 30);
        assert_eq!(p.decide(t0 + secs(15), Some(&cs)), None);
        assert_eq!(p.next_due(t0 + secs(15), Some(&cs)), Some(t0 + secs(30)));
        assert_eq!(p.decide(t0 + secs(30), Some(&cs)), Some(Some(cs.clone())));
    }

    #[test]
    fn server_interval_is_respected() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        let cs = g("cs", 100);
        p.on_success(t0, Some(cs.clone()), 60);
        assert_eq!(p.decide(t0 + secs(45), Some(&cs)), None);
        assert!(p.decide(t0 + secs(60), Some(&cs)).is_some());
        p.on_success(t0, Some(cs.clone()), 0);
        assert_eq!(p.next_due(t0, Some(&cs)), Some(t0 + secs(5)), "interval is clamped");
    }

    #[test]
    fn closing_game_sends_single_null() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        p.on_success(t0, Some(g("cs", 100)), 30);
        let t1 = t0 + secs(5);
        assert_eq!(p.decide(t1, None), Some(None));
        p.on_success(t1, None, 30);
        assert_eq!(p.decide(t1 + secs(100), None), None);
        assert_eq!(p.next_due(t1 + secs(100), None), None);
    }

    #[test]
    fn switching_or_restarting_game_is_sent_immediately() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        p.on_success(t0, Some(g("cs", 100)), 30);
        let dota = g("dota", 150);
        assert_eq!(p.decide(t0 + secs(1), Some(&dota)), Some(Some(dota)));
        let restarted = g("cs", 200);
        assert_eq!(p.decide(t0 + secs(1), Some(&restarted)), Some(Some(restarted)));
    }

    #[test]
    fn a_call_is_sent_alone_or_with_a_game_and_again_when_people_change() {
        assert_eq!(Activity::new(None, None), None);
        let mut p = Planner::default();
        let t0 = Instant::now();
        let call = Activity::new(None, Some(2)).unwrap();
        assert_eq!(p.decide(t0, Some(&call)), Some(Some(call.clone())), "no game is needed");
        p.on_success(t0, Some(call.clone()), 30);
        assert_eq!(p.decide(t0 + secs(15), Some(&call)), None);
        let more = Activity { call: Some(3), ..call };
        assert_eq!(p.decide(t0 + secs(15), Some(&more)), Some(Some(more.clone())), "someone joined");
        p.on_success(t0 + secs(15), Some(more), 30);
        let game = Activity { call: Some(3), ..g("cs", 100) };
        assert_eq!(p.decide(t0 + secs(16), Some(&game)), Some(Some(game.clone())));
        p.on_success(t0 + secs(16), Some(game), 30);
        assert_eq!(p.decide(t0 + secs(17), Some(&g("cs", 100))), Some(Some(g("cs", 100))), "the call ended, the game goes on");
    }

    #[test]
    fn network_errors_back_off_exponentially_and_recover() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        let cs = g("cs", 100);
        p.on_failure(t0, None);
        assert!(p.failing(Some(&cs)));
        assert_eq!(p.decide(t0 + secs(4), Some(&cs)), None);
        assert_eq!(p.next_due(t0, Some(&cs)), Some(t0 + secs(5)));
        assert!(p.decide(t0 + secs(5), Some(&cs)).is_some());
        let delays: Vec<u64> = (0..6)
            .map(|_| {
                p.on_failure(t0, None);
                (p.retry_at.unwrap() - t0).as_secs()
            })
            .collect();
        assert_eq!(delays, vec![10, 20, 40, 60, 60, 60]);
        p.on_success(t0 + secs(70), Some(cs.clone()), 30);
        assert!(!p.failing(Some(&cs)));
        assert_eq!(p.decide(t0 + secs(71), Some(&cs)), None);
    }

    #[test]
    fn rate_limit_retry_after_is_used() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        p.on_failure(t0, Some(42));
        assert_eq!(p.next_due(t0, Some(&g("cs", 1))), Some(t0 + secs(42)));
    }

    #[test]
    fn failed_null_is_retried() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        p.on_success(t0, Some(g("cs", 100)), 30);
        p.on_failure(t0 + secs(1), None);
        assert_eq!(p.decide(t0 + secs(2), None), None);
        assert_eq!(p.decide(t0 + secs(6), None), Some(None));
        p.on_success(t0 + secs(6), None, 30);
        assert_eq!(p.decide(t0 + secs(60), None), None);
    }

    #[test]
    fn idle_failure_without_report_does_not_keep_retrying() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        p.on_failure(t0, None);
        assert!(!p.failing(None));
        assert_eq!(p.next_due(t0, None), None);
        assert_eq!(p.decide(t0 + secs(100), None), None);
    }

    #[test]
    fn subscription_required_retries_every_minute_even_when_idle() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        let cs = g("cs", 100);
        p.on_success(t0, Some(cs.clone()), 30);
        p.on_subscription_required(t0 + secs(30));
        assert!(p.blocked);
        assert_eq!(p.reported(), None, "server closed the session");
        assert!(!p.failing(Some(&cs)), "not a network error");
        let t1 = t0 + secs(30);
        assert_eq!(p.decide(t1 + secs(30), Some(&cs)), None, "no regular 30 s pulse");
        assert_eq!(p.decide(t1 + secs(59), Some(&g("dota", 200))), None, "game switch waits too");
        assert_eq!(p.next_due(t1, Some(&cs)), Some(t1 + SUBSCRIPTION_RETRY));
        assert_eq!(p.decide(t1 + secs(60), Some(&cs)), Some(Some(cs.clone())));
        p.on_subscription_required(t1 + secs(60));
        let t2 = t1 + secs(60);
        assert_eq!(p.next_due(t2, None), Some(t2 + SUBSCRIPTION_RETRY), "idle still re-checks");
        assert_eq!(p.decide(t2 + secs(60), None), Some(None));
    }

    #[test]
    fn subscribed_button_retries_immediately_and_success_unblocks() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        let cs = g("cs", 100);
        p.on_subscription_required(t0);
        p.retry_now();
        assert_eq!(p.next_due(t0 + secs(1), Some(&cs)), Some(t0 + secs(1)));
        assert_eq!(p.decide(t0 + secs(1), Some(&cs)), Some(Some(cs.clone())));
        p.on_success(t0 + secs(1), Some(cs.clone()), 30);
        assert!(!p.blocked);
        assert_eq!(p.decide(t0 + secs(10), Some(&cs)), None);
        assert_eq!(p.next_due(t0 + secs(10), Some(&cs)), Some(t0 + secs(31)), "back to the server interval");
    }

    #[test]
    fn forced_retry_still_rejected_waits_a_minute_again() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        p.on_subscription_required(t0);
        p.retry_now();
        assert!(p.decide(t0 + secs(5), None).is_some());
        p.on_subscription_required(t0 + secs(5));
        assert_eq!(p.decide(t0 + secs(6), None), None);
        assert_eq!(p.next_due(t0 + secs(6), None), Some(t0 + secs(65)));
    }

    #[test]
    fn paused_while_blocked_is_silent_until_button() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        p.on_subscription_required(t0);
        p.set_paused(true);
        assert_eq!(p.decide(t0 + secs(120), None), None);
        assert_eq!(p.next_due(t0 + secs(120), None), None);
        p.retry_now();
        assert_eq!(p.decide(t0 + secs(121), None), Some(None));
        p.set_paused(false);
        p.on_subscription_required(t0 + secs(121));
        assert_eq!(p.decide(t0 + secs(181), None), Some(None));
    }

    #[test]
    fn network_error_while_blocked_keeps_blocked_and_backs_off() {
        let mut p = Planner::default();
        let t0 = Instant::now();
        p.on_subscription_required(t0);
        p.retry_now();
        p.on_failure(t0 + secs(1), None);
        assert!(p.blocked);
        assert!(p.failing(None));
        assert_eq!(p.next_due(t0 + secs(1), None), Some(t0 + secs(6)));
    }

    #[test]
    fn channel_name_from_url() {
        let s = Subscription::new(None, Some("https://t.me/spoteezy".into()));
        assert_eq!(s.channel.as_deref(), Some("@spoteezy"));
        let s = Subscription::new(Some(" @teez ".into()), Some("https://t.me/spoteezy".into()));
        assert_eq!(s.channel.as_deref(), Some("@teez"));
        let s = Subscription::new(None, Some("https://t.me/+AbCdEf123".into()));
        assert_eq!((s.channel, s.url.as_deref()), (None, Some("https://t.me/+AbCdEf123")));
        let s = Subscription::new(Some("@spoteezy".into()), Some("javascript:alert(1)".into()));
        assert_eq!(s.url, None, "only https:// and tg:// links are opened");
        assert_eq!(Subscription::new(None, None).channel, None);
    }
}
