import { expect, test } from "bun:test";
import { ExchangeClient, ValidationError } from "@bloxwap/hyperliquid";
import {
  buildPerpDeploy,
  perpDeploy,
  PerpDeployRequest,
  type PerpDeployParameters,
} from "@bloxwap/hyperliquid/api/exchange";
import { canonicalize, createL1ActionHash } from "@bloxwap/hyperliquid/signing";
import { encode } from "@jsr/std__msgpack";
import { keccak_256 } from "@noble/hashes/sha3.js";
import type * as v from "valibot";
import { recordingTransport, singleWalletConfig, FIXED_NONCE, LIMIT_ORDER } from "./_mockTransport.ts";

const address = "0xabcdefabcdefabcdefabcdefabcdefabcdefabcd";
const proxies = [
  { modifyApproval: true },
  { modifyBackstopLiquidatorApproval: false },
  { setReduceOnly: true },
  { cancel: { cancels: [{ a: 100001, o: 123 }], f: true } },
  { cancelAll: {} },
  { cancelAll: { assets: null } },
  { cancelAll: { assets: [100001, 100002] } },
  { order: { orders: [{ ...LIMIT_ORDER, r: true }], grouping: "na" } },
  { sendAsset: { destination: address, amount: "100" } },
];
const registration = {
  maxGas: null,
  assetRequest: { coin: "test:BTC", szDecimals: 3, oraclePx: "100", marginTableId: 1, marginMode: "normal" },
  dex: "test",
  schema: { fullName: "Test", collateralToken: 0, oracleUpdater: null, isStar: true },
};
const starSchemaRegistration = {
  maxGas: null,
  assetRequest: { coin: "test:BTC", szDecimals: 3, oraclePx: "100", marginTableId: 1, marginMode: "normal" },
  dex: "test",
  schema: {
    fullName: "Test",
    collateralToken: 0,
    oracleUpdater: null,
    starSchema: { blockPortfolioMargin: true },
  },
};
const nullStarSchemaRegistration = {
  maxGas: null,
  assetRequest: { coin: "test:BTC", szDecimals: 3, oraclePx: "100", marginTableId: 1, marginMode: "normal" },
  dex: "test",
  schema: { fullName: "Test", collateralToken: 0, oracleUpdater: null, starSchema: null },
};
const operations = [
  { registerAsset2: registration },
  { registerAsset2: starSchemaRegistration },
  { registerAsset2: nullStarSchemaRegistration },
  {
    registerAsset: {
      ...registration,
      assetRequest: { coin: "test:BTC", szDecimals: 3, oraclePx: "100", marginTableId: 1, onlyIsolated: false },
    },
  },
  {
    registerAsset: {
      ...starSchemaRegistration,
      assetRequest: { coin: "test:BTC", szDecimals: 3, oraclePx: "100", marginTableId: 1, onlyIsolated: false },
    },
  },
  {
    registerAsset: {
      ...nullStarSchemaRegistration,
      assetRequest: { coin: "test:BTC", szDecimals: 3, oraclePx: "100", marginTableId: 1, onlyIsolated: false },
    },
  },
  {
    star: {
      dex: "test",
      operation: {
        setOracle: {
          oraclePxs: [
            ["test:BTC", "100"],
            ["test:ETH", "50"],
          ],
        },
      },
    },
  },
  {
    star: {
      dex: "test",
      operation: { blockPortfolioMargin: true },
    },
  },
  {
    star: {
      dex: "test",
      operation: { blockPortfolioMargin: false },
    },
  },
  ...proxies.map((proxy) => ({ star: { dex: "test", operation: { proxy: [address, proxy] } } })),
  {
    setSubDeployers: {
      dex: "test",
      subDeployers: [
        { variant: { hip3Star: "modifyApproval" }, user: address, allowed: true },
        { variant: { hip3Star: "blockPortfolioMargin" }, user: address, allowed: true },
        { variant: { hip3Star: "setOracle" }, user: address, allowed: true },
        { variant: "setOracle", user: address, allowed: false },
      ],
    },
  },
] as PerpDeployParameters[];

test("all star operations, registration and mixed grants have independent signing-byte parity", async () => {
  for (const operation of operations) {
    const { transport, calls } = recordingTransport();
    const config = singleWalletConfig(transport);
    await perpDeploy(config, operation);
    await new ExchangeClient(config).perpDeploy(operation);
    const expected = { type: "perpDeploy", ...operation };
    expect(calls[0].payload.action).toEqual(expected);
    expect(calls[0].payload).toEqual(calls[1].payload);
    const encoded = encode(expected as Parameters<typeof encode>[0]);
    const bytes = new Uint8Array(encoded.length + 9);
    bytes.set(encoded);
    new DataView(bytes.buffer).setBigUint64(encoded.length, BigInt(FIXED_NONCE));
    expect(createL1ActionHash({ action: calls[0].payload.action, nonce: FIXED_NONCE })).toBe(
      `0x${Buffer.from(keccak_256(bytes)).toString("hex")}`,
    );
  }
});

