import { allPerpMetas } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "allPerpMetas",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/allPerpMetas.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "AllPerpMetasResponse");

    const data = await Promise.all([client.allPerpMetas()]);

    schemaCoverage(responseSchema, data, [
      // Legacy timestamps and explicit normal mode are covered by offline snapshots.
      "#/items/properties/universe/items/properties/marginMode/enum/2",
      "#/items/properties/universe/items/properties/lastGrowthModeChangeTime/present",
    ]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "allPerpMetas",
  method: allPerpMetas,
  signature: "none",
});
