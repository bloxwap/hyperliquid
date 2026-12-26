import { expect, test } from "bun:test";
import Ajv from "ajv";
import { HttpTransport, InfoClient, type IRequestTransport } from "@bloxwap/hyperliquid";
import { userStarState } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { OFFLINE } from "../../_offline.ts";
const user = "0x0c839e7f21c712e64f80ca0775ec1f35a43af3ee";
runOfflineMethodTests({
  name: "userStarState",
  method: userStarState,
  signature: "params",
  cases: [{ params: { user } }],
  invalidParams: [{}, { user: "invalid" }],
});
const schema = typeToJsonSchema(
  new URL("../../../src/api/info/_methods/userStarState.ts", import.meta.url).pathname,
  "UserStarStateResponse",
);
const validate = new Ajv({ strict: false }).compile(schema);
test("observed nonempty tuple response, null restricted response, and approved/null states validate", () => {
  expect(validate(null)).toBe(true);
  expect(validate({ dexToState: [["nimb", null]] })).toBe(true);
  expect(validate({ dexToState: [["test", { isReduceOnly: false, isBackstopLiquidatorDepositAllowed: true }]] })).toBe(
    true,
  );
  expect(validate({ dexToState: [] })).toBe(true);
  expect(validate({ dexToState: { test: null } })).toBe(false);
});
test("offline userStarState returns null for restricted users via standalone and InfoClient", async () => {
  const nullTransport: IRequestTransport = {
    isTestnet: true,
    request: async () => null as never,
  };
  const direct = await userStarState({ transport: nullTransport }, { user });
  const viaClient = await new InfoClient({ transport: nullTransport }).userStarState({ user });
  expect(direct).toBeNull();
  expect(viaClient).toBeNull();
  expect(validate(direct), JSON.stringify(validate.errors)).toBe(true);
});
test.skipIf(OFFLINE)("read-only testnet userStarState preserves server tuples or null", async () => {
  const result = await userStarState({ transport: new HttpTransport({ isTestnet: true }) }, { user });
  if (result !== null) {
    expect(Array.isArray(result.dexToState)).toBe(true);
  }
  expect(validate(result), JSON.stringify(validate.errors)).toBe(true);
});
