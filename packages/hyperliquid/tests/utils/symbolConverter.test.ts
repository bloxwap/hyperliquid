/**
 * Tests for SymbolConverter: symbol/asset-id mapping for perps, spot pairs,
 * builder dexs and outcome markets.
 * @module
 */

import { beforeAll, describe, test } from "bun:test";
import { assertEquals } from "@jsr/std__assert";
import { HttpTransport, type IRequestTransport } from "@bloxwap/hyperliquid";
import { SymbolConverter } from "@bloxwap/hyperliquid/utils";
import type { OutcomeMetaResponse, SpotMetaResponse } from "@bloxwap/hyperliquid/api/info";
import { OFFLINE } from "../_offline.ts";

// ============================================================
// Helpers
// ============================================================

/** Builds a request transport that serves a fixed `outcomeMeta` and empty perpetual/spot metadata. */
function createOutcomeTransport(outcomeMeta: OutcomeMetaResponse): IRequestTransport {
  const responses: Record<string, unknown> = {
    meta: { universe: [] },
    spotMeta: { tokens: [], universe: [] },
    outcomeMeta,
  };
  return {
    isTestnet: false,
    request<T>(_endpoint: "info" | "exchange" | "explorer", payload: unknown): Promise<T> {
      const { type } = payload as { type: string };
      return Promise.resolve(responses[type] as T);
    },
  };
}

/** Builds a request transport that serves a fixed `spotMeta` and empty perpetual/outcome metadata. */
function createSpotTransport(spotMeta: SpotMetaResponse): IRequestTransport {
  const responses: Record<string, unknown> = {
    meta: { universe: [] },
    spotMeta,
    outcomeMeta: { outcomes: [], questions: [] },
  };
  return {
    isTestnet: false,
    request<T>(_endpoint: "info" | "exchange" | "explorer", payload: unknown): Promise<T> {
      const { type } = payload as { type: string };
      return Promise.resolve(responses[type] as T);
    },
  };
}

// ============================================================
// Test Data
// ============================================================

const PERP_EXPECTATIONS = {
  BTC: { assetId: 0, szDecimals: 5 },
  ETH: { assetId: 1, szDecimals: 4 },
} as const;

const SPOT_EXPECTATIONS = {
  "PURR/USDC": { assetId: 10000, szDecimals: 0, pairId: "PURR/USDC" },
  "HYPE/USDC": { assetId: 10107, szDecimals: 2, pairId: "@107" },
} as const;

const DEX_EXPECTATIONS = {
  "test:ABC": { assetId: 110000 },
  "unit:ES": { assetId: 120000 },
} as const;

/** A trimmed `spotMeta` response with one canonical pair, modeled on real mainnet data. */
const SPOT_META: SpotMetaResponse = {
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
      deployerTradingFeeShare: "0",
    },
    {
      name: "PURR",
      szDecimals: 0,
      weiDecimals: 0,
      index: 1,
      tokenId: "0x00000000000000000000000000000001",
      isCanonical: true,
      evmContract: null,
      fullName: null,
      deployerTradingFeeShare: "0",
    },
  ],
  universe: [{ tokens: [1, 0], name: "@1", index: 0, isCanonical: true }],
};

/** A trimmed `outcomeMeta` response covering every supported market type, modeled on real mainnet data. */
const OUTCOME_META: OutcomeMetaResponse = {
  outcomes: [
    {
      outcome: 220,
      name: "Recurring",
      description: "class:priceBinary|underlying:BTC|expiry:20260608-0600|targetPrice:61720|period:1d",
      sideSpecs: [{ name: "Yes" }, { name: "No" }],
      quoteToken: "USDC",
    },
    {
      outcome: 222,
      name: "Recurring Named Outcome",
      description: "index:0",
      sideSpecs: [{ name: "Yes" }, { name: "No" }],
      quoteToken: "USDC",
    },
    {
      outcome: 223,
      name: "Recurring Named Outcome",
      description: "index:1",
      sideSpecs: [{ name: "Yes" }, { name: "No" }],
      quoteToken: "USDC",
    },
    {
      outcome: 224,
      name: "Recurring Named Outcome",
      description: "index:2",
      sideSpecs: [{ name: "Yes" }, { name: "No" }],
      quoteToken: "USDC",
    },
    {
      outcome: 170,
      name: "NBA Finals Game 3",
      description: "metadata=category:sports|subCategory:basketball",
      sideSpecs: [{ name: "San Antonio" }, { name: "New York" }],
      quoteToken: "USDC",
    },
    {
      outcome: 173,
      name: "Argentina",
      description: "",
      sideSpecs: [{ name: "Yes" }, { name: "No" }],
      quoteToken: "USDC",
    },
    {
      outcome: 101,
      name: "Below 4.3%",
      description: "",
      sideSpecs: [{ name: "Yes" }, { name: "No" }],
      quoteToken: "USDC",
    },
    {
      outcome: 100,
      name: "Fallback",
      description: "",
      sideSpecs: [{ name: "Yes" }, { name: "No" }],
      quoteToken: "USDC",
    },
    {
      outcome: 171,
      name: "Fallback",
      description: "",
      sideSpecs: [{ name: "Yes" }, { name: "No" }],
      quoteToken: "USDC",
    },
    {
      outcome: 221,
      name: "Recurring Fallback",
      description: "",
      sideSpecs: [{ name: "Yes" }, { name: "No" }],
      quoteToken: "USDC",
    },
  ],
  questions: [
    {
      question: 33,
      name: "Recurring",
      description: "class:priceBucket|underlying:BTC|expiry:20260608-0600|priceThresholds:60485,62954|period:1d",
      fallbackOutcome: 221,
      namedOutcomes: [222, 223, 224],
      settledNamedOutcomes: [],
    },
    {
      question: 32,
      name: "2026 World Cup Champion",
      description: "",
      fallbackOutcome: 171,
      namedOutcomes: [173],
      settledNamedOutcomes: [],
    },
    {
      question: 19,
      name: "May CPI year-over-year",
      description: "",
      fallbackOutcome: 100,
      namedOutcomes: [101],
      settledNamedOutcomes: [],
    },
  ],
};

