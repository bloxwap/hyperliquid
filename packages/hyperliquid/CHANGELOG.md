# Changelog

All notable changes to `@bloxwap/hyperliquid` are documented in this file.

## 0.16.0 - 2026-12-29

Hyperliquid API parity update and targeted performance pass (`floatToWire`, activity-gated WebSocket keep-alive, and
deduplicated exchange `SignatureSchema`).

### Added

- **HIP-3 `perpDeploy` deployer actions**:
  - Added `setFeeTrialsDisabled: { dex: string; disabled: boolean }`,
    `setFundingPremiumFormulas: [string, "s" | "m"][]`, and
    `setExternalPerpPxBounds: [string, string | null][]` variants to `PerpDeployRequest` and canonical L1 signing.
  - Added optional `starSchema?: { blockPortfolioMargin: boolean } | null` to `PerpDexSchemaInput` (used by
    `registerAsset` / `registerAsset2`).
  - Added `{ blockPortfolioMargin: boolean }` to `Hip3StarOperation` (`star.operation`) and
    `{ hip3Star: "blockPortfolioMargin" }` to `setSubDeployers` permissions.
- **`perpDexs` info response**: Added `assetToFundingPremiumFormula`, `assetToExternalPerpPxBound`, and
  `"blockPortfolioMargin"` on `subDeployers` `hip3Star` permissions.
- **`userNonFundingLedgerUpdates` delta types** (info & subscription): Added `hip3LiquidatorDeposit`,
  `hip3LiquidatorWithdraw`, `accountActivationGas`, `gossipPriorityGasAuction`, and `reserveRequestWeight`.

### Changed

- **`userStarState` info response**: `UserStarStateResponse` now allows `null`, matching live Hyperliquid responses
  for users restricted from trading HIP-3* assets.

### Performance

- **`floatToWire` Clinger integer-scaled fast path**: Added an exact integer-scaled fast path for `1e-12 <= |x| < 1e7`
  that avoids `toFixed(9)` dtoa and `Number(wire)` strtod (`utils/float_to_wire`: 341.8 ns → 142.1 ns, -58.4%).
- **Activity-gated WebSocket keep-alive**: `WebSocketKeepAlive` now tracks inbound frame activity via
  `HyperliquidEventTarget._onActivity` (zero timer churn and no `MessageEvent` allocations on the hot path) and only
  sends `{"method":"ping"}` frames when a socket has been silent for the configured idle window. Active connections
  receiving live market or user traffic send zero redundant pings, preserving outbound IP message quota; any inbound
  frame also disarms a pending pong timeout. Default `keepAlive` settings are now `interval: 25_000` ms and
  `timeout: 5_000` ms (previously `5_000` ms / `3_000` ms).
- **Deduplicated exchange `SignatureSchema`**: Extracted shared `SignatureSchema` (`SignatureObjectSchema`) in
  `api/_schemas.ts` and reused it across all 62 exchange request schemas, reducing emitted bundle size, declaration
  footprint, and schema initialization overhead.

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.15.2...v0.16.0

## 0.15.2 - 2026-12-24

