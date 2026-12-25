import { expect, test } from "bun:test";
import {
  HedgedTransport,
  HttpTransport,
  MultiWebSocketTransport,
  SubscriptionClient,
  WebSocketQuota,
  WebSocketTransport,
} from "@bloxwap/hyperliquid";
import { createEdgeRelay } from "../../.dev/edge_relay.ts";
import { LoopbackServer } from "../../.dev/perf/_loopbackServer.ts";

test("EdgeRelay subscribes to allMids while HTTP warmup is still pending", async () => {
  const pinned = Promise.withResolvers<void>();
  const upstream = new LoopbackServer({
    onWsMessage(_conn, text) {
      const frame = JSON.parse(text);
      if (frame.method === "subscribe" && frame.subscription.type === "allMids") pinned.resolve();
      return false;
    },
  });
  await upstream.start();
  let overlapped = false;
  const http = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      await pinned.promise;
      overlapped = request.method === "HEAD" && !request.signal.aborted;
      return new Response(null);
    },
  });
  try {
    const relay = await createEdgeRelay({
      port: 0,
      timeoutMs: 5_000,
      upstreams: [{ name: "loopback", apiUrl: http.url.origin, wsUrl: upstream.wsUrl }],
    });
    try {
      expect(overlapped).toBe(true);
    } finally {
      await relay.close();
    }
  } finally {
    pinned.resolve();
    await http.stop(true);
    await upstream.close();
  }
});

/**
 * End-to-end loopback tests for the zero-node EdgeRelay + HedgedTransport + MultiWebSocketTransport
 * over real local TCP/HTTP/WebSocket sockets (zero external network calls).
 */
