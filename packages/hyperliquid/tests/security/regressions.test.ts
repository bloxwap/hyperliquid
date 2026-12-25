/**
 * Security regression tests for TypeScript SDK and EdgeRelay fixes.
 * @module
 */

import { describe, expect, test } from "bun:test";
import { deflateRawSync } from "node:zlib";
import * as v from "valibot";
import {
  HttpRequestError,
  HttpTransport,
  HyperliquidError,
  type IRequestTransport,
  type ISubscription,
  type ISubscriptionTransport,
  MultiWebSocketTransport,
  TransportError,
} from "@bloxwap/hyperliquid";
import { cloidFromInt, order, prepareRequest, submitPrepared } from "@bloxwap/hyperliquid/api/exchange";
import {
  CoreReader,
  HyperCoreNodeTransport,
  NodeBookFeed,
  RegionalBookRelay,
  regionalBooks,
} from "@bloxwap/hyperliquid/core";
import {
  AbstractWalletError,
  CanonicalizeError,
  canonicalize,
  createL1ActionHash,
  getWalletAddress,
  signMultiSigL1,
  signMultiSigUserSigned,
} from "@bloxwap/hyperliquid/signing";
import { FormatError, formatPrice, formatSize, SymbolConverter } from "@bloxwap/hyperliquid/utils";
import { privateKeyToAccount } from "viem/accounts";
import { createEdgeRelay } from "../../.dev/edge_relay.ts";
import { encodeWsFrame, LoopbackServer } from "../../.dev/perf/_loopbackServer.ts";
import { collectPagesConcurrently } from "../../src/api/info/_methods/_base/_pagination.ts";
import {
  _setForceStreamDecompressForTests,
  decompressJson,
  decompressJsonSync,
  MAX_DECOMPRESSED_BYTES,
} from "../../src/api/subscription/_methods/_base/_decompress.ts";
import { fastAssetCtxs } from "../../src/api/subscription/_methods/fastAssetCtxs.ts";
import { applyL2Diff, project, snapshot } from "../../src/core/book.ts";
import { createL1AgentDigest, createMultiSigDigest, parseHexChainId } from "../../src/signing/_fastDigest.ts";
import { encode, MsgpackWriter } from "../../src/signing/_msgpack.ts";
import { redactSignature } from "../../src/transport/_redact.ts";
import { exchangeWeight } from "../../src/transport/_wire.ts";
import { isSubset, normalize, normalizedEquals, specificity } from "../../src/transport/websocket/_id.ts";
import { toDecimal, toFixed } from "../../src/utils/_decimal.ts";
import { FakeRuntime } from "../_fakeRuntime.ts";

const ANVIL_WALLET = privateKeyToAccount("0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80");

function compressBase64(text: string): string {
  return deflateRawSync(Buffer.from(text, "utf8")).toString("base64");
}

// =============================================================================
// 1. Decompression bomb caps, scratch ceiling & non-Buffer async race
// =============================================================================

describe("Security: _decompress raw-DEFLATE bomb & async base64 race", () => {
  test("sync and stream decompressors reject raw-DEFLATE bombs exceeding MAX_DECOMPRESSED_BYTES", async () => {
    const hugeJson = JSON.stringify("A".repeat(MAX_DECOMPRESSED_BYTES + 256 * 1024));
    const bombB64 = compressBase64(hugeJson);
    expect(bombB64.length).toBeLessThan(128 * 1024);

    // Sync node:zlib path enforces maxOutputLength natively.
    expect(() => decompressJsonSync(bombB64)).toThrow();

    // Stream DecompressionStream path rejects immediately and cancels reader.
    _setForceStreamDecompressForTests(true);
    try {
      await expect(decompressJson(bombB64)).rejects.toThrow("Decompressed payload exceeds safety limit");
      // Also test tight limit hitting on first chunk.
      const small = compressBase64(JSON.stringify({ hello: "world-exceeds-10" }));
      await expect(decompressJson(small, 10)).rejects.toThrow("Decompressed payload exceeds safety limit");
      // Multi-chunk valid frame larger than 4 MiB retained scratch ceiling succeeds without growing scratch.
      const bigValid = compressBase64(JSON.stringify("B".repeat(4 * 1024 * 1024 + 1024)));
      const decoded = await decompressJson<string>(bigValid);
      expect(decoded.length).toBe(4 * 1024 * 1024 + 1024);
    } finally {
      _setForceStreamDecompressForTests(false);
    }
  });

  test("concurrent non-Buffer decodeBase64 + DecompressionStream calls do not corrupt each other", async () => {
    const payloadA = compressBase64(JSON.stringify({ feed: "A", data: "a".repeat(32_768) }));
    const payloadB = compressBase64(JSON.stringify({ feed: "B", data: "b".repeat(32_768) }));

    const origBuffer = (globalThis as { Buffer?: unknown }).Buffer;
    _setForceStreamDecompressForTests(true);
    try {
      (globalThis as { Buffer?: unknown }).Buffer = undefined;
      const [resA, resB] = await Promise.all([
        decompressJson<{ feed: string; data: string }>(payloadA),
        decompressJson<{ feed: string; data: string }>(payloadB),
      ]);
      expect(resA.feed).toBe("A");
      expect(resA.data.length).toBe(32_768);
      expect(resB.feed).toBe("B");
      expect(resB.data.length).toBe(32_768);
    } finally {
      (globalThis as { Buffer?: unknown }).Buffer = origBuffer;
      _setForceStreamDecompressForTests(false);
    }
  });

  test("rejects non-safe-integer maxBytes on sync/stream paths and rejects invalid base64 padding without Buffer", async () => {
    const validB64 = compressBase64(JSON.stringify({ ok: true }));
    for (const badMax of [Number.NaN, -1, 1.5, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY]) {
      expect(() => decompressJsonSync(validB64, badMax)).toThrow(RangeError);
    }
    _setForceStreamDecompressForTests(true);
    try {
      for (const badMax of [Number.NaN, -1, 1.5, Number.POSITIVE_INFINITY]) {
        await expect(decompressJson(validB64, badMax)).rejects.toThrow(RangeError);
      }

      const origBuffer = (globalThis as { Buffer?: unknown }).Buffer;
      try {
        (globalThis as { Buffer?: unknown }).Buffer = undefined;
        for (const badB64 of ["====", "A=AA", "AA=A", "=AAA"]) {
          await expect(decompressJson(badB64)).rejects.toThrow("Invalid base64");
        }
      } finally {
        (globalThis as { Buffer?: unknown }).Buffer = origBuffer;
      }
    } finally {
      _setForceStreamDecompressForTests(false);
    }
  });
});

