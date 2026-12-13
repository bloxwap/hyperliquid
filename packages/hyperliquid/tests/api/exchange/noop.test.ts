import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "noop",
  codeTestFn: async (_t, exchClient) => {
    const sourceFile = new URL("../../../src/api/exchange/_methods/noop.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "NoopSuccessResponse");

    const data = await Promise.all([exchClient.noop({ nonce: Date.now() })]);

    schemaCoverage(responseSchema, data);
  },
});
