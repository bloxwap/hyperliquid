//! Static EIP-712 type specifications for all 17 unique Hyperliquid user-signed actions.
//!
//! Field names, Solidity types, and ordering match the Hyperliquid protocol and
//! `@bloxwap/hyperliquid`'s `packages/hyperliquid/src/api/exchange/_methods/*.ts` verbatim.

use crate::errors::{HyperliquidError, Result};
use crate::signing::{Eip712Field, Eip712TypeSpec};

/// 1. `approveAgent` — `HyperliquidTransaction:ApproveAgent` (`nonce`).
pub static APPROVE_AGENT: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:ApproveAgent",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "agentAddress", field_type: "address" },
        Eip712Field { name: "agentName", field_type: "string" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 2. `approveBuilderFee` — `HyperliquidTransaction:ApproveBuilderFee` (`nonce`).
pub static APPROVE_BUILDER_FEE: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:ApproveBuilderFee",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "maxFeeRate", field_type: "string" },
        Eip712Field { name: "builder", field_type: "address" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 3. `cDeposit` (alias `stakingDeposit`) — `HyperliquidTransaction:CDeposit` (`nonce`).
pub static C_DEPOSIT: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:CDeposit",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "wei", field_type: "uint64" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 4. `convertToMultiSigUser` — `HyperliquidTransaction:ConvertToMultiSigUser` (`nonce`).
pub static CONVERT_TO_MULTI_SIG_USER: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:ConvertToMultiSigUser",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "signers", field_type: "string" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 5. `cWithdraw` (alias `stakingWithdraw`) — `HyperliquidTransaction:CWithdraw` (`nonce`).
pub static C_WITHDRAW: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:CWithdraw",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "wei", field_type: "uint64" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 6. `linkStakingUser` — `HyperliquidTransaction:LinkStakingUser` (`nonce`).
pub static LINK_STAKING_USER: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:LinkStakingUser",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "user", field_type: "address" },
        Eip712Field { name: "isFinalize", field_type: "bool" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 7. `sendAsset` — `HyperliquidTransaction:SendAsset` (`nonce`).
pub static SEND_ASSET: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:SendAsset",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "destination", field_type: "string" },
        Eip712Field { name: "sourceDex", field_type: "string" },
        Eip712Field { name: "destinationDex", field_type: "string" },
        Eip712Field { name: "token", field_type: "string" },
        Eip712Field { name: "amount", field_type: "string" },
        Eip712Field { name: "fromSubAccount", field_type: "string" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 8. `sendToEvmWithData` — `HyperliquidTransaction:SendToEvmWithData` (`nonce`).
pub static SEND_TO_EVM_WITH_DATA: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:SendToEvmWithData",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "token", field_type: "string" },
        Eip712Field { name: "amount", field_type: "string" },
        Eip712Field { name: "sourceDex", field_type: "string" },
        Eip712Field { name: "destinationRecipient", field_type: "string" },
        Eip712Field { name: "addressEncoding", field_type: "string" },
        Eip712Field { name: "destinationChainId", field_type: "uint32" },
        Eip712Field { name: "gasLimit", field_type: "uint64" },
        Eip712Field { name: "data", field_type: "bytes" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 9. `spotSend` — `HyperliquidTransaction:SpotSend` (`time`).
pub static SPOT_SEND: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:SpotSend",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "destination", field_type: "string" },
        Eip712Field { name: "token", field_type: "string" },
        Eip712Field { name: "amount", field_type: "string" },
        Eip712Field { name: "time", field_type: "uint64" },
    ],
};

/// 10. `stakingLinkDisableTradingUser` — `HyperliquidTransaction:StakingLinkDisableTradingUser` (`nonce`).
pub static STAKING_LINK_DISABLE_TRADING_USER: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:StakingLinkDisableTradingUser",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "tradingUser", field_type: "address" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 11. `tokenDelegate` — `HyperliquidTransaction:TokenDelegate` (`nonce`).
pub static TOKEN_DELEGATE: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:TokenDelegate",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "validator", field_type: "address" },
        Eip712Field { name: "wei", field_type: "uint64" },
        Eip712Field { name: "isUndelegate", field_type: "bool" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 12. `usdClassTransfer` — `HyperliquidTransaction:UsdClassTransfer` (`nonce`).
pub static USD_CLASS_TRANSFER: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:UsdClassTransfer",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "amount", field_type: "string" },
        Eip712Field { name: "toPerp", field_type: "bool" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 13. `usdSend` — `HyperliquidTransaction:UsdSend` (`time`).
pub static USD_SEND: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:UsdSend",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "destination", field_type: "string" },
        Eip712Field { name: "amount", field_type: "string" },
        Eip712Field { name: "time", field_type: "uint64" },
    ],
};

/// 14. `userDexAbstraction` — `HyperliquidTransaction:UserDexAbstraction` (`nonce`).
pub static USER_DEX_ABSTRACTION: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:UserDexAbstraction",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "user", field_type: "address" },
        Eip712Field { name: "enabled", field_type: "bool" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 15. `userPortfolioMargin` — `HyperliquidTransaction:UserPortfolioMargin` (`nonce`).
pub static USER_PORTFOLIO_MARGIN: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:UserPortfolioMargin",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "user", field_type: "address" },
        Eip712Field { name: "enabled", field_type: "bool" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 16. `userSetAbstraction` — `HyperliquidTransaction:UserSetAbstraction` (`nonce`).
pub static USER_SET_ABSTRACTION: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:UserSetAbstraction",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "user", field_type: "address" },
        Eip712Field { name: "abstraction", field_type: "string" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

/// 17. `withdraw3` (alias `withdraw`) — `HyperliquidTransaction:Withdraw` (`time`).
pub static WITHDRAW3: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:Withdraw",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "destination", field_type: "string" },
        Eip712Field { name: "amount", field_type: "string" },
        Eip712Field { name: "time", field_type: "uint64" },
    ],
};

/// All 17 unique user-signed EIP-712 type specifications in canonical alphabetical order.
pub static ALL_USER_SIGNED_SPECS: [&Eip712TypeSpec; 17] = [
    &APPROVE_AGENT,
    &APPROVE_BUILDER_FEE,
    &C_DEPOSIT,
    &CONVERT_TO_MULTI_SIG_USER,
    &C_WITHDRAW,
    &LINK_STAKING_USER,
    &SEND_ASSET,
    &SEND_TO_EVM_WITH_DATA,
    &SPOT_SEND,
    &STAKING_LINK_DISABLE_TRADING_USER,
    &TOKEN_DELEGATE,
    &USD_CLASS_TRANSFER,
    &USD_SEND,
    &USER_DEX_ABSTRACTION,
    &USER_PORTFOLIO_MARGIN,
    &USER_SET_ABSTRACTION,
    &WITHDRAW3,
];

/// Return the nonce field name (`"time"` or `"nonce"`) for a user-signed EIP-712 type spec.
#[inline]
pub fn nonce_field_name(spec: &Eip712TypeSpec) -> &'static str {
    for field in spec.fields {
        if field.name == "time" {
            return "time";
        }
        if field.name == "nonce" {
            return "nonce";
        }
    }
    "nonce"
}

/// Checked variant of [`nonce_field_name`] that returns an error when `spec` defines neither a
/// `"nonce"` nor a `"time"` field.
#[inline]
pub fn try_nonce_field_name(spec: &Eip712TypeSpec) -> Result<&'static str> {
    for field in spec.fields {
        if field.name == "time" {
            return Ok("time");
        }
        if field.name == "nonce" {
            return Ok("nonce");
        }
    }
    Err(HyperliquidError::general(format!(
        "EIP-712 types must contain a \"nonce\" or \"time\" field in \"{}\"",
        spec.primary_type
    )))
}
