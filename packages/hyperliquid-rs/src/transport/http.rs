//! HTTP transport for Hyperliquid REST API (`info`, `exchange`, `explorer`).
//!
//! Mirrors `packages/hyperliquid/src/transport/http/mod.ts`.

use crate::errors::{HyperliquidError, Result};
use crate::transport::base::{Endpoint, RequestTransport, TransportResponse};
use crate::transport::network::{
    resolve_transport_is_testnet, MAINNET_API_URL, MAINNET_RPC_URL, TESTNET_API_URL,
    TESTNET_RPC_URL,
};
use crate::transport::rate_limiter::{request_weight, response_surcharge, TokenBucketRateLimiter};
use crate::transport::redact::{redact_signature_in_place, UNSERIALIZABLE_REQUEST};
use crate::transport::runtime::{Runtime, SystemRuntime};
use crate::utils::time::{
    days_from_civil, utc_timestamp_ms, utc_year_from_timestamp_ms, weekday_from_days,
};
use async_trait::async_trait;
use bytes::Bytes;
use http::header::{HeaderMap, HeaderValue, CONTENT_TYPE, RETRY_AFTER};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use url::Url;

/// Maximum characters included from a raw error response body before truncation.
const MAX_ERROR_BODY_CHARS: usize = 1024;
/// Default maximum byte length buffered for 2xx JSON response bodies (32 MiB).
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum byte length buffered for non-2xx / non-JSON error responses (16 KiB).
const MAX_ERROR_RESPONSE_BYTES: usize = 16 * 1024;

/// Configuration for automatic retry on HTTP `429 Too Many Requests`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpRateLimitRetryOptions {
    /// Maximum retries after the initial attempt (at most `max_retries + 1` attempts total).
    ///
    /// Default: `3`.
    pub max_retries: u32,
    /// Longest single retry delay in milliseconds. A `Retry-After` exceeding this cap surfaces
    /// [`HyperliquidError::HttpRateLimit`] immediately instead of retrying early.
    ///
    /// Default: `30_000`.
    pub max_delay_ms: u64,
}

impl Default for HttpRateLimitRetryOptions {
    fn default() -> Self {
        Self {
            max_retries: 3,
            max_delay_ms: 30_000,
        }
    }
}

/// Configuration options for [`HttpTransport`].
pub struct HttpTransportOptions {
    /// Explicit network flag. When `None`, derived from any official Hyperliquid host in
    /// `api_url`/`rpc_url`, defaulting to mainnet (`false`).
    pub is_testnet: Option<bool>,
    /// Custom base URL for `info` and `exchange` endpoints.
    pub api_url: Option<String>,
    /// Custom base URL for the `explorer` endpoint.
    pub rpc_url: Option<String>,
    /// Per-request timeout in ms (`None` disables the timeout).
    ///
    /// Default: `Some(10_000)`.
    pub timeout_ms: Option<u64>,
    /// Optional timeout override in ms for `Endpoint::Exchange` only:
    /// - `None`: inherit `timeout_ms`
    /// - `Some(None)`: disable timeout for exchange requests
    /// - `Some(Some(ms))`: override timeout for exchange requests to `ms`
    pub exchange_timeout_ms: Option<Option<u64>>,
    /// Opt-in client-side token-bucket rate limiter.
    pub rate_limit: Option<Arc<TokenBucketRateLimiter>>,
    /// Opt-in automatic retry on HTTP 429 responses.
    pub retry_on_rate_limit: Option<HttpRateLimitRetryOptions>,
    /// Extra HTTP headers merged onto every request (overrides default `Content-Type` if present).
    pub headers: HeaderMap,
    /// Clock and jitter source (defaults to [`SystemRuntime::shared`]).
    pub runtime: Option<Arc<dyn Runtime>>,
    /// Maximum decompressed response body size in bytes for 2xx JSON responses.
    ///
    /// Default: `32 MiB` ([`DEFAULT_MAX_RESPONSE_BYTES`]).
    pub max_response_bytes: usize,
    /// Optional pre-configured [`reqwest::Client`] (reuses caller's pool/TLS settings).
    pub client: Option<Client>,
}

impl Default for HttpTransportOptions {
    fn default() -> Self {
        Self {
            is_testnet: None,
            api_url: None,
            rpc_url: None,
            timeout_ms: Some(10_000),
            exchange_timeout_ms: None,
            rate_limit: None,
            retry_on_rate_limit: None,
            headers: HeaderMap::new(),
            runtime: None,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            client: None,
        }
    }
}

impl fmt::Debug for HttpTransportOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpTransportOptions")
            .field("is_testnet", &self.is_testnet)
            .field("api_url", &self.api_url)
            .field("rpc_url", &self.rpc_url)
            .field("timeout_ms", &self.timeout_ms)
            .field("exchange_timeout_ms", &self.exchange_timeout_ms)
            .field("rate_limit", &self.rate_limit)
            .field("retry_on_rate_limit", &self.retry_on_rate_limit)
            .field("headers", &self.headers)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("has_custom_runtime", &self.runtime.is_some())
            .field("has_custom_client", &self.client.is_some())
            .finish()
    }
}

/// HTTP/1.1 & HTTP/2 keep-alive transport for the Hyperliquid REST API.
pub struct HttpTransport {
    is_testnet: bool,
    api_url: String,
    rpc_url: String,
    timeout_ms: Option<u64>,
    exchange_timeout_ms: Option<Option<u64>>,
    rate_limit: Option<Arc<TokenBucketRateLimiter>>,
    retry_on_rate_limit: Option<HttpRateLimitRetryOptions>,
    headers: HeaderMap,
    runtime: Arc<dyn Runtime>,
    max_response_bytes: usize,
    client: Client,
    info_url: OnceLock<std::result::Result<Url, String>>,
    exchange_url: OnceLock<std::result::Result<Url, String>>,
    explorer_url: OnceLock<std::result::Result<Url, String>>,
}