// =============================================================================
// 2. HTTP Redirect SSRF & Bounded Response Buffering
// =============================================================================

describe("Security: HttpTransport redirect blocking & bounded response reading", () => {
  test("defaults redirect to error on request() and warmup(), and refuses live 302 redirects", async () => {
    const seenRedirects: (RequestRedirect | undefined)[] = [];
    const mockTransport = new HttpTransport({
      fetch: async (_input, init) => {
        seenRedirects.push(init?.redirect);
        return new Response("{}", { status: 200, headers: { "Content-Type": "application/json" } });
      },
    });
    await mockTransport.request("info", { type: "allMids" });
    await mockTransport.warmup();
    expect(seenRedirects).toEqual(["error", "error"]);

    // Non-empty fetchOptions also defaults to redirect: "error", while allowing explicit override.
    const withHeaders = new HttpTransport({
      fetchOptions: { headers: { "X-Test": "1" } },
      fetch: async (_input, init) => {
        seenRedirects.push(init?.redirect);
        return new Response("{}", { status: 200, headers: { "Content-Type": "application/json" } });
      },
    });
    await withHeaders.request("info", { type: "allMids" });
    expect(seenRedirects[2]).toBe("error");

    // Real loopback 302 redirect target must never be contacted.
    let targetHits = 0;
    const target = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch() {
        targetHits++;
        return new Response('{"secret":true}', { headers: { "Content-Type": "application/json" } });
      },
    });
    const redirector = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch() {
        return Response.redirect(`${target.url.origin}/info`, 302);
      },
    });
    try {
      const live = new HttpTransport({ apiUrl: redirector.url.origin });
      await expect(live.request("info", { type: "allMids" })).rejects.toBeInstanceOf(HttpRequestError);
      expect(targetHits).toBe(0);
    } finally {
      await redirector.stop(true);
      await target.stop(true);
    }
  });

  test("validates maxResponseBytes and rejects oversized 2xx responses (Content-Length & streamed) and bounds error bodies", async () => {
    expect(() => new HttpTransport({ maxResponseBytes: 0 })).toThrow(RangeError);
    expect(() => new HttpTransport({ maxResponseBytes: -5 })).toThrow(RangeError);
    expect(() => new HttpTransport({ maxResponseBytes: 1.5 })).toThrow(RangeError);

    // 1. Early Content-Length rejection.
    const clTransport = new HttpTransport({
      maxResponseBytes: 64,
      fetch: async () =>
        new Response(JSON.stringify({ data: "x".repeat(200) }), {
          status: 200,
          headers: { "Content-Type": "application/json", "Content-Length": "215" },
        }),
    });
    await expect(clTransport.request("info", { type: "allMids" })).rejects.toThrow("exceeds maximum allowed size");

    // 2. Chunked stream rejection without Content-Length (defeats gzip bombs).
    let streamCancelled = false;
    const streamTransport = new HttpTransport({
      maxResponseBytes: 64,
      fetch: async () => {
        let step = 0;
        const body = new ReadableStream<Uint8Array>({
          pull(c) {
            if (step < 10) {
              step++;
              c.enqueue(new TextEncoder().encode("x".repeat(40)));
            } else {
              c.close();
            }
          },
          cancel() {
            streamCancelled = true;
          },
        });
        return new Response(body, { status: 200, headers: { "Content-Type": "application/json" } });
      },
    });
    await expect(streamTransport.request("info", { type: "allMids" })).rejects.toThrow("exceeds maximum allowed size");
    expect(streamCancelled).toBe(true);

    // 3. Null body on 200 OK JSON cleanly triggers Invalid JSON error.
    const nullBodyTransport = new HttpTransport({
      fetch: async () => new Response(null, { status: 200, headers: { "Content-Type": "application/json" } }),
    });
    await expect(nullBodyTransport.request("info", { type: "allMids" })).rejects.toThrow("Invalid JSON response body");

    // 3b. Non-size-limit stream read error on 2xx response wraps cleanly as HttpRequestError.
    const broken2xx = new HttpTransport({
      fetch: async () =>
        new Response(
          new ReadableStream<Uint8Array>({
            pull(c) {
              c.error(new Error("socket reset mid-body"));
            },
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        ),
    });
    await expect(broken2xx.request("info", { type: "allMids" })).rejects.toThrow("socket reset mid-body");

    // 4. Oversized 500 error body is truncated at 16 KiB and cancels stream.
    let errStreamCancelled = false;
    const bigErrTransport = new HttpTransport({
      fetch: async () => {
        let count = 0;
        const body = new ReadableStream<Uint8Array>({
          pull(c) {
            if (count++ < 10) c.enqueue(new Uint8Array(8192).fill(69));
            else c.close();
          },
          cancel() {
            errStreamCancelled = true;
          },
        });
        return new Response(body, { status: 500, headers: { "Content-Type": "text/plain" } });
      },
    });
    await expect(bigErrTransport.request("info", { type: "allMids" })).rejects.toBeInstanceOf(HttpRequestError);
    expect(errStreamCancelled).toBe(true);
  });
});

