import { type L2Event, type L2Parameters, L2Request } from "@bloxwap/hyperliquid/api/subscription";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { collectEventsOverTime, runTest } from "./_t.ts";

runTest({
  name: "l2",
  mode: "api",
  fn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/subscription/_methods/l2.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "L2Event");
    const paramsSchema = valibotToJsonSchema(v.omit(L2Request, ["type"]));

    const params: L2Parameters[] = [
      { c: "BTC" },
      { c: "BTC", s: 2 },
      { c: "BTC", s: 3 },
      { c: "BTC", s: 4 },
      { c: "BTC", s: 5, m: 2 },
      { c: "BTC", s: 5, m: 5 },
      { c: "BTC", s: null, m: null },
      { c: "ETH", s: 5, m: 2 },
    ];

    const data = await collectEventsOverTime<L2Event>(async (cb) => {
      await Promise.all(params.map((p) => client.l2(p, cb)));
    }, 10_000);

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data, [
      // Removal/update arrays may legitimately be empty on quieter testnet intervals.
      "#/anyOf/1/properties/u/properties/r/items/*/array",
      "#/anyOf/1/properties/u/properties/l/items/*/array",
    ]);
  },
});
