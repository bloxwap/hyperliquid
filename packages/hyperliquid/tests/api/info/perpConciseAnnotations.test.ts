import { perpConciseAnnotations } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "perpConciseAnnotations",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/perpConciseAnnotations.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "PerpConciseAnnotationsResponse");

    const data = await Promise.all([client.perpConciseAnnotations()]);

    schemaCoverage(responseSchema, data);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "perpConciseAnnotations",
  method: perpConciseAnnotations,
  signature: "none",
});
