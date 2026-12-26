# Changelog

All notable changes to `bloxwap-hyperliquid` (Rust SDK) are documented in this file.

## 0.16.0 - 2026-12-26

Hyperliquid API parity update and targeted hot-path optimizations across WebSocket dispatch, serde deserialization,
order book diffs, and `float_to_wire`.

### Added

- **HIP-3 `perpDeploy` deployer actions**:
  - Added `PerpDeployAction::SetFeeTrialsDisabled`, `SetFundingPremiumFormulas`, and `SetExternalPerpPxBounds` (with
    `PerpFundingPremiumFormula`), verified bit-for-bit against the TypeScript L1 action hash.
  - Added optional `star_schema: Option<Option<Hip3StarSchemaInput>>` on `PerpDeploySchema` (`registerAsset` /
    `registerAsset2`).
  - Added `PerpDeployStarOperation::BlockPortfolioMargin` (for `PerpDeployAction::Star`) and
    `Hip3StarSubDeployerVariant::BlockPortfolioMargin` (for `setSubDeployers` permissions).
- **`perpDexs` info response**: Added `asset_to_funding_premium_formula` and `asset_to_external_perp_px_bound` on
  `PerpDex`, and verified `PerpDexSubDeployerFunction::Hip3Star { hip3_star: String }` deserialization for
  `"blockPortfolioMargin"`.
- **`userNonFundingLedgerUpdates` delta types** (info & subscription): Added `Hip3LiquidatorDeposit`,
  `Hip3LiquidatorWithdraw`, `AccountActivationGas`, `GossipPriorityGasAuction`, and `ReserveRequestWeight` to both
  `UserNonFundingLedgerDelta` and `LedgerDelta`.

### Changed

- **`user_star_state` info response**: `InfoClient::user_star_state` and `user_star_state_with_options` now return
  `Result<Option<UserStarStateResponse>>` to handle `null` responses for users restricted from trading HIP-3* assets.

### Performance

- **Single-pass WebSocket compact-envelope dispatch**: Added a SWAR-accelerated RFC 8259 validator + simultaneous
  routing-key extractor in `EventDispatcher::dispatch_raw_text` with single read-lock acquisition, eliminating
  redundant `RawEnvelope` parses and repeated route-key scans on compact frames (20.6%–43.9% faster across `l2Book`,
  `clearinghouseState`, `spotState`, `webData3`, `user_dispatch_15_users`, and `ws_mixed_firehose_200_subs`).
- **Zero-buffering `Leverage` deserialization & pre-sized `L2Book` levels**: Replaced `#[serde(tag = "type")]`
  content buffering on `Leverage` (info & subscription) with direct `MapAccess` visitors and pre-allocated 20-level
  side vectors on non-empty L2 snapshots.
- **Allocation-free `core::book::apply_l2_diff` & single-pass `units()`**: Replaced per-diff `HashSet`/`HashMap`
  allocations with stack bitmasks + sorted `Vec` updates and validated invariants directly without re-parsing prices
  (`core/book_apply_l2_diff`: 17.38 µs → 9.51 µs, -45.2%).
- **`float_to_wire` Clinger integer-scaled fast path**: Direct stack-buffer formatting for `|x| < 1e7` avoiding
  `format!("{x:.9}")` and `str::parse::<f64>()` (`utils/float_to_wire`: 371.1 ns → 75.3 ns, -79.7%).

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.15.2...v0.16.0

## 0.15.2 - 2026-12-24

