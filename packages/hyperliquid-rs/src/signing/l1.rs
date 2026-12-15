//! L1 (phantom-agent) action hashing, cached prefix hashing, EIP-712 `Agent` digesting, and signing.

use crate::errors::{HyperliquidError, Result};
use crate::signing::keccak::{
    keccak256, KeccakPrefix, AGENT_TYPEHASH, L1_DOMAIN_SEPARATOR, SOURCE_HASH_MAINNET,
    SOURCE_HASH_TESTNET,
};
use crate::signing::msgpack::{encode_l1_to_vec, MsgpackWriter};
use crate::signing::wallet::{AsyncWallet, Wallet};
use crate::types::{bytes32_to_hex0x, decode_hex_fixed, Signature};
use serde_json::Value;
use std::cell::RefCell;
use tiny_keccak::{Hasher, Keccak};

/// Minimum encoded msgpack byte length before [`CachedL1Action`] checkpoints a resumable Keccak
/// prefix state (2 Keccak-256 rate blocks = `2 * 136 = 272` bytes).
pub const CHECKPOINT_MIN_BYTES: usize = 272;

/// Maximum buffer capacity retained in the thread-local L1 msgpack scratch writer.
const MAX_RETAINED_WRITER_CAP: usize = 64 * 1024;

thread_local! {
    static L1_WRITER: RefCell<MsgpackWriter> = RefCell::new(MsgpackWriter::with_capacity(1024));
}

/// Encode the non-msgpack L1 preimage suffix into a fixed 38-byte stack buffer:
/// `u64_be(nonce) || (if vault { 0x01 || addr_20 } else { 0x00 }) || (if expires { 0x00 || u64_be(exp) } else { empty })`.
#[inline]
pub(crate) fn encode_l1_tail(
    nonce: u64,
    vault_address: Option<&str>,
    expires_after: Option<u64>,
    out: &mut [u8; 38],
) -> Result<usize> {
    out[0..8].copy_from_slice(&nonce.to_be_bytes());
    let mut len = 8;

    if let Some(vault) = vault_address {
        let addr = decode_hex_fixed::<20>(vault).map_err(|_| {
            HyperliquidError::validation(
                "Invalid vault address: expected a 0x-prefixed 20-byte hex string",
            )
        })?;
        out[len] = 0x01;
        out[len + 1..len + 21].copy_from_slice(&addr);
        len += 21;
    } else {
        out[len] = 0x00;
        len += 1;
    }

    if let Some(exp) = expires_after {
        out[len] = 0x00;
        out[len + 1..len + 9].copy_from_slice(&exp.to_be_bytes());
        len += 9;
    }

    Ok(len)
}

/// Hash pre-encoded L1 MessagePack bytes with nonce, optional vault address, and optional expiry.
/// Zero heap allocations.
pub fn create_l1_action_hash_from_msgpack(
    msgpack_bytes: &[u8],
    nonce: u64,
    vault_address: Option<&str>,
    expires_after: Option<u64>,
) -> Result<[u8; 32]> {
    let mut tail = [0u8; 38];
    let tail_len = encode_l1_tail(nonce, vault_address, expires_after, &mut tail)?;
    let mut hasher = Keccak::v256();
    hasher.update(msgpack_bytes);
    hasher.update(&tail[..tail_len]);
    let mut out = [0u8; 32];
    hasher.finalize(&mut out);
    Ok(out)
}

