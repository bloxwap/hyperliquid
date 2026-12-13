import {
  userTwapSliceFills,
  type UserTwapSliceFillsParameters,
  UserTwapSliceFillsRequest,
} from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "userTwapSliceFills",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/userTwapSliceFills.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "UserTwapSliceFillsResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(UserTwapSliceFillsRequest, ["type"]));

    const params: UserTwapSliceFillsParameters[] = [{ user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9" }];

    const data = await Promise.all(params.map((p) => client.userTwapSliceFills(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data, [
      "#/items/properties/fill/properties/builderFee/present",
      "#/items/properties/fill/properties/feeTrialEscrow/present",
      "#/items/properties/fill/properties/twapId/defined",
    ]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "userTwapSliceFills",
  method: userTwapSliceFills,
  signature: "params",
  cases: [{ params: { user: "0x0000000000000000000000000000000000000001" } }],
  invalidParams: [{ user: "0x123" }, {}],
});
