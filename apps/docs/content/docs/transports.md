---

title: Connect to Hyperliquid
description: Configure HTTP and WebSocket transports, rate limits, retries, and connection lifecycle.
---

# Connect to Hyperliquid

Every [client](clients.md) reaches Hyperliquid through a transport. Two core transports are built in —
[`HttpTransport`](#http) and [`WebSocketTransport`](#websocket) — and both expose the same request API, so switching
between them is a one-line change. Higher-level wrappers — [`InfoCacheTransport`](clients.md#caching-slow-changing-metadata),
[`SplitTransport`](#splittransport), [`HedgedTransport`](#hedgedtransport), and
[`MultiWebSocketTransport`](#multiwebsockettransport) — compose over them for caching, endpoint routing, tail-latency
hedging, and multi-upstream WebSocket redundancy.

The choice comes down to [subscriptions](clients.md#websocket-subscriptions): live data streams that only
`WebSocketTransport` can open. If you don't need them, `HttpTransport` is the simpler choice.

## Common options

Both transports take the same two options:

- `isTestnet` — connect to the Hyperliquid testnet instead of mainnet. When you pass a known Hyperliquid
  `apiUrl`, `rpcUrl`, or WebSocket `url` and omit the flag, the transport derives it from that host. An explicit flag
  that disagrees with a known host throws. Custom hosts (a proxy or your own node) are not checked.
- `timeout` — abort a request after this many milliseconds (default `10_000`; pass `null` to disable).

```ts
import { HttpTransport, WebSocketTransport } from "@bloxwap/hyperliquid";

const transport = new HttpTransport({ isTestnet: true, timeout: 30_000 });
//                    ^^^^^^^^^^^^^
//                    or `WebSocketTransport`
```

## HTTP

Each request is an independent POST with no connection to keep alive, which suits serverless functions, edge workers,
and unstable networks:

```ts
import { ExchangeClient, HttpTransport, InfoClient } from "@bloxwap/hyperliquid";
import { privateKeyToAccount } from "viem/accounts";

const wallet = privateKeyToAccount("0x...");
const transport = new HttpTransport();

const info = new InfoClient({ transport });
const exchange = new ExchangeClient({ wallet, transport });
//                                            ^^^^^^^^^
//                     A single transport instance can be reused with any client

const mids = await info.allMids();
```

### HTTP endpoints

`HttpTransport` uses two endpoints, both defaulting to Hyperliquid's public URLs (set `isTestnet` to send requests to
the testnet URL):

- `apiUrl` — info and exchange requests. Default: `https://api.hyperliquid.xyz`.
- `rpcUrl` — [explorer](https://app.hyperliquid.xyz/explorer) requests. Default: `https://rpc.hyperliquid.xyz`.

Override either to run against your [own node](https://github.com/hyperliquid-dex/node) or a proxy:

```ts
import { HttpTransport } from "@bloxwap/hyperliquid";

const transport = new HttpTransport({
  apiUrl: "https://custom-api.example.com",
  rpcUrl: "https://custom-rpc.example.com",
});
```

### Fetch options

`fetchOptions` is merged into every request the transport sends, so you can set any
[`RequestInit`](https://developer.mozilla.org/en-US/docs/Web/API/RequestInit) field (except `body` and `method`) — extra
headers, `credentials`, `cache`, and the like:

```ts
import { HttpTransport } from "@bloxwap/hyperliquid";

const transport = new HttpTransport({
  fetchOptions: {
    headers: { "X-Custom-Header": "value" },
  },
});
```

### Exchange timeout

`timeout` covers every request, so a hung `/exchange` POST blocks an order for the full duration. `exchangeTimeout`
gives the exchange endpoint its own — usually shorter — deadline, while info and explorer requests keep the global
one:

```ts
import { HttpTransport } from "@bloxwap/hyperliquid";

const transport = new HttpTransport({
  timeout: 10_000, // info and explorer requests
  exchangeTimeout: 5_000, // order placement, cancels, transfers
});
```

Pass `null` to disable the timeout for exchange requests only. Like `timeout`, the field is mutable on the instance.

### Connection warm-up

`transport.warmup({ endpoint?, signal? })` sends a lightweight `HEAD` request to pre-establish DNS, TCP, and TLS during
idle time ahead of the first real call (`endpoint` defaults to `"info"`, and accepts `"info" | "exchange" | "explorer"`).
Any HTTP response status (including `404` or `405`) counts as success; only network errors, timeouts, or aborts reject
with `HttpRequestError`. Connection reuse depends on the runtime and server.

```ts
import { HttpTransport } from "@bloxwap/hyperliquid";

const transport = new HttpTransport();
await transport.warmup({ endpoint: "exchange" });
```

### Response size limits and redirects

- **Redirects are refused by default.** Every `request()` and `warmup()` call sets `redirect: "error"` so a
  misconfigured proxy or compromised endpoint cannot redirect signed requests to another host.
- **Bounded response streaming.** 2xx JSON bodies are streamed up to `maxResponseBytes` (default `33_554_432`, 32 MiB)
  and non-2xx error bodies up to 16 KiB, aborting oversized responses or transparent gzip bombs before they exhaust
  memory. Pass `maxResponseBytes` to raise or tighten the 2xx cap.

### Rate limiting

Hyperliquid budgets REST requests at **1200 weight per minute per IP**; going over yields HTTP 429, and repeated
violations get the IP banned. An exchange request costs `1 + floor(batchLength / 40)` — unbatched actions cost 1, a
batch of 40–79 orders (or cancels) costs 2, 80–119 costs 3. Info endpoints cost 2–60 weight and explorer requests 40
(see [Rate limits](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/rate-limits-and-user-limits) for the full table).

`rateLimit` opts `HttpTransport` into a client-side token bucket paced to that budget: every request acquires its
weight before sending and **waits** while the bucket is empty instead of failing with a 429 after the fact:

```ts
import { HttpTransport, sharedHttpRateLimiter, TokenBucketRateLimiter } from "@bloxwap/hyperliquid";

// One process-wide 1200/minute bucket for this API host. A second transport with
// `rateLimit: true` (or the same defaults) draws from that same bucket.
const transport = new HttpTransport({
  rateLimit: { capacity: 1200, refillPerMinute: 1200 }, // the defaults, shown for clarity
});

// Share an explicit limiter — a private slice, several hosts on one IP, or a virtual clock.
const limiter = new TokenBucketRateLimiter(1200, 1200);
const proxied = new HttpTransport({ apiUrl: "https://proxy.example", rateLimit: limiter });

// The same instance `rateLimit: true` uses for the official mainnet API.
const mainnet = sharedHttpRateLimiter("https://api.hyperliquid.xyz");
```

The limiter bills the documented weights:

| Request                                                                                                      | Weight                        |
| ------------------------------------------------------------------------------------------------------------ | ----------------------------- |
| `info`: `l2Book`, `allMids`, `clearinghouseState`, `orderStatus`, `spotClearinghouseState`, `exchangeStatus` | 2                             |
| `info`: any other documented request                                                                         | 20                            |
| `info`: `userRole`                                                                                           | 60                            |
| `explorer`                                                                                                   | 40                            |
| `exchange`                                                                                                   | `1 + floor(batchLength / 40)` |

The exchange batch length is the longest array found anywhere in the action at any depth, unwrapping multi-sig
actions (the batch lives inside `action.payload.action`; the wrapper's `signatures` array is auth material, never
billed). That covers the documented batch keys (`orders`/`cancels`/`modifies`) and also bills deployer arrays
(`spotDeploy` genesis tuples, `perpDeploy` setter lists) and any future batch action — the docs define
`batch_length` as "the length of the array in the action" without closing the set, and over-billing is the safe
side. Arrays shorter than 40 entries (fixed tuples), `twapOrder`'s single `twap` object, and
`convertToMultiSigUser`'s wire-stringified `signers` keep the minimum weight of 1.

Response-size surcharges can only be known once the response arrives, so they are debited from the bucket **after**
the response: 1 extra weight per 20 returned items on the documented list endpoints (`recentTrades`, `userFills`,
`historicalOrders`, …), per 60 on `candleSnapshot`, and per returned block on explorer `blockList`. Later requests
then wait off the real cost rather than the estimate the request was sent with. Two caveats: the official docs warn
that older `blockList` blocks "may be weighted more heavily" server-side, so the +1-per-block debit is exact only
for recent blocks; and the item-count rule is an interpretation — the docs do not say whether the count is exactly
the top-level response array length (what the limiter bills) nor whether partial chunks round up or down (the
limiter rounds up). Both are settled client-side as deliberate conservative over-estimates; only the server-side
truth remains outstanding ([issue #49](https://github.com/bloxwap/hyperliquid/issues/49)).

- The wait happens before the request timeout is armed, so throttling never trips `timeout` / `exchangeTimeout`;
  aborting the request's signal cancels the wait instead — an aborted request never reaches the wire.
- A request that fails after the wait — even with HTTP 429 — keeps its pre-send weight debit (no refund): the
  server bills attempts, its own accounting of failed requests is undocumented, and keeping the debit is the
  conservative reading.
- The limiter is off by default; without `rateLimit` the transport never delays a request client-side.

The 1200 weight/minute budget is **per IP**, not per client. With the default budget and the platform clock, every
`HttpTransport` aimed at the same API host in this process shares one bucket (`sharedHttpRateLimiter`, keyed by
hostname and a non-default port), so an info client and an exchange client cannot each spend a full budget. Mainnet
and testnet are different hosts and keep separate buckets, because they are different servers. A custom capacity
stays private to the instance unless you set `shared: true` or pass a `TokenBucketRateLimiter`. A private bucket
does not see other transports. Set `shared: false` to keep a private bucket even at 1200 — a process that egresses
from several IPs needs one bucket per IP. A second shared bucket for a host that already has one, with a different
capacity or refill, throws.

The bucket is chosen from `apiUrl` at construction. Explorer requests on that transport debit it too. A custom
`runtime` drives a **private** bucket; the process-wide bucket keeps the platform clock unless you created it with
`sharedHttpRateLimiter(host, { runtime })` and passed that instance in. Other processes and other machines on the
IP still do not coordinate. Treat the limiter as best-effort local throttling, not a guarantee against 429s, and
handle [`HttpRateLimitError`](error-handling.md#httpratelimiterror) (which carries `status` and, when the server
sends a `Retry-After` header, a `retryAfter` hint in seconds) as the backstop.

### Automatic retry on 429

For hands-off 429 handling, opt into `retryOnRateLimit`:

```ts
const transport = new HttpTransport({
  retryOnRateLimit: true, // or { maxRetries: 3, maxDelayMs: 30_000 } — the defaults
});
```

When the server answers 429, the transport waits and retries instead of throwing: if the response carried a
`Retry-After` header it waits exactly that long (plus up to 1 s of jitter to spread herds); otherwise it falls back
to full-jitter exponential backoff. A `Retry-After` longer than `maxDelayMs` surfaces the `HttpRateLimitError`
rather than retrying sooner than the server allowed, and after `maxRetries` attempts the error propagates. The
overall `timeout` / `exchangeTimeout` spans every attempt and wait, caller aborts interrupt the wait, and when
`rateLimit` is also enabled each retry re-debits the bucket (the server bills attempts, not logical requests). The
two options complement each other: the limiter prevents 429s, the retry absorbs the rest. Off by default.

The separate **address-based** limits (requests allowed per user, growing with cumulative trading volume) are what
the [`userRateLimit`](clients.md) info method reports — it has no view of the shared per-IP weight budget either.
Per the official docs, an address gets 1 request per 1 USDC traded cumulatively since inception, on top of an
initial buffer of 10,000 requests; once limited, it is allowed one request every 10 seconds. Sub-accounts count as
separate users, and the limit applies to actions only, not info requests. Cancels get their own cumulative limit of
`min(limit + 100000, limit * 2)`, so hitting the address-based limit still leaves room to cancel open orders.
Batching interacts differently with the two budgets: a batch of `n` orders (or cancels) counts as one request
against the per-IP weight budget but as `n` requests against the address-based one.

Four adjacent rules from the exchange-endpoint and latency docs matter to anyone pacing orders:

- **Open-order limit** — 1000 open orders per user plus one more per 5M USDC of trading volume, capped at 5000
  total. An order placed while the user already has at least 1000 open orders is rejected if it is reduce-only or a
  trigger order.
- **High-congestion throttling** — during high congestion an address is limited to its previous-day maker-share
  percentage of the block space; the maker share is scaled by the asset's fee-tier volume contribution (HIP-3 assets
  under growth mode count less) and computed once per UTC day. Block space carries a constant cost per signature, so
  batching orders or cancels strictly decreases congestion weighting, and during high traffic it helps not to resend
  cancels whose results the API already returned.
- **Stale `expiresAfter`** — an action canceled because its `expiresAfter` timestamp went stale consumes 5x the
  usual address-based rate limit.
- **Mempool prioritization & daily caps** — mempool prioritization (including `f: true` fast cancels and `grouping: { p }`
  write priority fees, which require a ≥ 10 HYPE delegatable balance that agents can top up via `cDeposit2`) only works
  in Standard account abstraction; Unified Account and Portfolio Margin lose mempool prioritization and are capped at
  50,000 user actions per day. Sending any non-trading HyperCore action (outside `noop`, `scheduleCancel`, `cancel`,
  `cancelByCloid`, `order`, `modify`, and `batchModify`) deprioritizes all actions for that account until it commits,
  and an address that directly sends a CoreWriter action is deprioritized in the mempool.

## WebSocket

`WebSocketTransport` opens one connection and reuses it, shaving a little latency off each request and allows using the
subscription API:

```ts
import { SubscriptionClient, WebSocketTransport } from "@bloxwap/hyperliquid";

const transport = new WebSocketTransport();
const subs = new SubscriptionClient({ transport });
//                 ^^^^^^^^^^^^^^^^^^
//                 Unlike other clients, it supports only `WebSocketTransport`

await subs.allMids((data) => {
  console.log(data.mids);
});
// Promise is resolved when the subscription is connected
```

### WebSocket endpoints

Because a WebSocket transport is one open connection, it reaches a single endpoint per instance, unlike `HttpTransport`.
`WebSocketTransport` therefore takes one `url` (default `wss://api.hyperliquid.xyz/ws`) for info, exchange, and
subscriptions; [explorer](https://app.hyperliquid.xyz/explorer) subscriptions need a second transport pointed at
`wss://rpc.hyperliquid.xyz/ws`:

```ts
import { ExplorerClient, WebSocketTransport } from "@bloxwap/hyperliquid";

const transport = new WebSocketTransport({ url: "wss://rpc.hyperliquid.xyz/ws" });
//                                         ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
//                            Default value for `url` is `wss://api.hyperliquid.xyz/ws`.
//                            For explorer subscriptions, you need a separate transport pointed at `wss://rpc.hyperliquid.xyz/ws`.
const explorer = new ExplorerClient({ transport });

await explorer.explorerBlock((data) => {
  console.log(data);
});
```

### Reconnection

`WebSocketTransport` reconnects on its own when the connection drops, through the in-house
`ReconnectingWebSocket` (`packages/hyperliquid/src/transport/websocket/_reconnectingSocket.ts`) — a minimal WebSocket wrapper with
reconnection logic.

Reconnection defaults, tuned for a latency-critical trading connection:

- **Unbounded retries** — `maxRetries: Infinity`. The socket never silently stops reconnecting; the consecutive-failure
  counter resets once a connection stays open for `stableTimeout` (default `3_000` ms).
- **Backoff** — `reconnectionDelay` defaults to exponential backoff `2 ** attempt * 150` ms with equal jitter (half the
  capped delay is fixed, half uniform random), capped at **10 s**. The cap trades a slightly slower recovery after a
  long outage for not hammering an endpoint that is already struggling; pass a custom delay to change it.
- **Routine rotations reconnect immediately** — a clean close (code 1000, e.g. Hyperliquid's `Expired` connection
  rotation) skips the delay on the first retry of a streak and emits no `error` event; only repeated clean closes fall
  back to the backoff.
- **Handshake bound** — `connectionTimeout` (default `10_000` ms) recycles a stuck connection attempt through the same
  retry policy.
- **Closing-slot bound** — `closeTimeout` (default `1_000` ms; set to `null` to wait indefinitely) bounds how long an
  abandoned closing socket may hold its `WebSocketQuota` connection slot while waiting for the underlying `close` event,
  preventing half-open TCP blackholes from exhausting per-IP connection quotas until OS TCP timeouts expire.

Pass `reconnect` to change the retry count, delay, or connection timeout. See `ReconnectingWebSocketOptions` in the
source for the rest. `transport.close()` (or `socket.close()`) terminates permanently — no further reconnection is
attempted afterwards.

```ts
import { WebSocketTransport } from "@bloxwap/hyperliquid";

const transport = new WebSocketTransport({
  reconnect: { maxRetries: 5, reconnectionDelay: 1_000 },
});
```

### Keep-alive

An activity-gated ping/pong watchdog detects a half-open connection — one that looks open but no longer carries
frames — and forces a [reconnect](#reconnection). Any inbound frame resets the idle window so active sockets send zero
redundant pings; once a socket stays silent for `interval`, a ping is sent, and if no pong (or other inbound frame)
arrives within `timeout`, the connection is recycled.

Defaults are `interval: 25_000` and `timeout: 5_000`, so a silent dead feed is detected in at most ~30 s while live
streams spend zero ping quota. The server closes a connection that has been silent for ~60 s, so keep the interval well
below that. Lower values detect a stale feed faster at the cost of more idle ping traffic; raise them on constrained
networks.

```ts
import { WebSocketTransport } from "@bloxwap/hyperliquid";

const transport = new WebSocketTransport({
  keepAlive: { interval: 10_000, timeout: 5_000 },
});
```

### Resubscription

The SDK re-subscribes to every active channel on its own after a [reconnect](#reconnection), so you never restore them
by hand. Delivery pauses while the connection is down and resumes once it's back. Turn that off with
`resubscribe: false`:

```ts
const transport = new WebSocketTransport({ resubscribe: false });
```

If a subscription then fails to re-establish, every subscriber's `onError` callback is invoked and each subscription
handle's `failureSignal` aborts. Handle it as shown under [subscription errors](clients.md#errors).

### Connection state

The transport reduces the connection lifecycle to four states — `connecting`, `connected`, `reconnecting` (down,
retrying), and `disconnected` (permanently terminated by `close()`, or by the reconnection policy giving up). Read the
current one from `transport.connectionState`, and observe transitions on `transport.events`:

```ts
import { WebSocketTransport } from "@bloxwap/hyperliquid";

const transport = new WebSocketTransport();
transport.events.addEventListener("connectionstatechange", (event) => {
  console.log(event.detail); // "connecting" | "connected" | "reconnecting" | "disconnected"
});
```

The event fires once per actual transition. While `reconnecting`, outgoing frames are buffered and subscriptions resume
on their own (see [reconnection](#reconnection) and [resubscription](#resubscription)), so most consumers only need this
to surface connection status or to run their own teardown on `disconnected`.

### WebSocket limits

Hyperliquid scopes every documented WebSocket limit to your **IP address**, not to the connection — two of them say so
in their own text ("across all websocket connections"):

| Limit                                  | Value       | Scope                          |
| -------------------------------------- | ----------- | ------------------------------ |
| Connections                            | 10          | per IP                         |
| New connections                        | 30/minute   | per IP                         |
| Subscriptions                          | 1000        | per IP                         |
| Unique users across user-specific subs | 14          | per IP                         |
| Messages sent to Hyperliquid           | 2000/minute | per IP, across all connections |
| Simultaneous inflight post requests    | 100         | per IP, across all connections |

The unique-user value needs a caveat: the official docs still say **10**, while the server's own refusal message
says 15 (`Cannot track more than 15 total users.`) — and neither number is what the server enforces. A live mainnet
probe found the 15th distinct user refused, so the SDK guards at **14**, one below the message's claim
(`packages/hyperliquid/src/transport/websocket/_quota.ts`). Erring low is the safe direction: refusing one subscription the server might
have taken costs a slot, while admitting one it refuses costs a 10 s request timeout.

Because that scope is the IP and not the socket, every `WebSocketTransport` on a network **shares one budget** by
default, and the subscription and unique-user guards count what the server counts. Two transports no longer admit 2000
subscriptions against a limit of 1000 — the excess is refused locally with a clear
[`WebSocketRequestError`](error-handling.md) instead of by the server, whose refusal carries no echoed request and
therefore surfaces only as a request timeout ten seconds later.

Reservations are released when a subscription is unsubscribed or when its connection is permanently closed, which is
when the server frees them too. Call `transport.close()` on a transport you are done with.

Pass your own `quota` when the default's assumption does not hold — a process behind several egress IPs needs one per
IP, and tests usually want isolation. Pass `rateLimit` to keep the default's [message pacing](#websocket-rate-limiting)
on the replacement; a `WebSocketQuota` constructed without it disables message pacing while retaining connection admission:

```ts
import { WebSocketQuota, WebSocketTransport } from "@bloxwap/hyperliquid";

const transport = new WebSocketTransport({ quota: new WebSocketQuota({ rateLimit: {} }) });
```

### WebSocket rate limiting

Outbound messages are **paced by default**: the shared quota runs a token bucket sized to the server's budget (capacity
2000, refilling 2000/minute), because the default transport is exactly the one that trips the limit — one reconnect
re-subscribes every held subscription at once, so 1000 subscriptions spend half the minute's budget instantly, and a
flapping socket repeats the burst until the server refuses.

Pacing only ever delays `subscribe` and `unsubscribe` frames. **`post` requests and keep-alive pings never wait**: the
SDK's default ordered dispatch policy fixes an exchange action's wire order by reaching the socket synchronously (the
exchange itself only requires each nonce to be unused and within the signer's 100-highest window; see
[bounded dispatch](clients.md#bounded-dispatch-for-remote-signing)), and delaying the keep-alive watchdog is how a
half-open connection goes unnoticed. Both still _debit_ the budget, so a
burst of orders correctly slows subscription traffic rather than silently overrunning the shared limit.

To opt out of pacing — or to resize the bucket — pass your own `quota`; constructed without `rateLimit`, it keeps the
subscription, unique-user and connection guards but never delays an outbound frame client-side:

```ts
import { WebSocketQuota, WebSocketTransport } from "@bloxwap/hyperliquid";

// No message pacing; connection admission still applies.
const transport = new WebSocketTransport({ quota: new WebSocketQuota() });

// Or keep pacing with a custom burst size and refill rate.
const paced = new WebSocketTransport({
  quota: new WebSocketQuota({ rateLimit: { capacity: 1000, refillPerMinute: 2000 } }),
});
```

As with [HTTP rate limiting](#rate-limiting), the budget is client-side bookkeeping: other processes, other machines
behind the same IP, and traffic the SDK cannot see all draw on the same server-side bucket.

### WebSocket connection limits

The shared quota admits at most **10 connecting/open/closing sockets** and **30 new connection attempts in
any rolling 60 seconds**, including initial handshakes, failures and reconnects. Excess attempts wait in FIFO order;
closing a waiting transport cancels its admission. A socket reservation is released when the underlying socket closes,
so reconnecting while the old socket is still closing cannot temporarily exceed the connection cap.

These settings apply independently of message pacing. Configure `maxConnections` and
`maxConnectionAttemptsPerMinute` on an explicit `WebSocketQuota`; set either to `null` to disable that guard.
Each quota coordinates only transports in the current process. Separate processes and other hosts behind the same IP
must coordinate externally or choose lower limits to leave room for one another. Connected order/post dispatch is
unchanged; the connection gate only delays creation of sockets.

## Multi-upstream and caching transports

The SDK also exports composable transports from `@bloxwap/hyperliquid` and `@bloxwap/hyperliquid/transport` for
caching, routing, hedging, and multi-upstream WebSocket redundancy. For local HyperCore read transports
(`FreshInfoTransport` and `HyperCoreNodeTransport` from `@bloxwap/hyperliquid/core`), see the
[HyperCore read guide](https://github.com/bloxwap/hyperliquid/blob/main/docs/hypercore-reads.md).

### `InfoCacheTransport`

Wraps any `IRequestTransport` (HTTP or WebSocket) to cache an allowlist of slow-changing metadata `info` endpoints
(`meta`, `spotMeta`, `allPerpMetas`, `perpDexs`, `marginTable`, `tokenDetails`, `outcomeMeta`, `outcomeTemplates`) and
optionally coalesce identical in-flight `info` calls. See
[Caching slow-changing metadata](clients.md#caching-slow-changing-metadata) for full configuration and examples.

### `SplitTransport`

Routes `info`, `exchange`, and `explorer` requests across separate transports, with optional per-`info`-type overrides
(`infoByType`) and optional error fallback (`fallbackOnError: true`, default `false`). All configured transports must
agree on `isTestnet`.

```ts
import { HttpTransport, SplitTransport, WebSocketTransport } from "@bloxwap/hyperliquid";

const native = new HttpTransport();
const edge = new HttpTransport({ apiUrl: "https://edge-relay.example.com" });
const ws = new WebSocketTransport();

const transport = new SplitTransport({
  info: native,
  infoByType: { allMids: edge, l2Book: edge, metaAndAssetCtxs: edge },
  fallbackOnError: true,
  exchange: ws,
  explorer: native,
});
```

### `HedgedTransport`

Wraps two or more named `IRequestTransport` upstreams with EWMA latency ranking (`ewmaAlpha: 0.25`), circuit breaking
(`failureThreshold: 3`, `cooldownMs: 5_000`), and adaptive tail-latency hedging for reads (`hedgeDelayMs: "adaptive"`,
clamped between `minHedgeDelayMs: 20` and `maxHedgeDelayMs: 250`, `initialHedgeDelayMs: 75`, `hedgeFactor: 1.5`,
`maxHedges: 1`). Each upstream can scope `endpoints` and `infoTypes` for partial providers. For `exchange` writes,
`exchangePolicy` defaults to `"primary"` (single highest-ranked healthy upstream, never duplicated); `"race"` submits
the same pre-signed fixed-nonce payload to up to `1 + maxHedges` upstreams concurrently.

### `MultiWebSocketTransport`

Subscribes across two or more named `ISubscriptionTransport` upstreams simultaneously:

- **`"auto"` (default)** — runs active-active racing on monotonic/keyed channels (`l2Book`, `bbo`, `trades`,
  `orderUpdates`, `userFills`, or any channel matched by a custom `dedup` extractor), dropping slower duplicates and
  stale updates, and runs zero-gap hot-standby on unversioned snapshot channels (`allMids`, `fastAssetCtxs`,
  `assetCtxs`, etc.), cutting over immediately on error or after `stallTimeoutMs` of silence (default `3_000` ms).
- **`"race"`** / **`"standby"`** — forces active-active racing or hot-standby across every channel.

## Injectable runtimes

Both transports run on the platform by default: the global `fetch` and `WebSocket`, `Date.now`, `performance.now`,
`setTimeout`, and `Math.random`. Each of these can be replaced per transport, without touching the globals, which is
how tests exercise timeouts, retries, and reconnects deterministically and in isolation from one another.

- `HttpTransport` accepts `fetch`.
- `WebSocketTransport` (and `ReconnectingWebSocket`) accept `webSocketFactory`.
- Both, plus `WebSocketQuota`, `InfoCacheTransport`, `HedgedTransport`, `MultiWebSocketTransport`, and
  `TokenBucketRateLimiter`, accept `runtime`: any subset of `now`, `monotonicNow`,
  `setTimeout`, `clearTimeout`, `setInterval`, `clearInterval`, and `random`. Omitted members fall back to the
  platform, and the result is resolved once at construction, not per request.

The `Runtime` and `TimerHandle` types and `systemRuntime` are exported from `@bloxwap/hyperliquid/transport/runtime`
(and the `@bloxwap/hyperliquid/transport` barrel). Runtime methods keep their receiver, so a stateful fake clock can be
passed directly. A minimal one is enough to drive a 429 retry without sleeping:

```ts
import { expect, test } from "bun:test";
import { HttpTransport } from "@bloxwap/hyperliquid";
import type { Runtime, TimerHandle } from "@bloxwap/hyperliquid/transport/runtime";

/** Timers fire only when the test advances the clock. */
class FakeClock implements Runtime {
  elapsed = 0;
  private timers = new Map<number, { due: number; callback: () => void }>();
  private nextId = 0;
  now = () => 1_700_000_000_000 + this.elapsed;
  monotonicNow = () => this.elapsed;
  random = () => 0; // no jitter
  setTimeout = (callback: () => void, ms: number): TimerHandle => {
    this.timers.set(++this.nextId, { due: this.elapsed + ms, callback });
    return this.nextId;
  };
  clearTimeout = (handle: TimerHandle | undefined) => void this.timers.delete(handle as number);
  setInterval = this.setTimeout; // not needed by HttpTransport
  clearInterval = this.clearTimeout;
  advance(ms: number) {
    this.elapsed += ms;
    for (const [id, timer] of [...this.timers].sort((a, b) => a[1].due - b[1].due)) {
      if (timer.due > this.elapsed) break;
      this.timers.delete(id);
      timer.callback();
    }
  }
}

test("retries a 429 after Retry-After", async () => {
  const clock = new FakeClock();
  let calls = 0;
  const transport = new HttpTransport({
    runtime: clock,
    retryOnRateLimit: true,
    fetch: async () =>
      ++calls === 1
        ? new Response("", { status: 429, headers: { "Retry-After": "2" } })
        : Response.json({ BTC: "30000" }),
  });

  const pending = transport.request("info", { type: "allMids" });
  await new Promise((resolve) => setImmediate(resolve)); // let the first attempt settle
  clock.advance(1_999);
  expect(calls).toBe(1); // still waiting out the server's 2 s
  clock.advance(1);
  expect(await pending).toEqual({ BTC: "30000" });
  expect(calls).toBe(2);
});
```

Wall time (`now`) is used only for protocol timestamps: exchange nonces and HTTP-date `Retry-After` headers. Every
elapsed-time decision (request deadlines, rate-limit refills, cache TTLs, connection-attempt windows) reads
`monotonicNow`, so a wall-clock correction neither fires nor stalls them.

Injecting a runtime or factory never forks state that must stay shared:

- A `WebSocketTransport` without an explicit `quota` still uses the per-network shared `WebSocketQuota`, which keeps
  the platform clock. To drive connection and message budgets on a fake clock too, pass
  `quota: new WebSocketQuota({ runtime })`.
- Exchange nonces still come from the process-wide manager keyed by signer and network, on the platform wall clock, so
  HTTP and WebSocket clients for the same signer never collide. To control nonces in a test, pass a `nonceManager`
  function to the `ExchangeClient`.