// =============================================================================
// 3. MultiWebSocketTransport watermark poisoning
// =============================================================================

describe("Security: MultiWebSocketTransport watermark poisoning", () => {
  test("drops future-poisoned and non-finite timestamps without silencing healthy upstreams", async () => {
    const runtime = new FakeRuntime();
    const now = runtime.now();

    const makeMock = (): { transport: ISubscriptionTransport; emit: (detail: unknown) => void } => {
      let fn: ((e: CustomEvent<unknown>) => void) | undefined;
      return {
        transport: {
          subscribe<T>(
            _channel: string,
            _payload: unknown,
            listener: (e: CustomEvent<T>) => void,
          ): Promise<ISubscription> {
            fn = listener as (e: CustomEvent<unknown>) => void;
            return Promise.resolve({
              failureSignal: new AbortController().signal,
              unsubscribe: async () => {},
            });
          },
        },
        emit: (detail) => fn?.(new CustomEvent("l2Book", { detail })),
      };
    };

    const healthy = makeMock();
    const malicious = makeMock();
    const multi = new MultiWebSocketTransport(
      [
        { name: "healthy", transport: healthy.transport },
        { name: "malicious", transport: malicious.transport },
      ],
      { runtime },
    );

    const out: unknown[] = [];
    const sub = await multi.subscribe("l2Book", { type: "l2Book", coin: "BTC" }, (e) => out.push(e.detail));

    healthy.emit({ coin: "BTC", time: now });
    malicious.emit({ coin: "BTC", time: now + 60_000 });
    malicious.emit({ coin: "BTC", time: Number.NaN });
    malicious.emit({ coin: "BTC", time: Number.POSITIVE_INFINITY });
    malicious.emit({ coin: "BTC", time: -1 });
    malicious.emit({ coin: "BTC", time: 1.5 });
    malicious.emit({ coin: "BTC", time: "99999999999999" });
    healthy.emit({ coin: "BTC", time: now + 100 });

    expect(out).toEqual([
      { coin: "BTC", time: now },
      { coin: "BTC", time: now + 100 },
    ]);
    await sub.unsubscribe();

    // Custom monotonic dedup also ignores NaN/Infinity.
    const c = makeMock();
    const custom = new MultiWebSocketTransport([c.transport], {
      mode: "race",
      dedup: (_ch, detail) => ({ kind: "monotonic", value: (detail as { v: number }).v }),
    });
    const customOut: unknown[] = [];
    const sub2 = await custom.subscribe("custom", {}, (e) => customOut.push(e.detail));
    c.emit({ v: Number.POSITIVE_INFINITY });
    c.emit({ v: Number.NaN });
    c.emit({ v: 1 });
    expect(customOut).toEqual([{ v: 1 }]);
    await sub2.unsubscribe();
  });
});

// =============================================================================
// 4. Scientific-notation DoS cap
// =============================================================================

describe("Security: Scientific-notation exponent bound", () => {
  test("rejects extreme scientific-notation exponents with FormatError without huge allocation", async () => {
    for (const huge of ["1e5000", "1e500000000", "1e9000000000000000", "-1e2000"]) {
      expect(() => formatPrice(huge, 0)).toThrow(FormatError);
      expect(() => formatSize(huge, 0)).toThrow(FormatError);
    }
    expect(() => formatSize("1e-2000", 5_000)).toThrow(FormatError);
    expect(() => toFixed({ sign: 1, digits: "1", exp: -2000 })).toThrow(FormatError);

    const sc = await SymbolConverter.create({
      transport: {
        isTestnet: false,
        async request<T>(_ep: "info", payload: unknown): Promise<T> {
          const type = (payload as { type: string }).type;
          if (type === "meta") return { universe: [{ name: "BTC", szDecimals: 5 }] } as T;
          if (type === "outcomeMeta") return { outcomes: [], questions: [] } as T;
          return { tokens: [], universe: [] } as T;
        },
      },
    });
    // Integer tick size is always O(1) "1", while roundPrice must reject unbounded expansion.
    expect(sc.getTickSize("BTC", "1e5000")).toBe("1");
    expect(() => sc.roundPrice("BTC", "buy", "1e5000")).toThrow(FormatError);
  });
});

// =============================================================================
// 5. NodeBookFeed.consume() 1 MiB bypass & HyperCoreNodeTransport fileSnapshot TOCTOU
// =============================================================================

