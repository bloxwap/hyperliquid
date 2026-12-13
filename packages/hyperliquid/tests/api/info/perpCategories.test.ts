import { perpCategories } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "perpCategories",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/perpCategories.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "PerpCategoriesResponse");

    const data = await Promise.all([client.perpCategories()]);

    schemaCoverage(responseSchema, data);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "perpCategories",
  method: perpCategories,
  signature: "none",
});