No breaking changes. Fuzz-discovered panic/DoS hardening, dependency & feature trimming, and reliability improvements
(#254).

### Fixed

- **Decimal, calendar & formatting panic safety**: Guarded UTF-8 char boundaries in `DecimalParts` truncation/slicing
  (`to_decimal_places`, `to_significant_digits`, `try_to_fixed`), saturated extreme exponent arithmetic, handled
  `NaN`/`Infinity` in `exact_decimal_parts`, switched `utils::time` and `CoreReader`/`NodeBookFeed`/`RegionalBookRelay`/
  `parse_retry_after_ms` timestamp math to overflow-safe `i128`, and used `u32::try_from` / checked asset-ID math in
  `SymbolConverter`.
- **Timeout, depth & cache bounds**: Replaced unchecked `Instant::now() + Duration` deadline math with `checked_add`/
  bounded durations (`HttpTransport`, `WebSocketTransport`, `CoreReader`, `FreshInfoTransport`), fixed `NonceManager`
  overflow at `i64::MAX`, bounded `MsgpackWriter` nesting depth and `hyperliquid_sign_domain_separator` cache size,
  made `InfoCacheTransport::write_stable_key` and WebSocket routing equality/subset walks iterative, validated
  `HedgedTransport` numeric options and `MultiWebSocketTransport::dedup_cache_size`, and bounded `RegionalBookStream`
  chunk buffering.
- **CLI RPC proxy hardening**: Rejected duplicate `Content-Length`/`Origin`/`Content-Type` headers and unsupported
  `Transfer-Encoding`, applied write timeouts to `send_http_json` and WebSocket echo responses, and blocked
  `fileSnapshot` requests on proxied WebSocket client frames.

### Performance

- Trimmed crate dependencies and feature gates: disabled `futures-util` default features (dropping `futures-macro`),
  removed unused `hex` and `reqwest/json` runtime dependencies, moved `tokio/rt-multi-thread` and `tokio/net` behind
  the `cli` feature for leaner `default-features = false` library builds, and disabled unused `clap` default features
  (12 fewer crates in `Cargo.lock`).
- Deduplicated raw-DEFLATE decompression into `transport::websocket::decompress`.

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.15.1...v0.15.2

## 0.15.1 - 2026-12-22

No breaking changes. Security hardening, `#![forbid(unsafe_code)]`, and dependency updates.

### Security

- **Eliminated `unsafe` code (`#![forbid(unsafe_code)]`)**: Replaced the unsound `as_bytes_mut()` mutation in
  `DecimalParts::round_prefix_half_even` and `symbol_converter::round_to_tick` with 100% safe UTF-8 operations, added
  validating `DecimalParts::new`, and enabled `#![forbid(unsafe_code)]` crate-wide.
- **Raw-DEFLATE decompression bomb cap**: Enforced a 16 MiB `MAX_DECOMPRESSED_BYTES` ceiling in both
  `transport::websocket::decompress` and `SubscriptionClient`'s shared decompressor.
- **HTTP redirect SSRF & response bounds**: Configured `reqwest::redirect::Policy::none()` in `HttpTransport` and
  streamed HTTP bodies with a configurable `max_response_bytes` limit (default 32 MiB; 16 KiB on error responses) to
  block redirects and transparent gzip bombs.
- **Multi-WebSocket watermark hardening**: Bounded `l2Book`/`bbo` monotonic timestamps in `MultiWebSocketTransport`
  against future clock-skew poisoning and non-finite/non-integer values.
- **Scientific-notation DoS cap**: Added `MAX_FIXED_EXPONENT` (`±1000`) and `DecimalParts::try_to_fixed()`, preventing
  unbounded allocations in `format_price`, `format_size`, and `SymbolConverter::round_price`.
- **`submit_prepared` network parity**: Rejected cross-network (`is_testnet`) submission of prepared payloads.
- **`NonceManager` & WebSocket sink write hardening**: Fixed the concurrent stale-prune nonce regression and entry-count
  underflow race in `NonceManager::get_nonce`, replaced the unbounded WS outbound channel with a bounded queue, and
  wrapped all `WebSocketTransport` sink writes/flushes in bounded timeouts.
- **`hyperliquid rpc` proxy hardening**: Added `Host` validation (DNS rebinding), `Origin` validation (CSWSH/CSRF),
  `Content-Type: application/json` enforcement, `fileSnapshot` blocking, upstream URL credential/query redaction,
  connection concurrency limits, single total request read deadlines, and explicit `WebSocketConfig` size caps.
- **Removed unmaintained `chrono` (`RUSTSEC-2026-0543`)**: Replaced `chrono` with zero-dependency UTC civil-calendar
  helpers across `bloxwap-hyperliquid` and `packages/core-book`, clearing all `cargo audit` and `osv-scanner` advisories.

## 0.15.0 - 2026-12-22

### Changed

- The `hyperliquid` binary and its `clap` dependency are behind the `cli` feature, which is enabled by default.
  Library-only users can drop them with `default-features = false`.
- `tokio` is built with only the features the SDK uses instead of `full`.

## 0.14.0 - 2026-12-15

Initial release of the native Rust Hyperliquid SDK (`bloxwap-hyperliquid`, imported as `hyperliquid`) with full feature
parity to `@bloxwap/hyperliquid@0.14.0`.

### Added

- **Signing & Cryptography (`hyperliquid::signing`)**: Native `secp256k1` (RFC 6979 deterministic low-S) + `tiny-keccak`
  Keccak-256 with resumable `KeccakPrefix` checkpoints, byte-identical L1 MessagePack canonicalization, EIP-712 Phantom
  `Agent`, User-Signed EIP-712, Multi-Sig L1 & User-Signed envelopes, `PrivateKeyWallet` with KAT self-check and EIP-55
  address derivation, and lock-free monotonic `NonceManager`.
- **Transports (`hyperliquid::transport`)**: `HttpTransport` (HTTP/1.1 & HTTP/2 keep-alive pooling, single-pass byte
  deserialization, RFC 9110 `Retry-After` 429 retry, token-bucket weights & post-response surcharges),
  `WebSocketTransport` (19-channel compound routing, SIMD zero-parse unlistened-channel skip, single-pass `RawValue`
  dispatch, 4-tier echo matching, clean-`1000` instant reconnect, keep-alive blackhole watchdog, `WebSocketQuota`),
  `TokenBucketRateLimiter`, `InfoCacheTransport`, `HedgedTransport`, `SplitTransport`, and `MultiWebSocketTransport`.
- **API Clients (`hyperliquid::api`)**:
  - `InfoClient`: all 91 methods (81 standard endpoints + 10 `*_all` / `*_pages` pagination helpers).
  - `ExchangeClient`: all 73 methods (20 user-signed, 47 L1-signed with 11 coin-resolving methods, 6 lifecycle /
    prepared / canonical methods) with `Ordered` and `Bounded` concurrent dispatch policies.
  - `SubscriptionClient`: all 31 channels (32 methods) with shared per-transport `zlib-rs` raw-DEFLATE decompression fan-out
    (`fastAssetCtxs`, `l2`, `pac`, `sac`) and epoch-tracked `unsubscribe_all`.
  - `ExplorerClient`: all 5 methods (3 HTTP + 2 WebSocket duck-channel streams) with single- or dual-transport configs.
- **Actions (`hyperliquid::actions`)**: all 67 immutable `CanonicalAction` builders, explicit 3-stage
  `sign_action` / `submit_action` / `execute_action` pipeline, and bounded `OrderBatcher`.
- **HyperCore Read Engine (`hyperliquid::core`)**: `CoreBook`, `CoreReader`, `EventRace`, `GossipPriorityMonitor`,
  `FreshInfoTransport`, `SpeculativeBooks`, `NodeBookFeed`, `HyperCoreNodeTransport`, and `RegionalBookRelay` (binary v1
  frame codec byte-compatible with `@bloxwap/hyperliquid`).
- **Utilities (`hyperliquid::utils`)**: exact base-10 string decimals (`format_price`, `format_size`, `float_to_wire`,
  `cloid_from_int`) and `SymbolConverter` (perps, spot, HIP-3 builder DEXs, HIP-4 outcomes).
- **CLI & Local RPC Binary (`hyperliquid`)**: `info`, `explorer`, `subscribe`, `sign`, `utils`, and `rpc` (local HTTP +
  WebSocket RPC proxy/echo server).
- **Benchmarks (`--features bench-bins`)**: `perf` (Tier 1 microbenchmarks) and `loopback_load` (Tier 2 live TCP
  HTTP/1.1 + WebSocket RPC benchmark).
