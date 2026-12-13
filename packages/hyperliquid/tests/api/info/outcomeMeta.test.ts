import { outcomeMeta } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "outcomeMeta",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/outcomeMeta.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "OutcomeMetaResponse");

    const data = await Promise.all([client.outcomeMeta()]);

    schemaCoverage(responseSchema, data, [
      // Current servers always include these; the offline snapshots cover legacy omission.
      "#/properties/deployers/missing",
      "#/properties/feeScale/missing",
      "#/properties/outcomes/items/properties/sideSpecs/items/properties/token/present",
      // deployer is only present for outcomes deployed from a template (unobserved live).
      "#/properties/outcomes/items/properties/deployer/present",
      "#/properties/questions/items/properties/settledNamedOutcomes/array",
    ]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "outcomeMeta",
  method: outcomeMeta,
  signature: "none",
});
