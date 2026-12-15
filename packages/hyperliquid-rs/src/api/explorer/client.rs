//! Client for the Hyperliquid Explorer API endpoint (all 5 methods).
//!
//! Mirrors `packages/hyperliquid/src/api/explorer/client.ts`:
//! - Supports single-transport (request-only, subscription-only, or combined) as well as
//!   dual-transport (`request_transport` + `subscription_transport`).
//! - HTTP request methods (`Endpoint::Explorer`, validated + `assert_success_response`):
//!   `block_details`, `tx_details`, `user_details`.
//! - WebSocket subscription methods:
//!   `explorer_block` (channel `"explorerBlock_"`), `explorer_txs` (channel `"explorerTxs_"`).

use crate::api::explorer::types::*;
use crate::errors::{assert_success_response, HyperliquidError, Result};
use crate::transport::base::{
    Endpoint, RequestTransport, SubscribeOptions, Subscription, SubscriptionListener,
    SubscriptionTransport,
};
use crate::types::{is_lower_hex, normalize_address, normalize_hex};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Validate and normalize a 66-character `0x`-prefixed transaction hash (lowercase).
fn normalize_tx_hash(value: &str) -> Result<String> {
    if is_lower_hex(value, Some(66)) {
        return Ok(value.to_owned());
    }
    if value.len() != 66 {
        return Err(HyperliquidError::validation(format!(
            "Invalid transaction hash length (expected 66): {value}"
        )));
    }
    normalize_hex(value)
}

/// Client for the Hyperliquid blockchain explorer (HTTP queries + WebSocket subscriptions).
#[derive(Clone)]
pub struct ExplorerClient {
    request_transport: Option<Arc<dyn RequestTransport>>,
    subscription_transport: Option<Arc<dyn SubscriptionTransport>>,
}

impl ExplorerClient {
    /// Create a request-only `ExplorerClient` (e.g. backed by `HttpTransport` on the RPC URL).
    #[inline]
    pub fn new_request(transport: Arc<dyn RequestTransport>) -> Self {
        Self {
            request_transport: Some(transport),
            subscription_transport: None,
        }
    }

    /// Create a subscription-only `ExplorerClient` (e.g. backed by `WebSocketTransport` on `wss://rpc.hyperliquid.xyz/ws`).
    #[inline]
    pub fn new_subscription(transport: Arc<dyn SubscriptionTransport>) -> Self {
        Self {
            request_transport: None,
            subscription_transport: Some(transport),
        }
    }

    /// Create an `ExplorerClient` from a single transport implementing both request and subscription traits.
    #[inline]
    pub fn new_combined<T>(transport: Arc<T>) -> Self
    where
        T: RequestTransport + SubscriptionTransport + 'static,
    {
        Self {
            request_transport: Some(transport.clone()),
            subscription_transport: Some(transport),
        }
    }

    /// Create a dual-transport `ExplorerClient` routing requests through `request_transport`
    /// and subscriptions through `subscription_transport`.
    #[inline]
    pub fn new_dual(
        request_transport: Arc<dyn RequestTransport>,
        subscription_transport: Arc<dyn SubscriptionTransport>,
    ) -> Self {
        Self {
            request_transport: Some(request_transport),
            subscription_transport: Some(subscription_transport),
        }
    }

    /// Access the configured request transport, if any.
    #[inline]
    pub fn request_transport(&self) -> Option<&Arc<dyn RequestTransport>> {
        self.request_transport.as_ref()
    }

    /// Access the configured subscription transport, if any.
    #[inline]
    pub fn subscription_transport(&self) -> Option<&Arc<dyn SubscriptionTransport>> {
        self.subscription_transport.as_ref()
    }

    #[inline]
    fn require_request_transport(&self) -> Result<&Arc<dyn RequestTransport>> {
        self.request_transport.as_ref().ok_or_else(|| {
            HyperliquidError::transport(
                "ExplorerClient has no request transport configured (use new_request, new_combined, or new_dual)",
            )
        })
    }

    #[inline]
    fn require_subscription_transport(&self) -> Result<&Arc<dyn SubscriptionTransport>> {
        self.subscription_transport.as_ref().ok_or_else(|| {
            HyperliquidError::transport(
                "ExplorerClient has no subscription transport configured (use new_subscription, new_combined, or new_dual)",
            )
        })
    }

    // ============================================================
    // 1. blockDetails
    // ============================================================

    /// Request block details by block height (`Endpoint::Explorer`).
    pub async fn block_details(
        &self,
        height: u64,
        cancel: Option<CancellationToken>,
    ) -> Result<BlockDetailsResponse> {
        let transport = self.require_request_transport()?;
        let payload = json!({
            "type": "blockDetails",
            "height": height,
        });
        let raw = transport
            .request(Endpoint::Explorer, &payload, cancel)
            .await?;
        assert_success_response(&raw)?;
        Ok(serde_json::from_value(raw)?)
    }

