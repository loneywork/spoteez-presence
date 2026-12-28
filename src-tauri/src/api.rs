//! Клиент API SpoTEEZ Presence (PROTOCOL.md).

use std::fmt;
use std::time::Duration;

use reqwest::{header, Client, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const DEFAULT_BASE: &str = "https://api.spoteez.cc";
const DISCORD_DETECTABLE: &str = "https://discord.com/api/v9/applications/detectable";
const DISCORD_TOKEN: &str = "https://streamkit.discord.com/overlay/token";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: i64,
    pub first_name: String,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PairStart {
    pub code: String,
    pub secret: String,
    pub url: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug)]
pub enum PollResult {
    Pending,
    Approved { token: String, user: User },
    Rejected,
    Expired,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Me {
    pub user: User,
    #[serde(default = "yes")]
    pub show_in_groups: bool,
    /// Подписан ли пользователь на обязательный канал; `None` — сервер не сообщил.
    #[serde(default)]
    pub subscribed: Option<bool>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct HeartbeatGame<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub icon_hash: Option<&'a str>,
}

pub enum GamesResponse {
    NotModified,
    Fresh { body: Vec<u8>, etag: Option<String> },
}

#[derive(Debug)]
pub enum ApiError {
    /// 401 — токен отозван, устройство отвязано.
    Unauthorized,
    RateLimited(u64),
    /// 403 `subscription_required` на пульсе: нужна подписка на канал.
    SubscriptionRequired { channel: Option<String>, url: Option<String> },
    Status(u16, String),
    Network(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Unauthorized => write!(f, "invalid_token"),
            ApiError::RateLimited(s) => write!(f, "rate_limited ({s}s)"),
            ApiError::SubscriptionRequired { .. } => write!(f, "subscription_required"),
            ApiError::Status(code, err) => write!(f, "http {code} {err}"),
            ApiError::Network(e) => write!(f, "network: {e}"),
        }
    }
}

impl From<reqwest::Error> for ApiError {
    fn from(e: reqwest::Error) -> Self {
        ApiError::Network(e.without_url().to_string())
    }
}

fn classify(status: StatusCode, body: Option<ErrorBody>, retry_header: Option<u64>) -> ApiError {
    let body = body.unwrap_or(ErrorBody {
        error: String::new(),
        retry_after: None,
        channel: None,
        url: None,
    });
    match status {
        StatusCode::UNAUTHORIZED => ApiError::Unauthorized,
        StatusCode::TOO_MANY_REQUESTS => ApiError::RateLimited(body.retry_after.or(retry_header).unwrap_or(30)),
        StatusCode::FORBIDDEN if body.error == "subscription_required" => ApiError::SubscriptionRequired {
            channel: body.channel.filter(|c| !c.trim().is_empty()),
            url: body.url.filter(|u| !u.trim().is_empty()),
        },
        s => ApiError::Status(s.as_u16(), body.error),
    }
}

#[derive(Clone)]
pub struct Api {
    base: String,
    http: Client,
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: String,
    #[serde(default)]
    retry_after: Option<u64>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

impl Api {
    pub fn new(app_version: &str, os: &str) -> Self {
        let base = std::env::var("SPOTEEZ_API_URL")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_BASE.to_string());
        let http = Client::builder()
            .user_agent(format!("SpoTEEZ-Presence/{app_version} ({os})"))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .pool_idle_timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(1)
            .build()
            .expect("http client");
        Api { base, http }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/presence/{path}", self.base)
    }