test("registerAsset and registerAsset2 canonicalize starSchema right after oracleUpdater and before isStar", async () => {
  const actionSchema = PerpDeployRequest.entries.action as v.GenericSchema;
  const scrambledSchema = {
    isStar: true,
    starSchema: { blockPortfolioMargin: false },
    oracleUpdater: null,
    collateralToken: 0,
    fullName: "Ordered",
  };
  const expectedSchemaKeys = ["fullName", "collateralToken", "oracleUpdater", "starSchema", "isStar"];

  for (const [variant, assetRequest] of [
    [
      "registerAsset2",
      { coin: "test:BTC", szDecimals: 3, oraclePx: "100", marginTableId: 1, marginMode: "normal" as const },
    ],
    ["registerAsset", { coin: "test:BTC", szDecimals: 3, oraclePx: "100", marginTableId: 1, onlyIsolated: false }],
  ] as const) {
    const params = {
      [variant]: {
        schema: scrambledSchema,
        dex: "test",
        assetRequest,
        maxGas: null,
      },
    } as PerpDeployParameters;

    const { transport, calls } = recordingTransport();
    await perpDeploy(singleWalletConfig(transport), params);
    const wireAction = calls[0].payload.action as Record<string, { schema: Record<string, unknown> }>;
    expect(Object.keys(wireAction[variant]!.schema)).toEqual(expectedSchemaKeys);

    const canonical = canonicalize(actionSchema, wireAction) as typeof wireAction;
    expect(Object.keys(canonical[variant]!.schema)).toEqual(expectedSchemaKeys);
    expect(canonical).toBe(wireAction);

    const built = buildPerpDeploy(params);
    const builtPayload = built.payload as Record<string, { schema: Record<string, unknown> }>;
    expect(Object.keys(builtPayload[variant]!.schema)).toEqual(expectedSchemaKeys);

    // Msgpack bytes and L1 action hash must match an independently constructed canonical object.
    const expectedAction = {
      type: "perpDeploy",
      [variant]: {
        maxGas: null,
        assetRequest,
        dex: "test",
        schema: {
          fullName: "Ordered",
          collateralToken: 0,
          oracleUpdater: null,
          starSchema: { blockPortfolioMargin: false },
          isStar: true,
        },
      },
    };
    const encoded = encode(expectedAction as Parameters<typeof encode>[0]);
    const bytes = new Uint8Array(encoded.length + 9);
    bytes.set(encoded);
    new DataView(bytes.buffer).setBigUint64(encoded.length, BigInt(FIXED_NONCE));
    expect(createL1ActionHash({ action: wireAction, nonce: FIXED_NONCE })).toBe(
      `0x${Buffer.from(keccak_256(bytes)).toString("hex")}`,
    );
  }
});

test("buildPerpDeploy supports star blockPortfolioMargin and hip3Star blockPortfolioMargin grant", () => {
  const toggle = buildPerpDeploy({ star: { dex: "test", operation: { blockPortfolioMargin: true } } });
  expect(toggle.payload).toEqual({
    type: "perpDeploy",
    star: { dex: "test", operation: { blockPortfolioMargin: true } },
  });

  const grant = buildPerpDeploy({
    setSubDeployers: {
      dex: "test",
      subDeployers: [{ variant: { hip3Star: "blockPortfolioMargin" }, user: address, allowed: true }],
    },
  });
  expect(grant.payload).toEqual({
    type: "perpDeploy",
    setSubDeployers: {
      dex: "test",
      subDeployers: [{ variant: { hip3Star: "blockPortfolioMargin" }, user: address, allowed: true }],
    },
  });
});

test("nested addresses normalize and invalid star/grant payloads reject before signing", async () => {
  const { transport, calls } = recordingTransport();
  await perpDeploy(singleWalletConfig(transport), {
    star: {
      dex: "test",
      operation: {
        proxy: [
          address.toUpperCase().replace("0X", "0x") as `0x${string}`,
          { sendAsset: { destination: address.toUpperCase().replace("0X", "0x") as `0x${string}`, amount: "1" } },
        ],
      },
    },
  });
  expect(calls[0].payload.action).toEqual({
    type: "perpDeploy",
    star: { dex: "test", operation: { proxy: [address, { sendAsset: { destination: address, amount: "1" } }] } },
  });
  for (const invalid of [
    { star: { dex: "test", operation: { proxy: [address, { cancelAll: { assets: [] } }] } } },
    { star: { dex: "test", operation: { proxy: [address, { cancelAll: { assets: Array(11).fill(1) } }] } } },
    { star: { dex: "test", operation: { proxy: [address, { order: { orders: [LIMIT_ORDER], grouping: "na" } }] } } },
    { star: { dex: "test", operation: { blockPortfolioMargin: "yes" } } },
    {
      registerAsset2: {
        ...starSchemaRegistration,
        schema: {
          fullName: "Test",
          collateralToken: 0,
          oracleUpdater: null,
          starSchema: { blockPortfolioMargin: "yes" },
        },
      },
    },
    {
      setSubDeployers: {
        dex: "test",
        subDeployers: [{ variant: { hip3Star: "unknownOp" }, user: address, allowed: true }],
      },
    },
  ]) {
    expect(() => perpDeploy(singleWalletConfig(transport), invalid as never)).toThrow(ValidationError);
  }
  expect(calls).toHaveLength(1);
});
