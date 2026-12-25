---

title: Rust SDK
description: Install and use bloxwap-hyperliquid, the native Rust Hyperliquid SDK and CLI with full feature parity.
---

# Rust SDK (`bloxwap-hyperliquid`)

`bloxwap-hyperliquid` is the native Rust Hyperliquid SDK published alongside `@bloxwap/hyperliquid` from the same monorepo. It provides full 1:1 feature parity across Info, Exchange, Subscriptions, Explorer, canonical action builders, `OrderBatcher`, signing, utilities, and `CoreReader`, compiled natively with `secp256k1`, `tiny-keccak`, `zlib-rs`, `tokio`, `reqwest`, and `tokio-tungstenite`.

## Installation

Add the crate from crates.io with Cargo:

```sh
cargo add bloxwap-hyperliquid
cargo add tokio --features full
```

Or add it to `Cargo.toml`:

```toml
[dependencies]
bloxwap-hyperliquid = "0.15"
tokio = { version = "1", features = ["full"] }
```

Library-only consumers can set `default-features = false` on `bloxwap-hyperliquid` to omit the `cli` feature (`clap`, `tokio/rt-multi-thread`, `tokio/net`, and `tokio/signal`).

The Rust library target is named `hyperliquid`, so import symbols directly from `hyperliquid::*`:

```rust
use hyperliquid::{HttpTransport, InfoClient, Result};
```

### Installing from Git or the monorepo workspace

```toml
[dependencies]
bloxwap-hyperliquid = { git = "https://github.com/bloxwap/hyperliquid", package = "bloxwap-hyperliquid" }
```

### Installing the CLI & local RPC binary

Install the bundled `hyperliquid` CLI and local HTTP/WebSocket RPC proxy binary:

```sh
cargo install bloxwap-hyperliquid
```

## Quick start

### Read market data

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

### Trade (single wallet)

Load private keys from environment variables or a secret store, and test against testnet (`HttpTransport::testnet()`) before using a funded key.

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
    let key = std::env::var("PRIVATE_KEY").expect("PRIVATE_KEY env var");
    let signer = ExchangeSigner::from_private_key(&key)?;

    let config = ExchangeConfig::new(transport, signer)
        .with_dispatch_policy(DispatchPolicy::Ordered);
    let exchange = ExchangeClient::new(config)?;
    exchange.warmup().await?;

    let result = exchange
        .order(OrderRequestParams {
            orders: vec![OrderParams {
                a: 0,
                coin: Some("BTC".to_owned()),
                b: true,
                p: "95000".to_owned(),
                s: "0.01".to_owned(),
                r: false,
                t: OrderType::Limit { tif: Tif::Gtc },
                c: None,
            }],
            grouping: Some(OrderGrouping::Na),
            builder: None,
        })
        .await?;

    println!("Order response: {result:?}");
    Ok(())
}
```

### Trade (multi-sig)

`signers[0]` acts as the leader (`outerSigner`) while all signers produce trimmed inner signatures in parallel:

```rust
use hyperliquid::{
    ExchangeClient, ExchangeConfig, ExchangeSigner, HttpTransport, PrivateKeyWallet,
    RequestTransport, Result, Wallet,
};
use std::sync::Arc;

async fn create_multisig(leader_key: &str, cosigner_key: &str, user: &str) -> Result<ExchangeClient> {
    let transport: Arc<dyn RequestTransport> = Arc::new(HttpTransport::testnet()?);
    let leader: Arc<dyn Wallet> = Arc::new(PrivateKeyWallet::from_hex(leader_key)?);
    let cosigner: Arc<dyn Wallet> = Arc::new(PrivateKeyWallet::from_hex(cosigner_key)?);

    let signer = ExchangeSigner::multi_sig(vec![leader, cosigner], user)?;
    ExchangeClient::new(ExchangeConfig::new(transport, signer))
}
```

### Subscribe over WebSocket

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

    let sub = subs
        .l2_book(
            L2BookParams::new("BTC"),
            |book| println!("BTC top bid = {:?}", book.levels[0].first()),
            SubscribeOptions::default(),
        )
        .await?;

    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    sub.unsubscribe().await?;
    ws.close().await;
    Ok(())
}
```

### Live HyperCore reads (`CoreReader`)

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

    println!("BTC BBO = {:?}, mark = {:?}", reader.bbo("BTC"), reader.mark_price("BTC"));
    reader.close().await;
    ws.close().await;
    Ok(())
}
```

## Feature parity

| Subsystem            | Coverage                                                                                                                                                                |
| -------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `InfoClient`         | All 91 methods (81 standard endpoints + 10 `*_all` / `*_pages` pagination helpers)                                                                                      |
| `ExchangeClient`     | All 73 methods (20 user-signed EIP-712, 47 L1-signed with 11 coin-resolving methods, 6 lifecycle/canonical methods)                                                     |
| `SubscriptionClient` | All 31 WebSocket channels + shared per-transport `zlib-rs` raw-DEFLATE fan-out + `unsubscribe_all` (32 methods)                                                         |
| `ExplorerClient`     | All 5 methods (3 HTTP + 2 WebSocket duck-channel streams)                                                                                                               |
| `actions`            | All 67 immutable `CanonicalAction` builders + `sign_action`/`submit_action`/`execute_action` + `OrderBatcher`                                                           |
| `core`               | `CoreBook`, `CoreReader`, `FreshInfoTransport`, `SpeculativeBooks`, `NodeBookFeed`, `HyperCoreNodeTransport`, `RegionalBookRelay`, `EventRace`, `GossipPriorityMonitor` |
| `transport`          | `HttpTransport`, `WebSocketTransport`, `TokenBucketRateLimiter`, `InfoCacheTransport`, `HedgedTransport`, `SplitTransport`, `MultiWebSocketTransport`                   |
| `signing`            | Byte-for-byte L1 MessagePack + Keccak-256, EIP-712 Agent/UserSigned/MultiSig, `PrivateKeyWallet`, `NonceManager`                                                        |
| `utils`              | `format_price`, `format_size`, `float_to_wire`, `cloid_from_int`, `SymbolConverter`                                                                                     |

## Performance vs. TypeScript

Measured on Apple M3 Max (`rustc 1.92.0 --release` vs. `Bun 1.4.4`) using `bun run bench:compare`:

- **Signing (21 scenarios):** **3.22x faster** geomean (`sign_l1_action_order_1` 4.78x, `eip712_agent_digest` 13.1x, `multisig_l1_3_signers` 5.06x).
- **Transactions (8 scenarios):** **2.08x faster** geomean (`nonce_manager_over_capacity` 3.66x at 56.7M/s, `order_100_concurrent_instant` 3.50x).
- **Live TCP Loopback RPC (16 metrics against shared server):** **1.33x faster** geomean (`WS connect p95` 3.32x, `50-concurrent signed orders` 1.63x, `100-concurrent WS post` 133k req/s).
- **Native WebSocket Firehose:** **537k frames/s** (`152.6 MB/s`) across 100 subscriptions with 100% delivery.

## CLI & local RPC proxy

```sh
hyperliquid info all-mids --pretty
hyperliquid subscribe bbo BTC --max-events 5
hyperliquid sign kat
hyperliquid utils format-price 97123.456 --sz-decimals 5
hyperliquid rpc --bind 127.0.0.1:8787 --echo
```

For full details on the TypeScript client concepts shared with Rust, see [Connect to Hyperliquid](transports.md), [Clients](clients.md), and [Signing](signing.md).
