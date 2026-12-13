import { type AgentSetAbstractionParameters, AgentSetAbstractionRequest } from "@bloxwap/hyperliquid/api/exchange";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "agentSetAbstraction",
  codeTestFn: async (_t, exchClient) => {
    const sourceFile = new URL("../../../src/api/exchange/_methods/agentSetAbstraction.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "AgentSetAbstractionSuccessResponse");
    const paramsSchema = valibotToJsonSchema(
      v.omit(v.object(AgentSetAbstractionRequest.entries.action.entries), ["type"]),
    );

    const params: AgentSetAbstractionParameters[] = [{ abstraction: "u" }];

    const data = await Promise.all(params.map((p) => exchClient.agentSetAbstraction(p)));

    schemaCoverage(paramsSchema, params, [
      "#/properties/abstraction/enum/0", // 'i' - transition not allowed
      "#/properties/abstraction/enum/2", // 'p' - transition not allowed
    ]);
    schemaCoverage(responseSchema, data);
  },
});