impl fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpTransport")
            .field("is_testnet", &self.is_testnet)
            .field("api_url", &self.api_url)
            .field("rpc_url", &self.rpc_url)
            .field("timeout_ms", &self.timeout_ms)
            .field("exchange_timeout_ms", &self.exchange_timeout_ms)
            .field("rate_limit", &self.rate_limit)
            .field("retry_on_rate_limit", &self.retry_on_rate_limit)
            .finish()
    }
}

impl HttpTransport {
    /// Creates a new [`HttpTransport`] from `options`.
    pub fn new(options: HttpTransportOptions) -> Result<Self> {
        let is_testnet = resolve_transport_is_testnet(
            "HttpTransport",
            options.is_testnet,
            &[options.api_url.as_deref(), options.rpc_url.as_deref()],
        )?;

        if let Some(retry) = options.retry_on_rate_limit {
            if retry.max_delay_ms == 0 {
                return Err(HyperliquidError::validation(format!(
                    "HttpTransport: retry_on_rate_limit.max_delay_ms must be positive (got {})",
                    retry.max_delay_ms
                )));
            }
        }
        if options.max_response_bytes == 0 {
            return Err(HyperliquidError::validation(
                "HttpTransport: max_response_bytes must be positive",
            ));
        }

        let api_url = options.api_url.unwrap_or_else(|| {
            if is_testnet {
                TESTNET_API_URL.to_owned()
            } else {
                MAINNET_API_URL.to_owned()
            }
        });
        let rpc_url = options.rpc_url.unwrap_or_else(|| {
            if is_testnet {
                TESTNET_RPC_URL.to_owned()
            } else {
                MAINNET_RPC_URL.to_owned()
            }
        });

        let client = match options.client {
            Some(c) => c,
            None => Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .pool_idle_timeout(Duration::from_secs(90))
                .tcp_nodelay(true)
                .build()
                .map_err(|e| {
                    HyperliquidError::transport(format!("HttpTransport: failed to build client: {e}"))
                })?,
        };

        Ok(Self {
            is_testnet,
            api_url,
            rpc_url,
            timeout_ms: options.timeout_ms,
            exchange_timeout_ms: options.exchange_timeout_ms,
            rate_limit: options.rate_limit,
            retry_on_rate_limit: options.retry_on_rate_limit,
            headers: options.headers,
            runtime: options.runtime.unwrap_or_else(SystemRuntime::shared),
            max_response_bytes: options.max_response_bytes,
            client,
            info_url: OnceLock::new(),
            exchange_url: OnceLock::new(),
            explorer_url: OnceLock::new(),
        })
    }

    /// Convenience constructor for mainnet with default options.
    pub fn mainnet() -> Result<Self> {
        Self::new(HttpTransportOptions::default())
    }

    /// Convenience constructor for testnet with default options.
    pub fn testnet() -> Result<Self> {
        Self::new(HttpTransportOptions {
            is_testnet: Some(true),
            ..Default::default()
        })
    }

    /// Base URL used for `info` and `exchange` requests.
    pub fn api_url(&self) -> &str {
        &self.api_url
    }

    /// Base URL used for `explorer` requests.
    pub fn rpc_url(&self) -> &str {
        &self.rpc_url
    }

    /// Configured default request timeout in ms.
    pub fn timeout_ms(&self) -> Option<u64> {
        self.timeout_ms
    }

    /// Configured exchange-specific timeout override in ms.
    pub fn exchange_timeout_ms(&self) -> Option<Option<u64>> {
        self.exchange_timeout_ms
    }

    /// Configured opt-in token-bucket rate limiter, if any.
    pub fn rate_limiter(&self) -> Option<&Arc<TokenBucketRateLimiter>> {
        self.rate_limit.as_ref()
    }

    /// Starts DNS, TCP, and TLS setup for `endpoint` using an HTTP `HEAD` request.
    ///
    /// Resolves `Ok(())` on any HTTP response status (including `404` or `405`). Only network
    /// errors, timeouts, or aborts return `Err(HyperliquidError::HttpRequest)`.
    pub async fn warmup(
        &self,
        endpoint: Endpoint,
        cancel: Option<CancellationToken>,
    ) -> Result<()> {
        let timeout_ms = self.effective_timeout_ms(endpoint);
        let deadline = timeout_ms
            .and_then(|ms| tokio::time::Instant::now().checked_add(Duration::from_millis(ms)));

        let url = match self.endpoint_url(endpoint) {
            Ok(u) => u.clone(),
            Err(err_msg) => {
                return Err(HyperliquidError::HttpRequest {
                    message: format!("Unknown HTTP request error: {err_msg}"),
                    status: None,
                    detail: None,
                    request: None,
                });
            }
        };

        let mut req = self.client.head(url);
        if !self.headers.is_empty() {
            req = req.headers(self.headers.clone());
        }

        let resp = match race_cancel_timeout(req.send(), deadline, cancel.as_ref()).await {
            RaceOutcome::Aborted => {
                return Err(HyperliquidError::HttpRequest {
                    message: "Request aborted".to_owned(),
                    status: None,
                    detail: Some("Request aborted".to_owned()),
                    request: None,
                });
            }
            RaceOutcome::TimedOut => {
                let msg = format!("Request timed out after {} ms", timeout_ms.unwrap_or(0));
                return Err(HyperliquidError::HttpRequest {
                    message: msg.clone(),
                    status: None,
                    detail: Some(msg),
                    request: None,
                });
            }
            RaceOutcome::Done(Ok(resp)) => resp,
            RaceOutcome::Done(Err(err)) => {
                return Err(HyperliquidError::HttpRequest {
                    message: format!("Unknown HTTP request error: {err}"),
                    status: None,
                    detail: None,
                    request: None,
                });
            }
        };

        // Drain bounded HEAD body so keep-alive connection returns cleanly to the pool without OOM risk.
        let _ = read_body_bounded(resp, MAX_ERROR_RESPONSE_BYTES, true, deadline, cancel.as_ref()).await;
        Ok(())
    }

