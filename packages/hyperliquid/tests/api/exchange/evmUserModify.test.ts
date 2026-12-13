import { type EvmUserModifyParameters, EvmUserModifyRequest } from "@bloxwap/hyperliquid/api/exchange";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "evmUserModify",
  codeTestFn: async (_t, exchClient) => {
    const sourceFile = new URL("../../../src/api/exchange/_methods/evmUserModify.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "EvmUserModifySuccessResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(v.object(EvmUserModifyRequest.entries.action.entries), ["type"]));

    const params: EvmUserModifyParameters[] = [{ usingBigBlocks: true }, { usingBigBlocks: false }];

    const data = await Promise.all(params.map((p) => exchClient.evmUserModify(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data);
  },
});
