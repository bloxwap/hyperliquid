/**
 * Offline coverage tests for all canonical action modules (`src/actions/*.ts`) and every `build*`
 * operation builder exported across `src/actions/` and `src/api/exchange/_methods/`.
 * @module
 */

import { readdirSync } from "node:fs";
import { describe, expect, test } from "bun:test";
import { privateKeyToAccount } from "viem/accounts";
import { HyperliquidError, ValidationError } from "@bloxwap/hyperliquid";
import type { ExchangeConfig } from "../../../src/api/exchange/_methods/_base/_config.ts";
import {
  CLOID,
  FIXED_NONCE,
  LIMIT_ORDER,
  MULTI_SIG_USER,
  multiSigConfig,
  recordingTransport,
  singleWalletConfig,
} from "./_mockTransport.ts";

// All 71 modules under `src/actions/*.ts`
import * as actionsCanonical from "../../../src/actions/_canonical.ts";
import * as actionsExecution from "../../../src/actions/execution.ts";
import * as actionsMod from "../../../src/actions/mod.ts";
import * as actionsOrderBatcher from "../../../src/actions/orderBatcher.ts";
import * as actionActivateOutcomeDeployer from "../../../src/actions/activateOutcomeDeployer.ts";
import * as actionAgentEnableDexAbstraction from "../../../src/actions/agentEnableDexAbstraction.ts";
import * as actionAgentSendAsset from "../../../src/actions/agentSendAsset.ts";
import * as actionAgentSetAbstraction from "../../../src/actions/agentSetAbstraction.ts";
import * as actionApproveAgent from "../../../src/actions/approveAgent.ts";
import * as actionApproveBuilderFee from "../../../src/actions/approveBuilderFee.ts";
import * as actionAuthorizeAqav2Role from "../../../src/actions/authorizeAqav2Role.ts";
import * as actionBatchModify from "../../../src/actions/batchModify.ts";
import * as actionBorrowLend from "../../../src/actions/borrowLend.ts";
import * as actionCancel from "../../../src/actions/cancel.ts";
import * as actionCancelByCloid from "../../../src/actions/cancelByCloid.ts";
import * as actionCDeposit from "../../../src/actions/cDeposit.ts";
import * as actionCDeposit2 from "../../../src/actions/cDeposit2.ts";
import * as actionClaimRewards from "../../../src/actions/claimRewards.ts";
import * as actionConvertToMultiSigUser from "../../../src/actions/convertToMultiSigUser.ts";
import * as actionCreateSubAccount from "../../../src/actions/createSubAccount.ts";
import * as actionCreateVault from "../../../src/actions/createVault.ts";
import * as actionCSignerAction from "../../../src/actions/cSignerAction.ts";
import * as actionCValidatorAction from "../../../src/actions/cValidatorAction.ts";
import * as actionCWithdraw from "../../../src/actions/cWithdraw.ts";
import * as actionEvmUserModify from "../../../src/actions/evmUserModify.ts";
import * as actionFinalizeEvmContract from "../../../src/actions/finalizeEvmContract.ts";
import * as actionGossipPriorityBid from "../../../src/actions/gossipPriorityBid.ts";
import * as actionHip3LiquidatorTransfer from "../../../src/actions/hip3LiquidatorTransfer.ts";
import * as actionLinkStakingUser from "../../../src/actions/linkStakingUser.ts";
import * as actionModify from "../../../src/actions/modify.ts";
import * as actionNoop from "../../../src/actions/noop.ts";
import * as actionOrder from "../../../src/actions/order.ts";
import * as actionOutcomeDeploy from "../../../src/actions/outcomeDeploy.ts";
import * as actionPerpDeploy from "../../../src/actions/perpDeploy.ts";
import * as actionRegisterReferrer from "../../../src/actions/registerReferrer.ts";
import * as actionReserveRequestWeight from "../../../src/actions/reserveRequestWeight.ts";
import * as actionScheduleCancel from "../../../src/actions/scheduleCancel.ts";
import * as actionSendAsset from "../../../src/actions/sendAsset.ts";
import * as actionSendToEvmWithData from "../../../src/actions/sendToEvmWithData.ts";
import * as actionSetDisplayName from "../../../src/actions/setDisplayName.ts";
import * as actionSetReferrer from "../../../src/actions/setReferrer.ts";
import * as actionSpotDeploy from "../../../src/actions/spotDeploy.ts";
import * as actionSpotSend from "../../../src/actions/spotSend.ts";
import * as actionSpotUser from "../../../src/actions/spotUser.ts";
import * as actionStakingDeposit from "../../../src/actions/stakingDeposit.ts";
import * as actionStakingLinkDisableTradingUser from "../../../src/actions/stakingLinkDisableTradingUser.ts";
import * as actionStakingWithdraw from "../../../src/actions/stakingWithdraw.ts";
import * as actionSubAccountModify from "../../../src/actions/subAccountModify.ts";
import * as actionSubAccountSpotTransfer from "../../../src/actions/subAccountSpotTransfer.ts";
import * as actionSubAccountTransfer from "../../../src/actions/subAccountTransfer.ts";
import * as actionTokenDelegate from "../../../src/actions/tokenDelegate.ts";
import * as actionTopUpIsolatedOnlyMargin from "../../../src/actions/topUpIsolatedOnlyMargin.ts";
import * as actionTrailingStop from "../../../src/actions/trailingStop.ts";
import * as actionTwapCancel from "../../../src/actions/twapCancel.ts";
import * as actionTwapOrder from "../../../src/actions/twapOrder.ts";
import * as actionUpdateIsolatedMargin from "../../../src/actions/updateIsolatedMargin.ts";
import * as actionUpdateLeverage from "../../../src/actions/updateLeverage.ts";
import * as actionUsdClassTransfer from "../../../src/actions/usdClassTransfer.ts";
import * as actionUsdSend from "../../../src/actions/usdSend.ts";
import * as actionUserDexAbstraction from "../../../src/actions/userDexAbstraction.ts";
import * as actionUserOutcome from "../../../src/actions/userOutcome.ts";
import * as actionUserPortfolioMargin from "../../../src/actions/userPortfolioMargin.ts";
import * as actionUserSetAbstraction from "../../../src/actions/userSetAbstraction.ts";
import * as actionValidatorAction from "../../../src/actions/validatorAction.ts";
import * as actionValidatorL1Stream from "../../../src/actions/validatorL1Stream.ts";
import * as actionValidatorSignerAction from "../../../src/actions/validatorSignerAction.ts";
import * as actionVaultDistribute from "../../../src/actions/vaultDistribute.ts";
import * as actionVaultModify from "../../../src/actions/vaultModify.ts";
import * as actionVaultTransfer from "../../../src/actions/vaultTransfer.ts";
import * as actionWithdraw from "../../../src/actions/withdraw.ts";
import * as actionWithdraw3 from "../../../src/actions/withdraw3.ts";

