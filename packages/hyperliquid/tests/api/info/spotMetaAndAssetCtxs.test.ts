import { spotMetaAndAssetCtxs } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "spotMetaAndAssetCtxs",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/spotMetaAndAssetCtxs.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "SpotMetaAndAssetCtxsResponse");

    const data = await Promise.all([client.spotMetaAndAssetCtxs()]);

    schemaCoverage(responseSchema, data);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "spotMetaAndAssetCtxs",
  method: spotMetaAndAssetCtxs,
  signature: "none",
});
