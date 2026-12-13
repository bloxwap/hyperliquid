import { validatorSummaries } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "validatorSummaries",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/validatorSummaries.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "ValidatorSummariesResponse");

    const data = await Promise.all([client.validatorSummaries()]);

    schemaCoverage(responseSchema, data);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "validatorSummaries",
  method: validatorSummaries,
  signature: "none",
});