    #[inline]
    fn effective_timeout_ms(&self, endpoint: Endpoint) -> Option<u64> {
        match endpoint {
            Endpoint::Exchange => self.exchange_timeout_ms.unwrap_or(self.timeout_ms),
            Endpoint::Info | Endpoint::Explorer => self.timeout_ms,
        }
    }

    fn endpoint_url(&self, endpoint: Endpoint) -> std::result::Result<&Url, &str> {
        let res = match endpoint {
            Endpoint::Info => self
                .info_url
                .get_or_init(|| build_endpoint_url(&self.api_url, "info")),
            Endpoint::Exchange => self
                .exchange_url
                .get_or_init(|| build_endpoint_url(&self.api_url, "exchange")),
            Endpoint::Explorer => self
                .explorer_url
                .get_or_init(|| build_endpoint_url(&self.rpc_url, "explorer")),
        };
        res.as_ref().map_err(String::as_str)
    }

    async fn send_request(
        &self,
        endpoint: Endpoint,
        body: Bytes,
        payload_for_billing: &Value,
        cancel: Option<CancellationToken>,
        allow_raw_bytes: bool,
    ) -> Result<TransportResponse> {
        let abort_err = |body: &Bytes| HyperliquidError::HttpRequest {
            message: "Request aborted".to_owned(),
            status: None,
            detail: Some("Request aborted".to_owned()),
            request: Some(error_request_snapshot(body, payload_for_billing)),
        };

        if cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(abort_err(&body));
        }

        // --- Rate limiting (runs BEFORE timeout is armed) ---
        let mut weight = 0.0;
        if let Some(ref limiter) = self.rate_limit {
            weight = request_weight(endpoint, payload_for_billing);
            if !limiter.try_acquire(weight) {
                if let Err(err) = limiter.acquire(weight, cancel.clone()).await {
                    if err.is_aborted()
                        || cancel
                            .as_ref()
                            .is_some_and(CancellationToken::is_cancelled)
                    {
                        return Err(abort_err(&body));
                    }
                    return Err(err);
                }
            }
        }

        // --- Arm overall request timeout (spans retries & retry waits) ---
        let timeout_ms = self.effective_timeout_ms(endpoint);
        let deadline = timeout_ms
            .and_then(|ms| tokio::time::Instant::now().checked_add(Duration::from_millis(ms)));
        let timeout_err = |body: &Bytes| {
            let msg = format!("Request timed out after {} ms", timeout_ms.unwrap_or(0));
            HyperliquidError::HttpRequest {
                message: msg.clone(),
                status: None,
                detail: Some(msg),
                request: Some(error_request_snapshot(body, payload_for_billing)),
            }
        };

        let url = match self.endpoint_url(endpoint) {
            Ok(u) => u.clone(),
            Err(err_msg) => {
                return Err(HyperliquidError::HttpRequest {
                    message: format!("Unknown HTTP request error: {err_msg}"),
                    status: None,
                    detail: None,
                    request: Some(error_request_snapshot(&body, payload_for_billing)),
                });
            }
        };

        let has_custom_content_type = self.headers.contains_key(CONTENT_TYPE);
        let retry_cfg = self.retry_on_rate_limit;

        for attempt in 0u32.. {
            let mut req = self.client.post(url.clone());
            if !has_custom_content_type {
                req = req.header(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            }
            if !self.headers.is_empty() {
                req = req.headers(self.headers.clone());
            }
            req = req.body(body.clone());

            let response = match race_cancel_timeout(req.send(), deadline, cancel.as_ref()).await {
                RaceOutcome::Aborted => return Err(abort_err(&body)),
                RaceOutcome::TimedOut => return Err(timeout_err(&body)),
                RaceOutcome::Done(Ok(resp)) => resp,
                RaceOutcome::Done(Err(err)) => {
                    return Err(HyperliquidError::HttpRequest {
                        message: format!("Unknown HTTP request error: {err}"),
                        status: None,
                        detail: None,
                        request: Some(error_request_snapshot(&body, payload_for_billing)),
                    });
                }
            };

            let status = response.status();
            let content_type_is_json = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.contains("application/json"));
            let retry_after_header = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);

