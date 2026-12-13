import { userAbstraction, type UserAbstractionParameters, UserAbstractionRequest } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "userAbstraction",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/userAbstraction.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "UserAbstractionResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(UserAbstractionRequest, ["type"]));

    const params: UserAbstractionParameters[] = [
      { user: "0x0000000000000000000000000000000000000001" }, // "default"
      { user: "0xe019d6167E7e324aEd003d94098496b6d986aB05" }, // "disabled"
      { user: "0x6b043579b088d44400dffa1ef1c5e3e3bfbdf9d2" }, // "portfolioMargin"
      { user: "0x8c9c52889ab9d259195a52fd412c250f8183c960" }, // "unifiedAccount"
    ];

    const data = await Promise.all(params.map((p) => client.userAbstraction(p)));

    schemaCoverage(paramsSchema, params);
    // "dexAbstraction" (#/enum/4) is accepted server-side (verified against the exchange
    // deserializer) but no testnet account is in that mode, so it can't be produced live.
    schemaCoverage(responseSchema, data, ["#/enum/4"]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "userAbstraction",
  method: userAbstraction,
  signature: "params",
  cases: [{ params: { user: "0x0000000000000000000000000000000000000001" } }],
  invalidParams: [{ user: "0x123" }, {}],
});
