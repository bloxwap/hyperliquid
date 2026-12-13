import { maxMarketOrderNtls } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "maxMarketOrderNtls",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/maxMarketOrderNtls.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "MaxMarketOrderNtlsResponse");

    const data = await Promise.all([client.maxMarketOrderNtls()]);

    schemaCoverage(responseSchema, data);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "maxMarketOrderNtls",
  method: maxMarketOrderNtls,
  signature: "none",
});