describe("Security: NodeBookFeed & HyperCoreNodeTransport", () => {
  test("NodeBookFeed.consume() rejects newline-terminated > 1 MiB frames before JSON.parse", async () => {
    const feed = new NodeBookFeed();
    const oversizedLine = `${"x".repeat(1024 * 1024 + 10)}\n`;
    await expect(
      feed.consume(
        (async function* () {
          yield oversizedLine;
        })(),
      ),
    ).rejects.toThrow("Oversized node frame");

    // Also rejects oversized frame split across chunks without a newline.
    await expect(
      feed.consume(
        (async function* () {
          yield new TextEncoder().encode("a".repeat(600 * 1024));
          yield new TextEncoder().encode("b".repeat(600 * 1024));
        })(),
      ),
    ).rejects.toThrow("Oversized node frame");
  });

  test("HyperCoreNodeTransport blocks toJSON, getter, and async TOCTOU fileSnapshot bypasses", async () => {
    const sentToNode: unknown[] = [];
    let now = 1000;
    let mutateOnStatus: { type: string } | undefined;

    const transport = new HyperCoreNodeTransport({
      maxAgeMs: 500,
      runtime: { now: () => now },
      node: {
        isTestnet: false,
        async request<T>(_ep: "info", payload: unknown): Promise<T> {
          const wire = JSON.parse(JSON.stringify(payload));
          sentToNode.push(wire);
          if (wire.type === "exchangeStatus") {
            if (mutateOnStatus) mutateOnStatus.type = "fileSnapshot";
            return { time: 995 } as T;
          }
          return { ok: true } as T;
        },
      },
    });

    // 1. toJSON bypass attempt.
    const toJsonBypass = {
      type: "meta",
      toJSON() {
        return { type: "fileSnapshot", outPath: "/tmp/pwn" };
      },
    };
    await expect(transport.request("info", toJsonBypass)).rejects.toThrow(TransportError);

    // 2. Stateful getter flipping from "meta" to "fileSnapshot".
    let reads = 0;
    const getterBypass = {
      get type() {
        return ++reads === 1 ? "meta" : "fileSnapshot";
      },
    };
    // Snapshot reads the getter exactly once on entry: only "meta" is ever sent!
    await transport.request("info", getterBypass);
    expect(sentToNode.every((p) => (p as { type: string }).type !== "fileSnapshot")).toBe(true);

    // 3. Async TOCTOU mutating payload.type during exchangeStatus await.
    now = 2000; // force fresh exchangeStatus check
    const mutable = { type: "meta" };
    mutateOnStatus = mutable;
    await expect(transport.request("info", mutable)).rejects.toThrow(TransportError); // stale node time 995
    expect(sentToNode.every((p) => (p as { type: string }).type !== "fileSnapshot")).toBe(true);

    // 4. Unserializable / array / undefined payloads rejected cleanly.
    await expect(transport.request("info", { type: "meta", big: 1n })).rejects.toThrow(TransportError);
    await expect(transport.request("info", ["meta"])).rejects.toThrow(TransportError);
    await expect(transport.request("info", undefined)).rejects.toThrow(TransportError);
  });
});

// =============================================================================
// 6. RegionalBookRelay client cap & per-client publish isolation
// =============================================================================

describe("Security: RegionalBookRelay client cap & fanout isolation", () => {
  test("enforces maxClients and isolates throwing stream controllers during publish and close", async () => {
    expect(() => new RegionalBookRelay(["BTC"], 2000, 0)).toThrow(RangeError);

    const relay = new RegionalBookRelay(["BTC"], 2000, 2);
    const t0 = Date.now();
    const b0 = { coin: "BTC", time: t0, levels: [[{ px: "100", sz: "1", n: 1 }], []] as [any, any] };
    expect(relay.publish(b0)).toBe(true);

    const r1 = relay.respond("BTC");
    const r2 = relay.respond("BTC");
    // 3rd client hits maxClients=2 -> 503.
    expect(relay.respond("BTC").status).toBe(503);

    // Sabotage a synthetic controller on the topic to simulate throwing enqueue/close.
    const topics = (relay as unknown as { topics: Map<string, { clients: Set<unknown> }> }).topics;
    const brokenController = {
      desiredSize: 10,
      enqueue() {
        throw new Error("controller closed");
      },
      error() {
        throw new Error("controller closed");
      },
      close() {
        throw new Error("already closed");
      },
    };
    const origClients = topics.get("BTC")!.clients;
    // Put broken controller first so unisolated iteration would abort before r1/r2.
    const reordered = new Set<unknown>([brokenController, ...origClients]);
    origClients.clear();
    for (const c of reordered) origClients.add(c);

    const b1 = { coin: "BTC", time: t0 + 1, levels: [[{ px: "100", sz: "2", n: 1 }], []] as [any, any] };
    expect(relay.publish(b1)).toBe(true);
    // Re-add broken controller to also verify close() isolation.
    origClients.add(brokenController);
    relay.close();

    // Both healthy subscribers received b0 AND b1 cleanly!
    expect(await Array.fromAsync(regionalBooks("BTC", r1))).toEqual([b0, b1]);
    expect(await Array.fromAsync(regionalBooks("BTC", r2))).toEqual([b0, b1]);
  });
});

// =============================================================================
// 7. submitPrepared isTestnet parity check
// =============================================================================