// ============================================================
// Tests
// ============================================================

describe.skipIf(OFFLINE)("SymbolConverter", () => {
  const transport = new HttpTransport();

  // Loaded once for the whole group: `describe` bodies cannot await, and the mainnet metadata
  // fetch is the same for every case below.
  let converter: SymbolConverter;

  beforeAll(async () => {
    converter = await SymbolConverter.create({ transport });
  });

  describe("getAssetId()", () => {
    test("perpetuals", () => {
      assertEquals(converter.getAssetId("BTC"), PERP_EXPECTATIONS.BTC.assetId);
      assertEquals(converter.getAssetId("ETH"), PERP_EXPECTATIONS.ETH.assetId);
    });

    test("spot", () => {
      assertEquals(converter.getAssetId("PURR/USDC"), SPOT_EXPECTATIONS["PURR/USDC"].assetId);
      assertEquals(converter.getAssetId("HYPE/USDC"), SPOT_EXPECTATIONS["HYPE/USDC"].assetId);
    });

    test("non-existent returns undefined", () => {
      assertEquals(converter.getAssetId("NONEXISTENT"), undefined);
      assertEquals(converter.getAssetId("NONE/EXISTENT"), undefined);
    });
  });

  describe("getSzDecimals()", () => {
    test("perpetuals", () => {
      assertEquals(converter.getSzDecimals("BTC"), PERP_EXPECTATIONS.BTC.szDecimals);
      assertEquals(converter.getSzDecimals("ETH"), PERP_EXPECTATIONS.ETH.szDecimals);
    });

    test("spot", () => {
      assertEquals(converter.getSzDecimals("PURR/USDC"), SPOT_EXPECTATIONS["PURR/USDC"].szDecimals);
      assertEquals(converter.getSzDecimals("HYPE/USDC"), SPOT_EXPECTATIONS["HYPE/USDC"].szDecimals);
    });

    test("non-existent returns undefined", () => {
      assertEquals(converter.getSzDecimals("NONEXISTENT"), undefined);
      assertEquals(converter.getSzDecimals("NONE/EXISTENT"), undefined);
    });
  });

  describe("getSpotPairId()", () => {
    test("existing pair", () => {
      assertEquals(converter.getSpotPairId("PURR/USDC"), SPOT_EXPECTATIONS["PURR/USDC"].pairId);
      assertEquals(converter.getSpotPairId("HYPE/USDC"), SPOT_EXPECTATIONS["HYPE/USDC"].pairId);
    });

    test("non-existent returns undefined", () => {
      assertEquals(converter.getSpotPairId("NONE/EXISTENT"), undefined);
      assertEquals(converter.getSpotPairId("BTC"), undefined);
    });
  });

  describe("getSymbolBySpotPairId()", () => {
    test("existing pair id", () => {
      assertEquals(converter.getSymbolBySpotPairId(SPOT_EXPECTATIONS["PURR/USDC"].pairId), "PURR/USDC");
      assertEquals(converter.getSymbolBySpotPairId(SPOT_EXPECTATIONS["HYPE/USDC"].pairId), "HYPE/USDC");
    });

    test("non-existent returns undefined", () => {
      assertEquals(converter.getSymbolBySpotPairId("@999999"), undefined);
      assertEquals(converter.getSymbolBySpotPairId("NONEXISTENT"), undefined);
    });
  });

  test("reload()", async () => {
    const freshConverter = new SymbolConverter({ transport });

    // Before reload, mappings are empty
    const before = freshConverter.getAssetId("BTC");
    assertEquals(before, undefined);

    // After reload, mappings are populated
    await freshConverter.reload();
    const after = freshConverter.getAssetId("BTC");
    assertEquals(after, PERP_EXPECTATIONS.BTC.assetId);
  });

  describe("create({ dexs })", () => {
    const testnetTransport = new HttpTransport({ isTestnet: true });

    test("dexs: false excludes all dexs", async () => {
      const conv = await SymbolConverter.create({ transport: testnetTransport, dexs: false });

      assertEquals(conv.getAssetId("test:ABC"), undefined);
      assertEquals(conv.getAssetId("unit:ES"), undefined);
    });

    test("dexs: [] excludes all dexs", async () => {
      const conv = await SymbolConverter.create({ transport: testnetTransport, dexs: [] });

      assertEquals(conv.getAssetId("test:ABC"), undefined);
      assertEquals(conv.getAssetId("unit:ES"), undefined);
    });

    test("dexs: [specific] includes only specified", async () => {
      const conv = await SymbolConverter.create({ transport: testnetTransport, dexs: ["test"] });

      assertEquals(conv.getAssetId("test:ABC"), DEX_EXPECTATIONS["test:ABC"].assetId);
      assertEquals(conv.getAssetId("unit:ES"), undefined);
    });

    test("dexs: true includes all dexs", async () => {
      const conv = await SymbolConverter.create({ transport: testnetTransport, dexs: true });

      assertEquals(conv.getAssetId("test:ABC"), DEX_EXPECTATIONS["test:ABC"].assetId);
      assertEquals(conv.getAssetId("unit:ES"), DEX_EXPECTATIONS["unit:ES"].assetId);
    });
  });
});

