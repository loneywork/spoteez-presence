//! Сколько людей в звонке Discord. Клиент Discord на этом компьютере сам отвечает на вопросы о текущем
//! голосовом канале через локальный RPC (сокет или канал `discord-ipc-N`), если пользователь это разрешил.
//!
//! Право `rpc` Discord выдаёт приложениям по заявке, поэтому доступ запрашивается от имени StreamKit
//! Overlay — приложения Discord для оверлеев; его же используют открытые оверлеи (Discover). Отсюда имя
//! «StreamKit Overlay» в окне согласия. Наружу уходит только число людей: без имён, сервера и канала.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::{timeout, Instant};

use crate::api::Api;
use crate::presence::{Cmd, SCAN_EVERY};
use crate::state::AppState;

const CLIENT_ID: &str = "207646673902501888";
/// Столько ждём обычный ответ.
const REPLY: Duration = Duration::from_secs(8);
/// Столько ждём, пока человек нажмёт кнопку в окне согласия.
const CONSENT: Duration = Duration::from_secs(180);
/// Пауза после неудачного продления (нет сети, ошибка Discord).
const RENEW_RETRY: Duration = Duration::from_secs(300);
const MAX_FRAME: usize = 16 * 1024 * 1024;

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

/// Токены по id аккаунта Discord: клиентов и аккаунтов на компьютере может быть несколько.
pub type Tokens = BTreeMap<String, String>;

#[derive(Debug, PartialEq)]
enum Error {
    /// Соединение непригодно: клиент закрыт, не ответил или ответил не по протоколу.
    Closed,
    /// Discord ответил ошибкой.
    Refused(String),
}

impl Error {
    /// Человек нажал «Отмена» в окне согласия (а не сбой сети).
    fn denied(&self) -> bool {
        matches!(self, Error::Refused(m) if m.contains("access_denied"))
    }
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Error::Closed
    }
}

