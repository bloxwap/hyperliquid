import { referral, type ReferralParameters, ReferralRequest } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "referral",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/referral.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "ReferralResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(ReferralRequest, ["type"]));

    const params: ReferralParameters[] = [
      { user: "0x0000000000000000000000000000000000000001" }, // referredBy = null
      { user: "0x091288cd1e81e065d1541ec73dd0dfdde2f529fa" }, // referredBy = hex
      { user: "0xe019d6167E7e324aEd003d94098496b6d986aB05" }, // referrerState.stage = ready
      { user: "0x97c36726668f490fa17eb2957a92D39116f171fE" }, // referrerState.stage = needToCreateCode
      { user: "0x0000000000000000000000000000000000000001" }, // referrerState.stage = needToTrade
    ];

    const data = await Promise.all(params.map((p) => client.referral(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data, ["#/properties/rewardHistory/array"]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "referral",
  method: referral,
  signature: "params",
  cases: [{ params: { user: "0x0000000000000000000000000000000000000001" } }],
  invalidParams: [{ user: "0x123" }, {}],
});