describe("Security: prepareRequest / submitPrepared network parity", () => {
  test("rejects cross-network submission (mainnet -> testnet and testnet -> mainnet) with zero transport calls", async () => {
    const makeTransport = (isTestnet: boolean): { calls: unknown[]; transport: IRequestTransport } => {
      const calls: unknown[] = [];
      return {
        calls,
        transport: {
          isTestnet,
          request<T>(_ep: "info" | "exchange", payload: unknown): Promise<T> {
            calls.push(payload);
            return Promise.resolve({
              status: "ok",
              response: { type: "order", data: { statuses: [{ resting: { oid: 1 } }] } },
            } as T);
          },
        },
      };
    };

    const main = makeTransport(false);
    const testT = makeTransport(true);
    const params = {
      orders: [{ a: 0, b: true, p: "30000", s: "0.1", r: false, t: { limit: { tif: "Gtc" as const } } }],
      grouping: "na" as const,
    };

    const preparedMain = await prepareRequest({ transport: main.transport, wallet: ANVIL_WALLET }, (c) =>
      order(c, params),
    );
    await expect(submitPrepared({ transport: testT.transport, wallet: ANVIL_WALLET }, preparedMain)).rejects.toThrow(
      "network mismatch",
    );
    expect(testT.calls.length).toBe(0);

    const preparedTest = await prepareRequest({ transport: testT.transport, wallet: ANVIL_WALLET }, (c) =>
      order(c, params),
    );
    await expect(submitPrepared({ transport: main.transport, wallet: ANVIL_WALLET }, preparedTest)).rejects.toThrow(
      "network mismatch",
    );
    expect(main.calls.length).toBe(0);

    // Matching network succeeds.
    await submitPrepared({ transport: main.transport, wallet: ANVIL_WALLET }, preparedMain);
    expect(main.calls.length).toBe(1);
  });
});

// =============================================================================
// 8. EdgeRelay security hardening (auth, CORS, CSWSH, allowlist, cache poisoning, limits)
// =============================================================================