/// Соединение с одним клиентом Discord. После `Error::Closed` его нужно выбросить.
struct Session<S> {
    io: S,
    /// id аккаунта, вошедшего в этот клиент.
    user: String,
    authed: bool,
    retry_at: Option<Instant>,
    nonce: u64,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Session<S> {
    async fn open(io: S) -> Result<Self, Error> {
        let mut s = Session { io, user: String::new(), authed: false, retry_at: None, nonce: 0 };
        let ready = timeout(REPLY, async {
            s.write(OP_HANDSHAKE, &json!({"v": 1, "client_id": CLIENT_ID})).await?;
            s.read().await
        })
        .await
        .map_err(|_| Error::Closed)??;
        s.user = ready["data"]["user"]["id"].as_str().ok_or(Error::Closed)?.to_string();
        Ok(s)
    }

    async fn write(&mut self, op: u32, body: &Value) -> Result<(), Error> {
        let body = body.to_string();
        let mut frame = Vec::with_capacity(8 + body.len());
        frame.extend_from_slice(&op.to_le_bytes());
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(body.as_bytes());
        self.io.write_all(&frame).await?;
        Ok(self.io.flush().await?)
    }

    async fn read(&mut self) -> Result<Value, Error> {
        loop {
            let op = self.io.read_u32_le().await?;
            let len = self.io.read_u32_le().await? as usize;
            if len > MAX_FRAME {
                return Err(Error::Closed);
            }
            let mut body = vec![0; len];
            self.io.read_exact(&mut body).await?;
            let body: Value = serde_json::from_slice(&body).map_err(|_| Error::Closed)?;
            match op {
                OP_FRAME => return Ok(body),
                OP_PING => self.write(OP_PONG, &body).await?,
                OP_CLOSE => return Err(Error::Closed),
                _ => {}
            }
        }
    }

    async fn call(&mut self, cmd: &str, args: Value, wait: Duration) -> Result<Value, Error> {
        self.nonce += 1;
        let nonce = self.nonce.to_string();
        timeout(wait, async {
            self.write(OP_FRAME, &json!({"cmd": cmd, "args": args, "nonce": nonce})).await?;
            loop {
                let mut reply = self.read().await?;
                if reply["nonce"].as_str() != Some(&nonce) {
                    continue;
                }
                if reply["evt"] == "ERROR" {
                    return Err(Error::Refused(reply["data"]["message"].as_str().unwrap_or_default().to_string()));
                }
                return Ok(reply["data"].take());
            }
        })
        .await
        .unwrap_or(Err(Error::Closed))
    }

    /// Код для обмена на токен. `silent` — без окна, если доступ уже разрешён.
    async fn authorize(&mut self, silent: bool) -> Result<String, Error> {
        let mut args = json!({"client_id": CLIENT_ID, "scopes": ["rpc"]});
        if silent {
            args["prompt"] = "none".into();
        }
        let data = self.call("AUTHORIZE", args, CONSENT).await?;
        data["code"].as_str().map(str::to_string).ok_or(Error::Closed)
    }

    async fn authenticate(&mut self, token: &str) -> Result<(), Error> {
        self.call("AUTHENTICATE", json!({"access_token": token}), REPLY).await?;
        self.authed = true;
        Ok(())
    }

    /// Людей в голосовом канале, где сейчас пользователь; `None` — он не в звонке.
    async fn people(&mut self) -> Result<Option<u32>, Error> {
        Ok(count_people(&self.call("GET_SELECTED_VOICE_CHANNEL", json!({}), REPLY).await?))
    }
}

/// Вместе с самим пользователем, без ботов.
fn count_people(channel: &Value) -> Option<u32> {
    let states = channel["voice_states"].as_array()?;
    let n = states.iter().filter(|s| s["user"]["bot"] != true).count();
    u32::try_from(n).ok().filter(|n| *n > 0)
}

// ---- клиенты на этом компьютере --------------------------------------------------------------

#[cfg(unix)]
type Stream = tokio::net::UnixStream;
#[cfg(windows)]
type Stream = tokio::net::windows::named_pipe::NamedPipeClient;

#[cfg(unix)]
fn endpoints() -> Vec<String> {
    let mut dirs: Vec<String> = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .filter(|d| !d.is_empty())
        .map(|d| d.trim_end_matches('/').to_string())
        .collect();
    dirs.push("/tmp".into());
    // Flatpak и Snap держат сокет в своём подкаталоге
    let subdirs = ["", "/app/com.discordapp.Discord", "/app/com.discordapp.DiscordCanary", "/app/dev.vencord.Vesktop", "/snap.discord"];
    let mut seen = std::collections::HashSet::new();
    dirs.iter()
        .flat_map(|d| subdirs.iter().flat_map(move |s| (0..10).map(move |i| format!("{d}{s}/discord-ipc-{i}"))))
        .filter(|p| seen.insert(p.clone()) && std::path::Path::new(p).exists())
        .collect()
}

#[cfg(windows)]
fn endpoints() -> Vec<String> {
    (0..10).map(|i| format!(r"\\.\pipe\discord-ipc-{i}")).collect()
}

async fn connect(endpoint: &str) -> Result<Session<Stream>, Error> {
    #[cfg(unix)]
    let io = timeout(REPLY, Stream::connect(endpoint)).await.map_err(|_| Error::Closed)??;
    #[cfg(windows)]
    let io = tokio::net::windows::named_pipe::ClientOptions::new().open(endpoint)?;
    Session::open(io).await
}

/// Кнопка «Звонок в Discord»: окно согласия в каждом аккаунте, открытом на компьютере.
/// Ошибка — `not_running` | `rejected` | `failed`.
pub async fn request_access(api: &Api) -> Result<Tokens, &'static str> {
    let mut tokens = Tokens::new();
    let mut error = "not_running";
    for endpoint in endpoints() {
        let Ok(mut s) = connect(&endpoint).await else { continue };
        if tokens.contains_key(&s.user) {
            continue;
        }
        match s.authorize(false).await {
            Ok(code) => match api.discord_token(&code).await {
                Ok(token) => {
                    tokens.insert(s.user, token);
                }
                Err(e) => {
                    log::warn!("discord token: {e}");
                    error = "failed";
                }
            },
            Err(e) if e.denied() => error = "rejected",
            Err(e) => {
                log::warn!("discord authorize: {e:?}");
                error = "failed";
            }
        }
    }
    if tokens.is_empty() { Err(error) } else { Ok(tokens) }
}

/// Войти в сессию сохранённым токеном. Discord выдаёт его на неделю; просроченный меняется на новый
/// без окна. `Err(Refused)` с `denied()` — доступ отозван.
async fn sign_in(s: &mut Session<Stream>, token: &str, state: &AppState) -> Result<(), Error> {
    match s.authenticate(token).await {
        Err(Error::Refused(m)) => log::info!("discord: token expired ({m}), renewing"),
        r => return r,
    }
    let code = s.authorize(true).await?;
    let token = state.api.discord_token(&code).await.map_err(|e| Error::Refused(e.to_string()))?;
    s.authenticate(&token).await?;
    state.renew_discord_token(&s.user, token);
    Ok(())
}

