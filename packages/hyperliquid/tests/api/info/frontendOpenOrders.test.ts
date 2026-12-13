import {
  frontendOpenOrders,
  type FrontendOpenOrdersParameters,
  FrontendOpenOrdersRequest,
} from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "frontendOpenOrders",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/frontendOpenOrders.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "FrontendOpenOrdersResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(FrontendOpenOrdersRequest, ["type"]));

    const params: FrontendOpenOrdersParameters[] = [
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9" },
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9", dex: "gato" },
    ];

    const data = await Promise.all(params.map((p) => client.frontendOpenOrders(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data, [
      "#/items/properties/orderType/enum/0",
      "#/items/properties/orderType/enum/4",
      "#/items/properties/orderType/enum/5",
      "#/items/properties/orderType/enum/6",
      "#/items/properties/orderType/enum/7",
      "#/items/properties/orderType/enum/8",
      "#/items/properties/orderType/enum/9",
      "#/items/properties/tif/enum/1",
      "#/items/properties/tif/enum/3",
      "#/items/properties/tif/enum/4",
      "#/items/properties/tif/enum/5",
      "#/items/properties/cloid/defined",
      "#/items/properties/children/*",
    ]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "frontendOpenOrders",
  method: frontendOpenOrders,
  signature: "params",
  cases: [
    { params: { user: "0x0000000000000000000000000000000000000001" } },
    { params: { user: "0x0000000000000000000000000000000000000001", dex: "test" } },
  ],
  invalidParams: [{ user: "0x123" }, { user: "0x0000000000000000000000000000000000000001", dex: 123 }],
});
