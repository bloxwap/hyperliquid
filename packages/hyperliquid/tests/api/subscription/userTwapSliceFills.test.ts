import {
  type UserTwapSliceFillsEvent,
  type UserTwapSliceFillsParameters,
  UserTwapSliceFillsRequest,
} from "@bloxwap/hyperliquid/api/subscription";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { collectEventsOverTime, runTest } from "./_t.ts";

runTest({
  name: "userTwapSliceFills",
  mode: "api",
  fn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/subscription/_methods/userTwapSliceFills.ts", import.meta.url)
      .pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "UserTwapSliceFillsEvent");
    const paramsSchema = valibotToJsonSchema(v.omit(UserTwapSliceFillsRequest, ["type"]));

    const params: UserTwapSliceFillsParameters[] = [
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9" },
      { user: "0xe019d6167E7e324aEd003d94098496b6d986aB05" },
    ];

    const data = await collectEventsOverTime<UserTwapSliceFillsEvent>(async (cb) => {
      await Promise.all(params.map((p) => client.userTwapSliceFills(p, cb)));
    }, 10_000);

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data, [
      "#/properties/twapSliceFills/items/properties/fill/properties/builderFee/present",
      "#/properties/twapSliceFills/items/properties/fill/properties/feeTrialEscrow/present",
      "#/properties/twapSliceFills/items/properties/fill/properties/twapId/defined",
      "#/properties/isSnapshot/missing",
    ]);
  },
});
