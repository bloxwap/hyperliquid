# `bloxwap-hyperliquid` (Rust SDK)

Native Rust SDK, CLI, and local HTTP/WebSocket RPC proxy for [Hyperliquid](https://hyperliquid.xyz), built for **full 1:1 feature parity** with [`@bloxwap/hyperliquid`](https://www.npmjs.com/package/@bloxwap/hyperliquid) while delivering native Rust performance (`secp256k1`, `tiny-keccak`, `zlib-rs`, `tokio`, `reqwest`, `tokio-tungstenite`).

[![crates.io](https://img.shields.io/crates/v/bloxwap-hyperliquid?style=flat-square&color=orange)](https://crates.io/crates/bloxwap-hyperliquid)
[![docs.rs](https://img.shields.io/docsrs/bloxwap-hyperliquid?style=flat-square&color=orange)](https://docs.rs/bloxwap-hyperliquid)
[![Rust CI](https://img.shields.io/github/actions/workflow/status/bloxwap/hyperliquid/tests_rust.yml?branch=main&label=Rust+CI&style=flat-square)](https://github.com/bloxwap/hyperliquid/actions/workflows/tests_rust.yml)
[![License: MIT](https://img.shields.io/crates/l/bloxwap-hyperliquid?style=flat-square&color=blue)](https://github.com/bloxwap/hyperliquid/blob/main/LICENSE)

## Installation

### Library (crates.io)

Add `bloxwap-hyperliquid` and `tokio` with Cargo:

```sh
cargo add bloxwap-hyperliquid
cargo add tokio --features full
```

Or add it directly to `Cargo.toml`:

```toml
[dependencies]
bloxwap-hyperliquid = "0.15"
tokio = { version = "1", features = ["full"] }
```

Library-only consumers can set `default-features = false` on `bloxwap-hyperliquid` to omit the `cli` feature (`clap`, `tokio/rt-multi-thread`, `tokio/net`, and `tokio/signal`).

Because `[lib] name = "hyperliquid"`, import symbols from `hyperliquid::*`:

```rust
use hyperliquid::{HttpTransport, InfoClient, Result};
```

You can also depend directly on the monorepo over git or a local workspace path:

```toml
[dependencies]
# Git dependency:
bloxwap-hyperliquid = { git = "https://github.com/bloxwap/hyperliquid", package = "bloxwap-hyperliquid" }

# Local monorepo workspace dependency:
# bloxwap-hyperliquid = { path = "packages/hyperliquid-rs" }
```

### CLI & Local RPC Binary

Install the bundled `hyperliquid` CLI and local HTTP/WebSocket RPC proxy binary:

```sh
cargo install bloxwap-hyperliquid
```

## Release status

`0.15.x` is an early developer preview matching `@bloxwap/hyperliquid@0.15.x`. Expect breaking changes before `1.0`. See the [changelog](https://github.com/bloxwap/hyperliquid/blob/main/packages/hyperliquid-rs/CHANGELOG.md) for release notes.

## Usage Examples

### 1. Info API (`InfoClient`)

```rust
use hyperliquid::api::info::{L2BookParams, OpenOrdersParams};
use hyperliquid::{HttpTransport, InfoClient, RequestTransport, Result};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let transport: Arc<dyn RequestTransport> = Arc::new(HttpTransport::mainnet()?);
    let info = InfoClient::new(transport);

    let mids = info.all_mids(None).await?;
    println!("BTC mid = {:?}", mids.get("BTC"));

    let book = info
        .l2_book(L2BookParams {
            coin: "BTC".to_owned(),
            n_sig_figs: None,
            mantissa: None,
        })
        .await?;
    println!("Top bid = {:?}", book.levels[0].first());

    let orders = info
        .open_orders(OpenOrdersParams {
            user: "0x0000000000000000000000000000000000000000".to_owned(),
            dex: None,
        })
        .await?;
    println!("Open orders: {}", orders.len());
    Ok(())
}
```

### 2. Exchange API — Single Wallet (`ExchangeClient`)

```rust
use hyperliquid::api::exchange::{OrderGrouping, OrderParams, OrderRequestParams, OrderType, Tif};
use hyperliquid::{
    DispatchPolicy, ExchangeClient, ExchangeConfig, ExchangeSigner, HttpTransport,
    RequestTransport, Result,
};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let transport: Arc<dyn RequestTransport> = Arc::new(HttpTransport::testnet()?);
    let private_key = std::env::var("PRIVATE_KEY").expect("PRIVATE_KEY env var");
    let signer = ExchangeSigner::from_private_key(&private_key)?;

    let config = ExchangeConfig::new(transport, signer)
        .with_dispatch_policy(DispatchPolicy::Ordered);
    let exchange = ExchangeClient::new(config)?;
    exchange.warmup().await?;

    let response = exchange
        .order(OrderRequestParams {
            orders: vec![OrderParams {
                a: 0, // Or set `coin: Some("BTC".into())` for automatic symbol resolution
                coin: None,
                b: true,
                p: "97000".to_owned(),
                s: "0.01".to_owned(),
                r: false,
                t: OrderType::Limit { tif: Tif::Gtc },
                c: None,
            }],
            grouping: Some(OrderGrouping::Na),
            builder: None,
        })
        .await?;

    println!("Order response: {response:?}");
    Ok(())
}
```

### 3. Exchange API — Multi-Sig (`ExchangeSigner::multi_sig`)

`signers[0]` acts as the multi-sig leader while every wallet in `signers` signs the inner action envelope in parallel:

```rust
use hyperliquid::{
    ExchangeClient, ExchangeConfig, ExchangeSigner, HttpTransport, PrivateKeyWallet,
    RequestTransport, Result, Wallet,
};
use std::sync::Arc;

async fn build_multisig_client(
    leader_key: &str,
    cosigner_key: &str,
    multisig_user: &str,
) -> Result<ExchangeClient> {
    let transport: Arc<dyn RequestTransport> = Arc::new(HttpTransport::testnet()?);
    let leader: Arc<dyn Wallet> = Arc::new(PrivateKeyWallet::from_hex(leader_key)?);
    let cosigner: Arc<dyn Wallet> = Arc::new(PrivateKeyWallet::from_hex(cosigner_key)?);

    let signer = ExchangeSigner::multi_sig(vec![leader, cosigner], multisig_user)?;
    let exchange = ExchangeClient::new(ExchangeConfig::new(transport, signer))?;
    exchange.warmup().await?;
    Ok(exchange)
}
```

### 4. Real-Time WebSocket Subscriptions (`SubscriptionClient`)

```rust
use hyperliquid::api::subscription::L2BookParams;
use hyperliquid::{
    Result, SubscribeOptions, SubscriptionClient, SubscriptionTransport, WebSocketTransport,
    WebSocketTransportOptions,
};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let ws = Arc::new(WebSocketTransport::new(WebSocketTransportOptions::default())?);
    ws.ready(None).await?;

    let subs = SubscriptionClient::new(Arc::clone(&ws) as Arc<dyn SubscriptionTransport>);

    let book_sub = subs
        .l2_book(
            L2BookParams::new("BTC"),
            |book| {
                println!(
                    "BTC top bid={:?} ask={:?}",
                    book.levels[0].first(),
                    book.levels[1].first()
                );
            },
            SubscribeOptions::default(),
        )
        .await?;

    // Compressed `fastAssetCtxs` frames are decompressed once per transport across all listeners.
    let ctx_sub = subs
        .fast_asset_ctxs(
            |ctxs| {
                if let Some(btc) = ctxs.get("BTC") {
                    println!("BTC markPx={:?} midPx={:?}", btc.mark_px, btc.mid_px);
                }
            },
            SubscribeOptions::default(),
        )
        .await?;

    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    book_sub.unsubscribe().await?;
    ctx_sub.unsubscribe().await?;
    ws.close().await;
    Ok(())
}
```

### 5. Live HyperCore Read Model (`CoreReader`)

`CoreReader` maintains synchronized in-memory order books, BBOs, mark/mid prices, and account state across primary and backup WebSocket feeds with monotonic watermarks and stall-timeout failover:

```rust
use hyperliquid::{
    CoreReader, CoreReaderOptions, Result, SubscriptionTransport, WebSocketTransport,
    WebSocketTransportOptions,
};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let ws = Arc::new(WebSocketTransport::new(WebSocketTransportOptions::default())?);
    ws.ready(None).await?;

    let mut opts = CoreReaderOptions::new(Arc::clone(&ws) as Arc<dyn SubscriptionTransport>);
    opts.state_rx = Some(ws.subscribe_connection_state());
    opts.markets = vec!["BTC".to_owned(), "ETH".to_owned()];

    let reader = CoreReader::create(opts).await?;
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;

    if let Some(book) = reader.book("BTC") {
        println!("BTC book @ {} from {}", book.time, book.source);
    }
    println!("BTC BBO={:?} mark={:?}", reader.bbo("BTC"), reader.mark_price("BTC"));

    reader.close().await;
    ws.close().await;
    Ok(())
}
```

### 6. Bounded Order Microbatching (`OrderBatcher`)

`OrderBatcher` partitions concurrent independent orders by `(grouping, builder, vault_address, expires_after, order_class)` and flushes them in bounded batches without changing `ExchangeClient::order` semantics:

```rust
use hyperliquid::api::exchange::{OrderType, OrderWire, Tif};
use hyperliquid::{
    create_order_batcher, EnqueueOrderOptions, ExchangeConfig, ExchangeSigner, HttpTransport,
    OrderBatcherOptions, RequestTransport, Result,
};
use std::sync::Arc;

async fn submit_batched_orders(private_key: &str) -> Result<()> {
    let transport: Arc<dyn RequestTransport> = Arc::new(HttpTransport::testnet()?);
    let config = ExchangeConfig::new(transport, ExchangeSigner::from_private_key(private_key)?);
    let batcher = create_order_batcher(config, OrderBatcherOptions::default())?;

    let pending_a = batcher.enqueue(
        OrderWire {
            a: 0,
            b: true,
            p: "97000".to_owned(),
            s: "0.01".to_owned(),
            r: false,
            t: OrderType::Limit { tif: Tif::Gtc },
            c: None,
        },
        EnqueueOrderOptions::default(),
    );
    let pending_b = batcher.enqueue(
        OrderWire {
            a: 0,
            b: false,
            p: "97500".to_owned(),
            s: "0.01".to_owned(),
            r: false,
            t: OrderType::Limit { tif: Tif::Gtc },
            c: None,
        },
        EnqueueOrderOptions::default(),
    );

    batcher.flush().await;
    let (status_a, status_b) = tokio::try_join!(pending_a, pending_b)?;
    println!("Statuses: {status_a:?}, {status_b:?}");
    batcher.close(true).await;
    Ok(())
}
```

### 7. CLI & Local RPC Proxy Binary (`hyperliquid`)

```sh
# Query live Info API endpoints
hyperliquid info all-mids --pretty
hyperliquid info l2-book BTC

# Stream WebSocket subscriptions as NDJSON
hyperliquid subscribe bbo BTC --max-events 5
hyperliquid subscribe fast-asset-ctxs --max-events 3

# Cryptographic hashing, signing (reads PRIVATE_KEY strictly from env), and secp256k1 KAT check
hyperliquid sign kat
PRIVATE_KEY=0x... hyperliquid sign address

# Price / size formatting & CLOID utilities
hyperliquid utils format-price 97123.456 --sz-decimals 5
hyperliquid utils cloid-from-int 42

# Start local HTTP (/info, /explorer, /health) + WebSocket (/ws) RPC proxy or offline echo server
hyperliquid rpc --bind 127.0.0.1:8787 --echo
```

## Feature Parity Matrix (`@bloxwap/hyperliquid` ↔ `bloxwap-hyperliquid`)

| Module           | Parity Surface                    | Highlights                                                                                                                                                                                                                                                                                                                                  |
| ---------------- | --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Info**         | **91 methods**                    | All 81 standard `/info` endpoints + 10 pagination helpers (5 `*_all` / `*_pages` pairs) and `*_with_options` variants                                                                                                                                                                                                                       |
| **Exchange**     | **73 methods**                    | 20 user-signed EIP-712 methods, 47 L1-signed methods (including 11 `[coin]`-resolving methods), 6 lifecycle / prepared / canonical methods (`warmup`, `prepare_request`, `submit_prepared`, `sign`, `submit`, `execute`)                                                                                                                    |
| **Subscription** | **32 methods (31 channels)**      | All 31 WS channels + shared per-transport `SubscriptionTracker` (`unsubscribe_all`) + single-decode fan-out for compressed `fastAssetCtxs`, `l2`, `pac`, `sac`                                                                                                                                                                              |
| **Explorer**     | **5 methods**                     | 3 HTTP RPC methods (`block_details`, `tx_details`, `user_details`) + 2 WS streams (`explorer_block`, `explorer_txs`)                                                                                                                                                                                                                        |
| **Actions**      | **67 builders**                   | 62 unique + 5 alias immutable `CanonicalAction` builders with cached MessagePack + resumable `KeccakPrefix` checkpoints, 3-stage `sign_action` / `submit_action` / `execute_action`, and bounded `OrderBatcher`                                                                                                                             |
| **Core**         | **Full HyperCore read stack**     | `CoreBook`, `CoreReader`, `FreshInfoTransport`, `HyperCoreNodeTransport`, `RegionalBookRelay`, `SpeculativeBooks`, `GossipPriorityMonitor`, `EventRace`                                                                                                                                                                                     |
| **Transports**   | **7 transport layers**            | `HttpTransport` (HTTP/1.1 & HTTP/2 keep-alive, RFC 9110 `Retry-After` 429 retry, token bucket), `WebSocketTransport` (reconnecting, keep-alive watchdog, `WebSocketQuota`, SIMD zero-parse NUL-delimited `EventDispatcher`), `TokenBucketRateLimiter`, `InfoCacheTransport`, `HedgedTransport`, `SplitTransport`, `MultiWebSocketTransport` |
| **Signing**      | **Full L1 + EIP-712 + Multi-Sig** | Native `secp256k1` (low-S, RFC 6979) + `tiny-keccak`, L1 MessagePack + Keccak-256 (`CachedL1Action`), EIP-712 Agent / User-Signed / Multi-Sig, lock-free monotonic `NonceManager`, `PrivateKeyWallet`                                                                                                                                       |
| **Utils**        | **Full formatting & symbols**     | `format_price`, `format_size`, `float_to_wire`, `cloid_from_int`, `DecimalParts`, `SymbolConverter`                                                                                                                                                                                                                                         |

## Performance (vs. `@bloxwap/hyperliquid`)

Measured on Apple M3 Max (`rustc 1.92.0 --release` vs. `Bun 1.4.4`):

- **Tier 1 Microbenchmarks (61 matched scenarios):** **1.65x faster** geomean (`signing` **3.22x**, `connection` **5.17x**, `transaction` **2.08x**, `transport` **1.70x**, `heavy_load` **1.16x**).
- **Tier 2 Live TCP Loopback RPC (shared server, 16 metrics):** **1.33x faster** geomean (`WS connect p95` **3.32x**, `50-concurrent signed orders` **1.63x** at 16.8k orders/s, `100-concurrent WS post` **133k req/s**).
- **Embedded Native WS Firehose:** **537k frames/s** (`152.6 MB/s`) across 100 subscriptions with 100% delivery.

## Testing & Benchmarks (Monorepo)

From the repository root:

```sh
# Check all Rust targets (lib, hyperliquid CLI, bench bins, tests)
bun run check:rust

# Run Rust test suite
bun run test:rust

# Run BOTH TypeScript offline tests and Rust workspace tests
bun run test:all

# Run Rust Tier 1 microbenchmarks (requires `--features bench-bins`, handled by script)
bun run perf:rust -- --out /tmp/rust_perf.json

# Run Rust Tier 2 live TCP HTTP/1.1 + WebSocket RPC loopback load benchmark
bun run perf:load:rust -- --quick --out /tmp/rust_loopback.json

# Run unified TypeScript vs. Rust head-to-head benchmark (Tier 1 + shared-server Tier 2)
bun run bench:compare
```

## Security

**This SDK handles private keys and wallet operations.** Never hardcode private keys in source or commit them to version control. Load keys from environment variables or a secret manager, and prefer a Hyperliquid agent wallet (API wallet) over a master account key for trading bots.

## License

[MIT](https://github.com/bloxwap/hyperliquid/blob/main/LICENSE)
