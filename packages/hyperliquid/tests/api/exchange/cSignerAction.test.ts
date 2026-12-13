import { ApiRequestError } from "@bloxwap/hyperliquid";
import { type CSignerActionParameters, CSignerActionRequest } from "@bloxwap/hyperliquid/api/exchange";
import * as v from "valibot";
import { assertRejects } from "@jsr/std__assert";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "cSignerAction",
  codeTestFn: async (_t, exchClient) => {
    const paramsSchema = valibotToJsonSchema(
      v.union(CSignerActionRequest.entries.action.options.map((option) => v.omit(option, ["type"]))),
    );

    const params: CSignerActionParameters[] = [{ jailSelf: null }, { unjailSelf: null }];

    await Promise.all(
      params.map((p) =>
        assertRejects(
          async () => {
            await exchClient.cSignerAction(p);
          },
          ApiRequestError,
          "Signer invalid or inactive for current epoch",
        ),
      ),
    );

    schemaCoverage(paramsSchema, params);
  },
});
