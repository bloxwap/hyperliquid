import { gossipRootIps } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "gossipRootIps",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/gossipRootIps.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "GossipRootIpsResponse");

    const data = await Promise.all([client.gossipRootIps()]);

    schemaCoverage(responseSchema, data, ["#/array"]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "gossipRootIps",
  method: gossipRootIps,
  signature: "none",
});
