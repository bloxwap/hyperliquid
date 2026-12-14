/**
 * Head-to-head against upstream `@nktkas/hyperliquid` 0.33.2, the release this SDK forked from.
 *
 * Both SDKs place the same order through `ExchangeClient.order()` with the same viem account over the same
 * in-memory transport ({@linkcode MockExchangeTransport}), so the only variable is the client. Two measurements:
 *
 * 1. SDK CPU per order: sequential awaits over a 0 ms transport.
 * 2. Wall time for a burst of N concurrent orders on one wallet, at a fixed transport latency.
 *
 * Upstream holds its per-wallet lock through signing and the whole round trip, so a burst of N orders takes N
 * round trips and never has more than one request in flight. This SDK holds the lock only while it issues the
 * nonce and claims the request's dispatch slot, so the burst overlaps on the wire and takes about one round trip.
 * The run prints peak in-flight requests next to each wall time so that difference is visible.
 *
 * Everything is offline. Exchange-side processing and rate limits are not part of the measurement.
 *
 * @example
 * ```sh
 * bun run perf:upstream
 * bun run perf:upstream -- --latency 50 --sizes 1,10,100
 * ```
 * @module
 */

import { parseArgs } from "node:util";
import * as Upstream from "@nktkas/hyperliquid";
import { privateKeyToAccount } from "viem/accounts";
import { ExchangeClient } from "../../src/mod.ts";
import { MockExchangeTransport, TEST_PRIVATE_KEY } from "../../tests/perf/_helpers.ts";

const { values } = parseArgs({
  options: {
    latency: { type: "string", default: "100" },
    sizes: { type: "string", default: "1,5,10,25,50" },
  },
});
const latencyMs = Number(values.latency);
const sizes = values.sizes.split(",").map(Number);

/** One order, shaped as it goes over the wire. */
function order(i: number) {
  return {
    orders: [{ a: i % 50, b: i % 2 === 0, p: "30000", s: "0.001", r: false, t: { limit: { tif: "Gtc" as const } } }],
    grouping: "na" as const,
  };
}

interface Client {
  order(params: ReturnType<typeof order>): Promise<unknown>;
}

interface Sdk {
  name: string;
  create(transport: MockExchangeTransport): Client;
}

const SDKS: Sdk[] = [
  {
    name: "@nktkas/hyperliquid 0.33.2, viem account",
    create: (transport) => new Upstream.ExchangeClient({ transport, wallet: privateKeyToAccount(TEST_PRIVATE_KEY) }),
  },
  {
    name: "@bloxwap/hyperliquid, viem account",
    create: (transport) => new ExchangeClient({ transport, wallet: privateKeyToAccount(TEST_PRIVATE_KEY) }),
  },
  {
    name: "@bloxwap/hyperliquid, raw private key",
    create: (transport) => new ExchangeClient({ transport, wallet: TEST_PRIVATE_KEY }),
  },
];

function median(xs: number[]): number {
  return xs.slice().sort((a, b) => a - b)[Math.floor(xs.length / 2)];
}

/** Median µs per order, one order at a time over a 0 ms transport. */
async function cpuPerOrder(sdk: Sdk): Promise<number> {
  const client = sdk.create(new MockExchangeTransport(0));
  for (let i = 0; i < 300; i++) await client.order(order(i)); // JIT and signer warmup
  const runs: number[] = [];
  for (let r = 0; r < 7; r++) {
    const start = performance.now();
    for (let i = 0; i < 500; i++) await client.order(order(i));
    runs.push(((performance.now() - start) / 500) * 1000);
  }
  return median(runs);
}

/** Median wall time of `n` concurrent orders on one wallet, with the peak number of requests in flight. */
async function burst(sdk: Sdk, n: number): Promise<{ ms: number; peak: number }> {
  const runs: number[] = [];
  let peak = 0;
  for (let r = 0; r < 5; r++) {
    const transport = new MockExchangeTransport(latencyMs);
    const client = sdk.create(transport);
    await client.order(order(0));
    transport.maxInFlight = 0;
    const start = performance.now();
    await Promise.all(Array.from({ length: n }, (_, i) => client.order(order(i))));
    runs.push(performance.now() - start);
    peak = transport.maxInFlight;
  }
  return { ms: median(runs), peak };
}

const width = Math.max(...SDKS.map((s) => s.name.length));
console.log(`${typeof Bun === "undefined" ? `Node ${process.version}` : `Bun ${Bun.version}`}\n`);

console.log("SDK CPU per order (0 ms transport, sequential awaits)");
for (const sdk of SDKS) {
  console.log(`  ${sdk.name.padEnd(width)}  ${(await cpuPerOrder(sdk)).toFixed(1).padStart(7)} µs`);
}

console.log(`\nConcurrent orders on one wallet (${latencyMs} ms round trip): wall time, peak in flight`);
const [upstream, fork] = SDKS;
for (const n of sizes) {
  console.log(`  N = ${n}`);
  const results = new Map<Sdk, { ms: number; peak: number }>();
  for (const sdk of SDKS) {
    const result = await burst(sdk, n);
    results.set(sdk, result);
    console.log(
      `    ${sdk.name.padEnd(width)}  ${result.ms.toFixed(0).padStart(6)} ms  ${String(result.peak).padStart(4)}`,
    );
  }
  console.log(
    `    speedup (viem account vs upstream): ${(results.get(upstream)!.ms / results.get(fork)!.ms).toFixed(1)}x`,
  );
}