/// Compute the 32-byte L1 action hash of `action` (preserving exact JSON key order).
pub fn create_l1_action_hash_bytes(
    action: &Value,
    nonce: u64,
    vault_address: Option<&str>,
    expires_after: Option<u64>,
) -> Result<[u8; 32]> {
    let mut tail = [0u8; 38];
    let tail_len = encode_l1_tail(nonce, vault_address, expires_after, &mut tail)?;

    L1_WRITER.with(|cell| {
        if let Ok(mut writer) = cell.try_borrow_mut() {
            writer.clear();
            let res = writer.encode_l1_value(action).map(|()| {
                writer.write_raw(&tail[..tail_len]);
                keccak256(writer.as_bytes())
            });
            if writer.capacity() > MAX_RETAINED_WRITER_CAP {
                *writer = MsgpackWriter::with_capacity(1024);
            } else {
                writer.clear();
            }
            res
        } else {
            // Re-entrant fallback: allocate an independent writer.
            let mut writer = MsgpackWriter::new();
            writer.encode_l1_value(action)?;
            writer.write_raw(&tail[..tail_len]);
            Ok(keccak256(writer.as_bytes()))
        }
    })
}

/// Compute the `0x`-prefixed 66-char hex L1 action hash of `action`.
#[inline]
pub fn create_l1_action_hash_hex(
    action: &Value,
    nonce: u64,
    vault_address: Option<&str>,
    expires_after: Option<u64>,
) -> Result<String> {
    let hash = create_l1_action_hash_bytes(action, nonce, vault_address, expires_after)?;
    Ok(bytes32_to_hex0x(&hash))
}

/// Compute the 32-byte EIP-712 digest for the L1 `Agent` message:
/// `keccak256(0x1901 || L1_DOMAIN_SEPARATOR || keccak256(AGENT_TYPEHASH || sourceHash || actionHash))`.
/// Stack-allocated (96B struct + 66B envelope), zero heap allocations.
#[inline]
pub fn create_l1_agent_digest_bytes(action_hash: &[u8; 32], is_testnet: bool) -> [u8; 32] {
    let mut struct_buf = [0u8; 96];
    struct_buf[0..32].copy_from_slice(&AGENT_TYPEHASH);
    struct_buf[32..64].copy_from_slice(if is_testnet {
        &SOURCE_HASH_TESTNET
    } else {
        &SOURCE_HASH_MAINNET
    });
    struct_buf[64..96].copy_from_slice(action_hash);
    let struct_hash = keccak256(&struct_buf);

    let mut digest_buf = [0u8; 66];
    digest_buf[0] = 0x19;
    digest_buf[1] = 0x01;
    digest_buf[2..34].copy_from_slice(&L1_DOMAIN_SEPARATOR);
    digest_buf[34..66].copy_from_slice(&struct_hash);
    keccak256(&digest_buf)
}

/// Compute the `0x`-prefixed 66-char hex EIP-712 digest for the L1 `Agent` message.
#[inline]
pub fn create_l1_agent_digest_hex(action_hash: &[u8; 32], is_testnet: bool) -> String {
    bytes32_to_hex0x(&create_l1_agent_digest_bytes(action_hash, is_testnet))
}

/// Immutable pre-encoded L1 action with optional resumable [`KeccakPrefix`] checkpoint
/// (engaged automatically when the encoded msgpack payload is `>= 272` bytes).
///
/// Reuses the encoded msgpack bytes and (for large payloads) the absorbed Keccak sponge state
/// across repeated signings while always hashing fresh nonce, vault, and expiry tails.
#[derive(Debug, Clone)]
pub struct CachedL1Action {
    msgpack: Vec<u8>,
    prefix: Option<KeccakPrefix>,
}

impl CachedL1Action {
    /// Encode `action` once into L1 MessagePack and checkpoint a [`KeccakPrefix`] if `>= 272` bytes.
    pub fn new(action: &Value) -> Result<Self> {
        let msgpack = encode_l1_to_vec(action)?;
        Ok(Self::from_msgpack(msgpack))
    }

    /// Wrap pre-encoded L1 MessagePack bytes and checkpoint a [`KeccakPrefix`] if `>= 272` bytes.
    pub fn from_msgpack(msgpack: Vec<u8>) -> Self {
        let prefix = if msgpack.len() >= CHECKPOINT_MIN_BYTES {
            Some(KeccakPrefix::from_prefix(&msgpack))
        } else {
            None
        };
        Self { msgpack, prefix }
    }

