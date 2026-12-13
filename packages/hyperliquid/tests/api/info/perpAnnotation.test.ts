import { perpAnnotation, type PerpAnnotationParameters, PerpAnnotationRequest } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "perpAnnotation",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/perpAnnotation.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "PerpAnnotationResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(PerpAnnotationRequest, ["type"]));

    const params: PerpAnnotationParameters[] = [{ coin: "BTC" }];

    const data = await Promise.all(params.map((p) => client.perpAnnotation(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data, ["#/defined"]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "perpAnnotation",
  method: perpAnnotation,
  signature: "params",
  cases: [{ params: { coin: "ETH" } }],
  invalidParams: [{ coin: 123 }, {}],
});
