//! Native Rust Hyperliquid SDK (`bloxwap-hyperliquid`) with full feature parity
//! to `@bloxwap/hyperliquid`.

#![forbid(unsafe_code)]

pub mod actions;
pub mod api;
pub mod core;
pub mod errors;
pub mod signing;
pub mod transport;
pub mod types;
pub mod utils;

pub use actions::{
    create_order_batcher, execute_action, execute_action_typed, sign_action, submit_action,
    submit_action_typed, CanonicalAction, EnqueueOrderOptions, OrderBatcher, OrderBatcherOptions,
    PendingOrder, SignedAction,
};
pub use api::{
    DispatchPolicy, ExchangeClient, ExchangeConfig, ExchangeRequestOptions, ExchangeSigner,
    ExplorerClient, InfoClient, InfoRequestOptions, PaginationOptions, PreparedExchangeRequest,
    SubscriptionClient,
};
pub use core::{
    apply_l2_diff, decode_regional_stream, decode_relay_frame, encode_relay_frame, format_units,
    project, snapshot, units, BookReadOptions, BookValue, CoreBook, CoreLevel, CoreReader,
    CoreReaderOptions, CoreSource, CoreValue, EventRace, EventRaceStats, FreshInfoOptions,
    FreshInfoRouteStats, FreshInfoTransport, GossipPriorityMonitor, GossipPriorityStats,
    HyperCoreNodeOptions, HyperCoreNodeTransport, NodeBookFeed, NodeBookFrame, PendingLevel,
    ReadProvider, RegionalBookRelay, RelayStream, SampleSummary, Samples, SpeculativeBookView,
    SpeculativeBooks, SpeculativeStats, StartupMode, NODE_SUPPORTED_INFO_TYPES, RELAY_CONTENT_TYPE,
};
pub use errors::{assert_success_response, HyperliquidError, ReconnectingWebSocketErrorCode, Result};
pub use signing::{
    create_l1_action_hash_bytes, create_l1_action_hash_from_msgpack, create_l1_action_hash_hex,
    create_l1_agent_digest_bytes, create_l1_agent_digest_hex, create_multi_sig_digest_bytes,
    create_multi_sig_digest_hex, create_user_signed_digest_bytes, create_user_signed_digest_hex,
    keccak256, sign_l1_action, sign_multi_sig_l1, sign_multi_sig_user_signed,
    sign_user_signed_action, warmup_signing, AsyncWallet, CachedL1Action, Eip712Field,
    Eip712TypeSpec, KeccakPrefix, MsgpackWriter, NonceManager, PrivateKeyWallet, Wallet,
};
pub use transport::{
    Endpoint, ExchangePolicy, FakeRuntime, HedgeDelay, HedgedTransport, HedgedTransportOptions,
    HedgedUpstream, HttpRateLimitRetryOptions, HttpTransport, HttpTransportOptions,
    InfoCacheOptions, InfoCacheTransport, MultiWebSocketMode, MultiWebSocketTransport,
    MultiWebSocketTransportOptions, MultiWebSocketUpstream, RawSubscriptionListener,
    ReconnectOptions, RequestTransport, Runtime, SplitTransport, SplitTransportOptions,
    SubscribeOptions, Subscription, SubscriptionListener, SubscriptionTransport, SystemRuntime, TokenBucketRateLimiter,
    TransportResponse, WebSocketConnectionState, WebSocketKeepAliveOptions, WebSocketQuota,
    WebSocketQuotaOptions, WebSocketTransport, WebSocketTransportOptions, MAINNET_API_URL, MAINNET_API_WS_URL,
    MAINNET_RPC_URL, MAINNET_RPC_WS_URL, TESTNET_API_URL, TESTNET_API_WS_URL, TESTNET_RPC_URL,
    TESTNET_RPC_WS_URL,
};
pub use types::{
    bytes32_to_hex0x, bytes_to_hex0x, cloid_from_int, decode_hex_fixed, is_canonical_decimal,
    is_canonical_unsigned_decimal, is_lower_hex, normalize_address, normalize_cloid,
    normalize_decimal_string, normalize_hex, normalize_signed_decimal, normalize_unsigned_decimal,
    parse_hex_chain_id, trim_hex_leading_zeros, validate_percent, OidOrCloid, Signature,
};
pub use utils::{
    float_to_wire, format_price, format_price_f64, format_size, format_size_f64, DecimalParts,
    DexSelection, MarketType, RoundPriceOptions, Side, SymbolConverter,
};
