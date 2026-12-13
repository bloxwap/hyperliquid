import { ApiRequestError } from "@bloxwap/hyperliquid";
import { buildOrder, type OrderParameters, OrderRequest, order } from "@bloxwap/hyperliquid/api/exchange";
import { formatPrice, formatSize } from "@bloxwap/hyperliquid/utils";
import * as v from "valibot";
import { describe, expect, test } from "bun:test";
import { assertRejects, assertThrows } from "@jsr/std__assert";
import { ValidationError } from "@bloxwap/hyperliquid";
import type { IRequestTransport } from "@bloxwap/hyperliquid";
import { privateKeyToAccount } from "viem/accounts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { allMids, runTest, symbolConverter, topUpPerp } from "./_t.ts";

runTest({
  name: "order",
  codeTestFn: async (_t, exchClient) => {
    const sourceFile = new URL("../../../src/api/exchange/_methods/order.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "OrderSuccessResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(v.object(OrderRequest.entries.action.entries), ["type"]));

    await topUpPerp(exchClient, "80");
    await exchClient.approveBuilderFee({
      maxFeeRate: "0.001%",
      builder: "0xe019d6167E7e324aEd003d94098496b6d986aB05",
    });

    const id = symbolConverter.getAssetId("SOL")!;
    const szDecimals = symbolConverter.getSzDecimals("SOL")!;
    const midPx = allMids["SOL"];

    const pxUp = formatPrice(parseFloat(midPx) * 1.05, szDecimals);
    const pxDown = formatPrice(parseFloat(midPx) * 0.95, szDecimals);
    const sz = formatSize(15 / parseFloat(midPx), szDecimals);

    const params: OrderParameters[] = [
      // resting | limit | Gtc | no cloid | grouping=default
      {
        orders: [{ a: id, b: true, p: pxDown, s: sz, r: false, t: { limit: { tif: "Gtc" } } }],
      },
      // resting | limit | Alo | cloid
      {
        orders: [
          {
            a: id,
            b: true,
            p: pxDown,
            s: sz,
            r: false,
            t: { limit: { tif: "Alo" } },
            c: "0x17a5a40306205a0c6d60c7264153781c",
          },
        ],
        grouping: "na",
      },
      // filled | limit | Ioc | cloid
      {
        orders: [
          {
            a: id,
            b: true,
            p: pxUp,
            s: sz,
            r: false,
            t: { limit: { tif: "Ioc" } },
            c: "0x27a5a40306205a0c6d60c7264153781c",
          },
        ],
        grouping: "na",
      },
      // filled | limit | FrontendMarket | b=false | builder
      {
        orders: [{ a: id, b: false, p: pxDown, s: sz, r: false, t: { limit: { tif: "FrontendMarket" } } }],
        grouping: "na",
        builder: { b: "0xe019d6167E7e324aEd003d94098496b6d986aB05", f: 1 },
      },
      // trigger | tp | isMarket=true | r=true | normalTpsl
      {
        orders: [
          { a: id, b: false, p: pxDown, s: sz, r: false, t: { limit: { tif: "Gtc" } } },
          {
            a: id,
            b: true,
            p: pxDown,
            s: sz,
            r: true,
            t: { trigger: { isMarket: true, tpsl: "tp", triggerPx: pxUp } },
          },
        ],
        grouping: "normalTpsl",
      },
      // trigger | sl | isMarket=false | positionTpsl
      {
        orders: [
          {
            a: id,
            b: false,
            p: pxUp,
            s: sz,
            r: true,
            t: { trigger: { isMarket: false, tpsl: "sl", triggerPx: pxDown } },
          },
        ],
        grouping: "positionTpsl",
      },
    ];

    // Priority order: grouping={p:N} requires IOC on a perp asset; the temp account
    // has no resting orders to match against, so this rejects with "Order could not
    // immediately match". p=0 means no priority cost (no delegatable balance required).
    const priorityParam: OrderParameters = {
      orders: [{ a: id, b: true, p: pxDown, s: sz, r: false, t: { limit: { tif: "Ioc" } } }],
      grouping: { p: 0 },
    };
    await assertRejects(
      async () => {
        await exchClient.order(priorityParam);
      },
      ApiRequestError,
      "Order could not immediately match",
    );

    const data = await Promise.all(params.map((p) => exchClient.order(p)));

    schemaCoverage(
      paramsSchema,
      [...params, priorityParam],
      [
        "#/properties/builder/properties/s", // sub-builder splits require an additional existing user on testnet
      ],
    );
    schemaCoverage(responseSchema, data, [
      "#/properties/response/properties/data/properties/statuses/items/anyOf/2", // "waitingForFill"
    ]);
  },
});