// Corresponding 67 modules under `src/api/exchange/_methods/*.ts`
import * as methodActivateOutcomeDeployer from "../../../src/api/exchange/_methods/activateOutcomeDeployer.ts";
import * as methodAgentEnableDexAbstraction from "../../../src/api/exchange/_methods/agentEnableDexAbstraction.ts";
import * as methodAgentSendAsset from "../../../src/api/exchange/_methods/agentSendAsset.ts";
import * as methodAgentSetAbstraction from "../../../src/api/exchange/_methods/agentSetAbstraction.ts";
import * as methodApproveAgent from "../../../src/api/exchange/_methods/approveAgent.ts";
import * as methodApproveBuilderFee from "../../../src/api/exchange/_methods/approveBuilderFee.ts";
import * as methodAuthorizeAqav2Role from "../../../src/api/exchange/_methods/authorizeAqav2Role.ts";
import * as methodBatchModify from "../../../src/api/exchange/_methods/batchModify.ts";
import * as methodBorrowLend from "../../../src/api/exchange/_methods/borrowLend.ts";
import * as methodCancel from "../../../src/api/exchange/_methods/cancel.ts";
import * as methodCancelByCloid from "../../../src/api/exchange/_methods/cancelByCloid.ts";
import * as methodCDeposit from "../../../src/api/exchange/_methods/cDeposit.ts";
import * as methodCDeposit2 from "../../../src/api/exchange/_methods/cDeposit2.ts";
import * as methodClaimRewards from "../../../src/api/exchange/_methods/claimRewards.ts";
import * as methodConvertToMultiSigUser from "../../../src/api/exchange/_methods/convertToMultiSigUser.ts";
import * as methodCreateSubAccount from "../../../src/api/exchange/_methods/createSubAccount.ts";
import * as methodCreateVault from "../../../src/api/exchange/_methods/createVault.ts";
import * as methodCSignerAction from "../../../src/api/exchange/_methods/cSignerAction.ts";
import * as methodCValidatorAction from "../../../src/api/exchange/_methods/cValidatorAction.ts";
import * as methodCWithdraw from "../../../src/api/exchange/_methods/cWithdraw.ts";
import * as methodEvmUserModify from "../../../src/api/exchange/_methods/evmUserModify.ts";
import * as methodFinalizeEvmContract from "../../../src/api/exchange/_methods/finalizeEvmContract.ts";
import * as methodGossipPriorityBid from "../../../src/api/exchange/_methods/gossipPriorityBid.ts";
import * as methodHip3LiquidatorTransfer from "../../../src/api/exchange/_methods/hip3LiquidatorTransfer.ts";
import * as methodLinkStakingUser from "../../../src/api/exchange/_methods/linkStakingUser.ts";
import * as methodModify from "../../../src/api/exchange/_methods/modify.ts";
import * as methodNoop from "../../../src/api/exchange/_methods/noop.ts";
import * as methodOrder from "../../../src/api/exchange/_methods/order.ts";
import * as methodOutcomeDeploy from "../../../src/api/exchange/_methods/outcomeDeploy.ts";
import * as methodPerpDeploy from "../../../src/api/exchange/_methods/perpDeploy.ts";
import * as methodRegisterReferrer from "../../../src/api/exchange/_methods/registerReferrer.ts";
import * as methodReserveRequestWeight from "../../../src/api/exchange/_methods/reserveRequestWeight.ts";
import * as methodScheduleCancel from "../../../src/api/exchange/_methods/scheduleCancel.ts";
import * as methodSendAsset from "../../../src/api/exchange/_methods/sendAsset.ts";
import * as methodSendToEvmWithData from "../../../src/api/exchange/_methods/sendToEvmWithData.ts";
import * as methodSetDisplayName from "../../../src/api/exchange/_methods/setDisplayName.ts";
import * as methodSetReferrer from "../../../src/api/exchange/_methods/setReferrer.ts";
import * as methodSpotDeploy from "../../../src/api/exchange/_methods/spotDeploy.ts";
import * as methodSpotSend from "../../../src/api/exchange/_methods/spotSend.ts";
import * as methodSpotUser from "../../../src/api/exchange/_methods/spotUser.ts";
import * as methodStakingDeposit from "../../../src/api/exchange/_methods/stakingDeposit.ts";
import * as methodStakingLinkDisableTradingUser from "../../../src/api/exchange/_methods/stakingLinkDisableTradingUser.ts";
import * as methodStakingWithdraw from "../../../src/api/exchange/_methods/stakingWithdraw.ts";
import * as methodSubAccountModify from "../../../src/api/exchange/_methods/subAccountModify.ts";
import * as methodSubAccountSpotTransfer from "../../../src/api/exchange/_methods/subAccountSpotTransfer.ts";
import * as methodSubAccountTransfer from "../../../src/api/exchange/_methods/subAccountTransfer.ts";
import * as methodTokenDelegate from "../../../src/api/exchange/_methods/tokenDelegate.ts";
import * as methodTopUpIsolatedOnlyMargin from "../../../src/api/exchange/_methods/topUpIsolatedOnlyMargin.ts";
import * as methodTrailingStop from "../../../src/api/exchange/_methods/trailingStop.ts";
import * as methodTwapCancel from "../../../src/api/exchange/_methods/twapCancel.ts";
import * as methodTwapOrder from "../../../src/api/exchange/_methods/twapOrder.ts";
import * as methodUpdateIsolatedMargin from "../../../src/api/exchange/_methods/updateIsolatedMargin.ts";
import * as methodUpdateLeverage from "../../../src/api/exchange/_methods/updateLeverage.ts";
import * as methodUsdClassTransfer from "../../../src/api/exchange/_methods/usdClassTransfer.ts";
import * as methodUsdSend from "../../../src/api/exchange/_methods/usdSend.ts";
import * as methodUserDexAbstraction from "../../../src/api/exchange/_methods/userDexAbstraction.ts";
import * as methodUserOutcome from "../../../src/api/exchange/_methods/userOutcome.ts";
import * as methodUserPortfolioMargin from "../../../src/api/exchange/_methods/userPortfolioMargin.ts";
import * as methodUserSetAbstraction from "../../../src/api/exchange/_methods/userSetAbstraction.ts";
import * as methodValidatorAction from "../../../src/api/exchange/_methods/validatorAction.ts";
import * as methodValidatorL1Stream from "../../../src/api/exchange/_methods/validatorL1Stream.ts";
import * as methodValidatorSignerAction from "../../../src/api/exchange/_methods/validatorSignerAction.ts";
import * as methodVaultDistribute from "../../../src/api/exchange/_methods/vaultDistribute.ts";
import * as methodVaultModify from "../../../src/api/exchange/_methods/vaultModify.ts";
import * as methodVaultTransfer from "../../../src/api/exchange/_methods/vaultTransfer.ts";
import * as methodWithdraw from "../../../src/api/exchange/_methods/withdraw.ts";
import * as methodWithdraw3 from "../../../src/api/exchange/_methods/withdraw3.ts";

const { executeAction, signAction, submitAction } = actionsExecution;
type CanonicalAction<T> = actionsExecution.CanonicalAction<T>;

const ADDR1 = "0x0000000000000000000000000000000000000001" as const;
const ADDR2 = "0x0000000000000000000000000000000000000002" as const;
const VAULT = "0x457ab3acf4a4e01156ce269545a9d3d05fff2f0b" as const;
const SUB_ACCOUNT = "0xcb3f0bd249a89e45e86a44bcfc7113e4ffe84cd1" as const;
const USDC = "USDC:0xeb62eee3685fc4c43992febcd9e75443" as const;
const CHAIN_ID = "0x1" as const;

/** Dedicated local wallet for tests that touch `globalNonceManager`, isolated from shared fixtures. */
const ISOLATED_WALLET = privateKeyToAccount(`0x${"ab".repeat(32)}`);

/** Creates an offline ExchangeConfig using `signatureChainId: "0x1"` and deterministic clock/nonce. */
function makeConfig(): {
  config: ExchangeConfig;
  calls: ReturnType<typeof recordingTransport>["calls"];
} {
  const { calls, transport } = recordingTransport();
  return {
    config: singleWalletConfig(transport, { signatureChainId: CHAIN_ID }),
    calls,
  };
}

/** Recursively asserts that an object/array graph is frozen. */
function assertDeepFrozen(value: unknown): void {
  if (value === null || typeof value !== "object") return;
  expect(Object.isFrozen(value)).toBe(true);
  if (Array.isArray(value)) {
    for (const item of value) assertDeepFrozen(item);
  } else {
    for (const entry of Object.values(value as Record<string, unknown>)) {
      assertDeepFrozen(entry);
    }
  }
}

/** Asserts the ECDSA signature components on a recorded wire request. */
function assertSignature(signature: { r: string; s: string; v: number }): void {
  expect(signature.r).toMatch(/^0x[0-9a-f]{64}$/);
  expect(signature.s).toMatch(/^0x[0-9a-f]{64}$/);
  expect(signature.v === 27 || signature.v === 28).toBe(true);
}

// ============================================================
// 1. Module re-export parity across all `src/actions/*.ts`
// ============================================================