test("EdgeRelay shares 1 upstream subscription across 20 clients, serves RAM allMids/l2Book, and coalesces /info", async () => {
  const upstream = new LoopbackServer({ autoAnswer: true });
  await upstream.start();

  const relay = await createEdgeRelay({
    port: 0,
    upstreams: [{ name: "loopback", apiUrl: upstream.httpUrl, wsUrl: upstream.wsUrl }],
    prewarmMids: true,
    warmupOnStart: true,
  });

  const clients: WebSocketTransport[] = [];
  try {
    // 1. Push one allMids frame from upstream -> relay materializes it in RAM.
    const upstreamConn = upstream.lastConnection!;
    expect(upstreamConn).toBeDefined();
    upstreamConn.sendText(JSON.stringify({ channel: "allMids", data: { mids: { BTC: "101000.5", ETH: "3500.25" } } }));

    const waitUntil = async (fn: () => boolean, timeoutMs = 2_000): Promise<void> => {
      const deadline = performance.now() + timeoutMs;
      while (!fn() && performance.now() < deadline) {
        await new Promise((r) => setTimeout(r, 10));
      }
    };
    await waitUntil(() => relay.metrics().ramMidsWarm);
    expect(relay.metrics().ramMidsWarm).toBe(true);

    // 2. 10 HTTP POST /info { type: "allMids" } requests hit RAM directly with 0 upstream HTTP calls!
    const http = new HttpTransport({ apiUrl: relay.httpUrl });
    await http.warmup();
    const beforeUpstreamHttp = upstream.httpRequestCount;
    const midsResults = await Promise.all(
      Array.from({ length: 10 }, () => http.request<Record<string, string>>("info", { type: "allMids" })),
    );
    expect(midsResults[0]).toEqual({ BTC: "101000.5", ETH: "3500.25" });
    expect(upstream.httpRequestCount).toBe(beforeUpstreamHttp);
    expect(relay.metrics().httpInfoRamHits).toBe(10);

    // 3. 20 concurrent identical uncached /info calls coalesce into 1 upstream HTTP request!
    const beforeCoalesce = upstream.httpRequestCount;
    upstream.httpDelayMs = 40;
    let metaResults: unknown[];
    try {
      metaResults = await Promise.all(
        Array.from({ length: 20 }, () => http.request("info", { type: "clearinghouseState", user: "0xabc" })),
      );
    } finally {
      upstream.httpDelayMs = 0;
    }
    expect(metaResults.length).toBe(20);
    expect(upstream.httpRequestCount - beforeCoalesce).toBe(1);

    // 4. 20 downstream WebSocket clients subscribing to l2Book:BTC share ONE upstream subscription!
    const subsBefore = upstreamConn.subscribesReceived;
    const receivedByClient: number[] = new Array(20).fill(0);
    for (let i = 0; i < 20; i++) {
      const ws = new WebSocketTransport({
        url: relay.wsUrl,
        quota: new WebSocketQuota(),
        reconnect: { maxRetries: 0 },
      });
      clients.push(ws);
      await ws.ready();
      const subClient = new SubscriptionClient({ transport: ws });
      await subClient.l2Book({ coin: "BTC" }, () => {
        receivedByClient[i]!++;
      });
    }
    // Only 1 upstream subscribe was sent for all 20 downstream clients!
    expect(upstreamConn.subscribesReceived - subsBefore).toBe(1);

    const bookTime = Date.now();
    // Broadcast 1 upstream l2Book frame -> all 20 downstream clients receive it AND RAM l2Book warms!
    upstreamConn.sendText(
      JSON.stringify({
        channel: "l2Book",
        data: {
          coin: "BTC",
          time: bookTime,
          levels: [[{ px: "101000", sz: "2", n: 1 }], [{ px: "101001", sz: "3", n: 1 }]],
        },
      }),
    );
    await waitUntil(() => receivedByClient.every((n) => n >= 1));
    expect(receivedByClient.every((n) => n === 1)).toBe(true);

    // POST /info { type: "l2Book", coin: "BTC" } is now also served straight from edge RAM!
    const beforeBookHttp = upstream.httpRequestCount;
    const book = await http.request<{ coin: string; time: number }>("info", { type: "l2Book", coin: "BTC" });
    expect(book.coin).toBe("BTC");
    expect(book.time).toBe(bookTime);
    expect(upstream.httpRequestCount).toBe(beforeBookHttp);

    // An upstream can deliver an old frame just now. Recent receipt cannot refresh its exchange timestamp.
    let staleReceived = false;
    const staleSub = await new SubscriptionClient({ transport: clients[0] }).l2Book({ coin: "ETH" }, () => {
      staleReceived = true;
    });
    upstreamConn.sendText(
      JSON.stringify({ channel: "l2Book", data: { coin: "ETH", time: Date.now() - 60000, levels: [[], []] } }),
    );
    await waitUntil(() => staleReceived);
    expect(staleReceived).toBe(true);
    const beforeStale = upstream.httpRequestCount;
    await http.request("info", { type: "l2Book", coin: "ETH" });
    expect(upstream.httpRequestCount - beforeStale).toBe(1);
    await staleSub.unsubscribe();

    // 5. POST /exchange passes straight through without caching, and /health + /metrics respond.
    const ex = await http.request<{ status: string }>("exchange", { action: { type: "order" }, nonce: 1 });
    expect(ex.status).toBe("ok");

    const health = (await (await fetch(`${relay.httpUrl}/health`)).json()) as { ok: boolean };
    expect(health.ok).toBe(true);
    const metrics = relay.metrics();
    expect(metrics.downstreamWsClients).toBe(20);
    expect(metrics.wsFanoutRatio).toBeGreaterThanOrEqual(10);
  } finally {
    for (const ws of clients) ws.close();
    await relay.close();
    await upstream.close();
  }
});

