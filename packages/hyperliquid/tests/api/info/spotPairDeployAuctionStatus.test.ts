import { spotPairDeployAuctionStatus } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "spotPairDeployAuctionStatus",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/spotPairDeployAuctionStatus.ts", import.meta.url)
      .pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "SpotPairDeployAuctionStatusResponse");

    const data = await Promise.all([client.spotPairDeployAuctionStatus()]);

    schemaCoverage(responseSchema, data, [
      "#/properties/currentGas/null",
      "#/properties/currentGas/defined",
      "#/properties/endGas/null",
      "#/properties/endGas/defined",
    ]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "spotPairDeployAuctionStatus",
  method: spotPairDeployAuctionStatus,
  signature: "none",
});