const REEXPORT_MODULES: readonly {
  file: string;
  builderName: string;
  actionMod: Record<string, unknown>;
  methodMod: Record<string, unknown>;
}[] = [
  {
    file: "activateOutcomeDeployer.ts",
    builderName: "buildActivateOutcomeDeployer",
    actionMod: actionActivateOutcomeDeployer,
    methodMod: methodActivateOutcomeDeployer,
  },
  {
    file: "agentEnableDexAbstraction.ts",
    builderName: "buildAgentEnableDexAbstraction",
    actionMod: actionAgentEnableDexAbstraction,
    methodMod: methodAgentEnableDexAbstraction,
  },
  {
    file: "agentSendAsset.ts",
    builderName: "buildAgentSendAsset",
    actionMod: actionAgentSendAsset,
    methodMod: methodAgentSendAsset,
  },
  {
    file: "agentSetAbstraction.ts",
    builderName: "buildAgentSetAbstraction",
    actionMod: actionAgentSetAbstraction,
    methodMod: methodAgentSetAbstraction,
  },
  {
    file: "approveAgent.ts",
    builderName: "buildApproveAgent",
    actionMod: actionApproveAgent,
    methodMod: methodApproveAgent,
  },
  {
    file: "approveBuilderFee.ts",
    builderName: "buildApproveBuilderFee",
    actionMod: actionApproveBuilderFee,
    methodMod: methodApproveBuilderFee,
  },
  {
    file: "authorizeAqav2Role.ts",
    builderName: "buildAuthorizeAqav2Role",
    actionMod: actionAuthorizeAqav2Role,
    methodMod: methodAuthorizeAqav2Role,
  },
  {
    file: "batchModify.ts",
    builderName: "buildBatchModify",
    actionMod: actionBatchModify,
    methodMod: methodBatchModify,
  },
  {
    file: "borrowLend.ts",
    builderName: "buildBorrowLend",
    actionMod: actionBorrowLend,
    methodMod: methodBorrowLend,
  },
  { file: "cDeposit.ts", builderName: "buildCDeposit", actionMod: actionCDeposit, methodMod: methodCDeposit },
  { file: "cDeposit2.ts", builderName: "buildCDeposit2", actionMod: actionCDeposit2, methodMod: methodCDeposit2 },
  {
    file: "cSignerAction.ts",
    builderName: "buildCSignerAction",
    actionMod: actionCSignerAction,
    methodMod: methodCSignerAction,
  },
  {
    file: "cValidatorAction.ts",
    builderName: "buildCValidatorAction",
    actionMod: actionCValidatorAction,
    methodMod: methodCValidatorAction,
  },
  { file: "cWithdraw.ts", builderName: "buildCWithdraw", actionMod: actionCWithdraw, methodMod: methodCWithdraw },
  { file: "cancel.ts", builderName: "buildCancel", actionMod: actionCancel, methodMod: methodCancel },
  {
    file: "cancelByCloid.ts",
    builderName: "buildCancelByCloid",
    actionMod: actionCancelByCloid,
    methodMod: methodCancelByCloid,
  },
  {
    file: "claimRewards.ts",
    builderName: "buildClaimRewards",
    actionMod: actionClaimRewards,
    methodMod: methodClaimRewards,
  },
  {
    file: "convertToMultiSigUser.ts",
    builderName: "buildConvertToMultiSigUser",
    actionMod: actionConvertToMultiSigUser,
    methodMod: methodConvertToMultiSigUser,
  },
  {
    file: "createSubAccount.ts",
    builderName: "buildCreateSubAccount",
    actionMod: actionCreateSubAccount,
    methodMod: methodCreateSubAccount,
  },
  {
    file: "createVault.ts",
    builderName: "buildCreateVault",
    actionMod: actionCreateVault,
    methodMod: methodCreateVault,
  },
  {
    file: "evmUserModify.ts",
    builderName: "buildEvmUserModify",
    actionMod: actionEvmUserModify,
    methodMod: methodEvmUserModify,
  },
  {
    file: "finalizeEvmContract.ts",
    builderName: "buildFinalizeEvmContract",
    actionMod: actionFinalizeEvmContract,
    methodMod: methodFinalizeEvmContract,
  },
  {
    file: "gossipPriorityBid.ts",
    builderName: "buildGossipPriorityBid",
    actionMod: actionGossipPriorityBid,
    methodMod: methodGossipPriorityBid,
  },
  {
    file: "hip3LiquidatorTransfer.ts",
    builderName: "buildHip3LiquidatorTransfer",
    actionMod: actionHip3LiquidatorTransfer,
    methodMod: methodHip3LiquidatorTransfer,
  },
  {
    file: "linkStakingUser.ts",
    builderName: "buildLinkStakingUser",
    actionMod: actionLinkStakingUser,
    methodMod: methodLinkStakingUser,
  },
  { file: "modify.ts", builderName: "buildModify", actionMod: actionModify, methodMod: methodModify },
  { file: "noop.ts", builderName: "buildNoop", actionMod: actionNoop, methodMod: methodNoop },
  { file: "order.ts", builderName: "buildOrder", actionMod: actionOrder, methodMod: methodOrder },
  {
    file: "outcomeDeploy.ts",
    builderName: "buildOutcomeDeploy",
    actionMod: actionOutcomeDeploy,
    methodMod: methodOutcomeDeploy,
  },
  { file: "perpDeploy.ts", builderName: "buildPerpDeploy", actionMod: actionPerpDeploy, methodMod: methodPerpDeploy },
  {
    file: "registerReferrer.ts",
    builderName: "buildRegisterReferrer",
    actionMod: actionRegisterReferrer,
    methodMod: methodRegisterReferrer,
  },
  {
    file: "reserveRequestWeight.ts",
    builderName: "buildReserveRequestWeight",
    actionMod: actionReserveRequestWeight,
    methodMod: methodReserveRequestWeight,
  },
  {
    file: "scheduleCancel.ts",
    builderName: "buildScheduleCancel",
    actionMod: actionScheduleCancel,
    methodMod: methodScheduleCancel,
  },
  { file: "sendAsset.ts", builderName: "buildSendAsset", actionMod: actionSendAsset, methodMod: methodSendAsset },
  {
    file: "sendToEvmWithData.ts",
    builderName: "buildSendToEvmWithData",
    actionMod: actionSendToEvmWithData,
    methodMod: methodSendToEvmWithData,
  },
  {
    file: "setDisplayName.ts",
    builderName: "buildSetDisplayName",
    actionMod: actionSetDisplayName,
    methodMod: methodSetDisplayName,
  },
  {
    file: "setReferrer.ts",
    builderName: "buildSetReferrer",
    actionMod: actionSetReferrer,
    methodMod: methodSetReferrer,
  },
  { file: "spotDeploy.ts", builderName: "buildSpotDeploy", actionMod: actionSpotDeploy, methodMod: methodSpotDeploy },
  { file: "spotSend.ts", builderName: "buildSpotSend", actionMod: actionSpotSend, methodMod: methodSpotSend },
  { file: "spotUser.ts", builderName: "buildSpotUser", actionMod: actionSpotUser, methodMod: methodSpotUser },
  {
    file: "stakingDeposit.ts",
    builderName: "buildStakingDeposit",
    actionMod: actionStakingDeposit,
    methodMod: methodStakingDeposit,
  },
  {
    file: "stakingLinkDisableTradingUser.ts",
    builderName: "buildStakingLinkDisableTradingUser",
    actionMod: actionStakingLinkDisableTradingUser,
    methodMod: methodStakingLinkDisableTradingUser,
  },
  {
    file: "stakingWithdraw.ts",
    builderName: "buildStakingWithdraw",
    actionMod: actionStakingWithdraw,
    methodMod: methodStakingWithdraw,
  },
  {
    file: "subAccountModify.ts",
    builderName: "buildSubAccountModify",
    actionMod: actionSubAccountModify,
    methodMod: methodSubAccountModify,
  },
  {
    file: "subAccountSpotTransfer.ts",
    builderName: "buildSubAccountSpotTransfer",
    actionMod: actionSubAccountSpotTransfer,
    methodMod: methodSubAccountSpotTransfer,
  },
  {
    file: "subAccountTransfer.ts",
    builderName: "buildSubAccountTransfer",
    actionMod: actionSubAccountTransfer,
    methodMod: methodSubAccountTransfer,
  },
  {
    file: "tokenDelegate.ts",
    builderName: "buildTokenDelegate",
    actionMod: actionTokenDelegate,
    methodMod: methodTokenDelegate,
  },
  {
    file: "topUpIsolatedOnlyMargin.ts",
    builderName: "buildTopUpIsolatedOnlyMargin",
    actionMod: actionTopUpIsolatedOnlyMargin,
    methodMod: methodTopUpIsolatedOnlyMargin,
  },
  {
    file: "trailingStop.ts",
    builderName: "buildTrailingStop",
    actionMod: actionTrailingStop,
    methodMod: methodTrailingStop,
  },
  { file: "twapCancel.ts", builderName: "buildTwapCancel", actionMod: actionTwapCancel, methodMod: methodTwapCancel },
  { file: "twapOrder.ts", builderName: "buildTwapOrder", actionMod: actionTwapOrder, methodMod: methodTwapOrder },
  {
    file: "updateIsolatedMargin.ts",
    builderName: "buildUpdateIsolatedMargin",
    actionMod: actionUpdateIsolatedMargin,
    methodMod: methodUpdateIsolatedMargin,
  },
  {
    file: "updateLeverage.ts",
    builderName: "buildUpdateLeverage",
    actionMod: actionUpdateLeverage,
    methodMod: methodUpdateLeverage,
  },
  {
    file: "usdClassTransfer.ts",
    builderName: "buildUsdClassTransfer",
    actionMod: actionUsdClassTransfer,
    methodMod: methodUsdClassTransfer,
  },
  { file: "usdSend.ts", builderName: "buildUsdSend", actionMod: actionUsdSend, methodMod: methodUsdSend },
  {
    file: "userDexAbstraction.ts",
    builderName: "buildUserDexAbstraction",
    actionMod: actionUserDexAbstraction,
    methodMod: methodUserDexAbstraction,
  },
  {
    file: "userOutcome.ts",
    builderName: "buildUserOutcome",
    actionMod: actionUserOutcome,
    methodMod: methodUserOutcome,
  },
  {
    file: "userPortfolioMargin.ts",
    builderName: "buildUserPortfolioMargin",
    actionMod: actionUserPortfolioMargin,
    methodMod: methodUserPortfolioMargin,
  },
  {
    file: "userSetAbstraction.ts",
    builderName: "buildUserSetAbstraction",
    actionMod: actionUserSetAbstraction,
    methodMod: methodUserSetAbstraction,
  },
  {
    file: "validatorAction.ts",
    builderName: "buildValidatorAction",
    actionMod: actionValidatorAction,
    methodMod: methodValidatorAction,
  },
  {
    file: "validatorL1Stream.ts",
    builderName: "buildValidatorL1Stream",
    actionMod: actionValidatorL1Stream,
    methodMod: methodValidatorL1Stream,
  },
  {
    file: "validatorSignerAction.ts",
    builderName: "buildValidatorSignerAction",
    actionMod: actionValidatorSignerAction,
    methodMod: methodValidatorSignerAction,
  },
  {
    file: "vaultDistribute.ts",
    builderName: "buildVaultDistribute",
    actionMod: actionVaultDistribute,
    methodMod: methodVaultDistribute,
  },
  {
    file: "vaultModify.ts",
    builderName: "buildVaultModify",
    actionMod: actionVaultModify,
    methodMod: methodVaultModify,
  },
  {
    file: "vaultTransfer.ts",
    builderName: "buildVaultTransfer",
    actionMod: actionVaultTransfer,
    methodMod: methodVaultTransfer,
  },
  { file: "withdraw.ts", builderName: "buildWithdraw", actionMod: actionWithdraw, methodMod: methodWithdraw },
  { file: "withdraw3.ts", builderName: "buildWithdraw3", actionMod: actionWithdraw3, methodMod: methodWithdraw3 },
];

