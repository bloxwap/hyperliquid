import { tokenDetails, type TokenDetailsParameters, TokenDetailsRequest } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "tokenDetails",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/tokenDetails.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "TokenDetailsResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(TokenDetailsRequest, ["type"]));

    const params: TokenDetailsParameters[] = [
      { tokenId: "0x3d8a82efa63e86d54a1922c2afdac61e" }, // genesis = { ... }, deployer = hex, deployGas = string, deployTime = string
      { tokenId: "0xc4bf3f870c0e9465323c0b6ed28096c2" }, // genesis = null, deployer = null, deployTime = null
      { tokenId: "0xeb62eee3685fc4c43992febcd9e75443" }, // deployGas = null
    ];

    const data = await Promise.all(params.map((p) => client.tokenDetails(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data, ["#/properties/genesis/anyOf/0/properties/blacklistUsers/array"]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "tokenDetails",
  method: tokenDetails,
  signature: "params",
  cases: [{ params: { tokenId: "0x00000000000000000000000000000001" } }],
  invalidParams: [{ tokenId: "0x123" }, { tokenId: "not-hex" }],
});