    async fn send(rb: RequestBuilder) -> Result<Response, ApiError> {
        let resp = rb.send().await?;
        let status = resp.status();
        if status.is_success() || status == StatusCode::NOT_MODIFIED {
            return Ok(resp);
        }
        let retry_header = resp
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok());
        let body: Option<ErrorBody> = resp.json().await.ok();
        Err(classify(status, body, retry_header))
    }

    pub async fn pair(&self, device_name: &str, os: &str, app_version: &str) -> Result<PairStart, ApiError> {
        let rb = self.http.post(self.url("pair")).json(&json!({
            "device_name": device_name,
            "os": os,
            "app_version": app_version,
        }));
        Ok(Self::send(rb).await?.json().await?)
    }

    pub async fn poll(&self, code: &str, secret: &str) -> Result<PollResult, ApiError> {
        #[derive(Deserialize)]
        struct Approved {
            token: String,
            user: User,
        }
        let rb = self
            .http
            .post(self.url("pair/poll"))
            .json(&json!({"code": code, "secret": secret}));
        match Self::send(rb).await {
            Ok(resp) if resp.status() == StatusCode::ACCEPTED => Ok(PollResult::Pending),
            Ok(resp) => {
                let a: Approved = resp.json().await?;
                Ok(PollResult::Approved {
                    token: a.token,
                    user: a.user,
                })
            }
            Err(ApiError::Status(403, _)) => Ok(PollResult::Rejected),
            Err(ApiError::Status(410, _)) => Ok(PollResult::Expired),
            Err(e) => Err(e),
        }
    }

    pub async fn me(&self, token: &str) -> Result<Me, ApiError> {
        let rb = self.http.get(self.url("me")).bearer_auth(token);
        Ok(Self::send(rb).await?.json().await?)
    }

    /// Возвращает `interval` из ответа сервера.
    pub async fn heartbeat(
        &self,
        token: &str,
        game: Option<HeartbeatGame<'_>>,
        started_at: Option<u64>,
        ai: Option<(HeartbeatGame<'_>, u64)>,
        call: Option<u32>,
    ) -> Result<u64, ApiError> {
        #[derive(Deserialize)]
        struct Ok_ {
            #[serde(default)]
            interval: Option<u64>,
        }
        let mut body = json!({"game": game, "started_at": started_at});
        // ИИ-инструмент рядом с игрой (`game` — игра); только ИИ-инструмент уходит в `game`.
        if let Some((ai, ai_started_at)) = ai {
            body["ai"] = json!(ai);
            body["ai_started_at"] = ai_started_at.into();
        }
        if let Some(people) = call {
            body["call"] = json!({"app": "discord", "people": people});
        }
        let rb = self.http.post(self.url("heartbeat")).bearer_auth(token).json(&body);
        let resp = Self::send(rb).await?;
        let body: Ok_ = resp.json().await.unwrap_or(Ok_ { interval: None });
        Ok(body.interval.unwrap_or(30))
    }

    pub async fn unlink(&self, token: &str) -> Result<(), ApiError> {
        let rb = self.http.delete(self.url("device")).bearer_auth(token);
        Self::send(rb).await.map(drop)
    }

    pub async fn games(&self, etag: Option<&str>) -> Result<GamesResponse, ApiError> {
        // `ai=2` — вместе с ИИ-инструментами и правилами режимов T3 Code; `ai=1` у 0.2.0, без `ai` — только игры.
        let mut rb = self.http.get(self.url("games?ai=2")).timeout(Duration::from_secs(60));
        if let Some(etag) = etag {
            rb = rb.header(header::IF_NONE_MATCH, etag);
        }
        let resp = Self::send(rb).await?;
        if resp.status() == StatusCode::NOT_MODIFIED {
            return Ok(GamesResponse::NotModified);
        }
        let etag = resp
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.bytes().await?.to_vec();
        Ok(GamesResponse::Fresh { body, etag })
    }

    /// Код из окна согласия Discord → токен для локального RPC (`discord.rs`).
    pub async fn discord_token(&self, code: &str) -> Result<String, ApiError> {
        #[derive(Deserialize)]
        struct Token {
            access_token: String,
        }
        let rb = self.http.post(DISCORD_TOKEN).json(&json!({"code": code}));
        Ok(Self::send(rb).await?.json::<Token>().await?.access_token)
    }

    pub async fn discord_detectable(&self) -> Result<Vec<u8>, ApiError> {
        let rb = self.http.get(DISCORD_DETECTABLE).timeout(Duration::from_secs(120));
        Ok(Self::send(rb).await?.bytes().await?.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(json: &str) -> Option<ErrorBody> {
        serde_json::from_str(json).ok()
    }

    #[test]
    fn subscription_required_is_parsed() {
        let e = classify(
            StatusCode::FORBIDDEN,
            body(r#"{"error":"subscription_required","channel":"@spoteezy","url":"https://t.me/spoteezy"}"#),
            None,
        );
        match e {
            ApiError::SubscriptionRequired { channel, url } => {
                assert_eq!(channel.as_deref(), Some("@spoteezy"));
                assert_eq!(url.as_deref(), Some("https://t.me/spoteezy"));
            }
            e => panic!("{e:?}"),
        }
        let e = classify(StatusCode::FORBIDDEN, body(r#"{"error":"subscription_required","channel":null,"url":""}"#), None);
        assert!(matches!(e, ApiError::SubscriptionRequired { channel: None, url: None }));
    }

    #[test]
    fn other_403_stays_status() {
        let e = classify(StatusCode::FORBIDDEN, body(r#"{"error":"rejected"}"#), None);
        assert!(matches!(e, ApiError::Status(403, ref s) if s == "rejected"));
        assert!(matches!(classify(StatusCode::FORBIDDEN, None, None), ApiError::Status(403, _)));
    }

    #[test]
    fn rate_limit_and_unauthorized() {
        assert!(matches!(classify(StatusCode::TOO_MANY_REQUESTS, body(r#"{"retry_after":7}"#), Some(9)), ApiError::RateLimited(7)));
        assert!(matches!(classify(StatusCode::TOO_MANY_REQUESTS, None, Some(9)), ApiError::RateLimited(9)));
        assert!(matches!(classify(StatusCode::UNAUTHORIZED, None, None), ApiError::Unauthorized));
    }

    #[test]
    fn me_subscribed_is_optional() {
        let me: Me = serde_json::from_str(r#"{"user":{"id":1,"first_name":"A"},"subscribed":false}"#).unwrap();
        assert_eq!(me.subscribed, Some(false));
        assert!(me.show_in_groups);
        let me: Me = serde_json::from_str(r#"{"user":{"id":1,"first_name":"A"}}"#).unwrap();
        assert_eq!(me.subscribed, None);
    }
}