describe("src/actions module re-exports & type-only modules", () => {
  test("every .ts file under src/actions/ is statically imported and verified", () => {
    const actionsDir = new URL("../../../src/actions/", import.meta.url);
    const onDisk = readdirSync(actionsDir)
      .filter((f) => f.endsWith(".ts"))
      .sort();
    const checked = [
      "_canonical.ts",
      "execution.ts",
      "mod.ts",
      "orderBatcher.ts",
      ...REEXPORT_MODULES.map((m) => m.file),
    ].sort();
    expect(checked).toEqual(onDisk);
    expect(onDisk).toHaveLength(71);
  });

  test("core src/actions modules re-export expected symbols through src/actions/mod.ts", () => {
    expect(typeof actionsCanonical.canonicalAction).toBe("function");
    expect(typeof actionsCanonical.actionMetadata).toBe("function");
    expect(typeof actionsCanonical.immutableCopy).toBe("function");

    expect(actionsMod.executeAction).toBe(actionsExecution.executeAction);
    expect(actionsMod.signAction).toBe(actionsExecution.signAction);
    expect(actionsMod.submitAction).toBe(actionsExecution.submitAction);
    expect(actionsMod.createNonceManager).toBe(actionsExecution.createNonceManager);

    expect(actionsMod.OrderBatcher).toBe(actionsOrderBatcher.OrderBatcher);
    expect(actionsMod.createOrderBatcher).toBe(actionsOrderBatcher.createOrderBatcher);
  });

  test("all 67 src/actions/<op>.ts re-exports match src/api/exchange/_methods/<op>.ts and src/actions/mod.ts", () => {
    expect(REEXPORT_MODULES).toHaveLength(67);
    const modRecord = actionsMod as Record<string, unknown>;
    for (const { builderName, actionMod, methodMod } of REEXPORT_MODULES) {
      expect(Object.keys(actionMod)).toEqual([builderName]);
      expect(typeof actionMod[builderName]).toBe("function");
      expect(actionMod[builderName]).toBe(methodMod[builderName]);
      expect(modRecord[builderName]).toBe(methodMod[builderName]);
    }
  });

  test("friendly alias builders point to the exact underlying builder functions", () => {
    expect(actionsMod.buildWithdraw).toBe(actionsMod.buildWithdraw3);
    expect(actionsMod.buildStakingDeposit).toBe(actionsMod.buildCDeposit);
    expect(actionsMod.buildStakingWithdraw).toBe(actionsMod.buildCWithdraw);
    expect(actionsMod.buildValidatorAction).toBe(actionsMod.buildCValidatorAction);
    expect(actionsMod.buildValidatorSignerAction).toBe(actionsMod.buildCSignerAction);
  });

  test("type-only modules export no runtime code", async () => {
    const typeOnlyModules = await Promise.all([
      import("../../../src/api/exchange/_methods/_base/_config.ts"),
      import("../../../src/api/explorer/_methods/_base/_config.ts"),
      import("../../../src/api/info/_methods/_base/_config.ts"),
      import("../../../src/api/subscription/_methods/_base/_config.ts"),
      import("../../../src/api/subscription/_methods/_base/mod.ts"),
      import("../../../src/signing/_userSignedShape.ts"),
    ]);
    expect(typeOnlyModules).toHaveLength(6);
    for (const mod of typeOnlyModules) {
      expect(Object.keys(mod)).toEqual([]);
    }
  });
});

// ============================================================
// 2. Every `build*` function (all 67 builders)
// ============================================================

interface BuilderCase {
  name: string;
  expectedType: string;
  kind: "l1" | "user";
  nonceField?: "nonce" | "time";
  expectedNonce?: number;
  build: () => CanonicalAction<unknown>;
  assertPayload?: (payload: Readonly<Record<string, unknown>>) => void;
  assertWire?: (wireAction: Record<string, unknown>) => void;
}

const CUSTOM_NOOP_NONCE = FIXED_NONCE + 42;