            if !status.is_success() || !content_type_is_json {
                // Drain a bounded error body so keep-alive connections stay healthy without buffering bombs.
                let body_text = match read_body_bounded(
                    response,
                    MAX_ERROR_RESPONSE_BYTES,
                    true,
                    deadline,
                    cancel.as_ref(),
                )
                .await
                {
                    BoundedReadOutcome::Aborted => return Err(abort_err(&body)),
                    BoundedReadOutcome::TimedOut => return Err(timeout_err(&body)),
                    BoundedReadOutcome::Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
                    BoundedReadOutcome::LimitExceeded | BoundedReadOutcome::Err(_) => None,
                };

                if status.as_u16() == 429 {
                    if let Some(retry) = retry_cfg {
                        if attempt < retry.max_retries {
                            let asked_ms = retry_after_header
                                .as_deref()
                                .and_then(|h| parse_retry_after_ms(h, self.runtime.now_ms()));
                            if let Some(wait_ms) = retry_delay_ms(
                                asked_ms,
                                attempt,
                                retry.max_delay_ms,
                                self.runtime.random(),
                            ) {
                                if let Some(ref limiter) = self.rate_limit {
                                    limiter.charge(weight);
                                }
                                if wait_ms > 0 {
                                    match race_cancel_timeout(
                                        tokio::time::sleep(Duration::from_millis(wait_ms)),
                                        deadline,
                                        cancel.as_ref(),
                                    )
                                    .await
                                    {
                                        RaceOutcome::Aborted => return Err(abort_err(&body)),
                                        RaceOutcome::TimedOut => return Err(timeout_err(&body)),
                                        RaceOutcome::Done(()) => {}
                                    }
                                }
                                continue;
                            }
                        }
                    }

                    let detail = body_text
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(|s| truncate_str(s, MAX_ERROR_BODY_CHARS));
                    let message = format_http_error_message(status, detail.as_deref());
                    let retry_after = retry_after_header
                        .as_deref()
                        .and_then(|h| parse_retry_after(h, self.runtime.now_ms()));
                    return Err(HyperliquidError::HttpRateLimit {
                        message,
                        status: 429,
                        retry_after,
                        detail,
                        request: Some(error_request_snapshot(&body, payload_for_billing)),
                    });
                }

                let detail = body_text
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| truncate_str(s, MAX_ERROR_BODY_CHARS));
                let message = format_http_error_message(status, detail.as_deref());
                return Err(HyperliquidError::HttpRequest {
                    message,
                    status: Some(status.as_u16()),
                    detail,
                    request: Some(error_request_snapshot(&body, payload_for_billing)),
                });
            }

            // --- Read and parse 2xx application/json body with strict byte cap ---
            let raw_bytes = match read_body_bounded(
                response,
                self.max_response_bytes,
                false,
                deadline,
                cancel.as_ref(),
            )
            .await
            {
                BoundedReadOutcome::Aborted => return Err(abort_err(&body)),
                BoundedReadOutcome::TimedOut => return Err(timeout_err(&body)),
                BoundedReadOutcome::LimitExceeded => {
                    let detail = format!(
                        "Response body exceeds maximum allowed size of {} bytes",
                        self.max_response_bytes
                    );
                    let message = format_http_error_message(status, Some(&detail));
                    return Err(HyperliquidError::HttpRequest {
                        message,
                        status: Some(status.as_u16()),
                        detail: Some(detail),
                        request: Some(error_request_snapshot(&body, payload_for_billing)),
                    });
                }
                BoundedReadOutcome::Ok(b) => b,
                BoundedReadOutcome::Err(err) => {
                    return Err(HyperliquidError::HttpRequest {
                        message: format!("Unknown HTTP request error: {err}"),
                        status: None,
                        detail: None,
                        request: Some(error_request_snapshot(&body, payload_for_billing)),
                    });
                }
            };

            let can_fast_bytes = allow_raw_bytes
                && self.rate_limit.is_none()
                && !raw_bytes.windows(7).any(|w| w == b"\"error\"");
            if can_fast_bytes {
                return Ok(TransportResponse::Bytes(raw_bytes));
            }

            let parsed: Value = match serde_json::from_slice(&raw_bytes) {
                Ok(v) => v,
                Err(_) => {
                    let detail = "Invalid JSON response body".to_owned();
                    let message = format_http_error_message(status, Some(&detail));
                    return Err(HyperliquidError::HttpRequest {
                        message,
                        status: Some(status.as_u16()),
                        detail: Some(detail),
                        request: Some(error_request_snapshot(&body, payload_for_billing)),
                    });
                }
            };

            // Reject top-level `{ "type": "error" }` envelope on 200 OK (explorer/rpc failure shape).
            if let Some(obj) = parsed.as_object() {
                if obj.get("type").and_then(Value::as_str) == Some("error") {
                    let text = String::from_utf8_lossy(&raw_bytes);
                    let detail = obj
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_else(|| truncate_str(&text, MAX_ERROR_BODY_CHARS));
                    let message = format_http_error_message(status, Some(&detail));
                    return Err(HyperliquidError::HttpRequest {
                        message,
                        status: Some(status.as_u16()),
                        detail: Some(detail),
                        request: Some(error_request_snapshot(&body, payload_for_billing)),
                    });
                }
            }

            // Apply post-response array surcharge to the rate limiter.
            if let Some(ref limiter) = self.rate_limit {
                if parsed.as_array().is_some_and(|a| !a.is_empty()) {
                    let req_type = payload_for_billing.get("type").and_then(Value::as_str);
                    let surcharge = response_surcharge(endpoint, req_type, &parsed);
                    if surcharge > 0.0 {
                        limiter.charge(surcharge);
                    }
                }
            }

            return Ok(TransportResponse::Value(parsed));
        }

        unreachable!("retry loop always returns")
    }
}

#[async_trait]
impl RequestTransport for HttpTransport {
    #[inline]
    fn is_testnet(&self) -> bool {
        self.is_testnet
    }

    async fn request(
        &self,
        endpoint: Endpoint,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        let serialized = match serde_json::to_string(payload) {
            Ok(s) => s,
            Err(err) => {
                return Err(HyperliquidError::HttpRequest {
                    message: format!("Unknown HTTP request error: {err}"),
                    status: None,
                    detail: None,
                    request: Some(Value::String(UNSERIALIZABLE_REQUEST.to_owned())),
                });
            }
        };
        match self
            .send_request(endpoint, Bytes::from(serialized), payload, cancel, false)
            .await?
        {
            TransportResponse::Value(v) => Ok(v),
            TransportResponse::Bytes(b) => Ok(serde_json::from_slice(&b)?),
        }
    }

