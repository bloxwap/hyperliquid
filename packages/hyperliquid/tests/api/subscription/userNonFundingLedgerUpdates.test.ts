import { expect, test } from "bun:test";
import Ajv from "ajv";
import {
  type UserNonFundingLedgerUpdatesEvent,
  type UserNonFundingLedgerUpdatesParameters,
  UserNonFundingLedgerUpdatesRequest,
} from "@bloxwap/hyperliquid/api/subscription";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { collectEventsOverTime, runTest } from "./_t.ts";

runTest({
  name: "userNonFundingLedgerUpdates",
  mode: "api",
  fn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/subscription/_methods/userNonFundingLedgerUpdates.ts", import.meta.url)
      .pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "UserNonFundingLedgerUpdatesEvent");
    const paramsSchema = valibotToJsonSchema(v.omit(UserNonFundingLedgerUpdatesRequest, ["type"]));

    const params: UserNonFundingLedgerUpdatesParameters[] = [
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9" },
      { user: "0xc65008a70F511ae0407D26022ff1516422AceA94" },
      { user: "0x4993a3a6b03414ae9cf02a545db7a04af7c9f291" },
      { user: "0x11fe8a3dbc48b7b8138cdc9538015e2b928b86e8" },
      { user: "0x33199a11ddb431fd8175ad5f20d989662527a3e6" },
    ];

    const data = await collectEventsOverTime<UserNonFundingLedgerUpdatesEvent>(async (cb) => {
      await Promise.all(params.map((p) => client.userNonFundingLedgerUpdates(p, cb)));
    }, 10_000);

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data, [
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/1",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/3",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/4",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/5/properties/nonce/null",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/6",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/7",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/8",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/10",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/11",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/14",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/19",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/20",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/21",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/22",
      "#/properties/nonFundingLedgerUpdates/items/properties/delta/anyOf/23",
      "#/properties/isSnapshot/missing",
    ]);
  },
});

test("offline subscription event schema validates all newly added ledger delta variants", () => {
  const sourceFile = new URL("../../../src/api/subscription/_methods/userNonFundingLedgerUpdates.ts", import.meta.url)
    .pathname;
  const validate = new Ajv({ strict: false }).compile(typeToJsonSchema(sourceFile, "UserNonFundingLedgerUpdatesEvent"));
  const hash = "0x0000000000000000000000000000000000000000000000000000000000000001";
  const event: UserNonFundingLedgerUpdatesEvent = {
    isSnapshot: true,
    user: "0x0000000000000000000000000000000000000001",
    nonFundingLedgerUpdates: [
      {
        time: 1700000000000,
        hash,
        delta: { type: "hip3LiquidatorDeposit", dex: "xyz", amount: "100.5", token: "USDC" },
      },
      { time: 1700000000001, hash, delta: { type: "hip3LiquidatorWithdraw", dex: "xyz", amount: "50", token: "USDC" } },
      { time: 1700000000002, hash, delta: { type: "accountActivationGas", token: "USDC", amount: "1" } },
      { time: 1700000000003, hash, delta: { type: "gossipPriorityGasAuction", token: "HYPE", amount: "0.25" } },
      { time: 1700000000004, hash, delta: { type: "reserveRequestWeight", weight: 1000, usdc: "0.5" } },
    ],
  };
  expect(validate(event), JSON.stringify(validate.errors)).toBe(true);
});
