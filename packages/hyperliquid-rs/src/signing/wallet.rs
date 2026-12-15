//! Wallet trait, async wallet trait, native secp256k1 `PrivateKeyWallet`, EIP-55 checksumming,
//! secp256k1 KAT self-check, and signing warm-up.

use crate::errors::{HyperliquidError, Result};
use crate::signing::keccak::keccak256;
use crate::signing::l1::{create_l1_action_hash_bytes, create_l1_agent_digest_bytes, sign_l1_action};
use crate::types::{bytes32_to_hex0x, bytes_to_hex0x, Signature};
use async_trait::async_trait;
use secp256k1::{Message, PublicKey, SecretKey, SECP256K1};
use serde_json::json;
use std::fmt;
use std::sync::Arc;

/// Well-known KAT private key (matches `src/signing/_secp256k1SelfCheck.ts`).
const KAT_PRIVATE_KEY: &str = "0x822e9959e022b78423eb653a62ea0020cd283e71a2a8133a6ff2aeffaf373cff";
const KAT_EXPECTED_ADDRESS: &str = "0xe5ca49fb3bd9a581f0d1ef9cb5d7177da08bf901";
const KAT_DIGEST: [u8; 32] = [0x07u8; 32];
const KAT_EXPECTED_R: &str = "0x0679e17743b3bc599274a8fac074deaa1eb696b6224984f4142a759d81ee6e6d";
const KAT_EXPECTED_S: &str = "0x7065f593377652847b9730aa9e2bc2dfe0e1de8bdbdef9bf6ca9c2ac8ded0cf2";
const KAT_EXPECTED_V: u8 = 27;

const WARMUP_SIGNATURES: u64 = 3;

/// Synchronous Ethereum digest-signing wallet abstraction.
pub trait Wallet: Send + Sync {
    /// Lowercase 42-char `0x`-prefixed Ethereum address.
    fn address(&self) -> &str;

    /// Hex chain ID (defaults to `"0x1"`, matching local keys / viem local accounts).
    fn chain_id(&self) -> &str {
        "0x1"
    }

    /// Sign a 32-byte digest returning `{ r, s, v }` (low-S normalized, `v` in `{27, 28}`).
    fn sign_digest(&self, digest: &[u8; 32]) -> Result<Signature>;

    /// Whether signing runs purely in-process with no external side effects (remote/HSM/RPC
    /// wallets must leave this `false` so [`warmup_signing`] never issues throwaway signs to them).
    fn is_in_process(&self) -> bool {
        false
    }
}

impl<W: Wallet + ?Sized> Wallet for &W {
    #[inline]
    fn address(&self) -> &str {
        (**self).address()
    }

    #[inline]
    fn chain_id(&self) -> &str {
        (**self).chain_id()
    }

    #[inline]
    fn sign_digest(&self, digest: &[u8; 32]) -> Result<Signature> {
        (**self).sign_digest(digest)
    }

    #[inline]
    fn is_in_process(&self) -> bool {
        (**self).is_in_process()
    }
}

impl<W: Wallet + ?Sized> Wallet for Box<W> {
    #[inline]
    fn address(&self) -> &str {
        (**self).address()
    }

    #[inline]
    fn chain_id(&self) -> &str {
        (**self).chain_id()
    }

    #[inline]
    fn sign_digest(&self, digest: &[u8; 32]) -> Result<Signature> {
        (**self).sign_digest(digest)
    }

    #[inline]
    fn is_in_process(&self) -> bool {
        (**self).is_in_process()
    }
}

impl<W: Wallet + ?Sized> Wallet for Arc<W> {
    #[inline]
    fn address(&self) -> &str {
        (**self).address()
    }

    #[inline]
    fn chain_id(&self) -> &str {
        (**self).chain_id()
    }

    #[inline]
    fn sign_digest(&self, digest: &[u8; 32]) -> Result<Signature> {
        (**self).sign_digest(digest)
    }

    #[inline]
    fn is_in_process(&self) -> bool {
        (**self).is_in_process()
    }
}

/// Asynchronous wallet abstraction for remote signers, HSMs, MPC, or JSON-RPC providers.
/// Every synchronous [`Wallet`] automatically implements [`AsyncWallet`].
#[async_trait]
pub trait AsyncWallet: Send + Sync {
    /// Resolve the wallet's lowercase 42-char `0x`-prefixed Ethereum address.
    async fn address_async(&self) -> Result<String>;

    /// Resolve the wallet's hex chain ID (defaults to `"0x1"`).
    async fn chain_id_async(&self) -> Result<String> {
        Ok("0x1".to_owned())
    }

    /// Asynchronously sign a 32-byte digest returning `{ r, s, v }`.
    async fn sign_digest_async(&self, digest: &[u8; 32]) -> Result<Signature>;

