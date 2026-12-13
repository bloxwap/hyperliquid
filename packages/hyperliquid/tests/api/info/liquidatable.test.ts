import { liquidatable } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "liquidatable",
  isTestnet: false,
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/liquidatable.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "LiquidatableResponse");

    const data = await Promise.all([client.liquidatable()]);

    schemaCoverage(responseSchema, data, ["#/array"]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "liquidatable",
  method: liquidatable,
  signature: "none",
});
