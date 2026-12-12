/**
 * `pac` and `sac` decompression throughput: base64 + raw DEFLATE (RFC 1951) + JSON parse
 * end-to-end from the socket through {@linkcode SubscriptionClient}.
 *
 * Mirrors `scenarios/fast_asset_ctxs.ts` with the two shapes each channel carries:
 * - snapshot (initial full universe — dominated by raw inflate and JSON.parse throughput);
 * - delta (subsequent incremental updates — dominated by fixed per-frame decode overhead,
 *   plus positional `{}` entries for `pac`).
 *
 * Runs against {@linkcode MockWebSocket} with pre-compressed frame text so no network or
 * compression cost is billed to the scenario.
 * @module
 */

import { deflateRawSync } from "node:zlib";
import { SubscriptionClient, WebSocketQuota, WebSocketTransport } from "@bloxwap/hyperliquid";
import type { PacEvent, SacEvent } from "@bloxwap/hyperliquid/api/subscription";
import { scenario } from "../_harness.ts";
import { installMockWebSocket, lastMockWebSocket, type MockWebSocket, restoreWebSocket } from "../_helpers.ts";

/** Total perpetual assets across main + builder DEXs in a `pac` snapshot. */
const PAC_DEX_SIZES = [
  ["", 200],
  ["xyz", 60],
  ["flx", 60],
] as const;
/** Changed perpetual assets in a `pac` delta frame. */
const PAC_DELTA_CHANGED = 6;

/** Spot coins in a full `sac` snapshot frame. */
const SAC_SNAPSHOT_COINS = 320;
/** Spot coins in a `sac` delta frame. */
const SAC_DELTA_COINS = 6;

const SNAPSHOT_FRAMES = 50;
const PAC_DELTA_FRAMES = 1000;
const SAC_DELTA_FRAMES = 2000;

interface DecompressContext {
  transport: WebSocketTransport;
  socket: MockWebSocket;
  counter: { delivered: number; onComplete: (() => void) | undefined };
  frameText: string;
}

function buildPacFrame(delta: boolean): string {
  const payload: PacEvent = PAC_DEX_SIZES.map(([dex, count], dexIndex) => {
    const ctxs = new Array(count);
    for (let i = 0; i < count; i++) {
      if (delta) {
        ctxs[i] =
          dexIndex === 0 && i < PAC_DELTA_CHANGED
            ? { markPx: (1000 + i * 1.37).toFixed(4), midPx: (1000 + i * 1.36).toFixed(4) }
            : {};
      } else {
        const px = (1000 + (dexIndex * 100 + i) * 1.37).toFixed(4);
        const mid = (1000 + (dexIndex * 100 + i) * 1.36).toFixed(4);
        ctxs[i] = {
          funding: "0.0000125",
          openInterest: (500 + i * 12.5).toFixed(2),
          prevDayPx: px,
          dayNtlVlm: (1_000_000 + i * 1000).toFixed(2),
          oraclePx: px,
          markPx: px,
          midPx: i % 10 === 0 ? null : mid,
          dayBaseVlm: (1000 + i * 5).toFixed(3),
          premium: "0.0001",
          impactPxs: [mid, px],
        };
      }
    }
    return [dex, ctxs];
  });
  const compressed = Buffer.from(deflateRawSync(Buffer.from(JSON.stringify(payload)))).toString("base64");
  return JSON.stringify({ channel: "pac", data: compressed });
}

function buildSacFrame(coinCount: number, delta: boolean): string {
  const payload: SacEvent = {};
  for (let i = 0; i < coinCount; i++) {
    const px = (1 + i * 0.13).toFixed(4);
    const mid = (1 + i * 0.129).toFixed(4);
    payload[`@${i + 1}`] = delta
      ? { markPx: px, midPx: mid }
      : {
          prevDayPx: px,
          dayNtlVlm: (50_000 + i * 500).toFixed(2),
          markPx: px,
          midPx: i % 10 === 0 ? null : mid,
          dayBaseVlm: (10_000 + i * 25).toFixed(3),
          circulatingSupply: (1_000_000 + i * 1000).toFixed(2),
        };
  }
  const compressed = Buffer.from(deflateRawSync(Buffer.from(JSON.stringify(payload)))).toString("base64");
  return JSON.stringify({ channel: "sac", data: compressed });
}

function makeScenario(
  name: string,
  channel: "pac" | "sac",
  frameText: string,
  frames: number,
  description: string,
): void {
  scenario({
    name,
    group: "subscription",
    description,
    unit: "frame",
    unitsPerIteration: frames,
    iterations: 1,
    setup: async (): Promise<DecompressContext> => {
      installMockWebSocket();
      const transport = new WebSocketTransport({ url: "wss://perf.local/ws", quota: new WebSocketQuota() });
      await transport.ready();
      const socket = lastMockWebSocket();

      const counter: DecompressContext["counter"] = { delivered: 0, onComplete: undefined };
      const client = new SubscriptionClient({ transport });
      if (channel === "pac") {
        await client.pac(() => {
          if (++counter.delivered === frames) counter.onComplete?.();
        });
      } else {
        await client.sac(() => {
          if (++counter.delivered === frames) counter.onComplete?.();
        });
      }

      return { transport, socket, counter, frameText };
    },
    run: async ({ socket, counter, frameText: text }: DecompressContext) => {
      counter.delivered = 0;
      const drained = new Promise<void>((resolve) => {
        counter.onComplete = resolve;
      });
      for (let i = 0; i < frames; i++) {
        socket.dispatchEvent(new MessageEvent("message", { data: text }));
      }
      await drained;
      return { deliveredPerTick: counter.delivered / frames };
    },
    teardown: ({ transport }: DecompressContext) => {
      transport.close();
      restoreWebSocket();
    },
  });
}

makeScenario(
  "pac_snapshot_decompress",
  "pac",
  buildPacFrame(false),
  SNAPSHOT_FRAMES,
  "End-to-end pac delivery of a 3-DEX (320-asset) snapshot frame: base64 decode, raw inflate and JSON parse",
);

makeScenario(
  "pac_delta_decompress",
  "pac",
  buildPacFrame(true),
  PAC_DELTA_FRAMES,
  `End-to-end pac delivery of a 3-DEX delta frame (${PAC_DELTA_CHANGED} changed assets + positional {}): base64 decode, raw inflate and JSON parse`,
);

makeScenario(
  "sac_snapshot_decompress",
  "sac",
  buildSacFrame(SAC_SNAPSHOT_COINS, false),
  SNAPSHOT_FRAMES,
  `End-to-end sac delivery of a ${SAC_SNAPSHOT_COINS}-coin spot snapshot frame: base64 decode, raw inflate and JSON parse`,
);

makeScenario(
  "sac_delta_decompress",
  "sac",
  buildSacFrame(SAC_DELTA_COINS, true),
  SAC_DELTA_FRAMES,
  `End-to-end sac delivery of a ${SAC_DELTA_COINS}-coin spot delta frame: dominated by fixed per-frame decode overhead`,
);