describe("SymbolConverter outcome markets", () => {
  // Fed by a stub transport, so this group stays runnable offline.
  let converter: SymbolConverter;

  beforeAll(async () => {
    converter = await SymbolConverter.create({ transport: createOutcomeTransport(OUTCOME_META) });
  });

  describe("getAssetId()", () => {
    test("recurring binary", () => {
      assertEquals(converter.getAssetId("btc-above-61720-yes-jun-08-0600"), 100002200);
      assertEquals(converter.getAssetId("btc-above-61720-no-jun-08-0600"), 100002201);
    });

    test("recurring bucket", () => {
      assertEquals(converter.getAssetId("btc-price-range-jun-08-0600-below-60485-yes"), 100002220);
      assertEquals(converter.getAssetId("btc-price-range-jun-08-0600-60485-to-62954-yes"), 100002230);
      assertEquals(converter.getAssetId("btc-price-range-jun-08-0600-above-62954-yes"), 100002240);
    });

    test("sports", () => {
      assertEquals(converter.getAssetId("nba-finals-game-3-san-antonio"), 100001700);
      assertEquals(converter.getAssetId("nba-finals-game-3-new-york"), 100001701);
    });

    test("categorical", () => {
      assertEquals(converter.getAssetId("2026-world-cup-champion-argentina-yes"), 100001730);
      assertEquals(converter.getAssetId("2026-world-cup-champion-argentina-no"), 100001731);
      assertEquals(converter.getAssetId("may-cpi-year-over-year-below-43-yes"), 100001010);
    });

    test("fallback outcomes are skipped", () => {
      assertEquals(converter.getAssetId("fallback"), undefined);
      assertEquals(converter.getAssetId("recurring-fallback"), undefined);
    });

    test("malformed recurring expiry months or truncated expiries are skipped cleanly", async () => {
      const malformed = await SymbolConverter.create({
        transport: createOutcomeTransport({
          outcomes: [
            {
              outcome: 1,
              name: "BadMonth",
              description: "class:priceBinary|underlying:BTC|expiry:20269908-0600|targetPrice:100",
              sideSpecs: [{ name: "Yes" }],
              quoteToken: "USDC",
            },
            {
              outcome: 2,
              name: "ShortExpiry",
              description: "class:priceBinary|underlying:BTC|expiry:20260608|targetPrice:100",
              sideSpecs: [{ name: "Yes" }],
              quoteToken: "USDC",
            },
          ],
          questions: [],
        }),
      });
      assertEquals(malformed.getAssetId("btc-above-100-yes-undefined-08-0600"), undefined);
      assertEquals(malformed.getAssetId("btc-above-100-yes-jun-08-"), undefined);
    });
  });

  test("getSzDecimals()", () => {
    // Outcome markets take integer sizes only (HIP-4): fractional sizes are rejected.
    assertEquals(converter.getSzDecimals("nba-finals-game-3-san-antonio"), 0);
    assertEquals(converter.getSzDecimals("2026-world-cup-champion-argentina-yes"), 0);
  });
});

describe("SymbolConverter spot pair lookups", () => {
  // Fed by a stub transport, so this group stays runnable offline.
  let converter: SymbolConverter;

  beforeAll(async () => {
    converter = await SymbolConverter.create({ transport: createSpotTransport(SPOT_META) });
  });

  test("getSpotPairId()", () => {
    assertEquals(converter.getSpotPairId("PURR/USDC"), "@1");
    assertEquals(converter.getSpotPairId("NONE/EXISTENT"), undefined);
  });

  test("getSymbolBySpotPairId()", () => {
    assertEquals(converter.getSymbolBySpotPairId("@1"), "PURR/USDC");
    assertEquals(converter.getSymbolBySpotPairId("@999999"), undefined);
    assertEquals(converter.getSymbolBySpotPairId("PURR/USDC"), undefined);
  });
});
