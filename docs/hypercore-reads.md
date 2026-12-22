# Low-latency HyperCore reads

Use `CoreReader` when an application reads the same markets or accounts repeatedly. It keeps the latest state in memory. For one-off calls, use `InfoClient` with a `FreshInfoTransport` or `HyperCoreNodeTransport`. All three are read-only. No wallet, paid priority, extra HTTP polling, or self-hosted node is required.

## Start a reader

```ts
import { CoreReader, HttpTransport, InfoCacheTransport, WebSocketTransport } from "@bloxwap/hyperliquid";

const socket = new WebSocketTransport();
const info = new InfoCacheTransport(new HttpTransport(), { coalesce: ["l2Book"] });
const reader = await CoreReader.create({
  transport: socket,
  markets: ["BTC", "ETH"],
  contexts: true,
  info,
  onError: (error, source) => console.warn(source, error),
});

try {
  const first = await reader.book("BTC", { maxAgeMs: 1500, timeoutMs: 5000 });
  const bid = first.data.levels[0][0];
  console.log(bid?.px, first.time, first.receivedAt, first.source);

  // Synchronous lookups use the existing state.
  console.log(reader.book("ETH"), reader.bbo("BTC"), reader.markPrice("BTC"));
  console.log(reader.perpContext("", 0), reader.spotContext("@107"));

  const next = await reader.book("BTC", { afterTime: first.time, timeoutMs: 3000 });
  console.log(next.data.levels[1][0]?.px);
} finally {
  await reader.close();
  socket.close();
}
```

Use a dedicated socket per upstream and reader. A late listener on an already subscribed incremental feed can miss the initial snapshot. Creation waits for subscription confirmations. Synchronous reads return `undefined` until the relevant data arrives, and may still contain old values if an upstream stalls. Treat returned records as immutable. A reader owns its leases and timers. The caller owns its transports, including when creation fails.

With multiple sockets, the default `startup: "all"` waits for every feed to settle. Use `startup: "first"` to start reading as soon as any one feed confirms all its subscriptions. Slower feeds continue connecting in the background. Both modes reject if every feed fails. For the first usable book, await `reader.book(coin, { maxAgeMs, timeoutMs })` after creation.

When a socket reopens, the reader immediately requests fresh subscriptions and waits for a new depth snapshot before applying diffs. The transport controls connection backoff. A 500 ms retry remains for decoding and subscription failures and as a fallback for custom transports that omit the open event.

| Accessor                                                              | Feed and behavior                                                                                                                                                                                                                                          |
| --------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `book(coin)`                                                          | Up to 20 bid and ask levels. `l2` diffs remove indexes from the previous book before replacing levels by price. An updated level can lack `n`.                                                                                                             |
| `bbo(coin)`                                                           | Best bid and offer. No message is required for an unchanged quote.                                                                                                                                                                                         |
| `prices(coin)`, `markPrice(coin)`, `midPrice(coin)`                   | `fastAssetCtxs` patches. An omitted price is unchanged. A null mid means no mid. Set `prices: false` to disable.                                                                                                                                           |
| `perpContext(dex, index)`, `spotContext(coin)`                        | Enable `contexts: true` for `pac` and `sac`. Perp indexes follow the DEX universe. The main DEX uses the empty string. Standalone `SubscriptionClient.pac()` and `.sac()` deliver decoded patches.                                                         |
| `account(user)`, `positions(user)`, `openOrders(user)`, `fills(user)` | Set `users` to the addresses to follow. Main-DEX account and orders, plus up to 2,000 recent unique fills per user. For immediate order status changes, set `orderUpdates: true` on a dedicated socket for one user. That channel lacks a user identifier. |

`time` is the exchange timestamp when present. `receivedAt` is the local wall time of application. Keep machines synchronized. A locally recent receipt alone cannot prove exchange freshness. Mids, contexts and order snapshots lack a comparable exchange timestamp. For compressed market feeds the reader switches to a live standby after three seconds of channel silence by default (`stallTimeoutMs`). Unversioned account feeds use primary-first failover. The convenience price and position methods return plain values. Use `prices()` and `account()` for their timestamps.

A book read with options returns a promise. The result must satisfy both `time > afterTime` and the requested `maxAgeMs`. Without a bound, any available timestamp qualifies. When the cache misses, the reader watches the stream and can launch one Info request. It estimates the next update from observed intervals and defers the request if that update is expected before the measured request RTT. The first qualifying result cancels the other wait. A deadline or caller `signal` terminates the wait. The default deadline is three seconds. Use the coalescing wrapper above to share identical simultaneous requests.

