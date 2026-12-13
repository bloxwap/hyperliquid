import { predictedFundings } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "predictedFundings",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/predictedFundings.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "PredictedFundingsResponse");

    const data = await Promise.all([client.predictedFundings()]);

    schemaCoverage(responseSchema, data);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "predictedFundings",
  method: predictedFundings,
  signature: "none",
});
