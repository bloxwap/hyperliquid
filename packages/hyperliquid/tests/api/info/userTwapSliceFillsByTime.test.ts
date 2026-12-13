import {
  userTwapSliceFillsByTime,
  type UserTwapSliceFillsByTimeParameters,
  UserTwapSliceFillsByTimeRequest,
} from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "userTwapSliceFillsByTime",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/userTwapSliceFillsByTime.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "UserTwapSliceFillsByTimeResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(UserTwapSliceFillsByTimeRequest, ["type"]));

    const now = Date.now();
    const fiveYears = 1000 * 60 * 60 * 24 * 365 * 5;
    const params: UserTwapSliceFillsByTimeParameters[] = [
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9", startTime: now - fiveYears }, // endTime absent
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9", startTime: now - fiveYears, endTime: now }, // endTime present
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9", startTime: now - fiveYears, endTime: null }, // endTime null
    ];

    const data = await Promise.all(params.map((p) => client.userTwapSliceFillsByTime(p)));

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
  name: "userTwapSliceFillsByTime",
  method: userTwapSliceFillsByTime,
  signature: "params",
  cases: [
    { params: { user: "0x0000000000000000000000000000000000000001", startTime: 1000 } },
    { params: { user: "0x0000000000000000000000000000000000000001", startTime: 1000, endTime: 2000 } },
  ],
  invalidParams: [
    { user: "0x123", startTime: 1000 },
    { user: "0x0000000000000000000000000000000000000001", startTime: -1 },
    { user: "0x0000000000000000000000000000000000000001" },
  ],
});