    // ============================================================
    // 2. txDetails
    // ============================================================

    /// Request transaction details by 66-char `0x`-prefixed transaction hash (`Endpoint::Explorer`).
    pub async fn tx_details(
        &self,
        hash: &str,
        cancel: Option<CancellationToken>,
    ) -> Result<TxDetailsResponse> {
        let normalized_hash = normalize_tx_hash(hash)?;
        let transport = self.require_request_transport()?;
        let payload = json!({
            "type": "txDetails",
            "hash": normalized_hash,
        });
        let raw = transport
            .request(Endpoint::Explorer, &payload, cancel)
            .await?;
        assert_success_response(&raw)?;
        Ok(serde_json::from_value(raw)?)
    }

    // ============================================================
    // 3. userDetails
    // ============================================================

    /// Request user transaction details by 42-char `0x`-prefixed user address (`Endpoint::Explorer`).
    pub async fn user_details(
        &self,
        user: &str,
        cancel: Option<CancellationToken>,
    ) -> Result<UserDetailsResponse> {
        let normalized_user = normalize_address(user)?;
        let transport = self.require_request_transport()?;
        let payload = json!({
            "type": "userDetails",
            "user": normalized_user,
        });
        let raw = transport
            .request(Endpoint::Explorer, &payload, cancel)
            .await?;
        assert_success_response(&raw)?;
        Ok(serde_json::from_value(raw)?)
    }

    // ============================================================
    // 4. explorerBlock
    // ============================================================

