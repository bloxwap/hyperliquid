/**
 * Targeted offline unit tests achieving 100% line and function coverage across
 * API schemas, exchange execution base/client, order batcher, subscription tracking,
 * fastAssetCtxs, and utility format/symbolConverter modules.
 * @module
 */

import { describe, expect, test } from "bun:test";
import { HyperliquidError, parse } from "../../src/_base.ts";
import { OrderBatcher } from "../../src/actions/orderBatcher.ts";
import { Decimal } from "../../src/api/_schemas.ts";
import { reserveDispatch } from "../../src/api/exchange/_methods/_base/_dispatch.ts";
import { executeWithShell } from "../../src/api/exchange/_methods/_base/_shell.ts";
import { assertExpiresAfterTimestamp } from "../../src/api/exchange/_methods/_base/_timestamp.ts";
import { configWallet } from "../../src/api/exchange/_methods/_base/_wallet.ts";
import { executeL1Action } from "../../src/api/exchange/_methods/_base/execute.ts";
import { ExchangeClient } from "../../src/api/exchange/client.ts";
import { ON_TRACKED_UNSUBSCRIBE } from "../../src/api/subscription/_methods/_base/_identity.ts";
import { SubscriptionTracker } from "../../src/api/subscription/_methods/_base/_tracking.ts";
import { fastAssetCtxs } from "../../src/api/subscription/_methods/fastAssetCtxs.ts";
import { createFastLocalWallet } from "../../src/signing/_fastWallet.ts";
import { preloadPrivateKeyWallet } from "../../src/signing/_privateKeyWallet.ts";
import type { IRequestTransport, ISubscriptionTransport } from "../../src/transport/mod.ts";
import { FormatError, floatToWire } from "../../src/utils/_format.ts";
import { SymbolConverter } from "../../src/utils/_symbolConverter.ts";
import { FakeRuntime } from "../_fakeRuntime.ts";

// Default Foundry/Anvil account #0 (0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266).
const ANVIL_ACCOUNT_0 = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80" as const;
const SAMPLE_SIG = {
  r: "0x1111111111111111111111111111111111111111111111111111111111111111",
  s: "0x2222222222222222222222222222222222222222222222222222222222222222",
  v: 27,
} as const;

function makeMockTransport(response: unknown = { status: "ok", response: { type: "default" } }): IRequestTransport {
  return {
    isTestnet: false,
    request: async <T>(): Promise<T> => response as T,
  };
}

describe("api/_schemas coverage", () => {
  test("expandExponentNotation places decimal point inside digit sequence", () => {
    expect(parse(Decimal, "1.23e1")).toBe("12.3");
    expect(parse(Decimal, "-4.567E2")).toBe("-456.7");
  });
});

describe("utils/_format coverage", () => {
  test("floatToWire handles carries across the decimal point with and without trailing integer zeros", () => {
    expect(() => floatToWire(1.999999998)).toThrow(FormatError);
    expect(() => floatToWire(9.999999998)).toThrow(FormatError);
    expect(() => floatToWire(-9.999999998)).toThrow(FormatError);
    expect(() => floatToWire(19.999999998)).toThrow(FormatError);
  });
});

describe("utils/_symbolConverter coverage", () => {
  test("SymbolConverter filters builder dexs by explicit array and returns null for unknown recurring price class", async () => {
    const transport: IRequestTransport = {
      isTestnet: false,
      request: async <T>(_endpoint: "info" | "exchange" | "explorer", payload: unknown): Promise<T> => {
        const body = payload as { type: string; dex?: string };
        switch (body.type) {
          case "meta":
            if (body.dex === "flx") {
              return {
                universe: [{ name: "flx:GOLD", szDecimals: 2, maxLeverage: 10 }],
                marginTables: [],
              } as T;
            }
            return {
              universe: [{ name: "BTC", szDecimals: 5, maxLeverage: 50 }],
              marginTables: [],
            } as T;
          case "spotMeta":
            return {
              tokens: [
                {
                  name: "USDC",
                  szDecimals: 8,
                  weiDecimals: 8,
                  index: 0,
                  tokenId: "0x00000000000000000000000000000000",
                  isCanonical: true,
                  evmContract: null,
                  fullName: null,
                  deployerTradingFeeShare: "0.0",
                },
              ],
              universe: [],
            } as T;
          case "perpDexs":
            return [
              null,
              {
                name: "flx",
                fullName: "Felix",
                deployer: "0x0000000000000000000000000000000000000001",
                oracleUpdater: null,
                feeRecipient: null,
                assetToStreamingOiCap: [],
                subDeployers: [],
              },
              {
                name: "other",
                fullName: "Other",
                deployer: "0x0000000000000000000000000000000000000002",
                oracleUpdater: null,
                feeRecipient: null,
                assetToStreamingOiCap: [],
                subDeployers: [],
              },
            ] as T;
          case "outcomeMeta":
            return {
              outcomes: [
                {
                  outcome: 7,
                  name: "Unknown class",
                  description: "class:priceBinaryFuture|underlying:BTC|expiry:20260601-1200",
                  sideSpecs: [{ name: "Yes" }, { name: "No" }],
                },
              ],
              questions: [],
            } as T;
          default:
            throw new Error(`Unexpected info request: ${body.type}`);
        }
      },
    };

    const converter = await SymbolConverter.create({ transport, dexs: ["flx"] });
    expect(converter.getAssetId("flx:GOLD")).toBe(110000);
    expect(converter.getAssetId("BTC")).toBe(0);
    // Unknown recurring price class returns null from _recurringPriceSlug so no slug is registered.
    expect(converter.getAssetId("btc-above-100000-yes-jun-01-1200")).toBeUndefined();
  });
});