    async fn request_response(
        &self,
        endpoint: Endpoint,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<TransportResponse> {
        let serialized = match serde_json::to_string(payload) {
            Ok(s) => s,
            Err(err) => {
                return Err(HyperliquidError::HttpRequest {
                    message: format!("Unknown HTTP request error: {err}"),
                    status: None,
                    detail: None,
                    request: Some(Value::String(UNSERIALIZABLE_REQUEST.to_owned())),
                });
            }
        };
        self.send_request(endpoint, Bytes::from(serialized), payload, cancel, true)
            .await
    }

    async fn request_raw_json(
        &self,
        endpoint: Endpoint,
        raw_json: String,
        payload_for_billing: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        match self
            .send_request(
                endpoint,
                Bytes::from(raw_json),
                payload_for_billing,
                cancel,
                false,
            )
            .await?
        {
            TransportResponse::Value(v) => Ok(v),
            TransportResponse::Bytes(b) => Ok(serde_json::from_slice(&b)?),
        }
    }
}

// =============================================================================
// RFC 9110 Retry-After parser (delay-seconds + IMF-fixdate / RFC 850 / asctime)
// =============================================================================

/// Parses an RFC 9110 `Retry-After` header value into whole seconds relative to `now_ms`.
///
/// Supports:
/// - `delay-seconds` (decimal digits with optional surrounding whitespace)
/// - IMF-fixdate: `Sun, 06 Nov 1994 08:49:37 GMT`
/// - RFC 850 (obs-date): `Sunday, 06-Nov-94 08:49:37 GMT` (2-digit year > 50 years ahead rolls back 100 years)
/// - asctime: `Sun Nov  6 08:49:37 1994`
///
/// Validates calendar dates (rejecting e.g. Feb 31), leap seconds (`60` clamped to `59`), and
/// weekday consistency. Past HTTP-dates clamp to `Some(0)`. Invalid headers or overflowing
/// integers return `None`.
pub fn parse_retry_after(header: &str, now_ms: i64) -> Option<u64> {
    let trimmed = header.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.parse::<u64>().ok();
    }
    let target_ms = parse_http_date(trimmed, now_ms)?;
    if target_ms <= now_ms {
        Some(0)
    } else {
        let diff_ms = target_ms.saturating_sub(now_ms) as u64;
        Some(diff_ms.div_ceil(1000))
    }
}

/// Parses `Retry-After` into exact milliseconds for internal retry delay scheduling.
fn parse_retry_after_ms(header: &str, now_ms: i64) -> Option<f64> {
    let trimmed = header.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let secs = trimmed.parse::<u64>().ok()?;
        return Some((secs as f64) * 1000.0);
    }
    let target_ms = parse_http_date(trimmed, now_ms)?;
    if target_ms <= now_ms {
        Some(0.0)
    } else {
        Some((i128::from(target_ms) - i128::from(now_ms)) as f64)
    }
}

/// Parses an RFC 9110 §5.6.7 HTTP-date into UNIX epoch milliseconds.
fn parse_http_date(value: &str, now_ms: i64) -> Option<i64> {
    if !value.is_ascii() {
        return None;
    }
    let bytes = value.as_bytes();

    // 1. IMF-fixdate: "Sun, 06 Nov 1994 08:49:37 GMT" (29 bytes)
    if bytes.len() == 29
        && &bytes[3..5] == b", "
        && bytes[7] == b' '
        && bytes[11] == b' '
        && bytes[16] == b' '
        && &bytes[25..29] == b" GMT"
    {
        let weekday = parse_short_weekday(&value[0..3])?;
        let day = parse_2_digits(&bytes[5..7])?;
        let month = parse_month(&value[8..11])?;
        let year = parse_4_digits(&bytes[12..16])?;
        let (hour, minute, second) = parse_hms(&bytes[17..25])?;
        return build_validated_date(weekday, year, month, day, hour, minute, second);
    }

    // 2. asctime: "Sun Nov  6 08:49:37 1994" (24 bytes)
    if bytes.len() == 24
        && bytes[3] == b' '
        && bytes[7] == b' '
        && bytes[10] == b' '
        && bytes[19] == b' '
    {
        let weekday = parse_short_weekday(&value[0..3])?;
        let month = parse_month(&value[4..7])?;
        let day = if bytes[8] == b' ' {
            parse_1_digit(bytes[9])?
        } else {
            parse_2_digits(&bytes[8..10])?
        };
        let (hour, minute, second) = parse_hms(&bytes[11..19])?;
        let year = parse_4_digits(&bytes[20..24])?;
        return build_validated_date(weekday, year, month, day, hour, minute, second);
    }

    // 3. RFC 850: "Sunday, 06-Nov-94 08:49:37 GMT"
    if let Some((wk_str, rest)) = value.split_once(", ") {
        let rb = rest.as_bytes();
        if rb.len() == 22
            && rb[2] == b'-'
            && rb[6] == b'-'
            && rb[9] == b' '
            && &rb[18..22] == b" GMT"
        {
            let weekday = parse_long_weekday(wk_str)?;
            let day = parse_2_digits(&rb[0..2])?;
            let month = parse_month(&rest[3..6])?;
            let yy = parse_2_digits(&rb[7..9])? as i32;
            let (hour, minute, second) = parse_hms(&rb[10..18])?;
            let current_year = utc_year_from_timestamp_ms(now_ms);
            let mut year = (current_year / 100) * 100 + yy;
            if year > current_year + 50 {
                year -= 100;
            }
            return build_validated_date(weekday, year, month, day, hour, minute, second);
        }
    }

    None
}

fn build_validated_date(
    expected_weekday: u8,
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    mut second: u32,
) -> Option<i64> {
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    if second == 60 {
        second = 59; // leap-second marker -> final second of the same minute
    }
    let days = days_from_civil(year as i64, month, day)?;
    if weekday_from_days(days) != expected_weekday {
        return None;
    }
    utc_timestamp_ms(year, month, day, hour, minute, second, 0)
}

fn parse_short_weekday(s: &str) -> Option<u8> {
    match s {
        "Sun" => Some(0),
        "Mon" => Some(1),
        "Tue" => Some(2),
        "Wed" => Some(3),
        "Thu" => Some(4),
        "Fri" => Some(5),
        "Sat" => Some(6),
        _ => None,
    }
}

