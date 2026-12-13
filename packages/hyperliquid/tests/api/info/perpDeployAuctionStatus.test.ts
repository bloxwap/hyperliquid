import { perpDeployAuctionStatus } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "perpDeployAuctionStatus",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/perpDeployAuctionStatus.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "PerpDeployAuctionStatusResponse");

    const data = await Promise.all([client.perpDeployAuctionStatus()]);

    schemaCoverage(responseSchema, data, [
      "#/properties/currentGas/defined",
      "#/properties/endGas/null",
      "#/properties/currentGas/null",
      "#/properties/endGas/defined",
    ]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "perpDeployAuctionStatus",
  method: perpDeployAuctionStatus,
  signature: "none",
});