describe("api/exchange/_methods/_base/_timestamp coverage", () => {
  test("assertExpiresAfterTimestamp rejects non-safe-integer values", () => {
    expect(() => assertExpiresAfterTimestamp(1.5, Date.now())).toThrow(HyperliquidError);
    expect(() => assertExpiresAfterTimestamp(Number.NaN, Date.now())).toThrow(
      "expiresAfter must be a safe integer millisecond timestamp",
    );
  });
});

describe("api/exchange/_methods/_base/_dispatch coverage", () => {
  test("reserveDispatch rejects invalid nonces, traverses right subtree in blockedBefore, and rejects released waiters", async () => {
    const limits = { maxOvertakes: 1, maxPending: 32 };
    expect(() => reserveDispatch("cov-dispatch-invalid", -1, limits)).toThrow(
      "Bounded dispatch requires strictly increasing unique nonces",
    );

    // Promote a lane to treap and create a deep enough tree that blockedBefore descends into root.right.
    const key = "cov-dispatch-treap";
    const reservations = [];
    for (let i = 1; i <= 24; i++) {
      reservations.push(reserveDispatch(key, i, limits));
    }
    // Spend credit on older entries via middle sends so multiple nodes across both subtrees hit credit=0.
    // Release early reservations so the earliest unexhausted prefixes stay > 0 while a later node has credit=0.
    for (let i = 0; i < 6; i++) reservations[i].release();
    // Send reservation at index 10 (nonce 11): debits nonces 7..10 from credit=1 -> 0.
    await reservations[10].wait();
    // Release nonces 7..9 so only nonce 10 (in right half relative to root or vice versa) holds credit=0.
    for (let i = 6; i < 9; i++) reservations[i].release();

    // Queue a waiter behind the exhausted reservation, then release it while queued to hit lines 407-408.
    const ctrl = new AbortController();
    const waiterPromise = reservations[20].wait(ctrl.signal);
    // Also exercise blockedBefore across several nonces before releasing.
    const blockedPromise = reservations[18].wait();
    reservations[20].release();
    await expect(waiterPromise).rejects.toThrow("Dispatch reservation was released");

    // Release nonce 10 so blockedPromise unblocks cleanly, then clean up all remaining reservations.
    reservations[9].release();
    await blockedPromise;
    for (const r of reservations) r.release();

    // Second treap pass with varied nonces where left subtree has minCredit > 0 and right subtree has minCredit = 0.
    const key2 = "cov-dispatch-right";
    const res2 = [];
    for (let i = 1; i <= 20; i++) {
      res2.push(reserveDispatch(key2, i, { maxOvertakes: 2, maxPending: 32 }));
    }
    // Send two later nonces to zero credits, release half, keep probing to cover right-branch recursion.
    await res2[15].wait();
    await res2[16].wait();
    // Release 0..13 one by one and probe res2[18] / res2[19] to walk both left and right branches of treap.
    for (let i = 0; i < 14; i++) res2[i].release();
    const queued = res2[18].wait();
    res2[14].release();
    await queued;
    for (const r of res2) r.release();
  });
});

