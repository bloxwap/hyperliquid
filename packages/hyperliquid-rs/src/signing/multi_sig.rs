//! Multi-sig outer `SendMultiSig` digesting and L1 / user-signed multi-sig orchestration.

use crate::errors::{HyperliquidError, Result};
use crate::signing::keccak::{
    keccak256, HYPERLIQUID_CHAIN_HASH_MAINNET, HYPERLIQUID_CHAIN_HASH_TESTNET,
    SEND_MULTI_SIG_TYPEHASH,
};
use crate::signing::l1::{create_l1_action_hash_from_msgpack, create_l1_agent_digest_bytes};
use crate::signing::msgpack::{encode_l1_to_vec, encode_multi_sig_inner, MsgpackWriter};
use crate::signing::user_signed::{
    create_multi_sig_user_signed_inner_digest_bytes, hyperliquid_sign_domain_separator,
    Eip712TypeSpec,
};
use crate::signing::wallet::Wallet;
use crate::types::{bytes32_to_hex0x, normalize_address, parse_hex_chain_id, Signature};
use serde_json::{Map, Value};
use std::sync::Arc;

/// Compute the 32-byte EIP-712 digest for the outer `HyperliquidTransaction:SendMultiSig` message:
/// `keccak256(0x1901 || domainSeparator(chainId) || keccak256(SEND_MULTI_SIG_TYPEHASH || chainHash || multiSigActionHash || uint64(nonce)))`.
/// Stack-allocated (128B struct + 66B envelope), zero heap allocations.
pub fn create_multi_sig_digest_bytes(
    multi_sig_action_hash: &[u8; 32],
    nonce: u64,
    signature_chain_id: &str,
    is_testnet: bool,
) -> Result<[u8; 32]> {
    let chain_id = parse_hex_chain_id(signature_chain_id)?;

    let mut struct_buf = [0u8; 128];
    struct_buf[0..32].copy_from_slice(&SEND_MULTI_SIG_TYPEHASH);
    struct_buf[32..64].copy_from_slice(if is_testnet {
        &HYPERLIQUID_CHAIN_HASH_TESTNET
    } else {
        &HYPERLIQUID_CHAIN_HASH_MAINNET
    });
    struct_buf[64..96].copy_from_slice(multi_sig_action_hash);
    // uint64(nonce): 24 zero bytes + 8-byte BE u64
    struct_buf[120..128].copy_from_slice(&nonce.to_be_bytes());
    let struct_hash = keccak256(&struct_buf);

    let domain_sep = hyperliquid_sign_domain_separator(chain_id);
    let mut digest_buf = [0u8; 66];
    digest_buf[0] = 0x19;
    digest_buf[1] = 0x01;
    digest_buf[2..34].copy_from_slice(&domain_sep);
    digest_buf[34..66].copy_from_slice(&struct_hash);
    Ok(keccak256(&digest_buf))
}

/// Compute the `0x`-prefixed 66-char hex EIP-712 digest for `HyperliquidTransaction:SendMultiSig`.
#[inline]
pub fn create_multi_sig_digest_hex(
    multi_sig_action_hash: &[u8; 32],
    nonce: u64,
    signature_chain_id: &str,
    is_testnet: bool,
) -> Result<String> {
    let digest = create_multi_sig_digest_bytes(
        multi_sig_action_hash,
        nonce,
        signature_chain_id,
        is_testnet,
    )?;
    Ok(bytes32_to_hex0x(&digest))
}