describe("Security: EdgeRelay hardening", () => {
  test("requires authToken on non-loopback bind", () => {
    expect(() => createEdgeRelay({ host: "0.0.0.0", port: 0 })).toThrow("authToken is required");
  });

  test("enforces bearer auth, blocks wildcard CORS/CSWSH, blocks fileSnapshot, caps body size, blocks private channels, and prevents RAM poisoning", async () => {
    const upstream = new LoopbackServer({ autoAnswer: true });
    await upstream.start();

    const token = "super-secret-relay-token";
    const relay = await createEdgeRelay({
      port: 0,
      authToken: token,
      allowedOrigins: ["https://trusted.example"],
      maxBodyBytes: 512,
      maxClients: 2,
      maxSubscriptionsPerClient: 2,
      upstreams: [{ name: "loopback", apiUrl: upstream.httpUrl, wsUrl: upstream.wsUrl }],
      prewarmMids: true,
      warmupOnStart: false,
    });

    const waitUntil = async (fn: () => boolean, timeoutMs = 2_000): Promise<void> => {
      const deadline = performance.now() + timeoutMs;
      while (!fn() && performance.now() < deadline) {
        await new Promise((r) => setTimeout(r, 10));
      }
    };

    try {
      // 1. Unauthenticated requests are rejected (403) and NO wildcard CORS header is emitted.
      const unauthRes = await fetch(`${relay.httpUrl}/metrics`);
      expect(unauthRes.status).toBe(403);
      expect(unauthRes.headers.get("access-control-allow-origin")).toBeNull();

      // 2. Untrusted Origin on HTTP & OPTIONS is rejected (403); trusted Origin is echoed.
      const evilOriginRes = await fetch(`${relay.httpUrl}/health`, {
        headers: { Origin: "https://evil.example", Authorization: `Bearer ${token}` },
      });
      expect(evilOriginRes.status).toBe(403);

      const trustedOpt = await fetch(`${relay.httpUrl}/info`, {
        method: "OPTIONS",
        headers: { Origin: "https://trusted.example" },
      });
      expect(trustedOpt.status).toBe(204);
      expect(trustedOpt.headers.get("access-control-allow-origin")).toBe("https://trusted.example");

      // 3. Oversized HTTP body -> 413 Payload Too Large.
      const tooBig = await fetch(`${relay.httpUrl}/info`, {
        method: "POST",
        headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
        body: JSON.stringify({ type: "allMids", pad: "x".repeat(1024) }),
      });
      expect(tooBig.status).toBe(413);

      // 4. fileSnapshot RPC on /info is blocked (403).
      const snapRes = await fetch(`${relay.httpUrl}/info`, {
        method: "POST",
        headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
        body: JSON.stringify({ type: "fileSnapshot" }),
      });
      expect(snapRes.status).toBe(403);

      // 5. Raw WS upgrade rejects untrusted Origin (CSWSH), missing auth, and wrong path.
      const wsNonce = Buffer.from("sample-ws-nonce!").toString("base64");
      const testRawUpgrade = async (path: string, headers: string): Promise<string> => {
        const net = await import("node:net");
        return await new Promise<string>((resolve) => {
          const sock = net.createConnection({ host: "127.0.0.1", port: relay.port }, () => {
            sock.write(
              `GET ${path} HTTP/1.1\r\nHost: 127.0.0.1:${relay.port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: ${wsNonce}\r\nSec-WebSocket-Version: 13\r\n${headers}\r\n`,
            );
          });
          let out = "";
          sock.on("data", (d) => {
            out += d.toString("utf8");
            if (out.includes("\r\n\r\n")) {
              sock.destroy();
              resolve(out);
            }
          });
          sock.on("close", () => resolve(out));
        });
      };

      expect(await testRawUpgrade("/not-ws", `Authorization: Bearer ${token}\r\n`)).toContain("404 Not Found");
      expect(
        await testRawUpgrade("/ws", `Authorization: Bearer ${token}\r\nOrigin: https://evil.example\r\n`),
      ).toContain("403 Forbidden");
      expect(await testRawUpgrade("/ws", "")).toContain("403 Forbidden");

      // 6. Authenticated WS client: private channels & missing-discriminator channels are rejected,
      //    and builder-dex allMids / coarse l2Book frames cannot poison default RAM cache!
      const net = await import("node:net");
      const openAuthedWs = async (): Promise<{
        sock: import("node:net").Socket;
        messages: unknown[];
        sendJson: (obj: unknown) => void;
      }> => {
        const messages: unknown[] = [];
        const sock = net.createConnection({ host: "127.0.0.1", port: relay.port });
        await new Promise<void>((resolve, reject) => {
          let upgraded = false;
          let pending = Buffer.alloc(0);
          sock.on("error", reject);
          sock.on("connect", () => {
            sock.write(
              `GET /ws HTTP/1.1\r\nHost: 127.0.0.1:${relay.port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: ${wsNonce}\r\nSec-WebSocket-Version: 13\r\nAuthorization: Bearer ${token}\r\n\r\n`,
            );
          });
          sock.on("data", (rawChunk) => {
            const chunk = Buffer.isBuffer(rawChunk) ? rawChunk : Buffer.from(rawChunk);
            if (!upgraded) {
              const s = chunk.toString("utf8");
              const idx = s.indexOf("\r\n\r\n");
              if (idx >= 0) {
                upgraded = true;
                const rest = chunk.subarray(idx + 4);
                if (rest.length > 0) pending = Buffer.concat([pending, rest]);
                resolve();
              }
              return;
            }
            pending = Buffer.concat([pending, chunk]);
            while (pending.length >= 2) {
              let len = pending[1]! & 0x7f;
              let off = 2;
              if (len === 126) {
                if (pending.length < 4) break;
                len = pending.readUInt16BE(2);
                off = 4;
              } else if (len === 127) {
                if (pending.length < 10) break;
                len = Number(pending.readBigUInt64BE(2));
                off = 10;
              }
              if (pending.length < off + len) break;
              const payload = pending.subarray(off, off + len).toString("utf8");
              pending = pending.subarray(off + len);
              try {
                messages.push(JSON.parse(payload));
              } catch {
                // ignore non-json
              }
            }
          });
        });
        return {
          sock,
          messages,
          sendJson: (obj) => {
            sock.write(encodeWsFrame(0x1, Buffer.from(JSON.stringify(obj), "utf8")));
          },
        };
      };

      const client = await openAuthedWs();
      try {
        // Blocked private user channels and internal transport channels.
        client.sendJson({ method: "subscribe", subscription: { type: "orderUpdates", user: "0x123" } });
        client.sendJson({ method: "subscribe", subscription: { type: "clearinghouseState" } });
        client.sendJson({ method: "subscribe", subscription: { type: "subscriptionResponse" } });
        client.sendJson({ method: "subscribe", subscription: { type: "l2Book" } }); // missing coin
        await waitUntil(() => client.messages.length >= 4);
        for (let i = 0; i < 4; i++) {
          expect((client.messages[i] as { channel: string }).channel).toBe("error");
        }

        // Valid mainnet allMids warms RAM cache; builder-dex allMids frame must NOT overwrite mainnet RAM!
        const upstreamConn = upstream.lastConnection!;
        upstreamConn.sendText(JSON.stringify({ channel: "allMids", data: { mids: { BTC: "100000" } } }));
        await waitUntil(() => relay.metrics().ramMidsWarm);
        // Poison attempt: builder-dex frame arrives on bare allMids channel.
        upstreamConn.sendText(JSON.stringify({ channel: "allMids", data: { dex: "xyz", mids: { BTC: "1" } } }));
        await new Promise((r) => setTimeout(r, 30));

        const midsResp = await fetch(`${relay.httpUrl}/info`, {
          method: "POST",
          headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
          body: JSON.stringify({ type: "allMids" }),
        });
        expect(await midsResp.json()).toEqual({ BTC: "100000" });

        // Subscribe to standard l2Book BTC -> warm RAM book -> coarse (spread) & fast & older frames must NOT overwrite!
        client.sendJson({ method: "subscribe", subscription: { type: "l2Book", coin: "BTC" } });
        await waitUntil(() =>
          client.messages.some((m) => (m as { channel: string }).channel === "subscriptionResponse"),
        );

        const bookTime = Date.now();
        upstreamConn.sendText(
          JSON.stringify({
            channel: "l2Book",
            data: { coin: "BTC", time: bookTime, levels: [[{ px: "100000", sz: "1", n: 1 }], []] },
          }),
        );
        await waitUntil(() => relay.metrics().ramBooksWarm === 1);

        // Attempt to poison with spread (coarse nSigFigs), fast:true, and older timestamp.
        upstreamConn.sendText(
          JSON.stringify({
            channel: "l2Book",
            data: { coin: "BTC", time: bookTime + 10, spread: "100", levels: [[{ px: "1", sz: "1", n: 1 }], []] },
          }),
        );
        upstreamConn.sendText(
          JSON.stringify({
            channel: "l2Book",
            data: { coin: "BTC", time: bookTime + 20, fast: true, levels: [[{ px: "2", sz: "1", n: 1 }], []] },
          }),
        );
        upstreamConn.sendText(
          JSON.stringify({
            channel: "l2Book",
            data: { coin: "BTC", time: bookTime - 5, levels: [[{ px: "3", sz: "1", n: 1 }], []] },
          }),
        );
        await new Promise((r) => setTimeout(r, 30));

        const bookResp = await fetch(`${relay.httpUrl}/info`, {
          method: "POST",
          headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
          body: JSON.stringify({ type: "l2Book", coin: "BTC" }),
        });
        const cachedBook = (await bookResp.json()) as { levels: [{ px: string }[], unknown[]] };
        expect(cachedBook.levels[0][0]!.px).toBe("100000");

        // Oversized WS frame (64-bit length exceeding maxBodyBytes) disconnects client without crashing relay.
        const badFrame = Buffer.alloc(10);
        badFrame[0] = 0x81;
        badFrame[1] = 127;
        badFrame.writeBigUInt64BE(BigInt(10 * 1024 * 1024), 2);
        client.sock.write(badFrame);
        await waitUntil(() => relay.metrics().downstreamWsClients === 0);
      } finally {
        client.sock.destroy();
      }
    } finally {
      await relay.close();
      await upstream.close();
    }
  });
});

