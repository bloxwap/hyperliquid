import { allMids, type AllMidsParameters, AllMidsRequest } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "allMids",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/allMids.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "AllMidsResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(AllMidsRequest, ["type"]));

    const params: AllMidsParameters[] = [{}, { dex: "gato" }];

    const data = await Promise.all(params.map((p) => client.allMids(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "allMids",
  method: allMids,
  signature: "overloaded",
  cases: [{ params: { dex: "test" } }],
  invalidParams: [{ dex: 123 }],
});