    /// Whether signing is purely in-process with no external side effects.
    fn is_in_process(&self) -> bool {
        false
    }
}

#[async_trait]
impl<W: Wallet + ?Sized> AsyncWallet for W {
    async fn address_async(&self) -> Result<String> {
        Ok(self.address().to_owned())
    }

    async fn chain_id_async(&self) -> Result<String> {
        Ok(self.chain_id().to_owned())
    }

    async fn sign_digest_async(&self, digest: &[u8; 32]) -> Result<Signature> {
        self.sign_digest(digest)
    }

    fn is_in_process(&self) -> bool {
        Wallet::is_in_process(self)
    }
}

#[async_trait]
impl AsyncWallet for Arc<dyn AsyncWallet> {
    async fn address_async(&self) -> Result<String> {
        (**self).address_async().await
    }

    async fn chain_id_async(&self) -> Result<String> {
        (**self).chain_id_async().await
    }

    async fn sign_digest_async(&self, digest: &[u8; 32]) -> Result<Signature> {
        (**self).sign_digest_async(digest).await
    }

    fn is_in_process(&self) -> bool {
        (**self).is_in_process()
    }
}

/// Encode a 20-byte Ethereum address using EIP-55 mixed-case checksumming.
pub fn to_eip55_checksum(addr_bytes: &[u8; 20]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut lower = [0u8; 40];
    for (i, &b) in addr_bytes.iter().enumerate() {
        lower[i * 2] = HEX[(b >> 4) as usize];
        lower[i * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
    let hash = keccak256(&lower);
    let mut out = String::with_capacity(42);
    out.push_str("0x");
    for (i, &c) in lower.iter().enumerate() {
        if (b'a'..=b'f').contains(&c) {
            let nibble = if i % 2 == 0 {
                hash[i / 2] >> 4
            } else {
                hash[i / 2] & 0x0f
            };
            if nibble >= 8 {
                out.push((c - 32) as char);
            } else {
                out.push(c as char);
            }
        } else {
            out.push(c as char);
        }
    }
    out
}

/// Returns `true` if `addr` is a valid 42-char `0x`-prefixed Ethereum address whose mixed-case
/// letters match EIP-55 (all-lowercase and all-uppercase addresses are also accepted as valid).
pub fn is_valid_eip55_checksum(addr: &str) -> bool {
    let bytes = addr.as_bytes();
    if bytes.len() != 42 || bytes[0] != b'0' || (bytes[1] != b'x' && bytes[1] != b'X') {
        return false;
    }
    let body = &bytes[2..];
    if !body.iter().all(u8::is_ascii_hexdigit) {
        return false;
    }
    let has_lower = body.iter().any(|b| (b'a'..=b'f').contains(b));
    let has_upper = body.iter().any(|b| (b'A'..=b'F').contains(b));
    if !(has_lower && has_upper) {
        return true;
    }
    let mut lower = [0u8; 40];
    for (i, &b) in body.iter().enumerate() {
        lower[i] = b.to_ascii_lowercase();
    }
    let hash = keccak256(&lower);
    for (i, &b) in body.iter().enumerate() {
        if b.is_ascii_alphabetic() {
            let nibble = if i % 2 == 0 {
                hash[i / 2] >> 4
            } else {
                hash[i / 2] & 0x0f
            };
            let expected_upper = nibble >= 8;
            let is_upper = (b'A'..=b'F').contains(&b);
            if expected_upper != is_upper {
                return false;
            }
        }
    }
    true
}

/// Native secp256k1 in-process private-key wallet (RFC 6979 deterministic, low-S normalized).
#[derive(Clone)]
pub struct PrivateKeyWallet {
    secret_key: SecretKey,
    address: String,
    address_checksum: String,
    chain_id: String,
}

impl fmt::Debug for PrivateKeyWallet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never expose secret key bytes in debug output.
        f.debug_struct("PrivateKeyWallet")
            .field("address", &self.address)
            .field("chain_id", &self.chain_id)
            .finish()
    }
}

impl PrivateKeyWallet {
    /// Construct a wallet from a `0x`-prefixed 32-byte hex private key (exact 66 chars).
    /// Never echoes secret key material in error messages.
    pub fn from_hex(key: &str) -> Result<Self> {
        let bytes = key.as_bytes();
        if bytes.len() != 66 || bytes[0] != b'0' || bytes[1] != b'x' {
            return Err(HyperliquidError::wallet(
                "Invalid private key string: expected a 32-byte hex private key (`0x` followed by exactly 64 hexadecimal characters)",
            ));
        }
        let mut raw = [0u8; 32];
        for i in 0..32 {
            let hi = decode_nibble_silent(bytes[2 + i * 2])?;
            let lo = decode_nibble_silent(bytes[3 + i * 2])?;
            raw[i] = (hi << 4) | lo;
        }
        Self::from_bytes(&raw)
    }

