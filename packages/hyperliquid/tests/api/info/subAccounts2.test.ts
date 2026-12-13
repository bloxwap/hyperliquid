import { subAccounts2, type SubAccounts2Parameters, SubAccounts2Request } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "subAccounts2",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/subAccounts2.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "SubAccounts2Response");
    const paramsSchema = valibotToJsonSchema(v.omit(SubAccounts2Request, ["type"]));

    const params: SubAccounts2Parameters[] = [
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9" }, // length > 0
      { user: "0x0000000000000000000000000000000000000001" }, // null
    ];

    const data = await Promise.all(params.map((p) => client.subAccounts2(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data, [
      "#/anyOf/0/items/properties/dexToClearinghouseState/items/items/1/properties/assetPositions/items/properties/position/properties/leverage/anyOf/0",
      "#/anyOf/0/items/properties/dexToClearinghouseState/items/items/1/properties/assetPositions/items/properties/position/properties/liquidationPx/defined",
      "#/anyOf/0/items/properties/spotState/properties/evmEscrows/present",
      "#/anyOf/0/items/properties/spotState/properties/balances/items/anyOf/1",
      "#/anyOf/0/items/properties/spotState/properties/portfolioMarginEnabled/present",
      "#/anyOf/0/items/properties/spotState/properties/portfolioMarginRatio/present",
      "#/anyOf/0/items/properties/spotState/properties/tokenToPortfolioBorrowRatio/present",
      "#/anyOf/0/items/properties/spotState/properties/tokenToPortfolioSupplyRatio/present",
      "#/anyOf/0/items/properties/spotState/properties/tokenToAvailableAfterMaintenance/present",
      "#/anyOf/0/items/properties/spotState/properties/balances/items/anyOf/0/properties/spotHold/present",
      "#/anyOf/0/items/properties/spotState/properties/balances/items/anyOf/0/properties/ltv/present",
      "#/anyOf/0/items/properties/spotState/properties/balances/items/anyOf/0/properties/borrowed/present",
      "#/anyOf/0/items/properties/spotState/properties/balances/items/anyOf/0/properties/supplied/present",
      // abstraction is absent while the sub-account uses the default state (unobserved live).
      "#/anyOf/0/items/properties/abstraction/present",
    ]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "subAccounts2",
  method: subAccounts2,
  signature: "params",
  cases: [{ params: { user: "0x0000000000000000000000000000000000000001" } }],
  invalidParams: [{ user: "0x123" }, {}],
});
