import type { SacEvent } from "@bloxwap/hyperliquid/api/subscription";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { collectEventsOverTime, runTest } from "./_t.ts";

const sourceFile = new URL("../../../src/api/subscription/_methods/sac.ts", import.meta.url).pathname;
const responseSchema = typeToJsonSchema(sourceFile, "SacEvent");

runTest({
  name: "sac",
  mode: "api",
  fn: async (_t, client) => {
    const data = await collectEventsOverTime<SacEvent>(async (cb) => {
      await client.sac(cb);
    }, 10_000);

    schemaCoverage(responseSchema, data, [
      // Live sac frames may omit coin / totalSupply; covered offline in sacFanout.test.ts.
      "#/additionalProperties/properties/coin",
      "#/additionalProperties/properties/totalSupply",
    ]);
  },
});