/// Encode the outer multi-sig wrapper (without the `"type"` field) directly into MessagePack,
/// splicing pre-encoded `raw_action_msgpack` verbatim so the inner action tree is never traversed twice.
///
/// Exact key order:
/// `{ signatureChainId, signatures: [{ r, s, v }, ...], payload: { multiSigUser, outerSigner, action } }`.
fn encode_outer_wrapper_without_type(
    signature_chain_id: &str,
    inner_signatures: &[Signature],
    multi_sig_user_lower: &str,
    outer_signer_lower: &str,
    raw_action_msgpack: &[u8],
) -> Result<Vec<u8>> {
    let est_cap = 160 + inner_signatures.len() * 145 + raw_action_msgpack.len();
    let mut writer = MsgpackWriter::with_capacity(est_cap);

    writer.write_map_header(3)?;

    // 1. signatureChainId
    writer.write_str("signatureChainId")?;
    writer.write_str(signature_chain_id)?;

    // 2. signatures
    writer.write_str("signatures")?;
    writer.write_array_header(inner_signatures.len())?;
    for sig in inner_signatures {
        writer.write_map_header(3)?;
        writer.write_str("r")?;
        writer.write_str(&sig.r)?;
        writer.write_str("s")?;
        writer.write_str(&sig.s)?;
        writer.write_str("v")?;
        writer.write_u64(sig.v as u64);
    }

    // 3. payload: { multiSigUser, outerSigner, action }
    writer.write_str("payload")?;
    writer.write_map_header(3)?;
    writer.write_str("multiSigUser")?;
    writer.write_str(multi_sig_user_lower)?;
    writer.write_str("outerSigner")?;
    writer.write_str(outer_signer_lower)?;
    writer.write_str("action")?;
    writer.write_raw(raw_action_msgpack);

    Ok(writer.into_bytes())
}

/// Build the wire multi-sig wrapper JSON `Value` with exact key insertion order:
/// `{ type: "multiSig", signatureChainId, signatures, payload: { multiSigUser, outerSigner, action } }`.
fn build_multi_sig_wrapper_value(
    signature_chain_id: &str,
    inner_signatures: &[Signature],
    multi_sig_user_lower: &str,
    outer_signer_lower: &str,
    wire_action: &Value,
) -> Value {
    let sig_values: Vec<Value> = inner_signatures
        .iter()
        .map(|sig| {
            let mut m = Map::with_capacity(3);
            m.insert("r".to_owned(), Value::String(sig.r.clone()));
            m.insert("s".to_owned(), Value::String(sig.s.clone()));
            m.insert("v".to_owned(), Value::Number((sig.v as u64).into()));
            Value::Object(m)
        })
        .collect();

    let mut payload = Map::with_capacity(3);
    payload.insert(
        "multiSigUser".to_owned(),
        Value::String(multi_sig_user_lower.to_owned()),
    );
    payload.insert(
        "outerSigner".to_owned(),
        Value::String(outer_signer_lower.to_owned()),
    );
    payload.insert("action".to_owned(), wire_action.clone());

    let mut wrapper = Map::with_capacity(4);
    wrapper.insert("type".to_owned(), Value::String("multiSig".to_owned()));
    wrapper.insert(
        "signatureChainId".to_owned(),
        Value::String(signature_chain_id.to_owned()),
    );
    wrapper.insert("signatures".to_owned(), Value::Array(sig_values));
    wrapper.insert("payload".to_owned(), Value::Object(payload));
    Value::Object(wrapper)
}

/// Sign an L1 action with multi-sig orchestration.
///
/// 1. Encodes `action` to L1 MessagePack once.
/// 2. Hashes `[multiSigUserLower, outerSignerLower, action]` + `(nonce, vault, expires)` and derives
///    the shared `Agent` digest.
/// 3. Collects trimmed inner signatures from every signer in `signers` (`signers[0]` is the leader).
/// 4. Constructs the wire wrapper `{ type, signatureChainId, signatures, payload }`.
/// 5. Hashes the wrapper (minus `type`), computes the `SendMultiSig` digest, and signs with the
///    leader (untrimmed).
#[allow(clippy::too_many_arguments)]
pub fn sign_multi_sig_l1(
    signers: &[Arc<dyn Wallet>],
    multi_sig_user: &str,
    action: &Value,
    nonce: u64,
    vault_address: Option<&str>,
    expires_after: Option<u64>,
    signature_chain_id: &str,
    is_testnet: bool,
) -> Result<(Value, Signature)> {
    let leader = signers.first().ok_or_else(|| {
        HyperliquidError::wallet("Multi-sig signing requires at least one signer")
    })?;
    // Validate chain ID up front.
    let _ = parse_hex_chain_id(signature_chain_id)?;

    let multi_sig_user_lower = normalize_address(multi_sig_user)?;
    let outer_signer_lower = normalize_address(leader.address())?;

    // Encode action once and splice verbatim into both inner and outer msgpack preimages.
    let raw_action_msgpack = encode_l1_to_vec(action)?;
    let inner_msgpack =
        encode_multi_sig_inner(&multi_sig_user_lower, &outer_signer_lower, &raw_action_msgpack)?;
    let inner_action_hash = create_l1_action_hash_from_msgpack(
        &inner_msgpack,
        nonce,
        vault_address,
        expires_after,
    )?;
    let inner_digest = create_l1_agent_digest_bytes(&inner_action_hash, is_testnet);

    let mut inner_signatures = Vec::with_capacity(signers.len());
    for signer in signers {
        let sig = signer.sign_digest(&inner_digest)?.trimmed();
        inner_signatures.push(sig);
    }

    let wrapper = build_multi_sig_wrapper_value(
        signature_chain_id,
        &inner_signatures,
        &multi_sig_user_lower,
        &outer_signer_lower,
        action,
    );

    let outer_msgpack = encode_outer_wrapper_without_type(
        signature_chain_id,
        &inner_signatures,
        &multi_sig_user_lower,
        &outer_signer_lower,
        &raw_action_msgpack,
    )?;
    let multi_sig_action_hash = create_l1_action_hash_from_msgpack(
        &outer_msgpack,
        nonce,
        vault_address,
        expires_after,
    )?;
    let outer_digest = create_multi_sig_digest_bytes(
        &multi_sig_action_hash,
        nonce,
        signature_chain_id,
        is_testnet,
    )?;
    let outer_signature = leader.sign_digest(&outer_digest)?;

    Ok((wrapper, outer_signature))
}

