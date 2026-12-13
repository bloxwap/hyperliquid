import {
  delegatorRewards,
  type DelegatorRewardsParameters,
  DelegatorRewardsRequest,
} from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "delegatorRewards",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/delegatorRewards.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "DelegatorRewardsResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(DelegatorRewardsRequest, ["type"]));

    const params: DelegatorRewardsParameters[] = [
      { user: "0xedc88158266c50628a9ffbaa1db2635376577eea" }, // source = delegation
      { user: "0x3c83a5cae32a05e88ca6a0350edb540194851a76" }, // source = commission
    ];

    const data = await Promise.all(params.map((p) => client.delegatorRewards(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "delegatorRewards",
  method: delegatorRewards,
  signature: "params",
  cases: [{ params: { user: "0x0000000000000000000000000000000000000001" } }],
  invalidParams: [{ user: "0x123" }, {}],
});