const BUILDER_CASES: readonly BuilderCase[] = [
  {
    name: "buildActivateOutcomeDeployer",
    expectedType: "activateOutcomeDeployer",
    kind: "l1",
    build: () => actionsMod.buildActivateOutcomeDeployer({ activate: { venueName: "ab" } }),
  },
  {
    name: "buildAgentEnableDexAbstraction",
    expectedType: "agentEnableDexAbstraction",
    kind: "l1",
    build: () => actionsMod.buildAgentEnableDexAbstraction(),
  },
  {
    name: "buildAgentSendAsset",
    expectedType: "agentSendAsset",
    kind: "l1",
    build: () =>
      actionsMod.buildAgentSendAsset({
        destination: ADDR1,
        sourceDex: "",
        destinationDex: "test",
        token: USDC,
        amount: "0.01",
      }),
    assertPayload: (p) => {
      expect(p.fromSubAccount).toBe("");
      expect(p.nonce).toBe(0);
    },
    assertWire: (w) => {
      expect(w.nonce).toBe(FIXED_NONCE);
    },
  },
  {
    name: "buildAgentSetAbstraction",
    expectedType: "agentSetAbstraction",
    kind: "l1",
    build: () => actionsMod.buildAgentSetAbstraction({ abstraction: "u" }),
  },
  {
    name: "buildApproveAgent",
    expectedType: "approveAgent",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildApproveAgent({ agentAddress: ADDR1, agentName: "agentName" }),
    assertWire: (w) => {
      expect(w.agentName).toBe("agentName");
    },
  },
  {
    name: "buildApproveBuilderFee",
    expectedType: "approveBuilderFee",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildApproveBuilderFee({ maxFeeRate: "0.001%", builder: ADDR1 }),
  },
  {
    name: "buildAuthorizeAqav2Role",
    expectedType: "authorizeAqav2Role",
    kind: "l1",
    build: () => actionsMod.buildAuthorizeAqav2Role({ token: 0, role: "technical" }),
  },
  {
    name: "buildBatchModify",
    expectedType: "batchModify",
    kind: "l1",
    build: () => actionsMod.buildBatchModify({ modifies: [{ oid: 123, order: LIMIT_ORDER }] }),
  },
  {
    name: "buildBorrowLend",
    expectedType: "borrowLend",
    kind: "l1",
    build: () => actionsMod.buildBorrowLend({ operation: "supply", token: 0, amount: "30" }),
  },
  {
    name: "buildCDeposit",
    expectedType: "cDeposit",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildCDeposit({ wei: 1 }),
  },
  {
    name: "buildCDeposit2",
    expectedType: "cDeposit2",
    kind: "l1",
    build: () => actionsMod.buildCDeposit2({ wei: 1 }),
  },
  {
    name: "buildCSignerAction",
    expectedType: "CSignerAction",
    kind: "l1",
    build: () => actionsMod.buildCSignerAction({ jailSelf: null }),
  },
  {
    name: "buildCValidatorAction",
    expectedType: "CValidatorAction",
    kind: "l1",
    build: () =>
      actionsMod.buildCValidatorAction({
        changeProfile: {
          node_ip: { Ip: "1.2.3.4" },
          name: "validator",
          description: "desc",
          unjailed: false,
          disable_delegations: false,
          commission_bps: null,
          signer: null,
        },
      }),
  },
  {
    name: "buildCWithdraw",
    expectedType: "cWithdraw",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildCWithdraw({ wei: 1 }),
  },
  {
    name: "buildCancel",
    expectedType: "cancel",
    kind: "l1",
    build: () => actionsMod.buildCancel({ cancels: [{ a: 0, o: 123 }] }),
  },
  {
    name: "buildCancelByCloid",
    expectedType: "cancelByCloid",
    kind: "l1",
    build: () => actionsMod.buildCancelByCloid({ cancels: [{ asset: 0, cloid: CLOID }] }),
  },
  {
    name: "buildClaimRewards",
    expectedType: "claimRewards",
    kind: "l1",
    build: () => actionsMod.buildClaimRewards(),
  },
  {
    name: "buildConvertToMultiSigUser",
    expectedType: "convertToMultiSigUser",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildConvertToMultiSigUser({ signers: { authorizedUsers: [ADDR1], threshold: 1 } }),
    assertPayload: (p) => {
      expect(JSON.parse(p.signers as string)).toEqual({ authorizedUsers: [ADDR1], threshold: 1 });
    },
  },
  {
    name: "buildCreateSubAccount",
    expectedType: "createSubAccount",
    kind: "l1",
    build: () => actionsMod.buildCreateSubAccount({ name: "sub" }),
  },
  {
    name: "buildCreateVault",
    expectedType: "createVault",
    kind: "l1",
    build: () => actionsMod.buildCreateVault({ name: "test", description: "1234567890", initialUsd: 100 * 1e6 }),
    assertPayload: (p) => {
      expect(p.nonce).toBe(0);
    },
    assertWire: (w) => {
      expect(w.nonce).toBe(FIXED_NONCE);
    },
  },
  {
    name: "buildEvmUserModify",
    expectedType: "evmUserModify",
    kind: "l1",
    build: () => actionsMod.buildEvmUserModify({ usingBigBlocks: true }),
  },
  {
    name: "buildFinalizeEvmContract",
    expectedType: "finalizeEvmContract",
    kind: "l1",
    build: () => actionsMod.buildFinalizeEvmContract({ token: 0, input: { create: { nonce: 0 } } }),
  },
  {
    name: "buildGossipPriorityBid",
    expectedType: "gossipPriorityBid",
    kind: "l1",
    build: () => actionsMod.buildGossipPriorityBid({ slotId: 0, ip: "1.2.3.4", maxGas: 100_000_000 }),
  },
  {
    name: "buildHip3LiquidatorTransfer",
    expectedType: "hip3LiquidatorTransfer",
    kind: "l1",
    build: () => actionsMod.buildHip3LiquidatorTransfer({ dex: "test", ntl: 1_000_000, isDeposit: true }),
  },
  {
    name: "buildLinkStakingUser",
    expectedType: "linkStakingUser",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildLinkStakingUser({ user: ADDR1, isFinalize: false }),
  },
  {
    name: "buildModify",
    expectedType: "modify",
    kind: "l1",
    build: () => actionsMod.buildModify({ oid: 123, order: LIMIT_ORDER }),
  },
  {
    name: "buildNoop",
    expectedType: "noop",
    kind: "l1",
    expectedNonce: CUSTOM_NOOP_NONCE,
    build: () => actionsMod.buildNoop({ nonce: CUSTOM_NOOP_NONCE }),
  },
  {
    name: "buildOrder",
    expectedType: "order",
    kind: "l1",
    build: () => actionsMod.buildOrder({ orders: [LIMIT_ORDER], grouping: "na" }),
  },
  {
    name: "buildOutcomeDeploy",
    expectedType: "outcomeDeploy",
    kind: "l1",
    build: () =>
      actionsMod.buildOutcomeDeploy({
        venue: "ab",
        operation: {
          registerStandaloneOutcomeFromTemplate: { id: "abc", keywordToValue: [], deployerFeeScale: "1" },
        },
      }),
  },
  {
    name: "buildPerpDeploy",
    expectedType: "perpDeploy",
    kind: "l1",
    build: () =>
      actionsMod.buildPerpDeploy({
        registerAsset2: {
          maxGas: 1_000_000_000_000,
          assetRequest: { coin: "1", szDecimals: 1, oraclePx: "1", marginTableId: 1, marginMode: "noCross" },
          dex: "test",
          schema: null,
        },
      }),
  },
  {
    name: "buildRegisterReferrer",
    expectedType: "registerReferrer",
    kind: "l1",
    build: () => actionsMod.buildRegisterReferrer({ code: "TEST" }),
  },
  {
    name: "buildReserveRequestWeight",
    expectedType: "reserveRequestWeight",
    kind: "l1",
    build: () => actionsMod.buildReserveRequestWeight({ weight: 1 }),
  },
  {
    name: "buildScheduleCancel",
    expectedType: "scheduleCancel",
    kind: "l1",
    build: () => actionsMod.buildScheduleCancel(),
    assertPayload: (p) => {
      expect("time" in p).toBe(false);
    },
  },
  {
    name: "buildSendAsset",
    expectedType: "sendAsset",
    kind: "user",
    nonceField: "nonce",
    build: () =>
      actionsMod.buildSendAsset({
        destination: ADDR1,
        sourceDex: "",
        destinationDex: "test",
        token: USDC,
        amount: "0.01",
      }),
    assertPayload: (p) => {
      expect(p.fromSubAccount).toBe("");
    },
  },
  {
    name: "buildSendToEvmWithData",
    expectedType: "sendToEvmWithData",
    kind: "user",
    nonceField: "nonce",
    build: () =>
      actionsMod.buildSendToEvmWithData({
        token: "USDC",
        amount: "1",
        sourceDex: "spot",
        destinationRecipient: ADDR1,
        addressEncoding: "hex",
        destinationChainId: 998,
        gasLimit: 200_000,
        data: "0x",
      }),
  },
  {
    name: "buildSetDisplayName",
    expectedType: "setDisplayName",
    kind: "l1",
    build: () => actionsMod.buildSetDisplayName({ displayName: "name" }),
  },
  {
    name: "buildSetReferrer",
    expectedType: "setReferrer",
    kind: "l1",
    build: () => actionsMod.buildSetReferrer({ code: "TEST" }),
  },
  {
    name: "buildSpotDeploy",
    expectedType: "spotDeploy",
    kind: "l1",
    build: () =>
      actionsMod.buildSpotDeploy({
        registerToken2: {
          spec: { name: "TestToken", szDecimals: 8, weiDecimals: 8 },
          maxGas: 1_000_000,
          fullName: "TestToken (TT)",
        },
      }),
  },
  {
    name: "buildSpotSend",
    expectedType: "spotSend",
    kind: "user",
    nonceField: "time",
    build: () => actionsMod.buildSpotSend({ destination: ADDR1, token: USDC, amount: "1" }),
  },
  {
    name: "buildSpotUser",
    expectedType: "spotUser",
    kind: "l1",
    build: () => actionsMod.buildSpotUser({ toggleSpotDusting: { optOut: true } }),
  },
  {
    name: "buildStakingDeposit",
    expectedType: "cDeposit",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildStakingDeposit({ wei: 1 }),
  },
  {
    name: "buildStakingLinkDisableTradingUser",
    expectedType: "stakingLinkDisableTradingUser",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildStakingLinkDisableTradingUser({ tradingUser: ADDR1 }),
  },
  {
    name: "buildStakingWithdraw",
    expectedType: "cWithdraw",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildStakingWithdraw({ wei: 1 }),
  },
  {
    name: "buildSubAccountModify",
    expectedType: "subAccountModify",
    kind: "l1",
    build: () => actionsMod.buildSubAccountModify({ subAccountUser: SUB_ACCOUNT, name: "sub" }),
  },
  {
    name: "buildSubAccountSpotTransfer",
    expectedType: "subAccountSpotTransfer",
    kind: "l1",
    build: () =>
      actionsMod.buildSubAccountSpotTransfer({
        subAccountUser: SUB_ACCOUNT,
        isDeposit: true,
        token: USDC,
        amount: "1",
      }),
  },
  {
    name: "buildSubAccountTransfer",
    expectedType: "subAccountTransfer",
    kind: "l1",
    build: () => actionsMod.buildSubAccountTransfer({ subAccountUser: SUB_ACCOUNT, isDeposit: true, usd: 1 }),
  },
  {
    name: "buildTokenDelegate",
    expectedType: "tokenDelegate",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildTokenDelegate({ validator: ADDR1, wei: 1, isUndelegate: false }),
  },
  {
    name: "buildTopUpIsolatedOnlyMargin",
    expectedType: "topUpIsolatedOnlyMargin",
    kind: "l1",
    build: () => actionsMod.buildTopUpIsolatedOnlyMargin({ asset: 0, leverage: "0.5" }),
  },
  {
    name: "buildTrailingStop",
    expectedType: "trailingStop",
    kind: "l1",
    build: () =>
      actionsMod.buildTrailingStop({
        asset: 0,
        isBuy: true,
        sz: "0.1",
        reduceOnly: false,
        retracement: { pct: "1.234%" },
        activationPx: "30000",
      }),
  },
  {
    name: "buildTwapCancel",
    expectedType: "twapCancel",
    kind: "l1",
    build: () => actionsMod.buildTwapCancel({ a: 0, t: 1 }),
  },
  {
    name: "buildTwapOrder",
    expectedType: "twapOrder",
    kind: "l1",
    build: () => actionsMod.buildTwapOrder({ twap: { a: 0, b: true, s: "0.1", r: false, m: 5, t: false } }),
  },
  {
    name: "buildUpdateIsolatedMargin",
    expectedType: "updateIsolatedMargin",
    kind: "l1",
    build: () => actionsMod.buildUpdateIsolatedMargin({ asset: 0, isBuy: true, ntli: 1_000_000 }),
  },
  {
    name: "buildUpdateLeverage",
    expectedType: "updateLeverage",
    kind: "l1",
    build: () => actionsMod.buildUpdateLeverage({ asset: 0, isCross: true, leverage: 1 }),
  },
  {
    name: "buildUsdClassTransfer",
    expectedType: "usdClassTransfer",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildUsdClassTransfer({ amount: "1", toPerp: true }),
  },
  {
    name: "buildUsdSend",
    expectedType: "usdSend",
    kind: "user",
    nonceField: "time",
    build: () => actionsMod.buildUsdSend({ destination: ADDR1, amount: "1" }),
  },
  {
    name: "buildUserDexAbstraction",
    expectedType: "userDexAbstraction",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildUserDexAbstraction({ user: ADDR1, enabled: true }),
  },
  {
    name: "buildUserOutcome",
    expectedType: "userOutcome",
    kind: "l1",
    build: () => actionsMod.buildUserOutcome({ splitOutcome: { outcome: 0, amount: "1" } }),
  },
  {
    name: "buildUserPortfolioMargin",
    expectedType: "userPortfolioMargin",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildUserPortfolioMargin({ user: ADDR1, enabled: true }),
  },
  {
    name: "buildUserSetAbstraction",
    expectedType: "userSetAbstraction",
    kind: "user",
    nonceField: "nonce",
    build: () => actionsMod.buildUserSetAbstraction({ user: ADDR1, abstraction: "unifiedAccount" }),
  },
  {
    name: "buildValidatorAction",
    expectedType: "CValidatorAction",
    kind: "l1",
    build: () => actionsMod.buildValidatorAction({ unregister: null }),
  },
  {
    name: "buildValidatorL1Stream",
    expectedType: "validatorL1Stream",
    kind: "l1",
    build: () => actionsMod.buildValidatorL1Stream({ riskFreeRate: "0.05" }),
  },
  {
    name: "buildValidatorSignerAction",
    expectedType: "CSignerAction",
    kind: "l1",
    build: () => actionsMod.buildValidatorSignerAction({ unjailSelf: null }),
  },
  {
    name: "buildVaultDistribute",
    expectedType: "vaultDistribute",
    kind: "l1",
    build: () => actionsMod.buildVaultDistribute({ vaultAddress: VAULT, usd: 1_000_000 }),
  },
  {
    name: "buildVaultModify",
    expectedType: "vaultModify",
    kind: "l1",
    build: () => actionsMod.buildVaultModify({ vaultAddress: VAULT, allowDeposits: true, alwaysCloseOnWithdraw: true }),
  },
  {
    name: "buildVaultTransfer",
    expectedType: "vaultTransfer",
    kind: "l1",
    build: () => actionsMod.buildVaultTransfer({ vaultAddress: VAULT, isDeposit: true, usd: 5_000_000 }),
  },
  {
    name: "buildWithdraw",
    expectedType: "withdraw3",
    kind: "user",
    nonceField: "time",
    build: () => actionsMod.buildWithdraw({ amount: "2", destination: ADDR1 }),
  },
  {
    name: "buildWithdraw3",
    expectedType: "withdraw3",
    kind: "user",
    nonceField: "time",
    build: () => actionsMod.buildWithdraw3({ amount: "2", destination: ADDR1 }),
  },
];