test("MultiWebSocketTransport sustains 0 dropped/duplicate frames across upstream A clean rotation and silent blackhole", async () => {
  const upstreamA = new LoopbackServer({ autoAnswer: true });
  const upstreamB = new LoopbackServer({ autoAnswer: true });
  await Promise.all([upstreamA.start(), upstreamB.start()]);

  const wsA = new WebSocketTransport({
    url: upstreamA.wsUrl,
    quota: new WebSocketQuota(),
    keepAlive: { interval: 100, timeout: 100 },
    reconnect: { maxRetries: 0 },
  });
  const wsB = new WebSocketTransport({
    url: upstreamB.wsUrl,
    quota: new WebSocketQuota(),
    keepAlive: { interval: 2_000, timeout: 2_000 },
    reconnect: { maxRetries: 0 },
  });

  try {
    await Promise.all([wsA.ready(), wsB.ready()]);
    const multi = new MultiWebSocketTransport([
      { name: "A", transport: wsA },
      { name: "B", transport: wsB },
    ]);
    const client = new SubscriptionClient({ transport: multi });

    const seenTimes: number[] = [];
    const sub = await client.l2Book({ coin: "BTC" }, (book) => {
      seenTimes.push(book.time);
    });

    // Wait briefly so both A and B have confirmed upstream.
    const waitUntil = async (fn: () => boolean, timeoutMs = 2_000): Promise<void> => {
      const deadline = performance.now() + timeoutMs;
      while (!fn() && performance.now() < deadline) {
        await new Promise((r) => setTimeout(r, 10));
      }
    };
    await waitUntil(
      () =>
        (upstreamA.lastConnection?.subscribesReceived ?? 0) >= 1 &&
        (upstreamB.lastConnection?.subscribesReceived ?? 0) >= 1,
    );

    const connA = upstreamA.lastConnection!;
    const connB = upstreamB.lastConnection!;

    // Frame 1 on both A and B -> delivered exactly ONCE!
    const frame = (time: number): string =>
      JSON.stringify({ channel: "l2Book", data: { coin: "BTC", time, levels: [[], []] } });
    connA.sendText(frame(1001));
    connB.sendText(frame(1001));
    await waitUntil(() => seenTimes.length >= 1);

    // Silently blackhole upstream A right before Frames 2 & 3 -> upstream B delivers with 0 ms gap!
    connA.blackhole();
    connB.sendText(frame(1002));
    connB.sendText(frame(1003));
    await waitUntil(() => seenTimes.length >= 3);

    expect(seenTimes).toEqual([1001, 1002, 1003]);
    expect(sub.failureSignal?.aborted).toBe(false);
    await sub.unsubscribe();
  } finally {
    wsA.close();
    wsB.close();
    await Promise.all([upstreamA.close(), upstreamB.close()]);
  }
});

test("HedgedTransport recovers cleanly across two live loopback HTTP upstreams when one hits 429 storm", async () => {
  const throttled = new LoopbackServer({
    http429: { failAttempts: 10, retryAfterSeconds: 5, errorBodyBytes: 128 },
  });
  const healthy = new LoopbackServer();
  await Promise.all([throttled.start(), healthy.start()]);

  try {
    const hedged = new HedgedTransport(
      [
        { name: "throttled", transport: new HttpTransport({ apiUrl: throttled.httpUrl }) },
        { name: "healthy", transport: new HttpTransport({ apiUrl: healthy.httpUrl }) },
      ],
      // Disable timer hedging so loopback RTT jitter cannot trigger spurious speculative retries
      // onto the throttled upstream while its circuit is still closed (timer hedging is covered
      // deterministically with FakeRuntime in multiTransport.test.ts).
      { hedgeDelayMs: null, failureThreshold: 2, cooldownMs: 5_000 },
    );

    // First call immediately fails over from throttled (429) to healthy; EWMA ranks healthy #1
    // immediately so calls 2-5 bypass the throttled upstream completely.
    for (let i = 0; i < 5; i++) {
      const mids = await hedged.request<Record<string, string>>("info", { type: "allMids" });
      expect(mids.BTC).toBe("97000.0");
    }

    const stats = hedged.stats();
    expect(stats[0]!.requests).toBe(1);
    expect(stats[0]!.failures).toBe(1);
    expect(stats[1]!.successes).toBe(5);
  } finally {
    await Promise.all([throttled.close(), healthy.close()]);
  }
});