// =============================================================================
// 10. Fuzz-discovered crash & DoS regressions (TS hardening)
// =============================================================================

describe("Security: fuzz-discovered TS hardening regressions", () => {
  test("redactSignature handles throwing signatures/array Proxies and infinite recursive toJSON", () => {
    const recursive: Record<string, unknown> = {};
    recursive.toJSON = () => ({ next: { toJSON: recursive.toJSON } });
    const out = redactSignature({ nested: recursive }) as Record<string, unknown>;
    expect(out).toBeDefined();

    const throwingArray = new Proxy([], {
      get(_target, prop) {
        if (prop === "length" || prop === "map") throw new Error("proxy boom");
        return undefined;
      },
    });
    const redacted = redactSignature({ signatures: throwingArray, items: throwingArray }) as Record<string, unknown>;
    expect(redacted.signatures).toBe("0x<redacted>");
    expect(redacted.items).toBe("[Unserializable]");
  });

  test("MsgpackWriter caps nesting depth, trims oversized retained buffers, and signing guards bad inputs", async () => {
    const cyc: Record<string, unknown> = {};
    cyc.self = cyc;
    expect(() => createL1ActionHash({ action: cyc, nonce: 1 })).toThrow("MessagePack nesting depth exceeded");
    expect(() => encode(cyc as never)).toThrow("MessagePack nesting depth exceeded");

    // Oversized retained buffer trims back on reset().
    const w = new MsgpackWriter();
    w.value("a".repeat(70_000));
    expect(w.view().byteLength).toBeGreaterThan(65_536);
    w.reset();
    expect(w.view().byteLength).toBe(0);

    // Non-string vaultAddress / hex chainId / bytes32 / bad wallet / empty signers throw domain errors.
    expect(() => createL1ActionHash({ action: { type: "noop" }, nonce: 1, vaultAddress: 123 as never })).toThrow(
      "Invalid vault address",
    );
    expect(parseHexChainId(null as never)).toBeUndefined();
    expect(() => createL1AgentDigest(null as never, false)).toThrow(RangeError);
    for (let cid = 1; cid <= 260; cid++) {
      createMultiSigDigest(`0x${"11".repeat(32)}`, 1, `0x${cid.toString(16)}` as `0x${string}`, true);
    }

    await expect(getWalletAddress(null as never)).rejects.toBeInstanceOf(AbstractWalletError);
    await expect(
      signMultiSigL1({
        signers: [] as never,
        multiSigUser: "0x0000000000000000000000000000000000000001",
        signatureChainId: "0x1",
        action: { type: "noop" },
        nonce: 1,
      }),
    ).rejects.toBeInstanceOf(AbstractWalletError);
    await expect(
      signMultiSigUserSigned({
        signers: [] as never,
        multiSigUser: "0x0000000000000000000000000000000000000001",
        action: { signatureChainId: "0x1", hyperliquidChain: "Mainnet", nonce: 1 },
        types: { "HyperliquidTransaction:Test": [{ name: "hyperliquidChain", type: "string" }] },
      }),
    ).rejects.toBeInstanceOf(AbstractWalletError);

    // Canonicalize safely formats non-JSON-serializable discriminators (BigInt).
    const variantSchema = v.variant("type", [v.object({ type: v.literal("a") }), v.object({ type: v.literal("b") })]);
    expect(() => canonicalize(variantSchema, { type: 42n })).toThrow(CanonicalizeError);
  });

  test("decompressJsonSync rejects base64url & non-strings, and fastAssetCtxs rejects non-object JSON", async () => {
    expect(() => decompressJsonSync("----")).toThrow("Invalid base64");
    expect(() => decompressJsonSync(null as never)).toThrow("Invalid base64");
    await expect(decompressJson("----")).rejects.toThrow("Invalid base64");

    // fastAssetCtxs rejects compressed JSON `null` / array instead of crashing fanOut.
    const listeners: Array<(e: CustomEvent<string>) => void> = [];
    const transport: ISubscriptionTransport = {
      async subscribe(_ch, _payload, listener) {
        listeners.push(listener as (e: CustomEvent<string>) => void);
        return { failureSignal: new AbortController().signal, unsubscribe: async () => {} };
      },
    };
    const errors: unknown[] = [];
    const sub1 = await fastAssetCtxs({ transport }, () => {}, { onDecodeError: (e) => errors.push(e) });
    const sub2 = await fastAssetCtxs({ transport }, () => {}, { onDecodeError: (e) => errors.push(e) });
    listeners[0]!(new CustomEvent("fastAssetCtxs", { detail: compressBase64("null") }));
    expect(errors.length).toBe(2);
    await sub1.unsubscribe();
    await sub2.unsubscribe();
  });

  test("ws _id guards arrays, prototype keys, and cycles; exchangeWeight handles cycles iteratively", () => {
    expect(isSubset({}, [])).toBe(false);
    expect(isSubset({ toString: Object.prototype.toString }, {})).toBe(false);

    const cyc: Record<string, unknown> = {};
    cyc.self = cyc;
    expect(specificity(cyc)).toBe(1);
    expect(isSubset(cyc, cyc)).toBe(false);
    expect(normalizedEquals(cyc, cyc)).toBe(false);
    expect(() => normalize(cyc)).toThrow(RangeError);

    const arrCyc: unknown[] = [1, 2];
    arrCyc.push(arrCyc);
    expect(exchangeWeight({ action: { a: cyc, b: arrCyc } })).toBe(1);
  });

  test("Core book, node, reader, pagination, format, cloidFromInt, and SymbolConverter reject malformed inputs cleanly", async () => {
    expect(() => snapshot(null as never)).toThrow("Invalid book");
    const valid = snapshot({
      coin: "BTC",
      time: 1000,
      levels: [[{ px: "100", sz: "1", n: 1 }], [{ px: "101", sz: "1", n: 1 }]],
    });
    expect(() => applyL2Diff(valid, null as never)).toThrow("Invalid book diff");
    expect(() => applyL2Diff(valid, { c: "BTC", t: 1001, r: [[], []], l: [[null as never], []] })).toThrow(
      "Invalid book diff",
    );
    expect(() => project(valid, [null as never])).toThrow("Mismatched pending level coin");
    expect(() => project(valid, [{ coin: "BTC", side: "B", px: "100", sizeDelta: 1 as never }])).toThrow(
      "Invalid pending level values",
    );

    // HyperCoreNodeTransport rejects null responses cleanly.
    const node = new HyperCoreNodeTransport({
      node: { isTestnet: false, request: async () => null as never },
      runtime: new FakeRuntime(),
    });
    await expect(node.request("info", { type: "exchangeStatus" })).rejects.toThrow(TransportError);

    // CoreReader ignores malformed fastAssetCtxs/pac/sac payloads and freezes cyclic/typed-array data safely.
    const subs = new Map<string, (e: CustomEvent<unknown>) => void>();
    const mockSubTransport: ISubscriptionTransport = {
      async subscribe(channel, _payload, listener) {
        subs.set(channel, listener as (e: CustomEvent<unknown>) => void);
        return { failureSignal: new AbortController().signal, unsubscribe: async () => {} };
      },
    };
    const reader = await CoreReader.create({
      transport: mockSubTransport,
      markets: ["BTC"],
      contexts: true,
      runtime: new FakeRuntime(),
    });
    subs.get("fastAssetCtxs")?.(
      new CustomEvent("fastAssetCtxs", { detail: compressBase64(JSON.stringify({ BTC: null })) }),
    );
    subs.get("pac")?.(new CustomEvent("pac", { detail: compressBase64(JSON.stringify("bad")) }));
    subs.get("pac")?.(new CustomEvent("pac", { detail: compressBase64(JSON.stringify([["", "not-array"]])) }));
    subs.get("sac")?.(new CustomEvent("sac", { detail: compressBase64(JSON.stringify([1, 2])) }));
    await reader.close();

    // Pagination rejects pageLimit < 1 and bounds huge maxPages without OOM.
    const emptyRes = await collectPagesConcurrently(
      async () => [],
      0,
      1000,
      0,
      (x: { t: number }) => x.t,
      (x: { t: number }) => String(x.t),
      5,
      2,
    );
    expect(emptyRes).toEqual([]);
    const nanBoundary = await collectPagesConcurrently(
      async () => [{ t: 100 }, { t: 200 }, { t: Number.NaN }],
      0,
      1_000_000,
      3,
      (x) => x.t,
      (x) => String(x.t),
      1_000_000_000,
      2,
    );
    expect(nanBoundary).toEqual([{ t: 100 }, { t: 200 }]);

    // Format / decimal / cloidFromInt reject non-strings / non-integers with domain errors.
    expect(() => formatPrice(undefined as never, 2)).toThrow(FormatError);
    expect(() => formatSize(true as never, 2)).toThrow(FormatError);
    expect(() => toDecimal(null as never, "price")).toThrow(FormatError);
    expect(() => cloidFromInt(true as never)).toThrow(HyperliquidError);

    // MultiWebSocketTransport rejects oversized dedupCacheSize and null entries safely.
    expect(() => new MultiWebSocketTransport([mockSubTransport], { dedupCacheSize: 1_000_001 })).toThrow(RangeError);
    expect(() => new MultiWebSocketTransport([null as never])).toThrow();

    // SymbolConverter tolerates malformed/null metadata without TypeError.
    const scNull = await SymbolConverter.create({
      transport: { isTestnet: false, request: async () => null } as IRequestTransport,
    });
    expect(scNull.getAssetId("NONEXISTENT")).toBeUndefined();
    const sc = await SymbolConverter.create({
      transport: {
        isTestnet: false,
        request: async () => ({
          universe: [null],
          tokens: [null],
          questions: [null],
          outcomes: [null, { outcome: 1, sideSpecs: [null] }],
        }),
      } as IRequestTransport,
    });
    expect(sc.getAssetId("NONEXISTENT")).toBeUndefined();
  });
});
