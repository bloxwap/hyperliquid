/**
 * Tests for the per-wallet dispatch order guaranteed by `executeWithShell`.
 *
 * The SDK's default `"ordered"` dispatch policy sends a wallet's exchange requests in nonce-issuance
 * order. The exchange does not require this — it accepts any unused nonce above the smallest of the
 * wallet's 100 highest — but it is the compatibility default (see `_boundedDispatch.test.ts`).
 * The nonce lock only fixes the order nonces are ISSUED in; signing happens outside it so that
 * concurrent callers on one wallet — where signing is a network round trip for any remote wallet —
 * can sign at the same time. A per-wallet dispatch chain is what restores wire order afterwards.
 *
 * That makes the interesting cases the ones where signing finishes out of order, and the ones where
 * a request never reaches the wire at all: a burned nonce must leave a gap (which the server
 * tolerates) without either stalling later requests or letting them overtake an earlier nonce that
 * is still being signed.
 * @module
 */

import { describe, test } from "bun:test";
import { assert, assertEquals } from "@jsr/std__assert";

import { executeWithShell } from "../../../src/api/exchange/_methods/_base/_shell.ts";
import { drain } from "../../_fakeRuntime.ts";

// ============================================================
// Helpers
// ============================================================

/** Records the nonce of every request that reaches the transport, in wire order. */
interface Harness {
  config: never;
  dispatched: number[];
  releaseTransport: () => void;
}

function createHarness(holdResponses = false): Harness {
  const dispatched: number[] = [];
  const transportGate = Promise.withResolvers<void>();
  if (!holdResponses) transportGate.resolve();
  const config = {
    transport: {
      isTestnet: false,
      request: async (_endpoint: string, body: { nonce: number }) => {
        dispatched.push(body.nonce);
        // When held, responses settle only after all callers have dispatched, so a serialized
        // implementation would stall instead of being hidden by wall-clock timing.
        await transportGate.promise;
        return { status: "ok", response: { type: "default" } };
      },
    },
    // Minimal viem local-account shape: callable `signTypedData` plus a string address.
    wallet: {
      address: "0x1111111111111111111111111111111111111111" as const,
      signTypedData: async (_params: unknown): Promise<`0x${string}`> => `0x${"11".repeat(65)}` as `0x${string}`,
    },
  } as never;
  return { config, dispatched, releaseTransport: () => transportGate.resolve() };
}

/**
 * Fires `count` concurrent requests whose signing gates are released strictly in `releaseOrder`,
 * optionally failing the one at `failAt`. Returns both settlement results and the observed peak
 * number of signers executing concurrently before any gate is released.
 */
async function runConcurrent(
  harness: Harness,
  count: number,
  releaseOrder: readonly number[],
  failAt?: number,
): Promise<{ results: PromiseSettledResult<unknown>[]; peakInFlight: number }> {
  const gates = Array.from({ length: count }, () => Promise.withResolvers<void>());
  let index = 0;
  let inFlight = 0;
  let peakInFlight = 0;

  const promises = Array.from({ length: count }, () =>
    executeWithShell(harness.config, async (_nonce) => {
      const mine = index++;
      inFlight++;
      if (inFlight > peakInFlight) peakInFlight = inFlight;
      try {
        await gates[mine]!.promise;
        if (mine === failAt) throw new Error("signing failed");
        return { action: { type: "test" }, signature: { r: "0x0", s: "0x0", v: 27 }, extras: {} };
      } finally {
        inFlight--;
      }
    }),
  );

  // Let every concurrent caller acquire its nonce and enter the signing callback before releasing
  // any gate, guaranteeing exact completion ordering without wall-clock sleeps.
  await drain();
  try {
    for (const i of releaseOrder) {
      gates[i]!.resolve();
      await Promise.resolve();
    }
    await drain();
  } finally {
    for (const gate of gates) gate.resolve();
    harness.releaseTransport();
  }

  const results = await Promise.allSettled(promises);
  return { results, peakInFlight };
}

/** Asserts the recorded wire order is strictly increasing. */
function assertStrictlyIncreasing(dispatched: number[], context: string): void {
  for (let i = 1; i < dispatched.length; i++) {
    assert(
      dispatched[i]! > dispatched[i - 1]!,
      `${context}: nonce ${dispatched[i]} reached the wire after ${dispatched[i - 1]} (order: ${dispatched.join(", ")})`,
    );
  }
}

// ============================================================
// Tests
// ============================================================

describe("executeWithShell dispatch order", () => {
  test("holds when signatures complete in reverse order", async () => {
    const harness = createHarness(true);
    // The first nonce signs slowest and the last signs fastest, so completion order is the exact
    // reverse of issue order — the case that distinguishes the default ordered policy from bounded dispatch.
    await runConcurrent(harness, 10, [9, 8, 7, 6, 5, 4, 3, 2, 1, 0]);

    assertEquals(harness.dispatched.length, 10);
    assertStrictlyIncreasing(harness.dispatched, "reversed signing order");
  });

  test("holds under jittered signing latency", async () => {
    const harness = createHarness(true);
    // Exact deterministic completion permutation of mixed signing latencies.
    const releaseOrder = [7, 1, 3, 5, 8, 2, 6, 9, 0, 4];
    await runConcurrent(harness, 10, releaseOrder);

    assertEquals(harness.dispatched.length, 10);
    assertStrictlyIncreasing(harness.dispatched, "jittered signing order");
  });

  test("a failed signature leaves a nonce gap without stalling or reordering the rest", async () => {
    // Each position matters: failing first, in the middle, and last exercise different sides of
    // the chain — in particular that a burned nonce still waits its turn before releasing, so a
    // later request cannot overtake an earlier one that is still signing.
    for (const failAt of [0, 3, 7]) {
      const harness = createHarness(true);
      const { results } = await runConcurrent(harness, 8, [7, 6, 5, 4, 3, 2, 1, 0], failAt);

      assertEquals(results.filter((r) => r.status === "rejected").length, 1, `failAt=${failAt}: one rejection`);
      assertEquals(harness.dispatched.length, 7, `failAt=${failAt}: the other seven still dispatch`);
      assertStrictlyIncreasing(harness.dispatched, `failAt=${failAt}`);
    }
  });

  test("signing runs concurrently across callers on one wallet", async () => {
    const harness = createHarness(true);
    const { peakInFlight } = await runConcurrent(harness, 8, [0, 1, 2, 3, 4, 5, 6, 7]);

    assertEquals(peakInFlight, 8, "all 8 callers must enter signing simultaneously before any finishes");
    assertEquals(harness.dispatched.length, 8);
    assertStrictlyIncreasing(harness.dispatched, "concurrent signing");
  });

  test("sequential callers still dispatch in order", async () => {
    const harness = createHarness(false);
    for (let i = 0; i < 5; i++) {
      await executeWithShell(harness.config, async (_nonce) => {
        return { action: { type: "test" }, signature: { r: "0x0", s: "0x0", v: 27 }, extras: {} };
      });
    }

    assertEquals(harness.dispatched.length, 5);
    assertStrictlyIncreasing(harness.dispatched, "sequential callers");
  });
});
