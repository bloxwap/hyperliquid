import { type SpotUserParameters, SpotUserRequest } from "@bloxwap/hyperliquid/api/exchange";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "spotUser",
  codeTestFn: async (_t, exchClient) => {
    const sourceFile = new URL("../../../src/api/exchange/_methods/spotUser.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "SpotUserSuccessResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(v.object(SpotUserRequest.entries.action.entries), ["type"]));

    const params: SpotUserParameters[] = [
      // optOut=true
      { toggleSpotDusting: { optOut: true } },
      // optOut=false
      { toggleSpotDusting: { optOut: false } },
    ];

    const data = await Promise.all(params.map((p) => exchClient.spotUser(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data);
  },
});