describe("all 67 canonical action builders", () => {
  test("BUILDER_CASES covers every build* export in src/actions/mod.ts", () => {
    const exportedBuilders = Object.keys(actionsMod)
      .filter((k) => k.startsWith("build"))
      .sort();
    const testedBuilders = BUILDER_CASES.map((c) => c.name).sort();
    expect(testedBuilders).toEqual(exportedBuilders);
    expect(testedBuilders).toHaveLength(67);
  });

  for (const entry of BUILDER_CASES) {
    test(`${entry.name}: returns frozen CanonicalAction and executes to a valid wire request`, async () => {
      const action = entry.build();
      assertDeepFrozen(action);
      expect(action.payload.type).toBe(entry.expectedType);
      entry.assertPayload?.(action.payload);

      const { config, calls } = makeConfig();
      const response = (await executeAction(config, action)) as { status: string };
      expect(response.status).toBe("ok");
      expect(calls).toHaveLength(1);
      expect(calls[0].endpoint).toBe("exchange");
      expect(calls[0].payload.nonce).toBe(entry.expectedNonce ?? FIXED_NONCE);
      assertSignature(calls[0].payload.signature);

      const wireAction = calls[0].payload.action;
      expect(wireAction.type).toBe(entry.expectedType);
      if (entry.kind === "user") {
        expect(wireAction.signatureChainId).toBe(CHAIN_ID);
        expect(wireAction.hyperliquidChain).toBe("Testnet");
        expect(wireAction[entry.nonceField!]).toBe(FIXED_NONCE);
      }
      entry.assertWire?.(wireAction);
    });
  }
});

// ============================================================
// 3. Optional branches, schema checks & uncovered lines
// ============================================================

