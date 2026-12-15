//! Core transport traits and contracts mirroring `src/transport/_base.ts`.

use crate::errors::Result;
use async_trait::async_trait;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Hyperliquid HTTP/WS request endpoint kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Endpoint {
    Info,
    Exchange,
    Explorer,
}

impl Endpoint {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Exchange => "exchange",
            Self::Explorer => "explorer",
        }
    }
}

/// Options passed to `SubscriptionTransport::subscribe`.
#[derive(Clone, Default)]
pub struct SubscribeOptions {
    /// Cancellation token aborting confirmation wait and detaching the listener.
    pub cancel: Option<CancellationToken>,
    /// Post-confirmation failure callback (invoked at most once).
    pub on_error: Option<Arc<dyn Fn(&crate::errors::HyperliquidError) + Send + Sync>>,
    /// Decode error callback for compressed channels (`fastAssetCtxs`, `l2`, `pac`, `sac`).
    pub on_decode_error: Option<Arc<dyn Fn(&crate::errors::HyperliquidError) + Send + Sync>>,
}

/// Callback invoked for each routed subscription frame.
pub type SubscriptionListener = Arc<dyn Fn(Value) + Send + Sync>;

/// Callback invoked with the raw JSON `data` payload slice for single-pass typed deserialization.
pub type RawSubscriptionListener = Arc<dyn Fn(&str) + Send + Sync>;

/// Unsubscribe closure boxed for `Subscription`.
pub type UnsubscribeFn =
    Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = Result<()>> + Send>> + Send>;

/// Active subscription handle matching `ISubscription` / `ClientSubscription`.
pub struct Subscription {
    unsubscribe: parking_lot::Mutex<Option<UnsubscribeFn>>,
    failure_token: CancellationToken,
    failure_reason: Arc<parking_lot::Mutex<Option<String>>>,
}

impl Subscription {
    pub fn new(
        unsubscribe: UnsubscribeFn,
        failure_token: CancellationToken,
        failure_reason: Arc<parking_lot::Mutex<Option<String>>>,
    ) -> Self {
        Self {
            unsubscribe: parking_lot::Mutex::new(Some(unsubscribe)),
            failure_token,
            failure_reason,
        }
    }

    /// Create a simple subscription handle with a synchronous cleanup callback.
    pub fn from_sync<F>(cleanup: F) -> Self
    where
        F: FnOnce() + Send + 'static,
    {
        let token = CancellationToken::new();
        let reason = Arc::new(parking_lot::Mutex::new(None));
        Self::new(
            Box::new(move || {
                cleanup();
                Box::pin(async { Ok(()) })
            }),
            token,
            reason,
        )
    }

    /// Unsubscribe cleanly (idempotent). Never triggers `failure_signal`.
    pub async fn unsubscribe(&self) -> Result<()> {
        let maybe_fn = self.unsubscribe.lock().take();
        if let Some(f) = maybe_fn {
            f().await
        } else {
            Ok(())
        }
    }

    /// Cancellation token that fires on post-confirmation transport failure (never on voluntary `unsubscribe`).
    pub fn failure_signal(&self) -> CancellationToken {
        self.failure_token.clone()
    }

    /// Reason string if `failure_signal` has fired.
    pub fn failure_reason(&self) -> Option<String> {
        self.failure_reason.lock().clone()
    }
}

/// Raw or parsed response body returned by [`RequestTransport::request_response`].
///
/// Returning [`TransportResponse::Bytes`] lets typed API clients (`InfoClient`, etc.)
/// deserialize directly into typed Rust structs in a single pass without building an
/// intermediate `serde_json::Value` tree.
pub enum TransportResponse {
    Bytes(bytes::Bytes),
    Value(Value),
}

/// Request/response transport (`IRequestTransport` in TS).
#[async_trait]
pub trait RequestTransport: Send + Sync {
    /// Whether this transport targets Hyperliquid testnet.
    fn is_testnet(&self) -> bool;

    /// Execute a raw JSON request against `endpoint`.
    async fn request(
        &self,
        endpoint: Endpoint,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value>;

    /// Execute a request and return either raw JSON bytes (for single-pass typed
    /// deserialization) or a pre-parsed [`Value`].
    async fn request_response(
        &self,
        endpoint: Endpoint,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<TransportResponse> {
        Ok(TransportResponse::Value(
            self.request(endpoint, payload, cancel).await?,
        ))
    }

    /// Optional pre-serialized wire JSON fast path (used by `HttpTransport` / `WebSocketTransport`
    /// for pre-validated exchange envelopes to avoid re-serialization).
    async fn request_raw_json(
        &self,
        endpoint: Endpoint,
        raw_json: String,
        payload_for_billing: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        let _ = raw_json;
        self.request(endpoint, payload_for_billing, cancel).await
    }
}

/// Subscription transport (`ISubscriptionTransport` in TS).
#[async_trait]
pub trait SubscriptionTransport: Send + Sync {
    /// Whether this transport targets Hyperliquid testnet.
    fn is_testnet(&self) -> bool;

    /// Subscribe to `channel` with `payload`, invoking `listener` on matching frames.
    async fn subscribe(
        &self,
        channel: &str,
        payload: Value,
        listener: SubscriptionListener,
        options: SubscribeOptions,
    ) -> Result<Subscription>;

    /// Subscribe to `channel` with `payload`, invoking `listener` with the raw JSON text of `data`.
    ///
    /// Transports that parse wire frames directly (e.g., `WebSocketTransport`) override this to
    /// deliver the borrowed `data` slice without building an intermediate `serde_json::Value`.
    /// The default implementation delegates to [`Self::subscribe`] and serializes each `Value`.
    async fn subscribe_raw(
        &self,
        channel: &str,
        payload: Value,
        listener: RawSubscriptionListener,
        options: SubscribeOptions,
    ) -> Result<Subscription> {
        let wrapped: SubscriptionListener = Arc::new(move |val: Value| {
            if let Ok(raw) = serde_json::to_string(&val) {
                listener(&raw);
            }
        });
        self.subscribe(channel, payload, wrapped, options).await
    }

    /// Unique transport identity (pointer address) for per-transport decoder/tracker sharing.
    fn transport_identity(&self) -> usize {
        self as *const Self as *const () as usize
    }
}