    /// Subscribe to explorer block updates (duck channel `"explorerBlock_"`, payload `{ "type": "explorerBlock" }`).
    pub async fn explorer_block<F>(
        &self,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Subscription>
    where
        F: Fn(ExplorerBlockEvent) + Send + Sync + 'static,
    {
        let transport = self.require_subscription_transport()?;
        let payload = json!({ "type": "explorerBlock" });
        let on_decode_error = options.on_decode_error.clone();
        let wrapped: SubscriptionListener = Arc::new(move |value: Value| {
            match serde_json::from_value::<ExplorerBlockEvent>(value) {
                Ok(event) => listener(event),
                Err(err) => {
                    if let Some(cb) = &on_decode_error {
                        cb(&HyperliquidError::Json(err));
                    }
                }
            }
        });
        transport
            .subscribe("explorerBlock_", payload, wrapped, options)
            .await
    }

    // ============================================================
    // 5. explorerTxs
    // ============================================================

    /// Subscribe to explorer transaction updates (duck channel `"explorerTxs_"`, payload `{ "type": "explorerTxs" }`).
    pub async fn explorer_txs<F>(
        &self,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Subscription>
    where
        F: Fn(ExplorerTxsEvent) + Send + Sync + 'static,
    {
        let transport = self.require_subscription_transport()?;
        let payload = json!({ "type": "explorerTxs" });
        let on_decode_error = options.on_decode_error.clone();
        let wrapped: SubscriptionListener = Arc::new(move |value: Value| {
            match serde_json::from_value::<ExplorerTxsEvent>(value) {
                Ok(event) => listener(event),
                Err(err) => {
                    if let Some(cb) = &on_decode_error {
                        cb(&HyperliquidError::Json(err));
                    }
                }
            }
        });
        transport
            .subscribe("explorerTxs_", payload, wrapped, options)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;

    struct MockReqTransport {
        calls: Mutex<Vec<(Endpoint, Value)>>,
        responder: Box<dyn Fn(&Value) -> Value + Send + Sync>,
    }

    impl MockReqTransport {
        fn new(f: impl Fn(&Value) -> Value + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                responder: Box::new(f),
            })
        }
    }

    #[async_trait]
    impl RequestTransport for MockReqTransport {
        fn is_testnet(&self) -> bool {
            false
        }

        async fn request(
            &self,
            endpoint: Endpoint,
            payload: &Value,
            _cancel: Option<CancellationToken>,
        ) -> Result<Value> {
            self.calls.lock().unwrap().push((endpoint, payload.clone()));
            Ok((self.responder)(payload))
        }
    }

    struct MockSubTransport {
        calls: Mutex<Vec<(String, Value)>>,
        listeners: Mutex<Vec<(String, SubscriptionListener)>>,
    }

    impl MockSubTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                listeners: Mutex::new(Vec::new()),
            })
        }

        fn dispatch(&self, channel: &str, data: Value) {
            let ls = self.listeners.lock().unwrap();
            for (ch, cb) in ls.iter() {
                if ch == channel {
                    cb(data.clone());
                }
            }
        }
    }

    #[async_trait]
    impl SubscriptionTransport for MockSubTransport {
        fn is_testnet(&self) -> bool {
            false
        }

        async fn subscribe(
            &self,
            channel: &str,
            payload: Value,
            listener: SubscriptionListener,
            _options: SubscribeOptions,
        ) -> Result<Subscription> {
            self.calls
                .lock()
                .unwrap()
                .push((channel.to_owned(), payload));
            self.listeners
                .lock()
                .unwrap()
                .push((channel.to_owned(), listener));
            Ok(Subscription::from_sync(|| {}))
        }
    }

    const HASH: &str = "0x4de9f1f5d912c23d8fbb0411f01bfe0000eb9f3ccb3fec747cb96e75e8944b06";
    const USER: &str = "0x9150749c4cec13dc7c1555d0d664f08d4d81be83";

    #[tokio::test]
    async fn dual_transport_routes_requests_and_subscriptions() {
        let req = MockReqTransport::new(|_| {
            json!({
                "type": "blockDetails",
                "blockDetails": {
                    "blockTime": 1700000000000u64,
                    "hash": HASH,
                    "height": 123,
                    "numTxs": 0,
                    "proposer": USER,
                    "txs": []
                }
            })
        });
        let sub = MockSubTransport::new();
        let client = ExplorerClient::new_dual(req.clone(), sub.clone());

        let block = client.block_details(123, None).await.unwrap();
        assert_eq!(block.block_details.height, 123);
        assert_eq!(req.calls.lock().unwrap().len(), 1);
        assert_eq!(req.calls.lock().unwrap()[0].0, Endpoint::Explorer);
        assert!(sub.calls.lock().unwrap().is_empty());

        let received = Arc::new(Mutex::new(Vec::<ExplorerBlockEvent>::new()));
        let recv_clone = Arc::clone(&received);
        let handle = client
            .explorer_block(
                move |evt| recv_clone.lock().unwrap().push(evt),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(sub.calls.lock().unwrap()[0].0, "explorerBlock_");
        assert_eq!(
            sub.calls.lock().unwrap()[0].1,
            json!({ "type": "explorerBlock" })
        );

        sub.dispatch("explorerBlock_", json!([]));
        assert_eq!(received.lock().unwrap().len(), 1);
        handle.unsubscribe().await.unwrap();
    }

    #[tokio::test]
    async fn tx_details_and_user_details_validate_and_check_errors() {
        let req = MockReqTransport::new(|payload| {
            if payload["type"] == "txDetails" {
                json!({ "type": "error", "message": "tx not found" })
            } else {
                json!({
                    "type": "userDetails",
                    "txs": [
                        {
                            "action": ["legacy", 1],
                            "block": 42,
                            "error": null,
                            "hash": HASH,
                            "time": 1000,
                            "user": USER
                        }
                    ]
                })
            }
        });
        let client = ExplorerClient::new_request(req.clone());

        // Invalid hash fails before hitting transport
        let err = client.tx_details("0x1234", None).await.unwrap_err();
        assert!(matches!(err, HyperliquidError::Validation(_)));
        assert!(req.calls.lock().unwrap().is_empty());

        // Valid uppercase hash gets lowercased and Explorer error envelope triggers ApiRequest
        let upper_hash = format!("0x{}", HASH[2..].to_ascii_uppercase());
        let err = client.tx_details(&upper_hash, None).await.unwrap_err();
        assert!(matches!(err, HyperliquidError::ApiRequest { .. }));
        assert_eq!(req.calls.lock().unwrap()[0].1["hash"], HASH);

        // userDetails supports positional historical action arrays
        let res = client.user_details(USER, None).await.unwrap();
        assert_eq!(res.txs.len(), 1);
        assert!(res.txs[0].action.is_array());
        assert_eq!(res.txs[0].action_type(), None);
    }

    #[tokio::test]
    async fn explorer_txs_uses_duck_channel() {
        let sub = MockSubTransport::new();
        let client = ExplorerClient::new_subscription(sub.clone());
        let received = Arc::new(Mutex::new(Vec::<ExplorerTxsEvent>::new()));
        let recv_clone = Arc::clone(&received);

        let _handle = client
            .explorer_txs(
                move |evt| recv_clone.lock().unwrap().push(evt),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();

        assert_eq!(sub.calls.lock().unwrap()[0].0, "explorerTxs_");
        assert_eq!(
            sub.calls.lock().unwrap()[0].1,
            json!({ "type": "explorerTxs" })
        );

        sub.dispatch(
            "explorerTxs_",
            json!([{
                "action": { "type": "order" },
                "block": 1,
                "error": null,
                "hash": HASH,
                "time": 1,
                "user": USER
            }]),
        );
        let events = received.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0][0].action_type(), Some("order"));
    }
}
