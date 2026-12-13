import { userRole, type UserRoleParameters, UserRoleRequest } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import * as v from "valibot";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "userRole",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/userRole.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "UserRoleResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(UserRoleRequest, ["type"]));

    const params: UserRoleParameters[] = [
      { user: "0x941a505ACc11F5f3A12b5eF0d414A8Bff45c5e77" }, // role = missing
      { user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9" }, // role = user
      { user: "0x457ab3acf4a4e01156ce269545a9d3d05fff2f0b" }, // role = vault
      { user: "0x4e5077e8ab0684fccaeace4ea7733f2c9da06fdc" }, // role = agent
      { user: "0x22a454d3322060475552e8f922ec0c778b8e5760" }, // role = subAccount
    ];

    const data = await Promise.all(params.map((p) => client.userRole(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "userRole",
  method: userRole,
  signature: "params",
  cases: [{ params: { user: "0x0000000000000000000000000000000000000001" } }],
  invalidParams: [{ user: "0x123" }, {}],
});
