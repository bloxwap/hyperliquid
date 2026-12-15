//! Endpoint- and `info`-type-aware transport router.
//!
//! Mirrors `packages/hyperliquid/src/transport/_split.ts`.

use crate::errors::{HyperliquidError, Result};
use crate::transport::base::{Endpoint, RequestTransport};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Configuration options for [`SplitTransport`].
pub struct SplitTransportOptions {
    /// Base transport for `info` requests.
    pub info: Arc<dyn RequestTransport>,
    /// Optional per-`info`-type overrides keyed by `payload["type"]`.
    pub info_by_type: HashMap<String, Arc<dyn RequestTransport>>,
    /// When `true`, an `info_by_type` override failure falls back to `info` unless the caller's
    /// cancellation token was aborted.
    pub fallback_on_error: bool,
    /// Optional dedicated transport for `exchange` requests.
    pub exchange: Option<Arc<dyn RequestTransport>>,
    /// Optional dedicated transport for `explorer` requests.
    pub explorer: Option<Arc<dyn RequestTransport>>,
}

impl SplitTransportOptions {
    /// Creates options with `info` as the base transport and no overrides/fallback.
    pub fn new(info: Arc<dyn RequestTransport>) -> Self {
        Self {
            info,
            info_by_type: HashMap::new(),
            fallback_on_error: false,
            exchange: None,
            explorer: None,
        }
    }
}

impl fmt::Debug for SplitTransportOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SplitTransportOptions")
            .field("is_testnet", &self.info.is_testnet())
            .field("info_by_type_keys", &self.info_by_type.keys().collect::<Vec<_>>())
            .field("fallback_on_error", &self.fallback_on_error)
            .field("has_exchange", &self.exchange.is_some())
            .field("has_explorer", &self.explorer.is_some())
            .finish()
    }
}

/// Routes `info`, `exchange`, and `explorer` requests across dedicated transports, with
/// optional per-`info`-type overrides and error fallback.
pub struct SplitTransport {
    is_testnet: bool,
    info: Arc<dyn RequestTransport>,
    info_by_type: HashMap<String, Arc<dyn RequestTransport>>,
    fallback_on_error: bool,
    exchange: Option<Arc<dyn RequestTransport>>,
    explorer: Option<Arc<dyn RequestTransport>>,
}

impl fmt::Debug for SplitTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SplitTransport")
            .field("is_testnet", &self.is_testnet)
            .field("info_by_type_count", &self.info_by_type.len())
            .field("fallback_on_error", &self.fallback_on_error)
            .field("has_exchange", &self.exchange.is_some())
            .field("has_explorer", &self.explorer.is_some())
            .finish()
    }
}

impl SplitTransport {
    /// Creates a [`SplitTransport`], enforcing a matching `is_testnet()` across all configured
    /// transports.
    pub fn new(options: SplitTransportOptions) -> Result<Self> {
        let is_testnet = options.info.is_testnet();

        if let Some(ref ex) = options.exchange {
            if ex.is_testnet() != is_testnet {
                return Err(HyperliquidError::validation(format!(
                    "SplitTransport: exchange.is_testnet ({}) disagrees with info.is_testnet ({is_testnet})",
                    ex.is_testnet()
                )));
            }
        }
        if let Some(ref exp) = options.explorer {
            if exp.is_testnet() != is_testnet {
                return Err(HyperliquidError::validation(format!(
                    "SplitTransport: explorer.is_testnet ({}) disagrees with info.is_testnet ({is_testnet})",
                    exp.is_testnet()
                )));
            }
        }
        for (req_type, target) in &options.info_by_type {
            if target.is_testnet() != is_testnet {
                return Err(HyperliquidError::validation(format!(
                    "SplitTransport: info_by_type[\"{req_type}\"].is_testnet ({}) disagrees with info.is_testnet ({is_testnet})",
                    target.is_testnet()
                )));
            }
        }

        Ok(Self {
            is_testnet,
            info: options.info,
            info_by_type: options.info_by_type,
            fallback_on_error: options.fallback_on_error,
            exchange: options.exchange,
            explorer: options.explorer,
        })
    }
}