Set `reconcileMs` to rotate one verification request per interval across books, clearinghouse state and open orders. The default is zero. The reader skips overlapping polls and preserves intervening order updates. A newer HTTP snapshot is kept separately from the incremental chain. Only matching timestamps allow a full Info snapshot to refresh that chain. The public feed has no contiguous sequence number, so some missing updates cannot be detected from timestamps alone. Reconnects, malformed updates and decompression failures invalidate the affected feed. Use the built-in WebSocket transport for automatic connection-state notifications.

## Compare providers

```ts
import { FreshInfoTransport, HttpTransport, InfoClient } from "@bloxwap/hyperliquid";

const reads = new FreshInfoTransport(
  [
    { name: "native", transport: new HttpTransport() },
    { name: "alternate", transport: new HttpTransport({ apiUrl: providerUrl }), infoTypes: ["l2Book"] },
  ],
  {
    maxAgeMs: 1000,
    hedgeDelayMs: 40,
    selectionWindowMs: 8,
    probeEvery: 50,
    probeIntervalMs: 5000,
  },
);
const client = new InfoClient({ transport: reads });
await client.l2Book({ coin: "BTC" });
console.table(reads.stats());
```

Use only trusted upstreams. Each additional request counts against its provider's budget. An allowlist can keep account queries on the primary. The router learns separately by request type, coin and DEX. It measures delivery age for `l2Book`, `clearinghouseState` and `exchangeStatus`. Other reads use round-trip time. Slow primaries trigger one backup, with sequential failover on errors. A nonzero selection window compares already running responses and may add that much delay. Zero returns the first qualifying response. Optional probes rotate through alternatives and let losing arms finish to collect measurements. Counts are cumulative and percentiles use the last 256 measurements.

For WebSockets, pass separate `backups: [{ name, transport }]` to the reader. Each connection maintains an independent book. Never interleave position-based diffs across providers. Reader watermarks prevent timestamped state moving backwards when a provider drops. Use `reader.race.stats()` to compare arrival times. For an independent continuous benchmark, run these commands from `packages/hyperliquid`.

```sh
# Supply HL_AB_B_WS through the environment. HL_AB_A_WS defaults to mainnet.
HL_COIN=BTC bun run core:benchmark
bun run .dev/provider_ab.ts --b-url "$PROVIDER_URL" --types l2Book --coins BTC,ETH
```

The first command matches BBO events by coin, timestamp, price, size and count on one machine. It reports every ten seconds. A win means first observation, including updates that only one provider delivered. Check observation counts alongside lag. The second command compares paired Info requests. Repeat in candidate regions before choosing a deployment location.

## Check connection setup locally

Run `bun .dev/perf/core_connectivity.ts` from `packages/hyperliquid` or use `node --experimental-transform-types .dev/perf/core_connectivity.ts` on Node 24. This offline benchmark measures time from socket rotation to a newer snapshot and time from startup to a usable book with a simulated 150 ms backup delay. The server sends a snapshot immediately upon subscription. Live results also depend on network latency and the upstream update cadence.

The benchmark also counts TCP connections for a `HEAD` followed by a read and for two sequential reads. `HttpTransport.warmup()` can start DNS and TLS work during idle time, but the runtime may close the socket after `HEAD`. When a read is already needed, send it directly. Reuse the transport for subsequent reads. The edge relay starts its HTTP warmup and `allMids` subscription concurrently.

## Regional book relay

The optional Bun service exposes public books only. Use the same secret in `HL_RELAY_TOKEN` on the origin and replica. The default listener is loopback. For cross-machine deployment use a private network and TLS termination with streaming enabled, and restrict client access. Run these commands in separate processes from `packages/hyperliquid`.

```sh
HL_MARKETS=BTC,ETH PORT=8788 bun run core:relay
HL_MARKETS=BTC,ETH PORT=8789 HL_RELAY_ORIGIN=http://127.0.0.1:8788 bun run core:relay
```

The first authorized request for a configured market starts a persistent shared subscription. The service uses `relay.respondWhenReady(coin, { signal })` to hold a cold or stale request for up to three seconds. It allows up to 256 pending requests per market. On timeout or overflow it returns 503. Retry with backoff. Use `relay.respond(coin)` for an immediate response when embedding the relay.

Only allowlisted markets are retained. New consumers receive a snapshot followed by indexed binary changes. Slow consumers disconnect and must request a new snapshot. Every frame identifies its predecessor. A replica retries the origin after a disconnect. Measure direct and relayed delivery in the deployment environment.