describe("builder branches & schema edge cases", () => {
  test("buildApproveAgent: unnamed, named, valid_until, and validation errors", async () => {
    // Unnamed variants omit `agentName` on wire (single-wallet and multi-sig).
    for (const unnamed of [
      actionsMod.buildApproveAgent({ agentAddress: ADDR1 }),
      actionsMod.buildApproveAgent({ agentAddress: ADDR1, agentName: null }),
      actionsMod.buildApproveAgent({ agentAddress: ADDR1, agentName: "" }),
    ]) {
      expect(unnamed.payload.agentName).toBe("");
      const { config, calls } = makeConfig();
      await executeAction(config, unnamed);
      expect("agentName" in calls[0].payload.action).toBe(false);

      const { calls: multiCalls, transport: multiTransport } = recordingTransport();
      await executeAction(multiSigConfig(multiTransport, { signatureChainId: CHAIN_ID }), unnamed);
      const inner = (multiCalls[0].payload.action.payload as { action: Record<string, unknown> }).action;
      expect("agentName" in inner).toBe(false);
    }

    // Named agent with valid `valid_until` inside 180-day window passes.
    const validUntil = Date.now() + 60_000;
    const withExpiry = actionsMod.buildApproveAgent({
      agentAddress: ADDR1,
      agentName: `bot valid_until ${validUntil}`,
    });
    expect(withExpiry.payload.agentName).toBe(`bot valid_until ${validUntil}`);
    const { config, calls } = makeConfig();
    await executeAction(config, withExpiry);
    expect(calls[0].payload.action.agentName).toBe(`bot valid_until ${validUntil}`);

    // Expiration > 180 days in the future is rejected.
    const tooFar = Date.now() + 181 * 24 * 60 * 60 * 1000;
    expect(() => actionsMod.buildApproveAgent({ agentAddress: ADDR1, agentName: `bot valid_until ${tooFar}` })).toThrow(
      ValidationError,
    );

    // Base name > 16 chars is rejected even with valid_until stripped.
    expect(() => actionsMod.buildApproveAgent({ agentAddress: ADDR1, agentName: "a".repeat(17) })).toThrow(
      ValidationError,
    );
  });

  test("buildScheduleCancel: omitted, null, valid future time, and rejected past time", async () => {
    const omitted = actionsMod.buildScheduleCancel();
    expect("time" in omitted.payload).toBe(false);

    const nulled = actionsMod.buildScheduleCancel({ time: null });
    expect("time" in nulled.payload).toBe(false);

    const futureTime = Date.now() + 30_000;
    const scheduled = actionsMod.buildScheduleCancel({ time: futureTime });
    expect(scheduled.payload.time).toBe(futureTime);

    const { config, calls } = makeConfig();
    await executeAction(config, scheduled);
    expect(calls[0].payload.action).toEqual({ type: "scheduleCancel", time: futureTime });

    expect(() => actionsMod.buildScheduleCancel({ time: Date.now() + 1_000 })).toThrow(ValidationError);
  });

  test("agentSendAsset & createVault: optional fields + default globalNonceManager fallback", async () => {
    // Explicit `fromSubAccount` on buildAgentSendAsset
    const withSub = actionsMod.buildAgentSendAsset({
      destination: ADDR1,
      sourceDex: "spot",
      destinationDex: "",
      token: USDC,
      amount: "2.5",
      fromSubAccount: SUB_ACCOUNT,
    });
    expect(withSub.payload.fromSubAccount).toBe(SUB_ACCOUNT);
    expect(withSub.payload.nonce).toBe(0);

    // Direct `agentSendAsset` without `config.nonceManager` covers the `globalNonceManager.getNonce` fallback.
    const { calls: sendCalls, transport: sendTransport } = recordingTransport();
    const defaultNonceConfig: ExchangeConfig = {
      transport: sendTransport,
      wallet: ISOLATED_WALLET,
      signatureChainId: CHAIN_ID,
    };
    await methodAgentSendAsset.agentSendAsset(defaultNonceConfig, {
      destination: ADDR1,
      sourceDex: "",
      destinationDex: "spot",
      token: USDC,
      amount: "1",
    });
    expect(sendCalls).toHaveLength(1);
    expect(sendCalls[0].payload.action.nonce).toBe(sendCalls[0].payload.nonce);
    expect(sendCalls[0].payload.nonce).toBeGreaterThan(0);

    // Direct `createVault` without `config.nonceManager` covers the `globalNonceManager.getNonce` fallback.
    const { calls: vaultCalls, transport: vaultTransport } = recordingTransport();
    const vaultDefaultConfig: ExchangeConfig = {
      transport: vaultTransport,
      wallet: ISOLATED_WALLET,
      signatureChainId: CHAIN_ID,
    };
    await methodCreateVault.createVault(vaultDefaultConfig, {
      name: "vault name",
      description: "vault description long enough",
      initialUsd: 100 * 1e6,
    });
    expect(vaultCalls).toHaveLength(1);
    expect(vaultCalls[0].payload.action.nonce).toBe(vaultCalls[0].payload.nonce);
    expect(vaultCalls[0].payload.nonce).toBeGreaterThan(0);

    // Invalid createVault parameters fail validation.
    expect(() => actionsMod.buildCreateVault({ name: "ab", description: "short", initialUsd: 1 })).toThrow(
      ValidationError,
    );
  });

  test("buildOrder: builder fee, priority grouping, trigger orders, and validation", async () => {
    const withBuilderAndPriority = actionsMod.buildOrder({
      orders: [
        {
          a: 0,
          b: true,
          p: "30000",
          s: "0.1",
          r: false,
          t: { limit: { tif: "Ioc" } },
          c: CLOID,
        },
      ],
      grouping: { p: 1_000 },
      builder: { b: ADDR1, f: 10 },
    });
    assertDeepFrozen(withBuilderAndPriority);
    expect(withBuilderAndPriority.payload.grouping).toEqual({ p: 1_000 });
    expect(withBuilderAndPriority.payload.builder).toEqual({ b: ADDR1, f: 10 });

    const withTrigger = actionsMod.buildOrder({
      orders: [
        {
          a: 0,
          b: false,
          p: "28000",
          s: "0.2",
          r: true,
          t: { trigger: { isMarket: true, triggerPx: "29000", tpsl: "sl" } },
        },
      ],
      grouping: "positionTpsl",
    });
    expect(withTrigger.payload.grouping).toBe("positionTpsl");

    const defaultGrouping = actionsMod.buildOrder({ orders: [LIMIT_ORDER] });
    expect(defaultGrouping.payload.grouping).toBe("na");

    const { config, calls } = makeConfig();
    await executeAction(config, withBuilderAndPriority);
    expect(calls[0].payload.action.builder).toEqual({ b: ADDR1, f: 10 });

    expect(() => actionsMod.buildOrder({ orders: [] })).toThrow(ValidationError);
    expect(() => actionsMod.buildOrder({ orders: [{ ...LIMIT_ORDER, p: "0" }] })).toThrow(ValidationError);
    expect(() =>
      actionsMod.buildOrder({
        orders: [
          {
            a: 0,
            b: true,
            p: "30000",
            s: "0.1",
            r: false,
            t: { trigger: { isMarket: true, triggerPx: "0", tpsl: "tp" } },
          },
        ],
      }),
    ).toThrow(ValidationError);
  });

  test("buildModify & buildBatchModify: Cloid oid and trigger order variants", () => {
    const triggerOrder = {
      a: 0,
      b: true,
      p: "30000",
      s: "0.1",
      r: false,
      t: { trigger: { isMarket: false, triggerPx: "29500", tpsl: "tp" as const } },
    };
    const mod = actionsMod.buildModify({ oid: CLOID, order: triggerOrder });
    expect(mod.payload.oid).toBe(CLOID);

    const batch = actionsMod.buildBatchModify({ modifies: [{ oid: CLOID, order: triggerOrder }] });
    expect((batch.payload.modifies as { oid: string }[])[0].oid).toBe(CLOID);
  });

  test("buildPerpDeploy: variants and schema checks", () => {
    const withSchema = actionsMod.buildPerpDeploy({
      registerAsset2: {
        maxGas: null,
        assetRequest: { coin: "BTC", szDecimals: 4, oraclePx: "50000", marginTableId: 1, marginMode: "normal" },
        dex: "test",
        schema: { fullName: "Test DEX", collateralToken: 0, oracleUpdater: ADDR1, isStar: true },
      },
    });
    expect(withSchema.payload.type).toBe("perpDeploy");

    const clamps = actionsMod.buildPerpDeploy({ setFundingClamps: [["BTC", "0.01"]] });
    expect(clamps.payload.setFundingClamps).toEqual([["BTC", "0.01"]]);
    expect(() => actionsMod.buildPerpDeploy({ setFundingClamps: [["BTC", "0.02"]] })).toThrow(ValidationError);

    const feesNormal = actionsMod.buildPerpDeploy({
      setDeployerFees: [["BTC", { scale: "3", growthMode: false }]],
    });
    expect(feesNormal.payload.type).toBe("perpDeploy");
    const feesGrowth = actionsMod.buildPerpDeploy({
      setDeployerFees: [["BTC", { scale: "9.5", growthMode: true }]],
    });
    expect(feesGrowth.payload.type).toBe("perpDeploy");
    expect(() => actionsMod.buildPerpDeploy({ setDeployerFees: [["BTC", { scale: "4", growthMode: false }]] })).toThrow(
      ValidationError,
    );
    expect(() => actionsMod.buildPerpDeploy({ setDeployerFees: [["BTC", { scale: "10", growthMode: true }]] })).toThrow(
      ValidationError,
    );

    const halted = actionsMod.buildPerpDeploy({ haltTrading: { coin: "BTC", isHalted: true } });
    expect(halted.payload.haltTrading).toEqual({ coin: "BTC", isHalted: true });

    const starOracle = actionsMod.buildPerpDeploy({
      star: { dex: "test", operation: { setOracle: { oraclePxs: [["BTC", "50000"]] } } },
    });
    expect(starOracle.payload.type).toBe("perpDeploy");

    const starBlockPm = actionsMod.buildPerpDeploy({
      star: { dex: "test", operation: { blockPortfolioMargin: true } },
    });
    expect(starBlockPm.payload.star).toEqual({ dex: "test", operation: { blockPortfolioMargin: true } });

    const feeTrials = actionsMod.buildPerpDeploy({
      setFeeTrialsDisabled: { dex: "test", disabled: true },
    });
    expect(feeTrials.payload.setFeeTrialsDisabled).toEqual({ dex: "test", disabled: true });

    const formulas = actionsMod.buildPerpDeploy({
      setFundingPremiumFormulas: [
        ["test:BTC", "s"],
        ["test:ETH", "m"],
      ],
    });
    expect(formulas.payload.setFundingPremiumFormulas).toEqual([
      ["test:BTC", "s"],
      ["test:ETH", "m"],
    ]);

    const bounds = actionsMod.buildPerpDeploy({
      setExternalPerpPxBounds: [
        ["test:BTC", "0.05"],
        ["test:ETH", null],
      ],
    });
    expect(bounds.payload.setExternalPerpPxBounds).toEqual([
      ["test:BTC", "0.05"],
      ["test:ETH", null],
    ]);

    const withStarSchema = actionsMod.buildPerpDeploy({
      registerAsset2: {
        maxGas: null,
        assetRequest: { coin: "BTC", szDecimals: 4, oraclePx: "50000", marginTableId: 1, marginMode: "normal" },
        dex: "test",
        schema: {
          fullName: "Test DEX",
          collateralToken: 0,
          oracleUpdater: ADDR1,
          starSchema: { blockPortfolioMargin: true },
        },
      },
    });
    expect(withStarSchema.payload.type).toBe("perpDeploy");

    const subDeployerBlockPm = actionsMod.buildPerpDeploy({
      setSubDeployers: {
        dex: "test",
        subDeployers: [{ variant: { hip3Star: "blockPortfolioMargin" }, user: ADDR1, allowed: true }],
      },
    });
    expect(subDeployerBlockPm.payload.type).toBe("perpDeploy");

    const starProxyOrder = actionsMod.buildPerpDeploy({
      star: {
        dex: "test",
        operation: {
          proxy: [ADDR1, { order: { orders: [{ ...LIMIT_ORDER, r: true }], grouping: "na" } }],
        },
      },
    });
    expect(starProxyOrder.payload.type).toBe("perpDeploy");

    expect(() =>
      actionsMod.buildPerpDeploy({
        star: {
          dex: "test",
          operation: {
            proxy: [ADDR1, { order: { orders: [{ ...LIMIT_ORDER, r: false }], grouping: "na" } }],
          },
        },
      }),
    ).toThrow(ValidationError);
  });

  test("buildSpotDeploy: variants and optional fields", () => {
    const variants: readonly CanonicalAction<unknown>[] = [
      actionsMod.buildSpotDeploy({
        registerToken2: { spec: { name: "TT", szDecimals: 2, weiDecimals: 8 }, maxGas: 1_000_000 },
      }),
      actionsMod.buildSpotDeploy({
        userGenesis: {
          token: 1,
          userAndWei: [[ADDR1, "100"]],
          existingTokenAndWei: [[0, "50"]],
          blacklistUsers: [[ADDR2, true]],
        },
      }),
      actionsMod.buildSpotDeploy({ genesis: { token: 1, maxSupply: "1000", noHyperliquidity: true } }),
      actionsMod.buildSpotDeploy({ registerSpot: { tokens: [1, 0] } }),
      actionsMod.buildSpotDeploy({
        registerHyperliquidity: { spot: 1, startPx: "1", orderSz: "10", nOrders: 5, nSeededLevels: 2 },
      }),
      actionsMod.buildSpotDeploy({ setDeployerTradingFeeShare: { token: 1, share: "10%" } }),
      actionsMod.buildSpotDeploy({ enableQuoteToken: { token: 1 } }),
      actionsMod.buildSpotDeploy({ disableQuoteToken: { token: 1 } }),
      actionsMod.buildSpotDeploy({ enableAlignedQuoteToken: { token: 1 } }),
      actionsMod.buildSpotDeploy({ disableAlignedQuoteToken: { token: 1 } }),
      actionsMod.buildSpotDeploy({
        setTokenAnnotation: {
          token: 1,
          annotation: { category: "defi", description: "desc", displayName: null, keywords: ["hl"] },
        },
      }),
      actionsMod.buildSpotDeploy({ setDeployerLabel: { label: "abc" } }),
      actionsMod.buildSpotDeploy({ requestEvmContract: { token: 1, address: ADDR1, evmExtraWeiDecimals: 10 } }),
      actionsMod.buildSpotDeploy({
        outcome: { registerStandaloneOutcomeFromTemplate: { id: "tpl", keywordToValue: [["k", "v"]] } },
      }),
    ];
    for (const action of variants) {
      assertDeepFrozen(action);
      expect(action.payload.type).toBe("spotDeploy");
    }
  });

  test("buildOutcomeDeploy & buildActivateOutcomeDeployer: variants and checks", () => {
    const deactivate = actionsMod.buildActivateOutcomeDeployer({ deactivate: null });
    expect(deactivate.payload).toEqual({ type: "activateOutcomeDeployer", deactivate: null });

    const operations: readonly CanonicalAction<unknown>[] = [
      actionsMod.buildOutcomeDeploy({
        venue: "ab",
        operation: {
          registerQuestionFromTemplate: {
            questionTemplateInstance: { id: "q1", keywordToValue: [], deployerFeeScale: "10" },
            namedOutcomeTemplateInstances: [{ id: "o1", keywordToValue: [["a", "b"]] }],
          },
        },
      }),
      actionsMod.buildOutcomeDeploy({
        venue: "ab",
        operation: {
          settleOutcome: {
            outcome: 1,
            settleFraction: "1",
            details: "",
            nameAndDescription: ["name", "desc"],
            sideNames: ["Yes", "No"],
          },
        },
      }),
      actionsMod.buildOutcomeDeploy({
        venue: "ab",
        operation: {
          settleQuestion2: {
            question: 1,
            outcomeSettlements: [
              {
                outcome: 1,
                settleFraction: "0.5",
                details: "",
                nameAndDescription: ["name", "desc"],
                sideNames: ["Yes", "No"],
              },
            ],
            nameAndDescription: ["qname", "qdesc"],
          },
        },
      }),
      actionsMod.buildOutcomeDeploy({
        venue: "ab",
        operation: {
          registerAndAssociateNamedOutcomeFromTemplate: {
            question: 1,
            namedOutcomeTemplateInstance: { id: "o2", keywordToValue: [] },
          },
        },
      }),
      actionsMod.buildOutcomeDeploy({
        venue: "ab",
        operation: {
          setSubDeployers: [{ variant: "settleOutcome", user: ADDR1, allowed: true }],
        },
      }),
    ];
    for (const action of operations) {
      assertDeepFrozen(action);
      expect(action.payload.type).toBe("outcomeDeploy");
    }

    expect(() =>
      actionsMod.buildOutcomeDeploy({
        venue: "ab",
        operation: {
          registerStandaloneOutcomeFromTemplate: { id: "abc", keywordToValue: [], deployerFeeScale: "11" },
        },
      }),
    ).toThrow(ValidationError);
  });

  test("buildCValidatorAction, buildCSignerAction, buildSetDisplayName, and remaining union variants", async () => {
    const registered = actionsMod.buildCValidatorAction({
      register: {
        profile: {
          node_ip: { Ip: "1.2.3.4" },
          name: "val",
          description: "desc",
          delegations_disabled: false,
          commission_bps: 100,
          signer: ADDR1,
        },
        unjailed: true,
        initial_wei: 1_000,
      },
    });
    expect(registered.payload.type).toBe("CValidatorAction");
    expect(actionsMod.buildCValidatorAction({ unregister: null }).payload.unregister).toBeNull();

    expect(actionsMod.buildCSignerAction({ jailSelf: null }).payload.jailSelf).toBeNull();
    expect(actionsMod.buildCSignerAction({ unjailSelf: null }).payload.unjailSelf).toBeNull();

    expect(actionsMod.buildSetDisplayName({ displayName: "" }).payload.displayName).toBe("");

    expect(
      actionsMod.buildSendAsset({
        destination: ADDR1,
        sourceDex: "spot",
        destinationDex: "",
        token: USDC,
        amount: "1",
        fromSubAccount: SUB_ACCOUNT,
      }).payload.fromSubAccount,
    ).toBe(SUB_ACCOUNT);

    // ConvertToMultiSigUser: sorted addresses, JSON string input, and `null` revert.
    const sorted = actionsMod.buildConvertToMultiSigUser({
      signers: { authorizedUsers: [ADDR2, ADDR1], threshold: 2 },
    });
    expect(JSON.parse(sorted.payload.signers as string)).toEqual({ authorizedUsers: [ADDR1, ADDR2], threshold: 2 });
    const fromJson = actionsMod.buildConvertToMultiSigUser({
      signers: JSON.stringify({ authorizedUsers: [ADDR2, ADDR1], threshold: 1 }),
    });
    expect(JSON.parse(fromJson.payload.signers as string)).toEqual({ authorizedUsers: [ADDR1, ADDR2], threshold: 1 });
    const reverted = actionsMod.buildConvertToMultiSigUser({ signers: null });
    expect(reverted.payload.signers).toBe("null");

    // FinalizeEvmContract string variants
    expect(actionsMod.buildFinalizeEvmContract({ token: 0, input: "firstStorageSlot" }).payload.input).toBe(
      "firstStorageSlot",
    );
    expect(actionsMod.buildFinalizeEvmContract({ token: 0, input: "customStorageSlot" }).payload.input).toBe(
      "customStorageSlot",
    );

    // TrailingStop absolute price distance & immediate activation
    const trailingPx = actionsMod.buildTrailingStop({
      asset: 0,
      isBuy: false,
      sz: "1",
      reduceOnly: true,
      retracement: { px: "50" },
      activationPx: null,
    });
    expect(trailingPx.payload.retracement).toEqual({ px: "50" });
    expect(trailingPx.payload.activationPx).toBeNull();

    // UsdClassTransfer subaccount format
    const subTransfer = actionsMod.buildUsdClassTransfer({
      amount: `1.5 subaccount:${SUB_ACCOUNT}`,
      toPerp: false,
    });
    expect(subTransfer.payload.amount).toBe(`1.5 subaccount:${SUB_ACCOUNT}`);

    // UserOutcome remaining variants
    expect(actionsMod.buildUserOutcome({ mergeOutcome: { outcome: 1, amount: null } }).payload.type).toBe(
      "userOutcome",
    );
    expect(actionsMod.buildUserOutcome({ mergeQuestion: { question: 1, amount: "5" } }).payload.type).toBe(
      "userOutcome",
    );
    expect(actionsMod.buildUserOutcome({ negateOutcome: { question: 1, outcome: 2, amount: "3" } }).payload.type).toBe(
      "userOutcome",
    );

    // UserSetAbstraction multi-sig wire mapping for every abstraction value
    const expectedLetters = [
      ["disabled", "i"],
      ["unifiedAccount", "u"],
      ["portfolioMargin", "p"],
      ["dexAbstraction", "dexAbstraction"],
    ] as const;
    for (const [abstraction, wireValue] of expectedLetters) {
      const { calls, transport } = recordingTransport();
      const action = actionsMod.buildUserSetAbstraction({ user: MULTI_SIG_USER, abstraction });
      await executeAction(multiSigConfig(transport, { signatureChainId: CHAIN_ID }), action);
      const inner = (calls[0].payload.action.payload as { action: Record<string, unknown> }).action;
      expect(inner.abstraction).toBe(wireValue);
    }
  });
});