/// Sign a user-signed EIP-712 action with multi-sig orchestration.
///
/// 1. Computes the shared inner EIP-712 digest with `payloadMultiSigUser` and `outerSigner`
///    injected immediately after `hyperliquidChain` (signed against `action`).
/// 2. Collects trimmed inner signatures from every signer in `signers` (`signers[0]` is the leader).
/// 3. Builds the wire wrapper placing `payload_action.unwrap_or(action)` in `payload.action`.
/// 4. Hashes the wrapper (minus `type`) with `nonce = action.nonce ?? action.time`, computes the
///    `SendMultiSig` digest, and signs with the leader (untrimmed).
pub fn sign_multi_sig_user_signed(
    signers: &[Arc<dyn Wallet>],
    multi_sig_user: &str,
    action: &Value,
    payload_action: Option<&Value>,
    spec: &Eip712TypeSpec,
    is_testnet: bool,
) -> Result<(Value, Signature)> {
    let leader = signers.first().ok_or_else(|| {
        HyperliquidError::wallet("Multi-sig signing requires at least one signer")
    })?;

    let signature_chain_id = action
        .get("signatureChainId")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            HyperliquidError::validation(
                "Missing string `signatureChainId` in multi-sig user-signed action",
            )
        })?;
    let nonce = action
        .get("nonce")
        .or_else(|| action.get("time"))
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            HyperliquidError::validation(
                "Missing integer `nonce` or `time` in multi-sig user-signed action",
            )
        })?;

    let multi_sig_user_lower = normalize_address(multi_sig_user)?;
    let outer_signer_lower = normalize_address(leader.address())?;

    let inner_digest = create_multi_sig_user_signed_inner_digest_bytes(
        action,
        spec,
        &multi_sig_user_lower,
        &outer_signer_lower,
        signature_chain_id,
    )?;

    let mut inner_signatures = Vec::with_capacity(signers.len());
    for signer in signers {
        let sig = signer.sign_digest(&inner_digest)?.trimmed();
        inner_signatures.push(sig);
    }

    let wire_action = payload_action.unwrap_or(action);
    let raw_action_msgpack = encode_l1_to_vec(wire_action)?;

    let wrapper = build_multi_sig_wrapper_value(
        signature_chain_id,
        &inner_signatures,
        &multi_sig_user_lower,
        &outer_signer_lower,
        wire_action,
    );

    let outer_msgpack = encode_outer_wrapper_without_type(
        signature_chain_id,
        &inner_signatures,
        &multi_sig_user_lower,
        &outer_signer_lower,
        &raw_action_msgpack,
    )?;
    let multi_sig_action_hash =
        create_l1_action_hash_from_msgpack(&outer_msgpack, nonce, None, None)?;
    let outer_digest = create_multi_sig_digest_bytes(
        &multi_sig_action_hash,
        nonce,
        signature_chain_id,
        is_testnet,
    )?;
    let outer_signature = leader.sign_digest(&outer_digest)?;

    Ok((wrapper, outer_signature))
}