```ts
import { regionalBooks } from "@bloxwap/hyperliquid/core";

const response = await fetch("http://127.0.0.1:8789/books/BTC", {
  headers: { Authorization: "Bearer " + token },
  signal,
});
for await (const book of regionalBooks("BTC", response)) {
  reader.ingestBook("regional", book);
}
```

Only ingest trusted, same-network, unaggregated snapshots. The binary protocol is internal to the relay. It preserves absent counts and does not implement Hyperliquid's public WebSocket protocol. The existing `bun run edge:relay` remains a separate development proxy. Its RAM book cache checks both source and receipt age.

## Local HyperCore node

Hyperliquid recommends [Tokyo for node latency](https://github.com/hyperliquid-dex/node). Run the reader near the node and benchmark local lag. The optional adapter defaults to the node's local HTTP Info server. Unsupported, failed or stale requests go to the explicit fallback. Omit it to keep requests local. The adapter checks `exchangeStatus` on demand and reuses a healthy timestamp for up to `maxAgeMs`. It never routes a file snapshot request. Keep the node's own Info endpoint private.

```ts
import { HyperCoreNodeTransport, HttpTransport, InfoClient, NodeBookFeed } from "@bloxwap/hyperliquid";

const books = new NodeBookFeed((frame) => reader.ingestBook("node", frame));
const transport = new HyperCoreNodeTransport({ books, fallback: new HttpTransport(), maxAgeMs: 1000 });
const local = new InfoClient({ transport });
await local.openOrders({ user });
```

The local Info server has no native `l2Book`. The optional Rust companion in [packages/core-book](../packages/core-book) reconstructs aggregated price levels without floating point. It requires a height-tagged `l4Snapshots` file with `includeUsers: false` and `includeTriggerOrders: false`, and matching complete batches from `--write-order-statuses --write-raw-book-diffs --batch-by-block --disable-output-file-buffering`. Use the [node's file snapshot API](https://github.com/hyperliquid-dex/node#evm-and-info-servers) locally, with `includeHeightInOutput: true`. Buffer both streams before requesting the snapshot so the next height is available. Per-event files from `--stream-with-block-info` require grouping by completed block first.

```sh
# From the repository root. Inputs can be ordered replay files or live named pipes.
cargo build --release --locked --manifest-path packages/core-book/Cargo.toml
packages/core-book/target/release/hypercore-book snapshot.json BTC statuses.jsonl < diffs.jsonl
```

The executable reads one market, joins status and diff batches by height and time, and writes one JSON line per block. Supply a continuous stream on each input across hourly log rotations. Missing heights, unknown orders or size disagreements stop the process. Restart from a new snapshot. No queue ordering is inferred within a price level. Connect the process's stdout to `await books.consume(child.stdout)` with a Node child process. A gap, malformed frame or stream end invalidates its cache. Validate node schema compatibility and compare snapshots periodically before relying on a deployment.

## Optional estimates and gossip monitoring

Keep [uncommitted transaction inputs](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/optimizing-latency) separate from confirmed state. With `split_client_blocks` enabled on the node and its upstream path, pass each fresh decoded [timestamp and transaction pair](https://www.quicknode.com/docs/hyperliquid/datasets/mempool-txs) to the estimator.

```ts
reader.speculative.observeTransaction(record, (assetId) => symbols.get(assetId));
const estimate = reader.speculative.book("BTC");
const observed = reader.confirmed.book("BTC");
console.log(estimate?.confirmed, observed?.time, reader.speculative.stats());
```

The estimator rejects timestamps more than one second from the local clock, deduplicates transaction hashes and models simple non-reduce-only ALO additions on visible depth. Use `observeAction` for a single decoded action or `observe` for a known signed size change at one level. Estimates expire after one second by default. They are discarded on a new confirmed book or reset. Accuracy compares affected sizes with the next observed book. It cannot prove that a particular order executed. Matching, margin checks, queue position and unknown cancellations are outside this model. Never replay historical input into a live estimator.

```ts
import { GossipPriorityMonitor, NodeBookFeed } from "@bloxwap/hyperliquid";

const monitor = new GossipPriorityMonitor(publicInfoTransport, nodePublicIp);
await monitor.refresh();
const feed = new NodeBookFeed((frame) => monitor.record(frame.time));
console.log(monitor.stats());
```

Refresh during each [gossip auction period](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/priority-fees). The monitor ignores blocks outside its observed window. It compares delivery ages by winning slot with the unprioritized baseline and reports auction prices. These are observational differences. No bid is placed.
