import { usdcRouting } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "usdcRouting",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/usdcRouting.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "UsdcRoutingResponse");

    const data = await Promise.all([client.usdcRouting()]);

    schemaCoverage(responseSchema, data, ["#/properties/depositRoute/enum/0", "#/properties/withdrawalRoute/enum/0"]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "usdcRouting",
  method: usdcRouting,
  signature: "none",
});
