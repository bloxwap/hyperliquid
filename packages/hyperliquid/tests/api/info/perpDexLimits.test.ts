import { perpDexLimits, type PerpDexLimitsParameters, PerpDexLimitsRequest } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "perpDexLimits",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/perpDexLimits.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "PerpDexLimitsResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(PerpDexLimitsRequest, ["type"]));

    const params: PerpDexLimitsParameters[] = [{ dex: "" }, { dex: "vntls" }];

    const data = await Promise.all(params.map((p) => client.perpDexLimits(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "perpDexLimits",
  method: perpDexLimits,
  signature: "params",
  cases: [{ params: { dex: "test" } }],
  invalidParams: [{ dex: 1 }, {}],
});