fn parse_long_weekday(s: &str) -> Option<u8> {
    match s {
        "Sunday" => Some(0),
        "Monday" => Some(1),
        "Tuesday" => Some(2),
        "Wednesday" => Some(3),
        "Thursday" => Some(4),
        "Friday" => Some(5),
        "Saturday" => Some(6),
        _ => None,
    }
}

fn parse_month(s: &str) -> Option<u32> {
    match s {
        "Jan" => Some(1),
        "Feb" => Some(2),
        "Mar" => Some(3),
        "Apr" => Some(4),
        "May" => Some(5),
        "Jun" => Some(6),
        "Jul" => Some(7),
        "Aug" => Some(8),
        "Sep" => Some(9),
        "Oct" => Some(10),
        "Nov" => Some(11),
        "Dec" => Some(12),
        _ => None,
    }
}

#[inline]
fn parse_1_digit(b: u8) -> Option<u32> {
    if b.is_ascii_digit() {
        Some((b - b'0') as u32)
    } else {
        None
    }
}

#[inline]
fn parse_2_digits(b: &[u8]) -> Option<u32> {
    if b.len() == 2 && b[0].is_ascii_digit() && b[1].is_ascii_digit() {
        Some(((b[0] - b'0') as u32) * 10 + ((b[1] - b'0') as u32))
    } else {
        None
    }
}

#[inline]
fn parse_4_digits(b: &[u8]) -> Option<i32> {
    if b.len() == 4 && b.iter().all(u8::is_ascii_digit) {
        Some(
            ((b[0] - b'0') as i32) * 1000
                + ((b[1] - b'0') as i32) * 100
                + ((b[2] - b'0') as i32) * 10
                + ((b[3] - b'0') as i32),
        )
    } else {
        None
    }
}

#[inline]
fn parse_hms(b: &[u8]) -> Option<(u32, u32, u32)> {
    if b.len() == 8 && b[2] == b':' && b[5] == b':' {
        Some((
            parse_2_digits(&b[0..2])?,
            parse_2_digits(&b[3..5])?,
            parse_2_digits(&b[6..8])?,
        ))
    } else {
        None
    }
}

// =============================================================================
// Bounded streaming body reader
// =============================================================================

enum BoundedReadOutcome {
    Ok(Bytes),
    LimitExceeded,
    Aborted,
    TimedOut,
    Err(reqwest::Error),
}

async fn read_body_bounded(
    mut response: reqwest::Response,
    max_bytes: usize,
    truncate_on_limit: bool,
    deadline: Option<tokio::time::Instant>,
    cancel: Option<&CancellationToken>,
) -> BoundedReadOutcome {
    if !truncate_on_limit {
        if let Some(len) = response.content_length() {
            if len > max_bytes as u64 {
                return BoundedReadOutcome::LimitExceeded;
            }
        }
    }

    let initial_cap = response
        .content_length()
        .map(|n| (n as usize).min(max_bytes).min(64 * 1024))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(initial_cap);

    loop {
        match race_cancel_timeout(response.chunk(), deadline, cancel).await {
            RaceOutcome::Aborted => return BoundedReadOutcome::Aborted,
            RaceOutcome::TimedOut => return BoundedReadOutcome::TimedOut,
            RaceOutcome::Done(Err(err)) => return BoundedReadOutcome::Err(err),
            RaceOutcome::Done(Ok(None)) => return BoundedReadOutcome::Ok(Bytes::from(buf)),
            RaceOutcome::Done(Ok(Some(chunk))) => {
                if buf.len().saturating_add(chunk.len()) > max_bytes {
                    if truncate_on_limit {
                        let remaining = max_bytes.saturating_sub(buf.len());
                        buf.extend_from_slice(&chunk[..remaining]);
                        return BoundedReadOutcome::Ok(Bytes::from(buf));
                    }
                    return BoundedReadOutcome::LimitExceeded;
                }
                buf.extend_from_slice(&chunk);
            }
        }
    }
}

// =============================================================================
// Helpers
// =============================================================================

/// Computes retry wait in ms:
/// - With `Retry-After`: `asked_ms + random * 1000`, or `None` if `asked_ms > max_delay_ms`.
/// - Without `Retry-After`: full-jitter exponential backoff `random * min(1000 * 2^attempt, max_delay_ms)`.
fn retry_delay_ms(
    asked_ms: Option<f64>,
    attempt: u32,
    max_delay_ms: u64,
    random: f64,
) -> Option<u64> {
    let jitter_unit = random.clamp(0.0, 1.0);
    if let Some(asked) = asked_ms {
        if asked > max_delay_ms as f64 {
            return None;
        }
        return Some((asked + jitter_unit * 1000.0).max(0.0).round() as u64);
    }
    let exp_ms = 1000u64.saturating_mul(1u64.checked_shl(attempt).unwrap_or(u64::MAX));
    let cap = exp_ms.min(max_delay_ms) as f64;
    Some((jitter_unit * cap).max(0.0).round() as u64)
}

/// Resolves an endpoint path against a base URL while preserving base path segments and query string.
fn build_endpoint_url(base: &str, endpoint: &str) -> std::result::Result<Url, String> {
    let mut base_url = Url::parse(base).map_err(|e| format!("invalid base URL '{base}': {e}"))?;
    let query = base_url.query().map(str::to_owned);
    if !base_url.path().ends_with('/') {
        let mut new_path = base_url.path().to_owned();
        new_path.push('/');
        base_url.set_path(&new_path);
    }
    let mut resolved = base_url
        .join(endpoint)
        .map_err(|e| format!("failed to join endpoint '{endpoint}': {e}"))?;
    resolved.set_query(query.as_deref());
    Ok(resolved)
}

