# Changelog

All notable changes to `bloxwap-hyperliquid` (Rust SDK) are documented in this file.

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
  - `SubscriptionClient`: all 32 channels with shared per-transport `zlib-rs` raw-DEFLATE decompression fan-out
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