/// Раз в `SCAN_EVERY` спрашивает клиентов Discord и сообщает циклу присутствия, когда число изменилось.
pub async fn watch(app: AppHandle, tx: mpsc::UnboundedSender<Cmd>) {
    let state = app.state::<AppState>();
    let mut sessions: BTreeMap<String, Session<Stream>> = BTreeMap::new();
    let mut last = None;
    loop {
        let mut people = None;
        if state.discord_tokens().is_empty() {
            sessions.clear();
        } else {
            for endpoint in endpoints() {
                if sessions.contains_key(&endpoint) {
                    continue;
                }
                if let Ok(s) = connect(&endpoint).await {
                    sessions.insert(endpoint, s);
                }
            }
            let mut dead = Vec::new();
            for (endpoint, s) in &mut sessions {
                // Каждый раз заново: токен мог продлить соседний клиент с тем же аккаунтом
                let Some(token) = state.discord_tokens().remove(&s.user) else { continue };
                if s.retry_at.is_some_and(|t| Instant::now() < t) {
                    continue;
                }
                if !s.authed {
                    match sign_in(s, &token, &state).await {
                        Ok(()) => {}
                        Err(e) if e.denied() => {
                            log::warn!("discord: access revoked");
                            state.forget_discord_account(&app, &s.user);
                            continue;
                        }
                        Err(Error::Refused(m)) => {
                            log::warn!("discord: {m}");
                            s.retry_at = Some(Instant::now() + RENEW_RETRY);
                            continue;
                        }
                        Err(Error::Closed) => {
                            dead.push(endpoint.clone());
                            continue;
                        }
                    }
                }
                match s.people().await {
                    Ok(n) => people = people.max(n),
                    Err(e) => {
                        log::info!("discord: {e:?}");
                        dead.push(endpoint.clone());
                    }
                }
            }
            for endpoint in dead {
                sessions.remove(&endpoint);
            }
        }
        if people != last {
            log::info!("discord call: {people:?}");
            last = people;
            if tx.send(Cmd::Call(people)).is_err() {
                return;
            }
        }
        // Доступ дали или забрали — не ждать следующего круга
        let _ = timeout(SCAN_EVERY, state.discord_changed.notified()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{duplex, DuplexStream};

    fn channel(bots: &[bool]) -> Value {
        json!({"id": "5", "name": "secret", "voice_states":
            bots.iter().map(|b| json!({"nick": "x", "user": {"id": "1", "bot": b}})).collect::<Vec<_>>()})
    }

    #[test]
    fn people_are_counted_without_bots() {
        assert_eq!(count_people(&Value::Null), None, "not in a call");
        assert_eq!(count_people(&channel(&[false])), Some(1), "alone in the channel");
        assert_eq!(count_people(&channel(&[false, true, false, false])), Some(3));
        assert_eq!(count_people(&channel(&[true])), None);
        assert_eq!(count_people(&json!({"id": "5"})), None);
    }

    #[test]
    fn only_a_refusal_by_the_user_is_denial() {
        assert!(Error::Refused("OAuth2 Error: access_denied: The resource owner denied the request".into()).denied());
        assert!(!Error::Refused("OAuth2 Error: server_error".into()).denied());
        assert!(!Error::Closed.denied());
    }

    async fn send(io: &mut DuplexStream, op: u32, body: Value) {
        let body = body.to_string();
        io.write_u32_le(op).await.unwrap();
        io.write_u32_le(body.len() as u32).await.unwrap();
        io.write_all(body.as_bytes()).await.unwrap();
    }

    async fn recv(io: &mut DuplexStream) -> (u32, Value) {
        let op = io.read_u32_le().await.unwrap();
        let mut body = vec![0; io.read_u32_le().await.unwrap() as usize];
        io.read_exact(&mut body).await.unwrap();
        (op, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn a_call_is_read_from_the_client() {
        let (ours, mut discord) = duplex(64 * 1024);
        let server = tokio::spawn(async move {
            let (op, hello) = recv(&mut discord).await;
            assert_eq!((op, hello["client_id"].as_str()), (OP_HANDSHAKE, Some(CLIENT_ID)));
            send(&mut discord, OP_FRAME, json!({"cmd": "DISPATCH", "evt": "READY", "data": {"user": {"id": "42"}}})).await;

            let (_, auth) = recv(&mut discord).await;
            assert_eq!(auth["cmd"], "AUTHENTICATE");
            send(&mut discord, OP_FRAME, json!({"nonce": auth["nonce"], "evt": "ERROR", "data": {"code": 4009, "message": "Invalid token"}})).await;
            let (_, auth) = recv(&mut discord).await;
            assert_eq!(auth["args"]["access_token"], "good");
            send(&mut discord, OP_FRAME, json!({"nonce": auth["nonce"], "evt": null, "data": {}})).await;

            let (_, ask) = recv(&mut discord).await;
            assert_eq!(ask["cmd"], "GET_SELECTED_VOICE_CHANNEL");
            // Пинг и чужое событие перед ответом
            send(&mut discord, OP_PING, json!({"t": 1})).await;
            send(&mut discord, OP_FRAME, json!({"cmd": "DISPATCH", "evt": "X", "nonce": null, "data": {}})).await;
            send(&mut discord, OP_FRAME, json!({"nonce": ask["nonce"], "evt": null, "data": channel(&[false, false, true])})).await;
            assert_eq!(recv(&mut discord).await, (OP_PONG, json!({"t": 1})));
        });
        let mut s = Session::open(ours).await.unwrap();
        assert_eq!(s.user, "42");
        assert_eq!(s.authenticate("old").await, Err(Error::Refused("Invalid token".into())));
        assert!(!s.authed);
        s.authenticate("good").await.unwrap();
        assert_eq!(s.people().await, Ok(Some(2)));
        server.await.unwrap();
        assert_eq!(s.people().await, Err(Error::Closed), "Discord was closed");
    }
}
