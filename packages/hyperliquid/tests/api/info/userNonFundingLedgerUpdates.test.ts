import { expect, test } from "bun:test";
import Ajv from "ajv";
import {
  userNonFundingLedgerUpdates,
  type UserNonFundingLedgerUpdatesParameters,
  UserNonFundingLedgerUpdatesRequest,
} from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "userNonFundingLedgerUpdates",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/userNonFundingLedgerUpdates.ts", import.meta.url)
      .pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "UserNonFundingLedgerUpdatesResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(UserNonFundingLedgerUpdatesRequest, ["type"]));

    const now = Date.now();
    const fiveYears = 1000 * 60 * 60 * 24 * 365 * 5;
    const params: UserNonFundingLedgerUpdatesParameters[] = [
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9" }, // startTime absent, endTime absent
      { user: "0xc65008a70F511ae0407D26022ff1516422AceA94" }, // startTime absent, endTime absent
      { user: "0x4993a3a6b03414ae9cf02a545db7a04af7c9f291" }, // startTime absent, endTime absent
      { user: "0x11fe8a3dbc48b7b8138cdc9538015e2b928b86e8" }, // startTime absent, endTime absent
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9", startTime: now - fiveYears }, // startTime present
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9", startTime: now - fiveYears, endTime: now }, // endTime present
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9", startTime: now - fiveYears, endTime: null }, // endTime null
      { user: "0x33199a11ddb431fd8175ad5f20d989662527a3e6", startTime: now - fiveYears }, // vaultLeaderCommission
    ];

    const data = await Promise.all(params.map((p) => client.userNonFundingLedgerUpdates(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data, [
      "#/items/properties/delta/anyOf/3/properties/leverageType/enum/0",
      "#/items/properties/delta/anyOf/19",
      "#/items/properties/delta/anyOf/20",
      "#/items/properties/delta/anyOf/21",
      "#/items/properties/delta/anyOf/22",
      "#/items/properties/delta/anyOf/23",
    ]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "userNonFundingLedgerUpdates",
  method: userNonFundingLedgerUpdates,
  signature: "params",
  cases: [
    { params: { user: "0x0000000000000000000000000000000000000001" } },
    { params: { user: "0x0000000000000000000000000000000000000001", startTime: 1000, endTime: 2000 } },
  ],
  invalidParams: [{ user: "0x123" }, { user: "0x0000000000000000000000000000000000000001", startTime: -1 }],
});

test("offline schema validates newly added ledger delta variants and rejects malformed deltas", () => {
  const sourceFile = new URL("../../../src/api/info/_methods/userNonFundingLedgerUpdates.ts", import.meta.url).pathname;
  const validate = new Ajv({ strict: false }).compile(
    typeToJsonSchema(sourceFile, "UserNonFundingLedgerUpdatesResponse"),
  );
  const hash = "0x0000000000000000000000000000000000000000000000000000000000000001";
  const samples = [
    { time: 1700000000000, hash, delta: { type: "hip3LiquidatorDeposit", dex: "xyz", amount: "100.5", token: "USDC" } },
    { time: 1700000000001, hash, delta: { type: "hip3LiquidatorWithdraw", dex: "xyz", amount: "50", token: "USDC" } },
    { time: 1700000000002, hash, delta: { type: "accountActivationGas", token: "USDC", amount: "1" } },
    { time: 1700000000003, hash, delta: { type: "gossipPriorityGasAuction", token: "HYPE", amount: "0.25" } },
    { time: 1700000000004, hash, delta: { type: "reserveRequestWeight", weight: 1000, usdc: "0.5" } },
  ];
  expect(validate(samples), JSON.stringify(validate.errors)).toBe(true);
  expect(
    validate([{ time: 1700000000005, hash, delta: { type: "reserveRequestWeight", weight: "1000", usdc: "0.5" } }]),
  ).toBe(false);
  expect(
    validate([{ time: 1700000000006, hash, delta: { type: "hip3LiquidatorDeposit", amount: "100", token: "USDC" } }]),
  ).toBe(false);
});