#[async_trait]
impl RequestTransport for SplitTransport {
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
        match endpoint {
            Endpoint::Info => {
                if !self.info_by_type.is_empty() {
                    if let Some(req_type) = payload.get("type").and_then(Value::as_str) {
                        if let Some(override_transport) = self.info_by_type.get(req_type) {
                            if !self.fallback_on_error {
                                return override_transport
                                    .request(Endpoint::Info, payload, cancel)
                                    .await;
                            }
                            return match override_transport
                                .request(Endpoint::Info, payload, cancel.clone())
                                .await
                            {
                                Ok(val) => Ok(val),
                                Err(err) => {
                                    if cancel
                                        .as_ref()
                                        .is_some_and(CancellationToken::is_cancelled)
                                    {
                                        return Err(err);
                                    }
                                    self.info.request(Endpoint::Info, payload, cancel).await
                                }
                            };
                        }
                    }
                }
                self.info.request(Endpoint::Info, payload, cancel).await
            }
            Endpoint::Exchange => {
                let Some(ref exchange) = self.exchange else {
                    return Err(HyperliquidError::transport(
                        "SplitTransport: no transport configured for \"exchange\"",
                    ));
                };
                exchange.request(Endpoint::Exchange, payload, cancel).await
            }
            Endpoint::Explorer => {
                let Some(ref explorer) = self.explorer else {
                    return Err(HyperliquidError::transport(
                        "SplitTransport: no transport configured for \"explorer\"",
                    ));
                };
                explorer.request(Endpoint::Explorer, payload, cancel).await
            }
        }
    }

    async fn request_raw_json(
        &self,
        endpoint: Endpoint,
        raw_json: String,
        payload_for_billing: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        match endpoint {
            Endpoint::Exchange => {
                let Some(ref exchange) = self.exchange else {
                    return Err(HyperliquidError::transport(
                        "SplitTransport: no transport configured for \"exchange\"",
                    ));
                };
                exchange
                    .request_raw_json(Endpoint::Exchange, raw_json, payload_for_billing, cancel)
                    .await
            }
            Endpoint::Explorer => {
                let Some(ref explorer) = self.explorer else {
                    return Err(HyperliquidError::transport(
                        "SplitTransport: no transport configured for \"explorer\"",
                    ));
                };
                explorer
                    .request_raw_json(Endpoint::Explorer, raw_json, payload_for_billing, cancel)
                    .await
            }
            Endpoint::Info => {
                if !self.info_by_type.is_empty() {
                    if let Some(req_type) = payload_for_billing.get("type").and_then(Value::as_str)
                    {
                        if let Some(override_transport) = self.info_by_type.get(req_type) {
                            if !self.fallback_on_error {
                                return override_transport
                                    .request_raw_json(
                                        Endpoint::Info,
                                        raw_json,
                                        payload_for_billing,
                                        cancel,
                                    )
                                    .await;
                            }
                            return match override_transport
                                .request_raw_json(
                                    Endpoint::Info,
                                    raw_json.clone(),
                                    payload_for_billing,
                                    cancel.clone(),
                                )
                                .await
                            {
                                Ok(val) => Ok(val),
                                Err(err) => {
                                    if cancel
                                        .as_ref()
                                        .is_some_and(CancellationToken::is_cancelled)
                                    {
                                        return Err(err);
                                    }
                                    self.info
                                        .request_raw_json(
                                            Endpoint::Info,
                                            raw_json,
                                            payload_for_billing,
                                            cancel,
                                        )
                                        .await
                                }
                            };
                        }
                    }
                }
                self.info
                    .request_raw_json(Endpoint::Info, raw_json, payload_for_billing, cancel)
                    .await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TaggedTransport {
        tag: &'static str,
        is_testnet: bool,
        should_fail: bool,
    }

    #[async_trait]
    impl RequestTransport for TaggedTransport {
        fn is_testnet(&self) -> bool {
            self.is_testnet
        }

        async fn request(
            &self,
            endpoint: Endpoint,
            _payload: &Value,
            cancel: Option<CancellationToken>,
        ) -> Result<Value> {
            if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
                return Err(HyperliquidError::transport("Request aborted"));
            }
            if self.should_fail {
                return Err(HyperliquidError::transport("override failed"));
            }
            Ok(json!({ "tag": self.tag, "endpoint": endpoint.as_str() }))
        }
    }

    #[test]
    fn rejects_mismatched_is_testnet() {
        let info = Arc::new(TaggedTransport {
            tag: "info",
            is_testnet: false,
            should_fail: false,
        });
        let exchange_test = Arc::new(TaggedTransport {
            tag: "ex",
            is_testnet: true,
            should_fail: false,
        });
        let err = SplitTransport::new(SplitTransportOptions {
            info,
            info_by_type: HashMap::new(),
            fallback_on_error: false,
            exchange: Some(exchange_test),
            explorer: None,
        })
        .unwrap_err();
        assert!(matches!(err, HyperliquidError::Validation(_)));
    }

    #[tokio::test]
    async fn routes_by_endpoint_and_info_type_with_optional_fallback() {
        let base_info = Arc::new(TaggedTransport {
            tag: "base",
            is_testnet: false,
            should_fail: false,
        });
        let fast_edge = Arc::new(TaggedTransport {
            tag: "edge",
            is_testnet: false,
            should_fail: false,
        });
        let failing_edge = Arc::new(TaggedTransport {
            tag: "bad_edge",
            is_testnet: false,
            should_fail: true,
        });
        let exchange = Arc::new(TaggedTransport {
            tag: "exchange",
            is_testnet: false,
            should_fail: false,
        });

        let mut info_by_type: HashMap<String, Arc<dyn RequestTransport>> = HashMap::new();
        info_by_type.insert("allMids".to_owned(), fast_edge);
        info_by_type.insert("l2Book".to_owned(), failing_edge);

        let split = SplitTransport::new(SplitTransportOptions {
            info: base_info,
            info_by_type,
            fallback_on_error: true,
            exchange: Some(exchange),
            explorer: None,
        })
        .unwrap();

        assert_eq!(
            split
                .request(Endpoint::Info, &json!({ "type": "allMids" }), None)
                .await
                .unwrap()["tag"],
            json!("edge")
        );
        assert_eq!(
            split
                .request(Endpoint::Info, &json!({ "type": "meta" }), None)
                .await
                .unwrap()["tag"],
            json!("base")
        );
        // Failing override falls back to base info
        assert_eq!(
            split
                .request(Endpoint::Info, &json!({ "type": "l2Book" }), None)
                .await
                .unwrap()["tag"],
            json!("base")
        );
        // Cancelled call does NOT fall back
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(split
            .request(Endpoint::Info, &json!({ "type": "l2Book" }), Some(cancel))
            .await
            .unwrap_err()
            .is_aborted());

        // Exchange routes to exchange transport; missing explorer errors
        assert_eq!(
            split
                .request(Endpoint::Exchange, &json!({}), None)
                .await
                .unwrap()["tag"],
            json!("exchange")
        );
        assert!(matches!(
            split.request(Endpoint::Explorer, &json!({}), None).await,
            Err(HyperliquidError::Transport(_))
        ));
    }
}
