<h1 align="center">Bloxwap Hyperliquid SDK</h1>

<p align="center"><strong>Blazing fast TypeScript SDK for Hyperliquid. <a href="https://bloxwap.github.io/hyperliquid/">Try the docs</a>.</strong></p>

<p align="center">
  <a href="https://www.npmjs.com/package/@bloxwap/hyperliquid"><img alt="npm version" src="https://img.shields.io/npm/v/@bloxwap/hyperliquid?style=flat-square&amp;color=blue"></a>
  <a href="https://www.npmjs.com/package/@bloxwap/hyperliquid"><img alt="npm downloads" src="https://img.shields.io/npm/dm/@bloxwap/hyperliquid?style=flat-square&amp;color=blue"></a>
  <a href="https://github.com/bloxwap/hyperliquid/actions/workflows/tests_offline.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/bloxwap/hyperliquid/tests_offline.yml?branch=main&amp;label=CI&amp;style=flat-square"></a>
  <a href="https://codecov.io/gh/bloxwap/hyperliquid"><img alt="Codecov coverage" src="https://img.shields.io/codecov/c/github/bloxwap/hyperliquid?branch=main&amp;style=flat-square"></a>
  <a href="https://bundlejs.com/?q=@bloxwap/hyperliquid&amp;config=%7B%22esbuild%22%3A%7B%22external%22%3A%5B%22viem%22%2C%22tiny-secp256k1%22%2C%22hash-wasm%22%5D%7D%7D"><img alt="Bundle size" src="https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fdeno.bundlejs.com%2F%3Fq%3D%40bloxwap%2Fhyperliquid%26config%3D%257B%2522esbuild%2522%253A%257B%2522external%2522%253A%255B%2522viem%2522%252C%2522tiny-secp256k1%2522%252C%2522hash-wasm%2522%255D%257D%257D&amp;query=%24.size.compressedSize&amp;label=minzipped+size&amp;style=flat-square&amp;color=blue"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/npm/l/@bloxwap/hyperliquid?style=flat-square&amp;color=blue"></a>
</p>

## Features

