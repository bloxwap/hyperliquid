import { ApiRequestError } from "@bloxwap/hyperliquid";
import { type PerpDeployParameters, PerpDeployRequest } from "@bloxwap/hyperliquid/api/exchange";
import * as v from "valibot";
import { assertRejects } from "@jsr/std__assert";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "perpDeploy",
  codeTestFn: async (_t, exchClient) => {
    const paramsSchema = valibotToJsonSchema(
      v.union(PerpDeployRequest.entries.action.options.map((option) => v.omit(option, ["type"]))),
    );

    const params: PerpDeployParameters[] = [
      {
        registerAsset2: {
          maxGas: 1000000000000,
          assetRequest: {
            coin: "1",
            szDecimals: 1,
            oraclePx: "1",
            marginTableId: 1,
            marginMode: "noCross",
          },
          dex: "test",
          schema: null,
        },
      },
      {
        registerAsset2: {
          maxGas: null,
          assetRequest: {
            coin: "2",
            szDecimals: 1,
            oraclePx: "1",
            marginTableId: 1,
            marginMode: "strictIsolated",
          },
          dex: "test",
          schema: {
            fullName: "test",
            collateralToken: 0,
            oracleUpdater: null,
          },
        },
      },
      {
        registerAsset2: {
          maxGas: null,
          assetRequest: {
            coin: "3",
            szDecimals: 1,
            oraclePx: "1",
            marginTableId: 1,
            marginMode: "noCross",
          },
          dex: "test",
          schema: {
            fullName: "test",
            collateralToken: 0,
            oracleUpdater: "0x0000000000000000000000000000000000000001",
          },
        },
      },
      {
        registerAsset2: {
          maxGas: null,
          assetRequest: {
            coin: "4",
            szDecimals: 1,
            oraclePx: "1",
            marginTableId: 1,
            marginMode: "normal",
          },
          dex: "test",
          schema: null,
        },
      },
      {
        registerAsset: {
          maxGas: 1000000000000,
          assetRequest: {
            coin: "1",
            szDecimals: 1,
            oraclePx: "1",
            marginTableId: 1,
            onlyIsolated: true,
          },
          dex: "test",
          schema: null,
        },
      },
      {
        registerAsset: {
          maxGas: null,
          assetRequest: {
            coin: "2",
            szDecimals: 1,
            oraclePx: "1",
            marginTableId: 1,
            onlyIsolated: false,
          },
          dex: "test",
          schema: {
            fullName: "test",
            collateralToken: 0,
            oracleUpdater: "0x0000000000000000000000000000000000000001",
          },
        },
      },
      {
        registerAsset: {
          maxGas: null,
          assetRequest: {
            coin: "3",
            szDecimals: 1,
            oraclePx: "1",
            marginTableId: 1,
            onlyIsolated: false,
          },
          dex: "test",
          schema: {
            fullName: "test",
            collateralToken: 0,
            oracleUpdater: null,
          },
        },
      },
      {
        setOracle: {
          dex: "test",
          oraclePxs: [
            ["TEST0", "12.0"],
            ["TEST1", "1"],
          ],
          markPxs: [
            [
              ["TEST0", "3.0"],
              ["TEST1", "14"],
            ],
          ],
          externalPerpPxs: [
            ["TEST0", "5.0"],
            ["TEST1", "6"],
          ],
        },
      },
      { setFundingMultipliers: [["TEST0", "1"]] },
      {
        setFundingInterestRates: [
          ["TEST0", "0.005"],
          ["TEST1", "-0.005"],
        ],
      },
      { setFundingClamps: [["TEST0", "0.0003"]] },
      {
        setFundingPremiumFormulas: [
          ["TEST0", "s"],
          ["TEST1", "m"],
        ],
      },
      {
        setExternalPerpPxBounds: [
          ["TEST0", "0.05"],
          ["TEST1", null],
        ],
      },
      { setDeployerFees: [["TEST0", { scale: "1", growthMode: false }]] },
      { setOpenInterestCaps: [["TEST0", null]] },
      { setMarginModes: [["TEST0", "normal"]] },
      { haltTrading: { coin: "TEST0", isHalted: true } },
      { setMarginTableIds: [["TEST0", 1]] },
      {
        insertMarginTable: {
          dex: "test",
          marginTable: {
            description: "test",
            marginTiers: [
              { lowerBound: 0, maxLeverage: 50 },
              { lowerBound: 1000000, maxLeverage: 10 },
            ],
          },
        },
      },
      {
        setFeeRecipient: {
          dex: "test",
          feeRecipient: "0x0000000000000000000000000000000000000000",
        },
      },
      { setFeeTrialsDisabled: { dex: "test", disabled: true } },
      { setOpenInterestCaps: [["TEST0", 1]] },
      {
        setSubDeployers: {
          dex: "test",
          subDeployers: [
            {
              variant: "setOracle",
              user: "0x0000000000000000000000000000000000000000",
              allowed: true,
            },
          ],
        },
      },
      {
        setMarginModes: [
          ["TEST0", "noCross"],
          ["TEST1", "strictIsolated"],
        ],
      },
      { setFeeScale: { dex: "test", scale: "2.5" } },
      { setGrowthModes: [["TEST0", true]] },
      {
        setPerpAnnotation: {
          coin: "TEST0",
          category: "other",
          description: "other perps",
          displayName: null,
          keywords: [],
        },
      },
      {
        setPerpAnnotation: {
          coin: "TEST0",
          category: "other",
          description: "other perps",
          displayName: "Some Perp",
          keywords: ["perp", "other"],
        },
      },
      { disableDex: "test" },
    ];

    await Promise.all(
      params.map((p) =>
        assertRejects(async () => {
          await exchClient.perpDeploy(p);
        }, ApiRequestError),
      ),
    );

    schemaCoverage(paramsSchema, params, [
      // Star signing/request variants have dedicated offline coverage; avoid live mutations.
      "#/anyOf/0/properties/registerAsset2/properties/schema/anyOf/0/properties/isStar/present",
      "#/anyOf/0/properties/registerAsset2/properties/schema/anyOf/0/properties/starSchema/present",
      "#/anyOf/1/properties/registerAsset/properties/schema/anyOf/0/properties/isStar/present",
      "#/anyOf/1/properties/registerAsset/properties/schema/anyOf/0/properties/starSchema/present",
      "#/anyOf/15/properties/setSubDeployers/properties/subDeployers/items/properties/variant/anyOf/1",
      "#/anyOf/20",
    ]);
  },
});