fn format_http_error_message(status: StatusCode, detail: Option<&str>) -> String {
    let reason = status.canonical_reason().unwrap_or("");
    let status_line = if reason.is_empty() {
        status.as_u16().to_string()
    } else {
        format!("{} {reason}", status.as_u16())
    };
    match detail {
        Some(d) if !d.is_empty() => format!("{status_line} - {d}"),
        _ => status_line,
    }
}

fn truncate_str(text: &str, limit: usize) -> String {
    let mut char_indices = text.char_indices();
    if let Some((byte_idx, _)) = char_indices.nth(limit) {
        let total_chars = limit + 1 + char_indices.count();
        format!("{}… ({total_chars} chars total)", &text[..byte_idx])
    } else {
        text.to_owned()
    }
}

fn error_request_snapshot(body: &Bytes, fallback_payload: &Value) -> Value {
    let mut val = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| fallback_payload.clone());
    redact_signature_in_place(&mut val);
    val
}

enum RaceOutcome<T> {
    Done(T),
    Aborted,
    TimedOut,
}

async fn race_cancel_timeout<F, T>(
    fut: F,
    deadline: Option<tokio::time::Instant>,
    cancel: Option<&CancellationToken>,
) -> RaceOutcome<T>
where
    F: Future<Output = T>,
{
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return RaceOutcome::Aborted;
    }
    if let Some(dl) = deadline {
        if tokio::time::Instant::now() >= dl {
            return RaceOutcome::TimedOut;
        }
    }
    match (deadline, cancel) {
        (None, None) => RaceOutcome::Done(fut.await),
        (Some(dl), None) => {
            tokio::select! {
                biased;
                res = fut => RaceOutcome::Done(res),
                _ = tokio::time::sleep_until(dl) => RaceOutcome::TimedOut,
            }
        }
        (None, Some(tok)) => {
            tokio::select! {
                biased;
                _ = tok.cancelled() => RaceOutcome::Aborted,
                res = fut => RaceOutcome::Done(res),
            }
        }
        (Some(dl), Some(tok)) => {
            tokio::select! {
                biased;
                _ = tok.cancelled() => RaceOutcome::Aborted,
                res = fut => RaceOutcome::Done(res),
                _ = tokio::time::sleep_until(dl) => RaceOutcome::TimedOut,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::redact::REDACTED_SIGNATURE;
    use crate::transport::runtime::FakeRuntime;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn parses_rfc9110_retry_after_forms_and_rejects_invalid() {
        // 1994-11-06T08:49:37Z in ms
        let target_ms = utc_timestamp_ms(1994, 11, 6, 8, 49, 37, 0).unwrap();
        let now_ms = target_ms - 15_000;

        assert_eq!(parse_retry_after(" 120 ", now_ms), Some(120));
        assert_eq!(parse_retry_after("0", now_ms), Some(0));
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT", now_ms),
            Some(15)
        );
        assert_eq!(
            parse_retry_after("Sun Nov  6 08:49:37 1994", now_ms),
            Some(15)
        );
        // Past date clamps to 0
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT", target_ms + 5000),
            Some(0)
        );
        // RFC 850 with 2-digit year relative to now_ms
        let rfc850_now = utc_timestamp_ms(2026, 1, 1, 0, 0, 0, 0).unwrap();
        // 2026-01-01 was Thursday; 10 seconds later
        assert_eq!(
            parse_retry_after("Thursday, 01-Jan-26 00:00:10 GMT", rfc850_now),
            Some(10)
        );
        // Leap second 60 maps to 59
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:60 GMT", target_ms - 22_000),
            Some(44)
        );

        // Invalid forms
        assert_eq!(parse_retry_after("", now_ms), None);
        assert_eq!(parse_retry_after("-5", now_ms), None);
        assert_eq!(parse_retry_after("12.5", now_ms), None);
        assert_eq!(
            parse_retry_after("99999999999999999999999999999", now_ms),
            None
        );
        // Wrong weekday (Nov 6 1994 was Sunday, not Monday)
        assert_eq!(
            parse_retry_after("Mon, 06 Nov 1994 08:49:37 GMT", now_ms),
            None
        );
        // Non-existent calendar day (Feb 31)
        assert_eq!(
            parse_retry_after("Thu, 31 Feb 1994 08:49:37 GMT", now_ms),
            None
        );
    }

    #[test]
    fn builds_endpoint_urls_preserving_path_and_query() {
        assert_eq!(
            build_endpoint_url("https://api.hyperliquid.xyz", "info")
                .unwrap()
                .as_str(),
            "https://api.hyperliquid.xyz/info"
        );
        assert_eq!(
            build_endpoint_url("https://proxy.example.com/hl?token=abc", "exchange")
                .unwrap()
                .as_str(),
            "https://proxy.example.com/hl/exchange?token=abc"
        );
        assert_eq!(
            build_endpoint_url("https://proxy.example.com/hl/?token=abc", "explorer")
                .unwrap()
                .as_str(),
            "https://proxy.example.com/hl/explorer?token=abc"
        );
    }

    async fn read_http_request(
        socket: &mut tokio::net::TcpStream,
        pending: &mut Vec<u8>,
    ) -> Option<String> {
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            if let Some(pos) = pending.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            let n = socket.read(&mut tmp).await.ok()?;
            if n == 0 {
                return None;
            }
            pending.extend_from_slice(&tmp[..n]);
        };
        let header_str = String::from_utf8_lossy(&pending[..header_end]);
        let content_length = header_str
            .lines()
            .find_map(|line| {
                let (name, val) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") {
                    val.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let total_len = header_end + content_length;
        while pending.len() < total_len {
            let n = socket.read(&mut tmp).await.ok()?;
            if n == 0 {
                return None;
            }
            pending.extend_from_slice(&tmp[..n]);
        }
        let req_bytes: Vec<u8> = pending.drain(..total_len).collect();
        Some(String::from_utf8_lossy(&req_bytes).into_owned())
    }

    async fn spawn_mock_http_server<F>(handler: F) -> String
    where
        F: Fn(usize, String) -> String + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let handler = Arc::new(handler);

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let count = Arc::clone(&count);
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut pending = Vec::new();
                    while let Some(req) = read_http_request(&mut socket, &mut pending).await {
                        let idx = count.fetch_add(1, Ordering::SeqCst);
                        let resp = handler(idx, req);
                        if socket.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        format!("http://{addr}")
    }

    #[tokio::test]
    async fn retries_429_redacts_errors_handles_error_envelope_and_warmup() {
        let base_url = spawn_mock_http_server(|idx, req| {
            if req.starts_with("HEAD ") {
                return "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n".to_owned();
            }
            if req.contains("\"errorEnvelope\"") {
                let body = r#"{"type":"error","message":"Invalid block"}"#;
                return format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
            }
            if req.contains("\"failSig\"") {
                let body = "bad request";
                return format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
            }
            if idx == 0 {
                let body = "rate limited";
                return format!(
                    "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
            }
            let body = r#"{"BTC":"100000"}"#;
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            )
        })
        .await;

        let fake_rt = Arc::new(FakeRuntime::default());
        fake_rt.set_random(0.0); // 0 jitter for deterministic fast retry

        let transport = HttpTransport::new(HttpTransportOptions {
            api_url: Some(base_url.clone()),
            rpc_url: Some(base_url),
            retry_on_rate_limit: Some(HttpRateLimitRetryOptions {
                max_retries: 2,
                max_delay_ms: 5_000,
            }),
            runtime: Some(fake_rt),
            ..Default::default()
        })
        .unwrap();

        // First call hits 429 with Retry-After: 0, retries and succeeds
        let mids = transport
            .request(Endpoint::Info, &json!({ "type": "allMids" }), None)
            .await
            .unwrap();
        assert_eq!(mids, json!({ "BTC": "100000" }));

        // Warmup succeeds even on 405 Method Not Allowed
        transport.warmup(Endpoint::Info, None).await.unwrap();

        // 200 OK { type: "error" } becomes HttpRequest error
        let err = transport
            .request(Endpoint::Explorer, &json!({ "type": "errorEnvelope" }), None)
            .await
            .unwrap_err();
        match err {
            HyperliquidError::HttpRequest {
                status, detail, ..
            } => {
                assert_eq!(status, Some(200));
                assert_eq!(detail.as_deref(), Some("Invalid block"));
            }
            other => panic!("expected HttpRequest, got {other:?}"),
        }

        // Error snapshot redacts signature
        let err = transport
            .request(
                Endpoint::Exchange,
                &json!({ "action": { "type": "failSig" }, "signature": { "r": "0x1", "s": "0x2", "v": 27 } }),
                None,
            )
            .await
            .unwrap_err();
        match err {
            HyperliquidError::HttpRequest {
                status, request, ..
            } => {
                assert_eq!(status, Some(400));
                assert_eq!(request.unwrap()["signature"], json!(REDACTED_SIGNATURE));
            }
            other => panic!("expected HttpRequest, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn retry_after_exceeding_max_delay_surfaces_429_and_raw_json_bills_surcharge() {
        let base_url = spawn_mock_http_server(|_idx, req| {
            if req.contains("\"rateCap\"") {
                return "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 120\r\nContent-Type: text/plain\r\nContent-Length: 4\r\n\r\nslow".to_owned();
            }
            if req.contains("\"nonJson\"") {
                return "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\n\r\nhi".to_owned();
            }
            // Return 21 items for userFills => surcharge = ceil(21 / 20) = 2
            let arr = format!("[{}]", vec!["1"; 21].join(","));
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                arr.len(),
                arr
            )
        })
        .await;

        let fake_rt = Arc::new(FakeRuntime::default());
        let limiter = Arc::new(TokenBucketRateLimiter::new(100.0, 1200.0, fake_rt.clone()).unwrap());
        let transport = HttpTransport::new(HttpTransportOptions {
            api_url: Some(base_url.clone()),
            rpc_url: Some(base_url),
            rate_limit: Some(limiter.clone()),
            retry_on_rate_limit: Some(HttpRateLimitRetryOptions {
                max_retries: 3,
                max_delay_ms: 5_000,
            }),
            runtime: Some(fake_rt),
            ..Default::default()
        })
        .unwrap();

        // Retry-After: 120s > max_delay_ms (5s) => surfaces HttpRateLimit immediately
        let err = transport
            .request(Endpoint::Info, &json!({ "type": "rateCap" }), None)
            .await
            .unwrap_err();
        match err {
            HyperliquidError::HttpRateLimit {
                status,
                retry_after,
                ..
            } => {
                assert_eq!(status, 429);
                assert_eq!(retry_after, Some(120));
            }
            other => panic!("expected HttpRateLimit, got {other:?}"),
        }

        // Non-JSON Content-Type on 200 OK rejects
        let err = transport
            .request(Endpoint::Info, &json!({ "type": "nonJson" }), None)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HyperliquidError::HttpRequest {
                status: Some(200),
                ..
            }
        ));

        // request_raw_json sends raw string and applies pre-weight (20) + post-response surcharge (2)
        // Remaining budget before this call: 100 - 20 (rateCap) - 20 (nonJson) = 60.
        // After this call: 60 - 20 - 2 = 38.
        let payload = json!({ "type": "userFills", "user": "0x0" });
        let raw = serde_json::to_string(&payload).unwrap();
        let resp = transport
            .request_raw_json(Endpoint::Info, raw, &payload, None)
            .await
            .unwrap();
        assert_eq!(resp.as_array().unwrap().len(), 21);
        assert!(limiter.try_acquire(38.0));
        assert!(!limiter.try_acquire(1.0));
    }
}
