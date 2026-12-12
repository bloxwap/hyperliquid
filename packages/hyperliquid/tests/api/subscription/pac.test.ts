import type { PacEvent } from "@bloxwap/hyperliquid/api/subscription";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { collectEventsOverTime, runTest } from "./_t.ts";

const sourceFile = new URL("../../../src/api/subscription/_methods/pac.ts", import.meta.url).pathname;
const responseSchema = typeToJsonSchema(sourceFile, "PacEvent");

runTest({
  name: "pac",
  mode: "api",
  fn: async (_t, client) => {
    const data = await collectEventsOverTime<PacEvent>(async (cb) => {
      await client.pac(cb);
    }, 10_000);

    schemaCoverage(responseSchema, data, [
      // Live pac frames may omit premium / impactPxs; covered offline in pacFanout.test.ts.
      "#/items/items/1/items/properties/premium",
      "#/items/items/1/items/properties/impactPxs",
    ]);
  },
});
