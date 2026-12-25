<h1 align="center">Bloxwap Hyperliquid SDK</h1>

<p align="center"><strong>Blazing fast TypeScript &amp; Rust SDKs for Hyperliquid. <a href="https://bloxwap.github.io/hyperliquid/">Try the docs</a>.</strong></p>

<p align="center">
  <a href="https://www.npmjs.com/package/@bloxwap/hyperliquid"><img alt="npm version" src="https://img.shields.io/npm/v/@bloxwap/hyperliquid?style=flat-square&amp;color=blue"></a>
  <a href="https://crates.io/crates/bloxwap-hyperliquid"><img alt="crates.io version" src="https://img.shields.io/crates/v/bloxwap-hyperliquid?style=flat-square&amp;color=orange"></a>
  <a href="https://docs.rs/bloxwap-hyperliquid"><img alt="docs.rs" src="https://img.shields.io/docsrs/bloxwap-hyperliquid?style=flat-square&amp;color=orange"></a>
  <a href="https://github.com/bloxwap/hyperliquid/actions/workflows/tests_offline.yml"><img alt="TypeScript CI" src="https://img.shields.io/github/actions/workflow/status/bloxwap/hyperliquid/tests_offline.yml?branch=main&amp;label=TS+CI&amp;style=flat-square"></a>
  <a href="https://github.com/bloxwap/hyperliquid/actions/workflows/tests_rust.yml"><img alt="Rust CI" src="https://img.shields.io/github/actions/workflow/status/bloxwap/hyperliquid/tests_rust.yml?branch=main&amp;label=Rust+CI&amp;style=flat-square"></a>
  <a href="https://codecov.io/gh/bloxwap/hyperliquid"><img alt="Codecov coverage" src="https://img.shields.io/codecov/c/github/bloxwap/hyperliquid?branch=main&amp;style=flat-square"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/npm/l/@bloxwap/hyperliquid?style=flat-square&amp;color=blue"></a>
</p>

## Packages

This monorepo ships two full-parity Hyperliquid SDKs side by side:

| Package                                                    | Registry                                                  | Target                                                                     | Guide                                               |
| ---------------------------------------------------------- | --------------------------------------------------------- | -------------------------------------------------------------------------- | --------------------------------------------------- |
| [`@bloxwap/hyperliquid`](packages/hyperliquid/README.md)   | [npm](https://www.npmjs.com/package/@bloxwap/hyperliquid) | Bun 1.3.3+, Node.js 22.12+, browsers, React Native                         | [Docs](https://bloxwap.github.io/hyperliquid/docs/) |
| [`bloxwap-hyperliquid`](packages/hyperliquid-rs/README.md) | [crates.io](https://crates.io/crates/bloxwap-hyperliquid) | Native Rust library (`use hyperliquid::*;`) + `hyperliquid` CLI/RPC binary | [Rust SDK docs](apps/docs/content/docs/rust.md)     |
| [`hypercore-book`](packages/core-book/Cargo.toml)          | Standalone binary                                         | Local HyperCore L4-to-L2 order book companion                              | [HyperCore reads](docs/hypercore-reads.md)          |

## Features

- **Full feature parity.** Both TypeScript and Rust SDKs cover all 91 Info endpoints (with pagination helpers), 73 Exchange actions (single-wallet and multi-sig), 31 WebSocket subscription channels (plus `unsubscribeAll`), 5 Explorer endpoints, 67 canonical action builders, `OrderBatcher`, and `CoreReader`.
- **Concurrent orders.** Orders sent at the same time from one wallet overlap instead of queuing: 10 at once finish in about one round trip, ~10x faster than `@nktkas/hyperliquid` 0.33.2.
- **Native Rust speed.** `bloxwap-hyperliquid` uses `libsecp256k1`, `tiny-keccak`, `zlib-rs`, `tokio`, `reqwest`, and `tokio-tungstenite` — delivering ~3.2x faster signing, ~4.8x faster single-order ECDSA, and 500k+ frames/s WebSocket fan-out on Apple Silicon.
- **Cross-environment TypeScript.** Compatible with Bun, Node.js, browsers, and React Native with minimal dependencies and `viem`, raw private key, or browser wallet support.
- **Tested.** Offline/online TypeScript suites, Rust byte-for-byte cryptographic parity suites, and head-to-head TS vs. Rust benchmarks run in one workspace.

## Installation

### TypeScript / JavaScript

```sh
# Bun 1.3.3+
bun add @bloxwap/hyperliquid

# Node.js 22.12+ / React Native 0.86+
npm install @bloxwap/hyperliquid

# pnpm / Yarn
pnpm add @bloxwap/hyperliquid
yarn add @bloxwap/hyperliquid
```

> React Native needs polyfills for compressed subscriptions (`fastAssetCtxs`, `l2`, `pac`, `sac`, and `CoreReader`) and for versions below 0.86. See the [documentation](https://bloxwap.github.io/hyperliquid/docs/).

### Rust

Add the crate from crates.io with Cargo:

```sh
cargo add bloxwap-hyperliquid
cargo add tokio --features full
```

Or declare it in `Cargo.toml`:

```toml
[dependencies]
bloxwap-hyperliquid = "0.15"
tokio = { version = "1", features = ["full"] }
```

Library-only consumers can set `default-features = false` on `bloxwap-hyperliquid` to omit the `cli` feature (`clap`, `tokio/rt-multi-thread`, `tokio/net`, and `tokio/signal`).

The library target is named `hyperliquid` (`use hyperliquid::*;`). To install the bundled CLI and local HTTP/WebSocket RPC proxy binary:

```sh
cargo install bloxwap-hyperliquid
```

## Release status

`0.15.x` is an early developer preview for both `@bloxwap/hyperliquid` (npm) and `bloxwap-hyperliquid` (crates.io). Expect breaking changes before `1.0`. See the [TypeScript changelog](packages/hyperliquid/CHANGELOG.md) and [Rust changelog](packages/hyperliquid-rs/CHANGELOG.md) for release notes.

## Usage (TypeScript)

### Read

```ts
import { HttpTransport, InfoClient } from "@bloxwap/hyperliquid";

const transport = new HttpTransport();
const info = new InfoClient({ transport });

const mids = await info.allMids();
const openOrders = await info.openOrders({ user: "0x..." });
const book = await info.l2Book({ coin: "BTC" });
```

### Live HyperCore reads

`CoreReader` keeps market and account state in memory. Use a dedicated socket and set a freshness bound when waiting for a book.

```ts
import { CoreReader, WebSocketTransport } from "@bloxwap/hyperliquid";

const socket = new WebSocketTransport();
try {
  const reader = await CoreReader.create({ transport: socket, markets: ["BTC"] });
  try {
    const book = await reader.book("BTC", { maxAgeMs: 1500, timeoutMs: 5000 });
    console.log(book.data.levels[0][0], book.time, book.source);
    console.log(reader.bbo("BTC"), reader.markPrice("BTC"));
  } finally {
    await reader.close();
  }
} finally {
  socket.close();
}
```

See the [HyperCore read guide](docs/hypercore-reads.md) for freshness-aware routing, regional replicas, local node integration, and experimental estimates.

### Trade

Install the optional `viem` package if you use `viem/accounts` (or pass a raw private key string directly as `wallet`).

```ts
import { ExchangeClient, HttpTransport } from "@bloxwap/hyperliquid";
import { privateKeyToAccount } from "viem/accounts";

const wallet = privateKeyToAccount("0x...");
const transport = new HttpTransport();
const exchange = new ExchangeClient({ transport, wallet });

const result = await exchange.order({
  orders: [
    {
      a: 0,
      b: true,
      p: "95000",
      s: "0.01",
      r: false,
      t: { limit: { tif: "Gtc" } },
    },
  ],
  grouping: "na",
});

await exchange.updateLeverage({ asset: 0, isCross: true, leverage: 5 });
await exchange.withdraw({ destination: "0x...", amount: "1" });
```

For low-latency bots, pass the raw private key string as `wallet` to sign with WASM secp256k1 by default (with a pure-JS fallback), install optional `hash-wasm` for keccak acceleration, and batch orders into one `exchange.order({ orders: [...] })` call. Details in the [low-latency recipe](https://bloxwap.github.io/hyperliquid/docs/signing/#low-latency-recipe-bots--hft).

### Subscribe

```ts
import { SubscriptionClient, WebSocketTransport } from "@bloxwap/hyperliquid";

const transport = new WebSocketTransport();
const subs = new SubscriptionClient({ transport });

await subs.allMids((data) => console.log(data));
await subs.openOrders({ user: "0x..." }, (data) => console.log(data));
await subs.l2Book({ coin: "ETH" }, (data) => console.log(data));
```

## Usage (Rust)

```rust
use hyperliquid::api::exchange::{OrderGrouping, OrderParams, OrderRequestParams, OrderType, Tif};
use hyperliquid::{
    ExchangeClient, ExchangeConfig, ExchangeSigner, HttpTransport, InfoClient, RequestTransport,
    Result,
};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let transport: Arc<dyn RequestTransport> = Arc::new(HttpTransport::mainnet()?);

    // Read market data
    let info = InfoClient::new(Arc::clone(&transport));
    let mids = info.all_mids(None).await?;
    println!("BTC mid = {:?}", mids.get("BTC"));

    // Place a signed order (load PRIVATE_KEY from the environment)
    let key = std::env::var("PRIVATE_KEY").expect("PRIVATE_KEY env var");
    let exchange = ExchangeClient::new(ExchangeConfig::new(
        transport,
        ExchangeSigner::from_private_key(&key)?,
    ))?;
    exchange.warmup().await?;

    let res = exchange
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
    println!("{res:?}");
    Ok(())
}
```

See the [Rust SDK README](packages/hyperliquid-rs/README.md) and [Rust SDK documentation](apps/docs/content/docs/rust.md) for WebSocket subscriptions, multi-sig, `CoreReader`, `OrderBatcher`, and the `hyperliquid` CLI.

## Benchmarks (TypeScript vs. Rust)

Run the built-in head-to-head suite (`Tier 1` CPU microbenchmarks + `Tier 2` live TCP HTTP/1.1 & WebSocket loopback RPC endpoints against the same local server):

```sh
bun run bench:compare
```

Measured highlights on Apple M3 Max (`Bun 1.4.4` vs. `rustc 1.92.0 --release`):

- **Signing (21 scenarios):** **3.22x faster** geomean (`sign_l1_action_order_1` 4.78x, `eip712_agent_digest` 13.1x, `multisig_l1_3_signers` 5.06x).
- **Transactions (8 scenarios):** **2.08x faster** geomean (`nonce_manager_over_capacity` 3.66x at 56.7M/s, `order_100_concurrent_instant` 3.50x).
- **Live TCP Loopback RPC (16 metrics):** **1.33x faster** geomean (`WS connect p95` 3.32x, `50-concurrent signed orders` 1.63x, `100-concurrent WS post` 133k req/s).
- **Native Rust WebSocket Firehose:** **537k frames/s** (`152.6 MB/s`) across 100 subscriptions with 100% delivery.

## Documentation

Browse the [SDK documentation](https://bloxwap.github.io/hyperliquid/docs/) for installation, clients, transports, signing, utilities, Rust usage, and guides.

The documentation uses [Fumadocs](https://www.fumadocs.dev/) and is hosted on GitHub Pages. Its Markdown source lives in [`apps/docs/content/docs/`](apps/docs/content/docs/README.md), the published npm README lives in [`packages/hyperliquid/README.md`](packages/hyperliquid/README.md), and the published crates.io README lives in [`packages/hyperliquid-rs/README.md`](packages/hyperliquid-rs/README.md).

## Development

This repository is a polyglot TypeScript (Bun) and Rust (Cargo) monorepo:

| Workspace                                                      | Purpose                                                                                        |
| -------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| [`packages/hyperliquid`](packages/hyperliquid/README.md)       | Published `@bloxwap/hyperliquid` TypeScript SDK, source, tests, and package tooling            |
| [`packages/hyperliquid-rs`](packages/hyperliquid-rs/README.md) | Published `bloxwap-hyperliquid` Rust SDK library, `hyperliquid` CLI/RPC binary, and benchmarks |
| [`packages/core-book`](packages/core-book/Cargo.toml)          | Standalone Rust L4-to-L2 local HyperCore order book companion binary                           |
| [`apps/docs`](apps/docs/README.md)                             | Fumadocs application, Markdown content, and GitHub Pages export                                |

The root package is private and coordinates development. The TypeScript SDK builds to `packages/hyperliquid/dist`, the Rust workspace builds to `target/`, and the docs app exports static files to `apps/docs/out`.

Run these commands from the repository root:

```sh
bun install --frozen-lockfile
bun run check
bun run test:offline
bun run test:rust
bun run build:all
bun run bench:compare
```

Type-checking and declaration emit use [tsrs](https://github.com/oxc-project/tsrs), the Rust port of the TypeScript 7 compiler, which ships native binaries for macOS (arm64/x64), Linux (arm64/x64), and Windows (arm64/x64).

To develop the documentation, run `bun run docs:dev` and open `http://localhost:3901`. See the [documentation app guide](apps/docs/README.md) for content checks, production builds, and GitHub Pages deployment.

## Security

**These SDKs handle private keys and wallet operations.** Never hardcode private keys in source or commit them to git. Load them from environment variables or a secret store (Bun auto-loads a local `.env`, which is gitignored in this repo).

For trading bots, prefer a Hyperliquid agent wallet (API wallet) over the master account key: an agent key can trade but cannot withdraw, and it can be revoked without rotating the master key.

See [Signing](https://bloxwap.github.io/hyperliquid/docs/signing/) for how wallets, signatures, and nonces work.

## License

[MIT](LICENSE)