- **Typed.** Source code is 100% TypeScript with comprehensive type safety.
- **Concurrent orders.** Orders sent at the same time from one wallet overlap instead of queuing: 10 at once finish in about one round trip, ~10x faster than `@nktkas/hyperliquid` 0.33.2.
- **Minimal dependencies.** A few small, trusted dependencies keep the bundle lean.
- **Cross-environment support.** Compatible with Bun, Node.js, React Native, and all major JavaScript runtimes.
- **Easy integration.** Works seamlessly with [viem](https://github.com/wevm/viem) accounts, local private keys, or JSON-RPC browser wallets.
- **Tested.** Offline and online test suites run in CI.

## Installation

### Bun 1.3.3+

```sh
bun add @bloxwap/hyperliquid
```

### Node.js 22.12+ / React Native 0.86+

```sh
npm install @bloxwap/hyperliquid
```

### pnpm

```sh
pnpm add @bloxwap/hyperliquid
```

### Yarn

```sh
yarn add @bloxwap/hyperliquid
```

> React Native needs polyfills for the `fastAssetCtxs` subscription and for versions below 0.86. See the [documentation](https://bloxwap.github.io/hyperliquid/docs/).

## Release status

`0.13.1` is an early developer preview. Expect breaking changes before `1.0`. See the [changelog](packages/hyperliquid/CHANGELOG.md) for release notes.

## Usage

### Read

```ts
// Import module
import { HttpTransport, InfoClient } from "@bloxwap/hyperliquid";

// Set up client with transport
const transport = new HttpTransport();
const info = new InfoClient({ transport });

// Query data

// Retrieve mids for all coins
const mids = await info.allMids();

// Retrieve a user's open orders
const openOrders = await info.openOrders({ user: "0x..." });

// L2 book snapshot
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

See the [HyperCore read guide](docs/hypercore-reads.md) for freshness-aware routing, regional replicas, local node integration and experimental estimates.

### Trade

Install the optional `viem` package if you use `viem/accounts` (or pass a raw private key string directly as `wallet`).

```ts
// Import modules
import { ExchangeClient, HttpTransport } from "@bloxwap/hyperliquid";
import { privateKeyToAccount } from "viem/accounts";

// Set up client with wallet and transport
const wallet = privateKeyToAccount("0x...");

const transport = new HttpTransport();
const exchange = new ExchangeClient({ transport, wallet });

// Execute an action

// Place an order
const result = await exchange.order({
  orders: [{
    a: 0,
    b: true,
    p: "95000",
    s: "0.01",
    r: false,
    t: { limit: { tif: "Gtc" } },
  }],
  grouping: "na",
});

// Update leverage
await exchange.updateLeverage({ asset: 0, isCross: true, leverage: 5 });

// Initiate a withdrawal request
await exchange.withdraw3({ destination: "0x...", amount: "1" });
```

For low-latency bots, pass the raw private key string as `wallet`: the client then signs with WASM secp256k1 by default, with a pure-JS fallback where WASM cannot load (~274 to ~104 µs per order on Node 24, ~155 to ~102 µs on Bun 1.4, measured on a Linux box). Install the optional `hash-wasm` package for ambient keccak acceleration; trusted callers can also pass `{ skipValidation: true }`. Batch many orders into one `exchange.order({ orders: [...] })` call: ~161 µs down to ~3.2 µs per order when 100 orders share one call. Details in the [low-latency recipe](https://bloxwap.github.io/hyperliquid/docs/signing/#low-latency-recipe-bots--hft).

### Subscribe

```ts
// Import module
import { SubscriptionClient, WebSocketTransport } from "@bloxwap/hyperliquid";

// Set up client with transport
const transport = new WebSocketTransport();
const subs = new SubscriptionClient({ transport });

// Subscribe to events

// Subscribe to mids for all coins
await subs.allMids((data) => {
  console.log(data);
});

// Subscribe to user's open orders
await subs.openOrders({ user: "0x..." }, (data) => {
  console.log(data);
});

// Subscribe to L2 book snapshot
await subs.l2Book({ coin: "ETH" }, (data) => {
  console.log(data);
});
```

## Documentation

Browse the [SDK documentation](https://bloxwap.github.io/hyperliquid/docs/) for installation, clients, transports, signing, utilities, and guides.

The documentation uses [Fumadocs](https://www.fumadocs.dev/) and is hosted on GitHub Pages. Its Markdown source lives in [`apps/docs/content/docs/`](apps/docs/content/docs/README.md), and the published npm package README lives in [`packages/hyperliquid/README.md`](packages/hyperliquid/README.md).

## Development

This repository is a Bun workspace with one install and one root `bun.lock`:

| Workspace | Purpose |
| --- | --- |
| [`packages/hyperliquid`](packages/hyperliquid/README.md) | Published `@bloxwap/hyperliquid` SDK, source, tests, and package tooling |
| [`apps/docs`](apps/docs/README.md) | Fumadocs application, Markdown content, and GitHub Pages export |

The root package is private and coordinates development. The SDK builds to `packages/hyperliquid/dist`; the docs app exports static files to `apps/docs/out`. Only the SDK's generated package is published to npm.

Run these commands from the repository root:

```sh
bun install --frozen-lockfile
bun run check
bun run test:offline
bun run build
```

Type-checking and declaration emit use [tsrs](https://github.com/oxc-project/tsrs), the Rust port of the TypeScript 7 compiler, which ships native binaries for macOS arm64 and Linux x64/arm64. On other platforms, or to compare against TypeScript 5, run `bun run typecheck:tsc` and build with `HL_TSC=tsc bun run build`. TypeScript 5.9 stays installed for the build's JS-API tooling and for the published-consumer check.

To develop the documentation, run `bun run docs:dev` and open `http://localhost:3901`. See the [documentation app guide](apps/docs/README.md) for content checks, production builds, and GitHub Pages deployment.

Coverage target is 100% line, branch, and function coverage.

## Security

**This SDK handles private keys and wallet operations.** Never hardcode private keys in source or commit them to git. Load them from environment variables or a secret store (Bun auto-loads a local `.env`, which is gitignored in this repo).

For trading bots, prefer a Hyperliquid agent wallet (API wallet) over the master account key: an agent key can trade but cannot withdraw, and it can be revoked without rotating the master key.

See [Signing](https://bloxwap.github.io/hyperliquid/docs/signing/) for how wallets, signatures, and nonces work.

## License

[MIT](LICENSE)