// ============================================================
// Offline: an empty orders array is rejected before sending (the server rejects empty batches)
// ============================================================

describe("order (offline)", () => {
  const wallet = privateKeyToAccount("0x0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef");
  const baseOrders = [{ a: 0, b: true, p: "1", s: "1", r: false, t: { limit: { tif: "Ioc" as const } } }];

  test("empty orders array fails validation before sending", () => {
    const transport: IRequestTransport = {
      isTestnet: true,
      request: () => Promise.reject(new Error("must not be sent")),
    };

    assertThrows(() => order({ transport, wallet }, { orders: [] }), ValidationError, "Invalid length");
  });

  test("priority grouping cap is 1e8 (issue #99)", async () => {
    const transport: IRequestTransport = {
      isTestnet: true,
      request: () => Promise.reject(new Error("validation passed")),
    };

    // Boundary: p = 1e8 (100%) passes client-side validation and reaches the transport.
    await assertRejects(
      () => order({ transport, wallet }, { orders: baseOrders, grouping: { p: 100_000_000 } }),
      Error,
      "validation passed",
    );
    // Above the cap: rejected by client-side validation before sending.
    assertThrows(
      () => order({ transport, wallet }, { orders: baseOrders, grouping: { p: 100_000_001 } }),
      ValidationError,
      "Invalid value",
    );
  });

  test("builder.s validates up to 5 sub-builders with positive shares summing to <= 100000", async () => {
    const transport: IRequestTransport = {
      isTestnet: true,
      request: () => Promise.reject(new Error("validation passed")),
    };
    const b = "0x0000000000000000000000000000000000000001" as const;
    const sub = (n: number) => `0x000000000000000000000000000000000000000${n}` as const;

    // Valid: 5 sub-builders summing to 100% (100_000) with mixed-case address normalized to lowercase.
    const fiveSubs = [
      { b: "0xABCDEF0000000000000000000000000000000002" as const, s: 20_000 },
      { b: sub(3), s: 20_000 },
      { b: sub(4), s: 20_000 },
      { b: sub(5), s: 20_000 },
      { b: sub(6), s: 20_000 },
    ];
    await assertRejects(
      () => order({ transport, wallet }, { orders: baseOrders, builder: { b, f: 10, s: fiveSubs } }),
      Error,
      "validation passed",
    );

    const canonical = buildOrder({
      orders: baseOrders,
      builder: { b, f: 10, s: [{ s: 50_000, b: "0xABCDEF0000000000000000000000000000000002" }] },
    });
    expect(canonical.payload.builder).toEqual({
      b,
      f: 10,
      s: [{ b: "0xabcdef0000000000000000000000000000000002", s: 50_000 }],
    });
    expect(Object.keys((canonical.payload.builder as { s: object[] }).s[0]!)).toEqual(["b", "s"]);

    // Invalid: empty sub-builder list.
    assertThrows(
      () => order({ transport, wallet }, { orders: baseOrders, builder: { b, f: 10, s: [] } }),
      ValidationError,
      "Invalid length",
    );
    // Invalid: more than 5 sub-builders.
    assertThrows(
      () =>
        order(
          { transport, wallet },
          { orders: baseOrders, builder: { b, f: 10, s: [2, 3, 4, 5, 6, 7].map((n) => ({ b: sub(n), s: 10_000 })) } },
        ),
      ValidationError,
      "Invalid length",
    );
    // Invalid: zero share.
    assertThrows(
      () => order({ transport, wallet }, { orders: baseOrders, builder: { b, f: 10, s: [{ b: sub(2), s: 0 }] } }),
      ValidationError,
      "Invalid value",
    );
    // Invalid: single share > 100_000.
    assertThrows(
      () => order({ transport, wallet }, { orders: baseOrders, builder: { b, f: 10, s: [{ b: sub(2), s: 100_001 }] } }),
      ValidationError,
      "Invalid value",
    );
    // Invalid: combined shares exceed 100_000.
    assertThrows(
      () =>
        order(
          { transport, wallet },
          {
            orders: baseOrders,
            builder: {
              b,
              f: 10,
              s: [
                { b: sub(2), s: 60_000 },
                { b: sub(3), s: 40_001 },
              ],
            },
          },
        ),
      ValidationError,
      "Sub-builder shares must sum to at most 100000",
    );
  });
});