describe("api/exchange/_methods/_base/_shell and execute coverage", () => {
  test("zero-hop sync fast path, prepareOnly fast path, mixed ordered/bounded guard, and skipValidation string expiresAfter", async () => {
    const wallet = await createFastLocalWallet(ANVIL_ACCOUNT_0, { wasm: false });
    const transport = makeMockTransport();
    const now = Date.now();

    // 1. Zero-hop synchronous ordered fast path (without and with extras.expiresAfter).
    const res1 = await executeWithShell<{ status: "ok" }>({ transport, wallet }, () => ({
      action: { type: "noop" },
      signature: SAMPLE_SIG,
    }));
    expect(res1.status).toBe("ok");

    const res2 = await executeWithShell<{ status: "ok" }>({ transport, wallet }, () => ({
      action: { type: "noop" },
      signature: SAMPLE_SIG,
      extras: { expiresAfter: now + 60_000 },
    }));
    expect(res2.status).toBe("ok");

    // 2. Abort during sync build in zero-hop fast path (line 222).
    const abortInBuild = new AbortController();
    await expect(
      executeWithShell(
        { transport, wallet },
        () => {
          abortInBuild.abort(new Error("aborted during build"));
          return { action: { type: "noop" }, signature: SAMPLE_SIG };
        },
        abortInBuild.signal,
      ),
    ).rejects.toThrow("aborted during build");

    // 3. prepareOnly fast path (sync build, async build, with expiresAfter, and abort during build).
    const preparedSync = await executeWithShell<{ action: unknown; nonce: number; expiresAfter?: number }>(
      { transport, wallet },
      () => ({ action: { type: "noop" }, signature: SAMPLE_SIG, extras: { expiresAfter: now + 60_000 } }),
      undefined,
      true,
    );
    expect(preparedSync.expiresAfter).toBe(now + 60_000);

    const preparedAsync = await executeWithShell<{ action: unknown; nonce: number }>(
      { transport, wallet },
      async () => ({ action: { type: "noop" }, signature: SAMPLE_SIG }),
      undefined,
      true,
    );
    expect(preparedAsync.action).toEqual({ type: "noop" });

    const abortInPrepare = new AbortController();
    await expect(
      executeWithShell(
        { transport, wallet },
        () => {
          abortInPrepare.abort(new Error("aborted in prepare"));
          return { action: { type: "noop" }, signature: SAMPLE_SIG };
        },
        abortInPrepare.signal,
        true,
      ),
    ).rejects.toThrow("aborted in prepare");

    // 4. Mixing ordered and bounded on the unlocked fast path (line 201).
    let releaseAsyncBuild!: () => void;
    const asyncOrdered = executeWithShell(
      { transport, wallet },
      () =>
        new Promise((resolve) => {
          releaseAsyncBuild = () => resolve({ action: { type: "noop" }, signature: SAMPLE_SIG });
        }),
    );
    // Allow asyncOrdered to claim dispatchChains synchronously after address lookup.
    await Promise.resolve();
    await expect(
      executeWithShell(
        { transport, wallet, dispatchPolicy: { mode: "bounded", maxOvertakes: 2, maxPending: 4 } },
        () => ({ action: { type: "noop" }, signature: SAMPLE_SIG }),
      ),
    ).rejects.toThrow("Cannot mix ordered and bounded calls for an active signer/network");
    releaseAsyncBuild();
    await asyncOrdered;

    // 5. executeL1Action with skipValidation: true and string expiresAfter (execute.ts line 110).
    const resSkip = await executeL1Action<{ status: "ok" }>(
      { transport, wallet },
      { type: "noop" },
      { expiresAfter: String(now + 60_000), skipValidation: true },
    );
    expect(resSkip.status).toBe("ok");
  });
});

describe("api/exchange/client coverage", () => {
  test("ExchangeClient constructor swallows background preload rejection for out-of-range raw private key", async () => {
    const transport = makeMockTransport();
    // 64 hex zeroes passes format check in configWallet but fails secp256k1 scalar range inside preloadPrivateKeyWallet.
    const zeroKey = `0x${"00".repeat(32)}` as const;
    const client = new ExchangeClient({ transport, wallet: zeroKey });
    expect(client).toBeInstanceOf(ExchangeClient);
    // Await the memoized preload promise directly so the constructor's `.catch(() => {})` handler settles deterministically.
    await expect(preloadPrivateKeyWallet(configWallet(client.config))).rejects.toThrow("secp256k1 scalar range");
  });
});

let dupNonceModuleCounter = 0;

describe("api/exchange/_methods/_base/_nonce duplicate realm warning coverage", () => {
  test("loading a second module instance triggers the one-time duplicate-package warning", async () => {
    const state = (globalThis as Record<symbol, { duplicateWarned?: boolean } | undefined>)[
      Symbol.for("@bloxwap/hyperliquid/nonce-state")
    ];
    const prevWarned = state?.duplicateWarned;
    if (state) state.duplicateWarned = false;

    const warnings: string[] = [];
    const origWarn = console.warn;
    console.warn = (...args: unknown[]) => {
      warnings.push(args.map(String).join(" "));
    };
    try {
      const dupSpec = `../../src/api/exchange/_methods/_base/_nonce.ts?cov-dup=${++dupNonceModuleCounter}`;
      const dup = (await import(dupSpec)) as typeof import("../../src/api/exchange/_methods/_base/_nonce.ts");
      expect(typeof dup.globalNonceManager.getNonce).toBe("function");
    } finally {
      console.warn = origWarn;
      if (state && prevWarned !== undefined) state.duplicateWarned = prevWarned;
    }
    expect(warnings.some((w) => w.includes("More than one copy of this package"))).toBe(true);
  });
});

