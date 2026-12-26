import { perpDexs } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "perpDexs",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/perpDexs.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "PerpDexsResponse");

    const data = await Promise.all([client.perpDexs()]);

    schemaCoverage(responseSchema, data, [
      // Legacy fee fields and pre-clamp/formula/bound snapshots are covered offline.
      "#/items/anyOf/0/properties/deployerFeeScale/present",
      "#/items/anyOf/0/properties/lastDeployerFeeScaleChangeTime/present",
      "#/items/anyOf/0/properties/assetToFundingClamp/missing",
      "#/items/anyOf/0/properties/assetToFundingPremiumFormula/missing",
      "#/items/anyOf/0/properties/assetToExternalPerpPxBound/missing",
    ]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "perpDexs",
  method: perpDexs,
  signature: "none",
});
