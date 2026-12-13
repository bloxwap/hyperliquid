import { spotDeployState, type SpotDeployStateParameters, SpotDeployStateRequest } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "spotDeployState",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/spotDeployState.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "SpotDeployStateResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(SpotDeployStateRequest, ["type"]));

    const params: SpotDeployStateParameters[] = [
      { user: "0x051dbfc562d44e4a01ebb986da35a47ab4f346db" }, // states.fullName = string, states.maxSupply = string
      { user: "0xd8cb8d9747f50be8e423c698f9104ee090540961" }, // states.fullName = null, states.maxSupply = null
    ];

    const data = await Promise.all(params.map((p) => client.spotDeployState(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data, [
      "#/properties/states/items/properties/blacklistUsers/array",
      "#/properties/gasAuction/properties/currentGas/defined",
      "#/properties/gasAuction/properties/endGas/null",
      "#/properties/gasAuction/properties/currentGas/null",
      "#/properties/gasAuction/properties/endGas/defined",
    ]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "spotDeployState",
  method: spotDeployState,
  signature: "params",
  cases: [{ params: { user: "0x0000000000000000000000000000000000000001" } }],
  invalidParams: [{ user: "0x123" }, {}],
});
