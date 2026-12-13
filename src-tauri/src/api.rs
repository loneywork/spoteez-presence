//! Клиент API SpoTEEZ Presence (PROTOCOL.md).

use std::fmt;
use std::time::Duration;

use reqwest::{header, Client, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const DEFAULT_BASE: &str = "https://api.spoteez.cc";
const DISCORD_DETECTABLE: &str = "https://discord.com/api/v9/applications/detectable";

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
    Status(u16, String),
    Network(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Unauthorized => write!(f, "invalid_token"),
            ApiError::RateLimited(s) => write!(f, "rate_limited ({s}s)"),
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
        let (error, retry_after) = body.map_or((String::new(), None), |b| (b.error, b.retry_after));
        Err(match status {
            StatusCode::UNAUTHORIZED => ApiError::Unauthorized,
            StatusCode::TOO_MANY_REQUESTS => {
                ApiError::RateLimited(retry_after.or(retry_header).unwrap_or(30))
            }
            s => ApiError::Status(s.as_u16(), error),
        })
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
    ) -> Result<u64, ApiError> {
        #[derive(Deserialize)]
        struct Ok_ {
            #[serde(default)]
            interval: Option<u64>,
        }
        let rb = self
            .http
            .post(self.url("heartbeat"))
            .bearer_auth(token)
            .json(&json!({"game": game, "started_at": started_at}));
        let resp = Self::send(rb).await?;
        let body: Ok_ = resp.json().await.unwrap_or(Ok_ { interval: None });
        Ok(body.interval.unwrap_or(30))
    }

    pub async fn unlink(&self, token: &str) -> Result<(), ApiError> {
        let rb = self.http.delete(self.url("device")).bearer_auth(token);
        Self::send(rb).await.map(drop)
    }

    pub async fn games(&self, etag: Option<&str>) -> Result<GamesResponse, ApiError> {
        let mut rb = self.http.get(self.url("games")).timeout(Duration::from_secs(60));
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

    pub async fn discord_detectable(&self) -> Result<Vec<u8>, ApiError> {
        let rb = self.http.get(DISCORD_DETECTABLE).timeout(Duration::from_secs(120));
        Ok(Self::send(rb).await?.bytes().await?.to_vec())
    }
}