describe("actions/orderBatcher coverage", () => {
  const sampleOrder = {
    a: 0,
    b: true,
    p: "30000",
    s: "0.1",
    r: false,
    t: { limit: { tif: "Gtc" as const } },
  };

  test("validates constructor limits, handles filled/invalid statuses, NUL vaultAddress key, and partial queued abort", async () => {
    const wallet = await createFastLocalWallet(ANVIL_ACCOUNT_0, { wasm: false });
    const transport = makeMockTransport();

    // Invalid limits throw RangeError (line 119).
    expect(() => new OrderBatcher({ transport, wallet }, { maxQueueSize: 0 })).toThrow(RangeError);
    expect(() => new OrderBatcher({ transport, wallet }, { maxBatchSize: -1 })).toThrow(RangeError);
    expect(() => new OrderBatcher({ transport, wallet }, { flushIntervalMs: -1 })).toThrow(RangeError);

    // Filled status (lines 29-39) and malformed status (line 42).
    let nextStatuses: unknown[] = [{ filled: { oid: 42, totalSz: "0.1", avgPx: "30000" } }];
    const statusTransport: IRequestTransport = {
      isTestnet: false,
      request: async <T>(): Promise<T> =>
        ({ status: "ok", response: { type: "order", data: { statuses: nextStatuses } } }) as T,
    };
    const runtime = new FakeRuntime();
    const batcher = new OrderBatcher(
      { transport: statusTransport, wallet },
      { maxBatchSize: 10, flushIntervalMs: 50, runtime },
    );

    const filledPromise = batcher.enqueue(sampleOrder);
    await batcher.flush();
    expect(await filledPromise).toEqual({ filled: { oid: 42, totalSz: "0.1", avgPx: "30000" } });

    nextStatuses = [{ unknownShape: 1 }];
    const badPromise = batcher.enqueue(sampleOrder);
    await batcher.flush();
    await expect(badPromise).rejects.toThrow();

    // Enqueue 2 compatible orders, abort 1 while queued so _decrementQueued hits remaining > 0 (line 235).
    nextStatuses = ["waitingForFill"];
    const ctrl = new AbortController();
    const p1 = batcher.enqueue(sampleOrder, { signal: ctrl.signal });
    const p2 = batcher.enqueue(sampleOrder);
    ctrl.abort(new Error("cancel first"));
    await expect(p1).rejects.toThrow("cancel first");
    await batcher.flush();
    expect(await p2).toBe("waitingForFill");

    // Vault address containing NUL byte exercises JSON.stringify fallback partition key (line 162).
    const nulCtrl = new AbortController();
    const nulPromise = batcher.enqueue(sampleOrder, {
      vaultAddress: "0x0000000000000000000000000000000000000001\0" as `0x${string}`,
      signal: nulCtrl.signal,
    });
    nulCtrl.abort(new Error("cancelled nul"));
    await expect(nulPromise).rejects.toThrow("cancelled nul");

    await batcher.close();
  });
});

describe("api/subscription fastAssetCtxs & SubscriptionTracker error paths coverage", () => {
  test("fastAssetCtxs retires recipient on async rejection and synchronous throw", async () => {
    const rejectingTransport: ISubscriptionTransport = {
      subscribe: () => Promise.reject(new Error("async sub failure")),
    };
    await expect(fastAssetCtxs({ transport: rejectingTransport }, () => {})).rejects.toThrow("async sub failure");

    const throwingTransport: ISubscriptionTransport = {
      subscribe: () => {
        throw new Error("sync sub failure");
      },
    };
    expect(() => fastAssetCtxs({ transport: throwingTransport }, () => {})).toThrow("sync sub failure");
  });

  test("SubscriptionTracker cleans up pending retire hook when inner subscribe throws synchronously", () => {
    let retired = false;
    const throwingTransport: ISubscriptionTransport = {
      subscribe: () => {
        throw new Error("sync inner failure");
      },
    };
    const tracker = new SubscriptionTracker(throwingTransport);
    expect(() =>
      tracker.subscribe("ch", { type: "ch" }, () => {}, {
        [ON_TRACKED_UNSUBSCRIBE]: () => {
          retired = true;
        },
      }),
    ).toThrow("sync inner failure");
    expect(retired).toBe(false);
  });
});