// ============================================================
// 4. `src/actions/execution.ts` edge cases
// ============================================================

describe("src/actions/execution.ts edge cases", () => {
  test("rejects vaultAddress and expiresAfter on user-signed canonical actions", async () => {
    const { config, calls } = makeConfig();
    const action = actionsMod.buildUsdSend({ destination: ADDR1, amount: "1" });

    await expect(executeAction(config, action, { vaultAddress: VAULT })).rejects.toThrow(
      "User-signed actions do not support vaultAddress or expiresAfter",
    );
    await expect(signAction(config, action, { expiresAfter: FIXED_NONCE + 60_000 })).rejects.toThrow(
      "User-signed actions do not support vaultAddress or expiresAfter",
    );
    expect(calls).toHaveLength(0);
  });

  test("executeAction converts synchronous ownership errors into rejected promises", async () => {
    const { config, calls } = makeConfig();
    await expect(executeAction(config, { payload: { type: "order" } })).rejects.toThrow(HyperliquidError);
    expect(calls).toHaveLength(0);
  });

  test("signAction + submitAction preserve custom nonce embedded in buildNoop", async () => {
    const { config, calls } = makeConfig();
    const action = actionsMod.buildNoop({ nonce: CUSTOM_NOOP_NONCE });
    const signed = await signAction(config, action);
    expect(signed.nonce).toBe(CUSTOM_NOOP_NONCE);
    expect(calls).toHaveLength(0);

    await submitAction(config, signed);
    expect(calls).toHaveLength(1);
    expect(calls[0].payload.nonce).toBe(CUSTOM_NOOP_NONCE);
  });
});
