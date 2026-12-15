//! Error hierarchy mirroring `@bloxwap/hyperliquid`.

use serde_json::Value;
use std::fmt;
use thiserror::Error;

/// Error code for low-level reconnecting WebSocket failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReconnectingWebSocketErrorCode {
    ReconnectionLimit,
    ReconnectionDeclined,
    TerminatedByUser,
    UnknownError,
}

impl fmt::Display for ReconnectingWebSocketErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::ReconnectionLimit => "RECONNECTION_LIMIT",
            Self::ReconnectionDeclined => "RECONNECTION_DECLINED",
            Self::TerminatedByUser => "TERMINATED_BY_USER",
            Self::UnknownError => "UNKNOWN_ERROR",
        };
        f.write_str(s)
    }
}

/// Top-level error enum covering the full `@bloxwap/hyperliquid` error hierarchy.
#[derive(Debug, Error)]
pub enum HyperliquidError {
    /// Generic SDK error (timestamp windows, policy mismatch, foreign action, etc.).
    #[error("{0}")]
    General(String),

    /// Schema / input validation error (equivalent to `ValidationError`).
    #[error("validation error: {0}")]
    Validation(String),

    /// Wallet / cryptographic signing error (equivalent to `AbstractWalletError`).
    #[error("wallet error: {0}")]
    Wallet(String),

    /// Action canonicalization error (equivalent to `CanonicalizeError`).
    #[error("canonicalize error: {0}")]
    Canonicalize(String),

    /// Number / price / size formatting error (equivalent to `FormatError`).
    #[error("format error: {0}")]
    Format(String),

    /// API-level error returned inside a valid HTTP/WS response body (`ApiRequestError`).
    #[error("{message}")]
    ApiRequest {
        message: String,
        response: Value,
    },

    /// Generic transport failure (`TransportError`).
    #[error("transport error: {0}")]
    Transport(String),

    /// HTTP transport failure (`HttpRequestError`).
    #[error("{message}")]
    HttpRequest {
        message: String,
        status: Option<u16>,
        detail: Option<String>,
        request: Option<Value>,
    },

    /// HTTP 429 rate-limit failure (`HttpRateLimitError`).
    #[error("{message}")]
    HttpRateLimit {
        message: String,
        status: u16,
        retry_after: Option<u64>,
        detail: Option<String>,
        request: Option<Value>,
    },

    /// WebSocket transport failure (`WebSocketRequestError`).
    #[error("{message}")]
    WebSocketRequest {
        message: String,
        request: Option<Value>,
    },

    /// Reconnecting WebSocket lifecycle failure (`ReconnectingWebSocketError`).
    #[error("reconnecting websocket error ({code}): {message}")]
    ReconnectingWebSocket {
        code: ReconnectingWebSocketErrorCode,
        message: String,
    },

    /// Serialization/deserialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    /// I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, HyperliquidError>;

impl HyperliquidError {
    pub fn general(msg: impl Into<String>) -> Self {
        Self::General(msg.into())
    }

    pub fn validation(msg: impl Into<String>) -> Self {
        Self::Validation(msg.into())
    }

    pub fn wallet(msg: impl Into<String>) -> Self {
        Self::Wallet(msg.into())
    }

    pub fn canonicalize(msg: impl Into<String>) -> Self {
        Self::Canonicalize(msg.into())
    }

    pub fn format(msg: impl Into<String>) -> Self {
        Self::Format(msg.into())
    }

    pub fn transport(msg: impl Into<String>) -> Self {
        Self::Transport(msg.into())
    }

    pub fn ws_request(msg: impl Into<String>, request: Option<Value>) -> Self {
        Self::WebSocketRequest {
            message: msg.into(),
            request,
        }
    }

    pub fn is_aborted(&self) -> bool {
        match self {
            Self::HttpRequest { message, .. }
            | Self::WebSocketRequest { message, .. }
            | Self::Transport(message)
            | Self::General(message) => {
                let lower = message.to_ascii_lowercase();
                lower.contains("aborted") || lower.contains("cancelled") || lower.contains("canceled")
            }
            _ => false,
        }
    }
}

/// Inspect a raw JSON API response (Exchange or Explorer) and return `Err(HyperliquidError::ApiRequest)`
/// if it matches any of the 5 Hyperliquid error shapes:
/// 1. `{ status: "err", response: string }`
/// 2. `{ response: { type: string, data: { statuses: [... { error: string } ...] } } }`
/// 3. `{ response: { data: { status: { error: string } } } }`
/// 4. `{ response: { data: { error: string } } }`
/// 5. `{ type: "error", message?: ... }` (Explorer)
pub fn assert_success_response(value: &Value) -> Result<()> {
    let Some(obj) = value.as_object() else {
        return Ok(());
    };

    // 5. Explorer error envelope: { "type": "error", "message": ... }
    if obj.get("type").and_then(Value::as_str) == Some("error") {
        let message = obj
            .get("message")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                "An unknown error occurred while processing an API request. See `response` for more details."
                    .to_string()
            });
        return Err(HyperliquidError::ApiRequest {
            message,
            response: value.clone(),
        });
    }

    // 1. Top-level exchange error: { "status": "err", "response": "..." }
    if obj.get("status").and_then(Value::as_str) == Some("err") {
        if let Some(msg) = obj.get("response").and_then(Value::as_str) {
            return Err(HyperliquidError::ApiRequest {
                message: msg.to_string(),
                response: value.clone(),
            });
        }
    }

    if let Some(resp) = obj.get("response").and_then(Value::as_object) {
        if let Some(data) = resp.get("data").and_then(Value::as_object) {
            // 2. Bulk statuses error: { response: { type, data: { statuses: [...] } } }
            if let Some(statuses) = data.get("statuses").and_then(Value::as_array) {
                let kind = resp.get("type").and_then(Value::as_str).unwrap_or("request");
                let mut errors = Vec::new();
                for (idx, item) in statuses.iter().enumerate() {
                    if let Some(err) = item.get("error").and_then(Value::as_str) {
                        errors.push(format!("{kind} {idx}: {err}"));
                    }
                }
                if !errors.is_empty() {
                    return Err(HyperliquidError::ApiRequest {
                        message: errors.join(", "),
                        response: value.clone(),
                    });
                }
            }

            // 3. Single nested status error: { response: { data: { status: { error: "..." } } } }
            if let Some(err) = data
                .get("status")
                .and_then(|s| s.get("error"))
                .and_then(Value::as_str)
            {
                return Err(HyperliquidError::ApiRequest {
                    message: err.to_string(),
                    response: value.clone(),
                });
            }

            // 4. Direct data error: { response: { data: { error: "..." } } }
            if let Some(err) = data.get("error").and_then(Value::as_str) {
                return Err(HyperliquidError::ApiRequest {
                    message: err.to_string(),
                    response: value.clone(),
                });
            }
        }
    }

    Ok(())
}