    /// Construct a wallet from raw 32-byte secp256k1 scalar bytes.
    pub fn from_bytes(key_bytes: &[u8; 32]) -> Result<Self> {
        let secret_key = SecretKey::from_slice(key_bytes).map_err(|_| {
            HyperliquidError::wallet("Private key is outside the secp256k1 scalar range")
        })?;
        let pubkey = PublicKey::from_secret_key(SECP256K1, &secret_key);
        let uncompressed = pubkey.serialize_uncompressed();
        let hash = keccak256(&uncompressed[1..65]);
        let mut addr_bytes = [0u8; 20];
        addr_bytes.copy_from_slice(&hash[12..32]);
        let address = bytes_to_hex0x(&addr_bytes);
        let address_checksum = to_eip55_checksum(&addr_bytes);
        Ok(Self {
            secret_key,
            address,
            address_checksum,
            chain_id: "0x1".to_owned(),
        })
    }

    /// Override the reported hex chain ID (defaults to `"0x1"`).
    pub fn with_chain_id(mut self, chain_id: impl Into<String>) -> Self {
        self.chain_id = chain_id.into();
        self
    }

    /// EIP-55 mixed-case checksummed Ethereum address (`0x...`).
    #[inline]
    pub fn address_checksum(&self) -> &str {
        &self.address_checksum
    }
}

#[inline]
fn decode_nibble_silent(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(HyperliquidError::wallet(
            "Invalid private key string: expected a 32-byte hex private key (`0x` followed by exactly 64 hexadecimal characters)",
        )),
    }
}

impl Wallet for PrivateKeyWallet {
    #[inline]
    fn address(&self) -> &str {
        &self.address
    }

    #[inline]
    fn chain_id(&self) -> &str {
        &self.chain_id
    }

    #[inline]
    fn is_in_process(&self) -> bool {
        true
    }

    fn sign_digest(&self, digest: &[u8; 32]) -> Result<Signature> {
        let msg = Message::from_digest(*digest);
        let sig = SECP256K1.sign_ecdsa_recoverable(&msg, &self.secret_key);
        let (rec_id, compact) = sig.serialize_compact();
        let rec_val = i32::from(rec_id);
        if rec_val != 0 && rec_val != 1 {
            return Err(HyperliquidError::wallet(
                "secp256k1 returned a signature with recovery id outside {0, 1}",
            ));
        }
        let mut r = [0u8; 32];
        let mut s = [0u8; 32];
        r.copy_from_slice(&compact[..32]);
        s.copy_from_slice(&compact[32..64]);
        Ok(Signature {
            r: bytes32_to_hex0x(&r),
            s: bytes32_to_hex0x(&s),
            v: 27 + (rec_val as u8),
        })
    }
}

/// Run the secp256k1 known-answer test (KAT) verifying RFC 6979 deterministic signing, low-S
/// normalization, recovery ID parity, and address derivation against the pinned viem vector.
pub fn verify_secp256k1_kat() -> Result<()> {
    let wallet = PrivateKeyWallet::from_hex(KAT_PRIVATE_KEY)?;
    if wallet.address() != KAT_EXPECTED_ADDRESS {
        return Err(HyperliquidError::wallet(format!(
            "secp256k1 KAT address mismatch: expected {KAT_EXPECTED_ADDRESS}, got {}",
            wallet.address()
        )));
    }
    let sig = wallet.sign_digest(&KAT_DIGEST)?;
    if sig.r != KAT_EXPECTED_R || sig.s != KAT_EXPECTED_S || sig.v != KAT_EXPECTED_V {
        return Err(HyperliquidError::wallet(
            "secp256k1 KAT signature mismatch against expected RFC 6979 low-S vector",
        ));
    }
    Ok(())
}

/// Warm up the signing subsystem: runs the secp256k1 KAT, exercises the L1 hash & Agent digest
/// path, and executes 3 throwaway L1 signatures on each in-process wallet (remote/non-in-process
/// wallets are never asked to sign).
pub fn warmup_signing(wallets: &[&dyn Wallet]) -> Result<()> {
    verify_secp256k1_kat()?;

    let warmup_action = json!({
        "type": "order",
        "orders": [{
            "a": 0,
            "b": true,
            "p": "30000",
            "s": "0.001",
            "r": false,
            "t": { "limit": { "tif": "Gtc" } }
        }],
        "grouping": "na"
    });

    let action_hash = create_l1_action_hash_bytes(&warmup_action, 0, None, None)?;
    let _ = create_l1_agent_digest_bytes(&action_hash, true);

    for &wallet in wallets {
        if !wallet.is_in_process() {
            continue;
        }
        for nonce in 0..WARMUP_SIGNATURES {
            let _ = sign_l1_action(wallet, &warmup_action, nonce, None, None, true)?;
        }
    }

    Ok(())
}
