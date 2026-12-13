import { HttpTransport, InfoClient } from "@bloxwap/hyperliquid";
import { webData2, type WebData2Parameters, WebData2Request } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

/**
 * `perpsAtOpenInterestCap` is a network-wide toggle: webData2 carries it for every user while any
 * perp on that network sits at its open interest cap, and omits it for every user otherwise. One
 * network can therefore show only one of the two branches, so a mainnet sample joins the testnet
 * ones (the networks usually differ: testnet rarely has a capped perp, mainnet usually does).
 */
const mainnetClient = new InfoClient({ transport: new HttpTransport({ timeout: 30_000 }) });
const MAINNET_USER = "0x563C175E6f11582f65D6d9E360A618699DEe14a9";

runTest({
  name: "webData2",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/webData2.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "WebData2Response");
    const paramsSchema = valibotToJsonSchema(v.omit(WebData2Request, ["type"]));

    const params: WebData2Parameters[] = [
      { user: "0x0000000000000000000000000000000000000000" },
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9" },
      { user: "0xe019d6167E7e324aEd003d94098496b6d986aB05" },
      { user: "0x1defed46db35334232b9f5fd2e5c6180276fb99d" },
    ];

    const data = await Promise.all([
      ...params.map((p) => client.webData2(p)),
      mainnetClient.webData2({ user: MAINNET_USER }),
    ]);

    // Ignore only a `perpsAtOpenInterestCap` branch that no sample in THIS run can show, which
    // happens only while both networks are in the same capped/uncapped state.
    const capped = data.filter((d) => "perpsAtOpenInterestCap" in d).length;
    const capIgnore =
      capped === 0
        ? ["#/properties/perpsAtOpenInterestCap/present"]
        : capped === data.length
          ? ["#/properties/perpsAtOpenInterestCap/missing"]
          : [];

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data, [
      "#/properties/openOrders/items/properties/orderType/enum/0",
      "#/properties/openOrders/items/properties/orderType/enum/4",
      "#/properties/openOrders/items/properties/orderType/enum/5",
      "#/properties/openOrders/items/properties/orderType/enum/6",
      "#/properties/openOrders/items/properties/orderType/enum/7",
      "#/properties/openOrders/items/properties/orderType/enum/8",
      "#/properties/openOrders/items/properties/orderType/enum/9",
      "#/properties/openOrders/items/properties/tif/enum/1",
      "#/properties/openOrders/items/properties/tif/enum/3",
      "#/properties/openOrders/items/properties/tif/enum/4",
      "#/properties/openOrders/items/properties/tif/enum/5",
      "#/properties/openOrders/items/properties/cloid/defined",
      "#/properties/meta/properties/universe/items/properties/marginMode/enum/1",
      "#/properties/meta/properties/universe/items/properties/marginMode/enum/2",
      "#/properties/meta/properties/universe/items/properties/growthMode/present",
      "#/properties/meta/properties/universe/items/properties/deployerFeeScale/present",
      "#/properties/meta/properties/universe/items/properties/lastFeeScaleChangeTime/present",
      "#/properties/meta/properties/universe/items/properties/lastGrowthModeChangeTime/present",
      "#/properties/twapStates/array",
      // trigger/stopPx always arrive as null for these accounts (no trigger/stop set), so
      // their missing/non-null branches are uncoverable live.
      "#/properties/twapStates/items/items/1/properties/trigger/missing",
      "#/properties/twapStates/items/items/1/properties/trigger/defined",
      "#/properties/twapStates/items/items/1/properties/stopPx/missing",
      "#/properties/twapStates/items/items/1/properties/stopPx/defined",
      ...capIgnore,
      "#/properties/agentAddress/defined",
      "#/properties/agentValidUntil/defined",
      "#/properties/openOrders/items/properties/children/*",
      "#/properties/spotState/properties/balances/items/anyOf/1",
      "#/properties/spotState/properties/portfolioMarginEnabled/present",
      "#/properties/spotState/properties/portfolioMarginRatio/present",
      "#/properties/spotState/properties/tokenToPortfolioBorrowRatio/present",
      "#/properties/spotState/properties/tokenToPortfolioSupplyRatio/present",
      "#/properties/spotState/properties/tokenToAvailableAfterMaintenance/present",
      "#/properties/spotState/properties/balances/items/anyOf/0/properties/spotHold/present",
      "#/properties/spotState/properties/balances/items/anyOf/0/properties/ltv/present",
      "#/properties/spotState/properties/balances/items/anyOf/0/properties/borrowed/present",
      "#/properties/spotState/properties/balances/items/anyOf/0/properties/supplied/present",
    ]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "webData2",
  method: webData2,
  signature: "params",
  cases: [{ params: { user: "0x0000000000000000000000000000000000000001" } }],
  invalidParams: [{ user: "0x123" }, {}],
});
