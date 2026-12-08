/**
 * This module re-exports all exchange-related API request functions and types.
 *
 * You can use raw functions to maximize tree-shaking in your app,
 * or to access {@link https://github.com/fabian-hiller/valibot | valibot} Request schemas
 * (responses are plain TypeScript types and are not validated at runtime).
 *
 * Also re-exported: {@linkcode cloidFromInt}, which builds a client order ID (the `c` field of
 * an order, or `cancelByCloid`'s parameter) from a non-negative integer.
 *
 * @example
 * ```ts
 * import { privateKeyToAccount } from "viem/accounts";
 * import { HttpTransport } from "@bloxwap/hyperliquid";
 * import { order } from "@bloxwap/hyperliquid/api/exchange";
 * //       ^^^^^
 * //       same name as in `ExchangeClient`
 *
 * const wallet = privateKeyToAccount("0x...");
 * const transport = new HttpTransport(); // or `WebSocketTransport`
 *
 * const data = await order(
 *   { transport, wallet }, // same params as in `ExchangeClient`
 *   {
 *     orders: [
 *       {
 *         a: 0,
 *         b: true,
 *         p: "30000",
 *         s: "0.1",
 *         r: false,
 *         t: { limit: { tif: "Gtc" } },
 *         c: "0x...",
 *       },
 *     ],
 *     grouping: "na",
 *   },
 * );
 * ```
 *
 * @module
 */

export {
  type ApiBulkErrorResponse,
  type ApiDataErrorResponse,
  type ApiErrorResponse,
  type ApiExplorerErrorResponse,
  ApiRequestError,
  type ApiSingleErrorResponse,
  type ApiTopLevelErrorResponse,
  type ExchangeConfig,
  type ExchangeMultiSigConfig,
  type ExchangeSingleWalletConfig,
} from "./_methods/_base/mod.ts";

export { cloidFromInt } from "../_schemas.ts";

export * from "./_methods/activateOutcomeDeployer.ts";
export * from "./_methods/agentEnableDexAbstraction.ts";
export * from "./_methods/agentSendAsset.ts";
export * from "./_methods/agentSetAbstraction.ts";
export * from "./_methods/approveAgent.ts";
export * from "./_methods/approveBuilderFee.ts";
export * from "./_methods/authorizeAqav2Role.ts";
export * from "./_methods/batchModify.ts";
export * from "./_methods/borrowLend.ts";
export * from "./_methods/cancel.ts";
export * from "./_methods/cancelByCloid.ts";
export * from "./_methods/cDeposit.ts";
export * from "./_methods/cDeposit2.ts";
export * from "./_methods/claimRewards.ts";
export * from "./_methods/convertToMultiSigUser.ts";
export * from "./_methods/createSubAccount.ts";
export * from "./_methods/createVault.ts";
export * from "./_methods/cSignerAction.ts";
export * from "./_methods/cValidatorAction.ts";
export * from "./_methods/cWithdraw.ts";
export * from "./_methods/evmUserModify.ts";
export * from "./_methods/finalizeEvmContract.ts";
export * from "./_methods/gossipPriorityBid.ts";
export * from "./_methods/hip3LiquidatorTransfer.ts";
export * from "./_methods/linkStakingUser.ts";
export * from "./_methods/modify.ts";
export * from "./_methods/noop.ts";
export * from "./_methods/order.ts";
export * from "./_methods/perpDeploy.ts";
export * from "./_methods/prepareRequest.ts";
export * from "./_methods/registerReferrer.ts";
export * from "./_methods/reserveRequestWeight.ts";
export * from "./_methods/scheduleCancel.ts";
export * from "./_methods/sendAsset.ts";
export * from "./_methods/sendToEvmWithData.ts";
export * from "./_methods/setDisplayName.ts";
export * from "./_methods/setReferrer.ts";
export * from "./_methods/spotDeploy.ts";
export * from "./_methods/spotSend.ts";
export * from "./_methods/spotUser.ts";
export * from "./_methods/stakingDeposit.ts";
export * from "./_methods/stakingLinkDisableTradingUser.ts";
export * from "./_methods/stakingWithdraw.ts";
export * from "./_methods/subAccountModify.ts";
export * from "./_methods/subAccountSpotTransfer.ts";
export * from "./_methods/subAccountTransfer.ts";
export * from "./_methods/submitPrepared.ts";
export * from "./_methods/tokenDelegate.ts";
export * from "./_methods/topUpIsolatedOnlyMargin.ts";
export * from "./_methods/trailingStop.ts";
export * from "./_methods/twapCancel.ts";
export * from "./_methods/twapOrder.ts";
export * from "./_methods/updateIsolatedMargin.ts";
export * from "./_methods/updateLeverage.ts";
export * from "./_methods/usdClassTransfer.ts";
export * from "./_methods/usdSend.ts";
export * from "./_methods/userDexAbstraction.ts";
export * from "./_methods/userOutcome.ts";
export * from "./_methods/userPortfolioMargin.ts";
export * from "./_methods/userSetAbstraction.ts";
export * from "./_methods/validatorAction.ts";
export * from "./_methods/validatorL1Stream.ts";
export * from "./_methods/validatorSignerAction.ts";
export * from "./_methods/vaultDistribute.ts";
export * from "./_methods/vaultModify.ts";
export * from "./_methods/vaultTransfer.ts";
export * from "./_methods/warmup.ts";
export * from "./_methods/withdraw.ts";
export * from "./_methods/withdraw3.ts";

export * from "./_methods/outcomeDeploy.ts";
