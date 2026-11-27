//! HTTP client for a local Headroom proxy (`/health`, `POST /v1/compress`).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

pub struct HeadroomClient {
    http: reqwest::Client,
    base: String,
}

#[derive(Serialize)]
pub struct CompressRequest {
    pub model: String,
    pub messages: Vec<Value>,
    pub config: CompressConfig,
}

#[derive(Serialize, Default)]
pub struct CompressConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frozen_message_count: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct CompressResponse {
    pub messages: Vec<Value>,
    #[serde(default)]
    pub tokens_before: u64,
    #[serde(default)]
    pub tokens_after: u64,
    #[serde(default)]
    pub compression_skipped: bool,
    #[serde(default)]
    pub skip_reason: Option<String>,
}

#[derive(Debug)]
pub enum CompressError {
    Timeout,
    Http(u16),
    Transport(String),
    Decode(String),
}

impl std::fmt::Display for CompressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => write!(f, "timeout"),
            Self::Http(status) => write!(f, "http status {status}"),
            Self::Transport(e) => write!(f, "transport: {e}"),
            Self::Decode(e) => write!(f, "decode: {e}"),
        }
    }
}

impl CompressError {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Http(_) => "http",
            Self::Transport(_) => "transport",
            Self::Decode(_) => "decode",
        }
    }
}

impl HeadroomClient {
    pub fn new(port: u16) -> Self {
        // no_proxy: a system/global proxy must never intercept loopback.
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap_or_default();
        Self {
            http,
            base: format!("http://127.0.0.1:{port}"),
        }
    }

    /// True iff `/health` answers with JSON `status == "healthy"`.
    pub async fn healthy(&self) -> bool {
        let resp = match self
            .http
            .get(format!("{}/health", self.base))
            .timeout(Duration::from_secs(2))
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => return false,
        };
        match resp.json::<Value>().await {
            Ok(v) => v.get("status").and_then(Value::as_str) == Some("healthy"),
            Err(_) => false,
        }
    }

    pub async fn compress(
        &self,
        req: &CompressRequest,
        timeout: Duration,
    ) -> Result<CompressResponse, CompressError> {
        let resp = self
            .http
            .post(format!("{}/v1/compress", self.base))
            .timeout(timeout)
            .json(req)
            .send()
            .await
            .map_err(map_err)?;
        let status = resp.status();
        if !status.is_success() {
            return Err(CompressError::Http(status.as_u16()));
        }
        let bytes = resp.bytes().await.map_err(map_err)?;
        serde_json::from_slice(&bytes).map_err(|e| CompressError::Decode(e.to_string()))
    }
}

fn map_err(e: reqwest::Error) -> CompressError {
    if e.is_timeout() {
        CompressError::Timeout
    } else if e.is_decode() {
        CompressError::Decode(e.to_string())
    } else {
        CompressError::Transport(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, routing::post, Router};

    async fn serve(app: Router) -> u16 {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(l, app).await.unwrap();
        });
        port
    }

    #[tokio::test]
    async fn healthy_requires_status_field() {
        let port =
            serve(Router::new().route("/health", get(|| async { r#"{"status":"degraded"}"# })))
                .await;
        assert!(!HeadroomClient::new(port).healthy().await);
        let port = serve(Router::new().route(
            "/health",
            get(|| async { include_str!("testdata/health_ok.json") }),
        ))
        .await;
        assert!(HeadroomClient::new(port).healthy().await);
    }

    fn req() -> CompressRequest {
        CompressRequest {
            model: "claude-sonnet-4-5".into(),
            messages: vec![serde_json::json!({"role":"user","content":"hi"})],
            config: CompressConfig::default(),
        }
    }

    #[tokio::test]
    async fn compress_parses_fixture() {
        let port = serve(Router::new().route(
            "/v1/compress",
            post(|| async { include_str!("testdata/anthropic_tail_tool_result.response.json") }),
        ))
        .await;
        let r = HeadroomClient::new(port)
            .compress(&req(), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(r.messages.len(), 4);
        assert!(r.tokens_after < r.tokens_before);
    }

    #[tokio::test]
    async fn compress_timeout() {
        let port = serve(Router::new().route(
            "/v1/compress",
            post(|| async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                "{}"
            }),
        ))
        .await;
        let r = HeadroomClient::new(port)
            .compress(&req(), Duration::from_millis(200))
            .await;
        assert!(matches!(r, Err(CompressError::Timeout)));
    }

    #[test]
    fn request_omits_unset_frozen_count() {
        let v = serde_json::to_value(req()).unwrap();
        assert_eq!(v["config"], serde_json::json!({}));
    }
}