    /// Borrow the cached L1 MessagePack bytes.
    #[inline]
    pub fn msgpack_bytes(&self) -> &[u8] {
        &self.msgpack
    }

    /// Returns `true` if a resumable Keccak prefix checkpoint is active (`len >= 272`).
    #[inline]
    pub fn has_prefix_checkpoint(&self) -> bool {
        self.prefix.is_some()
    }

    /// Hash the cached action with fresh `nonce`, optional `vault_address`, and optional `expires_after`.
    pub fn hash_bytes(
        &self,
        nonce: u64,
        vault_address: Option<&str>,
        expires_after: Option<u64>,
    ) -> Result<[u8; 32]> {
        let mut tail = [0u8; 38];
        let tail_len = encode_l1_tail(nonce, vault_address, expires_after, &mut tail)?;
        if let Some(prefix) = &self.prefix {
            Ok(prefix.finalize_with_suffix(&tail[..tail_len]))
        } else {
            let mut hasher = Keccak::v256();
            hasher.update(&self.msgpack);
            hasher.update(&tail[..tail_len]);
            let mut out = [0u8; 32];
            hasher.finalize(&mut out);
            Ok(out)
        }
    }

    /// Compute the `0x`-prefixed hex action hash for the cached action.
    #[inline]
    pub fn hash_hex(
        &self,
        nonce: u64,
        vault_address: Option<&str>,
        expires_after: Option<u64>,
    ) -> Result<String> {
        Ok(bytes32_to_hex0x(&self.hash_bytes(
            nonce,
            vault_address,
            expires_after,
        )?))
    }

    /// Hash and sign the cached action with `wallet`.
    #[inline]
    pub fn sign<W: Wallet + ?Sized>(
        &self,
        wallet: &W,
        nonce: u64,
        vault_address: Option<&str>,
        expires_after: Option<u64>,
        is_testnet: bool,
    ) -> Result<Signature> {
        let action_hash = self.hash_bytes(nonce, vault_address, expires_after)?;
        sign_l1_action_hash(wallet, &action_hash, is_testnet)
    }
}

/// Sign a precomputed 32-byte L1 action hash with a synchronous [`Wallet`].
#[inline]
pub fn sign_l1_action_hash<W: Wallet + ?Sized>(
    wallet: &W,
    action_hash: &[u8; 32],
    is_testnet: bool,
) -> Result<Signature> {
    let digest = create_l1_agent_digest_bytes(action_hash, is_testnet);
    wallet.sign_digest(&digest)
}

/// Hash and sign an L1 action with a synchronous [`Wallet`].
pub fn sign_l1_action<W: Wallet + ?Sized>(
    wallet: &W,
    action: &Value,
    nonce: u64,
    vault_address: Option<&str>,
    expires_after: Option<u64>,
    is_testnet: bool,
) -> Result<Signature> {
    let action_hash = create_l1_action_hash_bytes(action, nonce, vault_address, expires_after)?;
    let digest = create_l1_agent_digest_bytes(&action_hash, is_testnet);
    wallet.sign_digest(&digest)
}

/// Hash and sign an L1 action with an [`AsyncWallet`] (supports both sync local wallets and
/// asynchronous remote/HSM/RPC wallets).
pub async fn sign_l1_action_async<W: AsyncWallet + ?Sized>(
    wallet: &W,
    action: &Value,
    nonce: u64,
    vault_address: Option<&str>,
    expires_after: Option<u64>,
    is_testnet: bool,
) -> Result<Signature> {
    let action_hash = create_l1_action_hash_bytes(action, nonce, vault_address, expires_after)?;
    let digest = create_l1_agent_digest_bytes(&action_hash, is_testnet);
    wallet.sign_digest_async(&digest).await
}