No breaking changes. Fuzz-discovered crash/DoS hardening, bundle and dependency trimming, flaky-test elimination, and
documentation updates (#254).

### Fixed

- **Signing & MessagePack hardening**: Bound `MsgpackWriter` nesting depth and trim oversized retained singleton
  buffers on `reset()`, guard non-string `vaultAddress` / `hex` inputs and empty multi-sig signer lists with typed
  errors, cap the `HyperliquidSignTransaction` domain-separator cache, preserve own `__proto__` keys during L1 action
  hashing, and safely format non-JSON-serializable discriminators in `canonicalize`.
- **Transport & decompression hardening**: Guard `redactSignature` against throwing getters/Proxies and infinite
  recursive `toJSON` chains; align `decompressJsonSync` strict base64 validation with `decompressJson`; validate
  `HedgedTransport` and `MultiWebSocketTransport` numeric/upstream options eagerly; fix `isSubset` array and
  prototype-chain checks; bound recursion in WebSocket `_id` helpers and make `exchangeWeight` iterative and
  cycle-safe; guard `InfoCacheTransport` `ttlByType` `undefined` entries and `ArrayBufferView` freezing.
- **Core, pagination & formatting hardening**: Validate malformed payloads across `fastAssetCtxs`, `CoreReader`,
  `core/book`, `HyperCoreNodeTransport`, `NodeBookFeed`, `RegionalBookRelay`, `SymbolConverter`, `formatPrice`,
  `formatSize`, `toDecimal`, `cloidFromInt`, and concurrent pagination (`planWindows` / `collectPagesConcurrently`).

### Performance

- Deduplicated `_compressed.ts` into a shared `_core/subscription-compressed.js` chunk (`pac.js` and `sac.js` shrank
  from 4.5 KB to 260 B each) and pruned unreachable internal `.d.ts` declarations from the published package.
- Removed dead internal signing helpers (`Adjusted`/`preadjustL1Action`, `signL1Inner`, `signRawDigest`,
  `isPrivateKeyString`) including a hot-path `instanceof` check in `MsgpackWriter.valueL1`, and dropped unused
  devDependencies.

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.15.1...v0.15.2

## 0.15.1 - 2026-12-22

No breaking changes. Security hardening and dependency updates across the TypeScript and Rust SDKs.

### Security

- **Raw-DEFLATE decompression limits & async race fix**: Enforce a 16 MiB `MAX_DECOMPRESSED_BYTES` ceiling across both
  native `node:zlib` and `DecompressionStream` raw-DEFLATE inflate paths, cap retained scratch buffers at 4 MiB, and
  allocate owned buffers in the non-`Buffer` base64 decoder to prevent concurrent payload corruption.
- **HTTP redirect SSRF & bounded response streaming**: Default `HttpTransport.request()` and `warmup()` to
  `redirect: "error"` and stream HTTP response bodies with a configurable `maxResponseBytes` limit (default 32 MiB;
  16 KiB on error responses) to prevent redirect SSRF and transparent gzip decompression bombs.
- **Multi-WebSocket watermark hardening**: Reject future-skewed (`> now + 1000 ms`), negative, non-integer, or
  non-finite timestamps on raced `l2Book`/`bbo` streams so a single malicious upstream cannot poison the shared
  monotonic watermark.
- **Scientific-notation allocation DoS**: Cap fixed-point decimal expansion in `toFixed` at `±1000` exponent magnitude
  so extreme scientific-notation strings fail cleanly with `FormatError` in `formatPrice`, `formatSize`, and
  `roundPrice`.
- **HyperCore local node & regional relay hardening**: Enforce `NodeBookFeed.consume()`'s 1 MiB line limit incrementally
  before parsing, snapshot `HyperCoreNodeTransport` payloads via JSON round-trip to prevent `toJSON`/getter/TOCTOU
  bypasses of the `fileSnapshot` denylist, and add `maxClients` capping plus per-client exception isolation in
  `RegionalBookRelay.publish()`.
- **Network parity on `submitPrepared`**: Preserve signing context on `prepareRequest` payloads and enforce `isTestnet`
  parity in `submitPrepared` so mainnet signed payloads cannot be submitted to testnet endpoints (and vice versa).
- **EdgeRelay & CI/CD hardening**: Restrict `EdgeRelay` to an explicit public market-data channel allowlist, validate
  per-frame discriminators on `allMids`/`l2Book` RAM caches, require bearer auth / strict Origin checks (removing
  wildcard CORS), cap body/frame/client/subscription limits, remove `CODECOV_TOKEN` from CLI argv in CI, isolate
  release builds onto ephemeral `ubuntu-24.04` runners, and add root `SECURITY.md`.
- **Dependency updates**: Update `@noble/curves`, `@noble/hashes`, `valibot`, `hash-wasm`, and dev/docs packages to the
  latest compatible versions.

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.15.0...v0.15.1

## 0.15.0 - 2026-12-22

No breaking changes.

### Added

- `fundingHistoryAll` accepts `concurrency` to fetch a long history with several requests in flight. The default of `1`
  keeps the one-at-a-time walk. The records returned are the same; the same rate-limit weight is spent in a shorter
  burst, and gaps in the history can cost extra requests.

### Performance

- Raw private keys sign with an embedded WebAssembly build of libsecp256k1 0.6.0. Sequential `ExchangeClient.order()`
  calls take about half the SDK CPU time (63 to 32 µs on an Apple M3 Max with Bun and a stubbed transport). Signatures
  are byte-identical. The signer loads on first use and falls back to `tiny-secp256k1`, then `@noble/curves`, where
  WebAssembly or SIMD is unavailable. It adds about 0.3 MB to the installed package.
- `CoreReader` applies fills and L2 book diffs incrementally instead of rebuilding them on every event: about 3.7x
  faster per fill event with a 2,000-fill history, and about 3.2x faster per 20-level book diff.

### Security

- The WASM signer's self-check also verifies public-key derivation and key-range validation, so a module that signs
  correctly but derives the wrong address is refused.
- Update development and documentation dependencies with published advisories: `parse5` 8.1.1 (GHSA-wp8c-jm64-5g84),
  `semver` 7.8.6 (GHSA-rfgr-cjwv-66j6), and `minimatch` 11.0.10 (GHSA-3924-r96c-gp9w). None of them is a dependency of
  the published package.

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.14.0...v0.15.0

## 0.14.0 - 2026-12-15

No breaking changes to `@bloxwap/hyperliquid`. This release expands the repository into a polyglot TypeScript and Rust
monorepo, introducing the companion native Rust crate `bloxwap-hyperliquid` (`packages/hyperliquid-rs`) at version
`0.14.0` with full feature parity and a unified head-to-head benchmark suite.

### Added

- Companion native Rust SDK crate [`bloxwap-hyperliquid`](../hyperliquid-rs/README.md) (`cargo add bloxwap-hyperliquid`,
  library name `hyperliquid`) covering all 91 Info methods, 73 Exchange methods (single-wallet and multi-sig), 32
  WebSocket subscriptions, 5 Explorer methods, 67 canonical action builders, `OrderBatcher`, HyperCore live read engine
  (`CoreReader`, `CoreBook`, `RegionalBookRelay`, `FreshInfoTransport`, `SpeculativeBooks`, `NodeBookFeed`), and the
  `hyperliquid` CLI/RPC binary.
- Unified TypeScript vs. Rust benchmark runner (`bun run bench:compare`, `scripts/bench_compare.ts`) comparing Tier 1
  CPU microbenchmarks and Tier 2 live TCP HTTP/1.1 + WebSocket loopback RPC endpoints against the same hermetic server.
- Root Cargo workspace (`Cargo.toml`) and root convenience scripts (`check:rust`, `test:rust`, `test:all`, `build:rust`,
  `build:all`, `perf:rust`, `perf:load:rust`, `bench:compare`).

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.13.1...v0.14.0

## 0.13.1 - 2026-12-14

No library code changes. This release documents and benchmarks how `ExchangeClient` differs from upstream
`@nktkas/hyperliquid` 0.33.2, the release this SDK forked from, when one wallet sends exchange actions concurrently.

### Performance

- Concurrent exchange actions from one wallet overlap on the wire. Upstream holds its per-wallet lock through signing
  and the whole round trip, so N concurrent orders take N round trips. This SDK holds the lock only while it issues the
  nonce and claims the request's dispatch slot; requests still reach the transport in nonce order. With a 100 ms mock
  round trip, 10 concurrent orders finish in ~102 ms instead of ~1,014 ms (~10x) and 50 in ~105 ms instead of
  ~5,073 ms. Orders awaited one at a time see no change. This behavior has shipped since 0.1.0 and needs no
  configuration.

### Added

- `bun run perf:upstream` (`.dev/perf/upstream_concurrency.ts`) in the repository runs the offline head-to-head
  against upstream 0.33.2: SDK CPU per order and wall time for concurrent bursts on one wallet. See the
  [performance suite notes](https://github.com/bloxwap/hyperliquid/blob/v0.13.1/packages/hyperliquid/tests/perf/README.md#upstream-comparison-devperfupstream_concurrencyts).

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.13.0...v0.13.1

## 0.13.0 - 2026-12-12

### Added

- `CoreReader` and the `@bloxwap/hyperliquid/core` entry point for in-memory books, quotes, prices and account state.
  Book reads can wait for a newer exchange timestamp, enforce a maximum age and fall back to Info requests.
- Independent backup feeds, per-provider timing, freshness-aware Info routing and optional reconciliation.
  Set `startup: "first"` to read as soon as one feed confirms all subscriptions. The default waits for all feeds to settle.
- Typed `pac` and `sac` subscriptions for compressed perpetual and spot asset contexts, plus decode error callbacks.
- Regional book streaming, a local node adapter and speculative book estimates kept separate from confirmed state.
  The optional Rust book reconstruction tool and relay examples are available in the repository.

### Performance

- `CoreReader` requests fresh snapshots as soon as a reconnecting WebSocket opens.
- Cold regional requests can wait for the first fresh snapshot on the same connection.
- The edge relay starts HTTP warmup and its shared `allMids` subscription concurrently and checks exchange timestamps
  before serving cached books.

See the [HyperCore reads guide](https://github.com/bloxwap/hyperliquid/blob/v0.13.0/docs/hypercore-reads.md)
and the [full comparison](https://github.com/bloxwap/hyperliquid/compare/v0.12.0...v0.13.0).

## 0.12.0 - 2026-12-09

### Added

- Typed `l2` WebSocket order book snapshot-and-diff subscription (`SubscriptionClient.l2`,
  `@bloxwap/hyperliquid/api/subscription/l2`, and `L2Event`, `L2Snapshot`, `L2Diff`, `L2LevelUpdate`, and
  `L2Parameters` types):
  - Transparently decompresses base64 + raw-DEFLATE `{ c: string }` diff frames into `{ u: L2Diff }` events alongside
    `{ s: L2Snapshot }` snapshots and uncompressed `{ u: L2Diff }` diffs, including optional `spread` / `s` spread
    fields when `s` (significant figures) is set.
  - Shares single-pass compressed decoding per transport across sibling coins and listeners, maintains strict FIFO
    arrival ordering across interleaved snapshots and compressed/uncompressed diffs, and preserves per-subscriber
    mutable isolation (zero-copy for a sole recipient).

### Changed

- Extracted shared base64 + raw-DEFLATE decompression into `api/subscription/_methods/_base/_decompress.ts`, shared by
  `fastAssetCtxs` and `l2`.
- Replaced the literal `TEST_KEY` fixtures in `tests/api/_coverage100.test.ts` and `tests/signing/_coverage100.test.ts`
  with the well-known Foundry/Anvil default account `#0` test signer (`ANVIL_ACCOUNT_0`) so live secret-scanning checks
  pass cleanly without relying on new `.gitleaksignore` entries.
- Refreshed documentation branding, layout, and README copy.

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.11.0...v0.12.0

## 0.11.0 - 2026-12-08

### Added

- Multi-upstream and low-latency transport primitives exported from `@bloxwap/hyperliquid` and
  `@bloxwap/hyperliquid/transport`:
  - `SplitTransport` for routing `info`, `exchange`, `explorer`, and per-`info`-type overrides (with optional
    `fallbackOnError`) across independent transports.
  - `HedgedTransport` for adaptive EWMA latency ranking, circuit breaking, read tail-latency hedging with losing-arm
    cancellation, per-upstream endpoint/`infoTypes` scoping, `.stats()` telemetry, and opt-in `exchangePolicy: "race"`
    with duplicate-nonce hold.
  - `MultiWebSocketTransport` for active-active racing (monotonic/ring-set deduplication on `l2Book`, `bbo`, `trades`,
    `orderUpdates`, `userFills`, or custom `dedup` tokens) and 0 ms hot-standby failover on unversioned snapshot
    channels (`allMids`, `fastAssetCtxs`, `assetCtxs`).
  - `HttpTransport.warmup()` for zero-weight `HEAD` pre-warming of DNS, TCP, TLS, and HTTP keep-alive/HTTP/2 pools.
- `ReconnectingWebSocketOptions.closeTimeout` (default `1_000` ms) to release `WebSocketQuota` slots stuck on
  half-open / TCP-blackholed sockets.
- `cDeposit2` L1 exchange action (`ExchangeClient.cDeposit2`, `@bloxwap/hyperliquid/api/exchange/cDeposit2`,
  `@bloxwap/hyperliquid/actions/cDeposit2`) for agent-wallet staking deposits.
- Sub-builder fee sharing (`builder.s`) on `order` (up to 5 sub-builders in `0.001%` share units summing to at most
  `100_000`).
- `gossipPriorityBid` now supports `slotId` `0`, `1`, or `2`.

### Performance

- `WebSocketTransport.ready()` fans in concurrent callers over a single shared socket listener pair (~20x faster under
  500 concurrent waiters).
- Clean server `1000` WebSocket rotations reconnect immediately without a `setTimeout(..., 0)` timer clamp.
- `WebSocketDispatcher` parses and redacts `error.request` lazily on first read (~2.2x faster disconnect fan-out on
  in-flight signed posts).
- `HyperliquidEventTarget` expands its listened-channel prefix cache to a 64-slot direct-mapped table for interleaved
  multi-channel firehoses.
- `TimeoutWheel` switches to an indexed binary min-heap for O(log N) mixed-deadline scheduling and tombstone-free
  cancellation (~30% faster under 1,000 mixed deadlines).
- `OrderBatcher` switches its pending queue to a `Set` for O(1) pre-dispatch aborts (~16% faster under burst aborts).
- `HttpTransport` fast-paths auto-retried `429` responses in-loop without `response.clone()`, error allocation, or
  request redaction.
- `fastAssetCtxs` stream fallback drains via a flat FIFO async loop instead of a per-frame promise chain, dropping
  retired backlogs in O(1).
- Additional micro-optimizations across `MsgpackWriter`, `fastDigest`, `InfoCacheTransport` expiry heap,
  `exchangeWireJSON`, and `SymbolConverter`.

### Fixed

- Repeated silent TCP blackholes no longer exhaust `WebSocketQuota.maxConnections` and permanently deadlock
  reconnection.

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.10.0...v0.11.0

## 0.10.0 - 2026-12-03

### Performance

- `parse()` now normalizes non-canonical leaf values inline (checksummed addresses, numeric prices and sizes,
  numeric-string integers) instead of falling back to a full `v.parse()`, and every Exchange and Info request schema
  now compiles to the fast path, including `trailingStop`, `usdClassTransfer`, and `convertToMultiSigUser`. Parsing
  orders with numeric inputs is ~3x faster, mixed exchange actions ~2.1x, and info requests with a checksummed
  address ~1.35x.
- `HyperliquidEventTarget` drops WebSocket frames on channels nobody listens to without parsing them (~2.2x faster),
  and subscription echoes in the server's key order are matched without normalizing the request (~15% faster
  resubscribe bursts after a reconnect).

### Fixed

- `canonicalize()` reorders an optional key that appears earlier in the schema but later in the data when a later
  sibling forces a rebuild; previously its nested keys could keep their input order, changing the msgpack bytes for
  custom schemas.
- The compiled `parse()` fast path now returns exactly what `v.parse()` returns: unions defer to Valibot unless an
  earlier option definitively rejects the input, and `optional` / `nullish` / `nullable` defaults run through their
  wrapped schema.
- `Integer` and `UnsignedInteger` reject `0x` / `0b` / `0o` strings, so a cloid in an `oid` field
  (`modify`, `batchModify`, `orderStatus`) can no longer parse as an order id depending on its letter case.
- Info methods accept `null` as their trailing options argument again.
- `HttpTransport` never bypasses a `TokenBucketRateLimiter` subclass that overrides `acquire`.
- `HyperliquidEventTarget.addEventListener` with an already-aborted signal is a no-op, matching DOM semantics.
- A WebSocket request whose socket closes during `send` now rejects instead of hanging, and two identical
  subscription echoes arriving together settle two identical requests.
- A failed `tiny-secp256k1` WASM load is retried after a 5 second backoff instead of being cached for the process.
- `signTypedData` keeps a declared `__proto__` field as an own property.
- `TimeoutWheel` clamps negative timer delays.

### Upgrading from 0.9.0

- `canonicalize()` freezes a schema's `entries` (or union `options`) once it has cached a plan for it, so mutating a
  schema after first use now throws in strict mode.
- `Integer` / `UnsignedInteger` inputs written as hex, binary, or octal strings now fail validation; pass decimal
  strings or numbers.

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.9.0...v0.10.0

## 0.9.0 - 2026-12-03

### Added

- Info response types now include `"Trailing Stop Market"` in `FrontendOpenOrder.orderType`, optional `deployerLabel`
  on `SpotMetaResponse` tokens, and optional `nSamples` on `UserBorrowLendInterestResponse` entries.

### Performance

- Compiled a WeakMap-cached fast-path parser in `parse()` paired with fast leaf validators on `UnsignedDecimal`,
  `Decimal`, `Integer`, `UnsignedInteger`, `Hex`, `Address`, and `Cloid` (falling back to `v.parse()` for full
  Valibot error diagnostics). Combined with a single-pass compiled `canonicalize()` and static detection of already
  canonical Valibot output in `buildAction()`, 100-order parse + canonicalize is ~5.5x faster and validated info
  requests are ~1.4x faster.
- Accelerated L1, multi-sig, and user-signed signing paths: pre-populated EIP-712 scratch buffers, inline 32-byte hex
  decoding, `RawMsgpack` pre-encoded byte splicing for multi-sig L1 wrappers, synchronous `signDigestSync` /
  `signL1ActionSync` / `getWalletAddressSync`, direct parsed-signature return (`SIGN_DIGEST_PARSED`), cached WASM
  known-answer checks per loader, and a lockless uncontended exchange execution fast path.
- Accelerated HTTP and WebSocket transports: direct per-channel dispatch tables in `HyperliquidEventTarget`,
  allocation-light per-request abort state in `WebSocketDispatcher` (lazy `AbortController` only under contended
  pacing), class-backed `TimeoutWheel` handles, `relay2` without array allocation, cached endpoint URLs, synchronous
  rate-limiter `tryAcquire` fast path, and direct property descriptor checks in `exchangeWireJSON`.
- Optimized `floatToWire` (safe-integer fast path and single-slice normalization/carry), `formatPrice` / `formatSize`,
  `infoOptions` default reuse, and `fastAssetCtxs` single-subscriber dispatch.

### Fixed

- `MsgpackWriter.uint64()` now rejects negative, non-integer, and `>= 2^64` values with `RangeError` instead of
  silently wrapping modulo `2^64`.
- EIP-712 fast digest and signing paths now strictly validate `0x`-prefixed hex `signatureChainId` (rejecting
  trailing-garbage strings like `"0x1z"` instead of silently signing under a truncated `parseInt` domain), enforce
  32-byte hash lengths, validate nonces, and enforce `uintN` bit-width bounds.
- Multi-sig user-signed actions now place `payloadMultiSigUser` and `outerSigner` after spreading `args.action` so
  caller fields cannot spoof multi-sig headers, and inner digest thunks return independent buffer copies per signer.
- `parseSignature()` strictly validates the `0x` prefix and hexadecimal characters; `_privateKeyWallet` validates
  signature byte length and `{0, 1}` recovery IDs on both WASM and pure-JS backends.
- `parse()` rethrows non-Valibot errors cleanly without failing inside `v.summarize()`, and decimal schemas bound
  exponent expansion to reject extreme exponents like `"1e999999999"` with `ValidationError` instead of `RangeError`.
- `TokenBucketRateLimiter` rejects `NaN`, negative, and non-finite weights with `RangeError`; `WebSocketQuota` and
  `WebSocketKeepAlive` validate constructor limits/intervals up front; `HyperliquidEventTarget` guards against
  re-entrant shell clobbering, clears retained frame references after dispatch, and supports removing unfired
  `{ once: true }` listeners by original callback; `collectPages()` uses an indexed loop to avoid call-stack overflow
  on large pages.

### Upgrading from 0.8.0

Malformed `signatureChainId` values (such as trailing non-hex characters), out-of-range `uint64` MessagePack inputs,
non-finite or negative `TokenBucketRateLimiter` weights, and invalid `WebSocketQuota` / `WebSocketKeepAlive` numeric
options now throw `RangeError` / `TypeError` instead of silently truncating or poisoning state. The Node.js minimum
remains 22.12.0.

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.8.0...v0.9.0

## 0.8.0 - 2026-11-10

### Fixed

- The default nonce manager is stored on `globalThis` and shared by every `ExchangeClient` and every copy of the SDK
  in the same realm, so two clients for one signer cannot issue the same millisecond nonce. Separate processes and
  worker threads still need their own API wallet or a coordinated `nonceManager`.
- Custom nonces and `expiresAfter` are checked in every dispatch mode, including `skipValidation`. A seconds-scale,
  fractional, or out-of-window value throws `HyperliquidError` before it is sent.
- User-signed EIP-712 `types` must list the `HyperliquidTransaction:` primary type first, with `hyperliquidChain` as
  its first field. Definitions are checked at build time, and `signUserSignedAction` rejects a caller-supplied
  object that puts `EIP712Domain` (or any other type) first.
- `InfoCacheTransport` deep-freezes cached and coalesced responses once, when the shared request resolves.
  Callers still receive the same object, and a cache hit does not copy it. An in-place sort of `meta().universe`
  throws instead of remapping the asset ids `SymbolConverter` and `ExchangeClient` sign against. Copy a response
  before mutating it for display.
- `HttpTransport` and `WebSocketTransport` derive `isTestnet` from a known Hyperliquid `apiUrl`, `rpcUrl`, or `url`
  when the flag is omitted, and throw when an explicit flag disagrees with one of those hosts (or when `apiUrl` and
  `rpcUrl` name different networks). The other URL defaults to the derived network. Custom hosts are not checked.
  A derived WebSocket network also selects that network's shared quota.
- Browser bundles of `ExchangeClient`, `@bloxwap/hyperliquid/api/exchange`, and `@bloxwap/hyperliquid/signing` no
  longer pull in optional `tiny-secp256k1`, `hash-wasm`, or `viem/accounts`. Those packages load through opaque dynamic
  imports, so esbuild (`platform: browser`), Vite, and webpack build without a WASM loader. Node, Bun, and Deno still
  use the WASM secp256k1 and keccak signers by default, and fall back to pure JS when a package is missing or fails its
  self-check.
- `createFastLocalWallet` applies the same known-answer self-check as raw private-key signing before trusting
  `tiny-secp256k1`. The check runs once per loader. A module that later returns a short signature or a recovery id
  other than 0 or 1 is rejected instead of being hex-encoded and sent.

### Added

- HTTP rate limits for the default 1200 weight/minute budget are one process-wide bucket per API host
  (`sharedHttpRateLimiter`, `rateLimit: true`, or the same defaults on the platform clock). Pass a
  `TokenBucketRateLimiter` as `rateLimit` to share any other budget, or set `shared: false` for a private bucket.
  A custom capacity stays per instance unless `shared: true`. Mainnet and testnet do not share a bucket.

### Changed

- Pull requests that change the SDK or its build configuration build the publishable package, load that package, and
  compare tsrs declaration files with TypeScript 5.9. Union-member order and inferred object-member order may differ;
  any other declaration difference fails the check.

### Upgrading from 0.7.0

The default nonce manager is shared by every `ExchangeClient` for one signer in the same realm. Custom nonces and
`expiresAfter` are rejected when they fall outside the exchange window, including under `skipValidation`.
User-signed EIP-712 types must list the `HyperliquidTransaction:` primary type first. Cached info responses are
frozen; copy one before mutating it. Known Hyperliquid hosts select `isTestnet`, and a conflicting flag throws.
The default HTTP weight budget is one bucket per API host; pass `shared: false` for a private bucket. The Node.js
minimum remains 22.12.0.

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.7.0...v0.8.0

## 0.7.0 - 2026-10-23

### Added

- Exchange wallet configuration accepts raw 32-byte hex private key strings. Local signing uses optional WASM
  secp256k1 after a known-answer self-check, with a byte-equivalent pure-JS fallback. Existing wallet objects remain
  supported.
- `getWalletAddress`, `getWalletChainId`, and `warmupSigning` accept raw private key strings too.
- Info methods and `InfoClient` accept opt-in `skipValidation` options for trusted parameters already in wire form,
  while retaining request cancellation.
- `spotDeploy` supports `setTokenAnnotation` and `setDeployerLabel` actions.

### Fixed

- Time-ranged pagination preserves cumulative boundary multiplicities across repeated full pages, preventing
  duplicate records and unnecessary requests.
- Public WebSocket message listeners correctly track callback identity, capture flags, `once`, and abort signals.
  Removing an unregistered listener no longer suppresses a live listener.
- Cancelling a subscription's final local lease removes an unsent attempt from quota and disconnected-socket
  queues, while preserving other subscribers' leases.
- Compressed asset feeds retire recipients immediately on cancellation, failure, and `unsubscribeAll`, including
  pending confirmations and nested client trackers.

### Performance

- MessagePack encoding retains encoded prefixes when optional properties are explicitly `undefined`, preserving
  byte-for-byte action hashes without replaying large subtrees.
- HTTP transports cache rate-limit weights for reused immutable exchange actions and avoid redundant parsing for
  verified Info request types.
- WebSocket confirmation matching indexes rewritten subscription echoes. Compound routing selects matching
  candle intervals, users, and DEXs before invoking listeners.
- Bounded dispatch uses indexed eligibility and cumulative overtake accounting under queue pressure, retaining a
  lightweight path for small lanes and preserving nonce-window and wire-order guarantees.
- Cancelled timeout entries release their controllers promptly; queue compaction bounds retention behind stalled
  requests.
- Compressed asset feeds share decoding across client and free-function subscriptions, skip obsolete queued work,
  and avoid one full snapshot copy per multi-recipient frame.
- L1 multisig signers share a lazily computed inner digest. Typed-data-only wallets do not trigger unused hashing.
- Selected builder-DEX metadata requests overlap unrelated metadata loading while replacement mappings publish
  atomically.
- Transport-only and signing-only imports avoid loading the validation library.

### Changed

- Runtime dependencies now use `@noble/curves` and `@noble/hashes` 2.4.0 and Valibot 1.5.0. The curves dependency is
  loaded dynamically when raw-key signing cannot use WASM.
- `exchange.warmup()` and `warmupSigning` initialize and warm the local signing backend for raw private keys.
- Declaration builds and the primary type check use tsrs. Published consumers remain verified with TypeScript
  5.9; set `HL_TSC=tsc` for the declaration-build fallback or run `bun run typecheck:tsc` for its type check.
- Documentation uses the HIG presentation, updated callouts and fonts, and deferred search, market SDK, and
  animation dependencies. Documentation and development dependencies are refreshed.

### Upgrading from 0.6.0

Wallet-object configurations remain supported. The wallet field can now also be a private key string; use
`getWalletAddress` and `getWalletChainId` when reading either form. Request validation remains enabled by default.
The Node.js minimum remains 22.12.0.

Full comparison: https://github.com/bloxwap/hyperliquid/compare/v0.6.0...v0.7.0
