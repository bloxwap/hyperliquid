//! EIP-712 user-signed action digesting and signing under the `HyperliquidSignTransaction` domain.

use crate::errors::{HyperliquidError, Result};
use crate::signing::keccak::{
    keccak256, DOMAIN_VERSION_HASH, EIP712_DOMAIN_TYPEHASH, HYPERLIQUID_CHAIN_HASH_MAINNET,
    HYPERLIQUID_CHAIN_HASH_TESTNET, KECCAK256_EMPTY, MULTI_SIG_DOMAIN_NAME_HASH,
};
use crate::signing::wallet::{is_valid_eip55_checksum, AsyncWallet, Wallet};
use crate::types::{bytes32_to_hex0x, decode_hex_fixed, hex_nibble, parse_hex_chain_id, Signature};
use dashmap::DashMap;
use serde_json::Value;
use std::sync::OnceLock;

/// Single field descriptor inside an EIP-712 primary type definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Eip712Field {
    pub name: &'static str,
    pub field_type: &'static str,
}

/// Static EIP-712 type specification for a Hyperliquid user-signed action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Eip712TypeSpec {
    pub primary_type: &'static str,
    pub fields: &'static [Eip712Field],
}

/// Compute and cache the EIP-712 domain separator for `HyperliquidSignTransaction` (`version: "1"`,
/// `verifyingContract: 0x0000...0000`) at `chain_id`.
pub fn hyperliquid_sign_domain_separator(chain_id: u64) -> [u8; 32] {
    static CACHE: OnceLock<DashMap<u64, [u8; 32]>> = OnceLock::new();
    let cache = CACHE.get_or_init(DashMap::new);
    if let Some(existing) = cache.get(&chain_id) {
        return *existing;
    }

    let mut preimage = [0u8; 160];
    preimage[0..32].copy_from_slice(&EIP712_DOMAIN_TYPEHASH);
    preimage[32..64].copy_from_slice(&MULTI_SIG_DOMAIN_NAME_HASH);
    preimage[64..96].copy_from_slice(&DOMAIN_VERSION_HASH);
    // uint256(chain_id): 24 zero bytes + 8-byte BE u64
    preimage[120..128].copy_from_slice(&chain_id.to_be_bytes());
    // verifyingContract = address(0): bytes 128..160 remain zeroed
    let separator = keccak256(&preimage);
    const MAX_DOMAIN_CACHE: usize = 256;
    if cache.len() < MAX_DOMAIN_CACHE {
        cache.insert(chain_id, separator);
    }
    separator
}

/// Validate that `spec` follows Hyperliquid user-signed EIP-712 invariants:
/// primary type starts with `"HyperliquidTransaction:"` and the first field is
/// `("hyperliquidChain", "string")`.
pub fn validate_user_signed_spec(spec: &Eip712TypeSpec) -> Result<()> {
    if !spec.primary_type.starts_with("HyperliquidTransaction:") {
        return Err(HyperliquidError::general(
            "User-signed EIP-712 types must list the primary HyperliquidTransaction type first, \
             with hyperliquidChain as its first field. The SDK supplies the EIP-712 domain; \
             do not put EIP712Domain first.",
        ));
    }
    let Some(first) = spec.fields.first() else {
        return Err(HyperliquidError::general(
            "User-signed EIP-712 types must list the primary HyperliquidTransaction type first, \
             with hyperliquidChain as its first field. The SDK supplies the EIP-712 domain; \
             do not put EIP712Domain first.",
        ));
    };
    if first.name != "hyperliquidChain" || first.field_type != "string" {
        return Err(HyperliquidError::general(
            "User-signed EIP-712 types must list the primary HyperliquidTransaction type first, \
             with hyperliquidChain as its first field. The SDK supplies the EIP-712 domain; \
             do not put EIP712Domain first.",
        ));
    }
    Ok(())
}

/// Compute and cache the EIP-712 typehash `keccak256("PrimaryType(type1 name1,...)")` for `spec`.
fn cached_typehash(spec: &Eip712TypeSpec) -> [u8; 32] {
    static CACHE: OnceLock<DashMap<Eip712TypeSpec, [u8; 32]>> = OnceLock::new();
    let cache = CACHE.get_or_init(DashMap::new);
    if let Some(existing) = cache.get(spec) {
        return *existing;
    }

    let mut encoded = String::with_capacity(64 + spec.fields.len() * 24);
    encoded.push_str(spec.primary_type);
    encoded.push('(');
    for (i, field) in spec.fields.iter().enumerate() {
        if i > 0 {
            encoded.push(',');
        }
        encoded.push_str(field.field_type);
        encoded.push(' ');
        encoded.push_str(field.name);
    }
    encoded.push(')');

    let hash = keccak256(encoded.as_bytes());
    cache.insert(*spec, hash);
    hash
}

/// Compute and cache the multi-sig-extended EIP-712 typehash for `spec` (with
/// `address payloadMultiSigUser` and `address outerSigner` injected right after field 0).
fn cached_multi_sig_extended_typehash(spec: &Eip712TypeSpec) -> [u8; 32] {
    static CACHE: OnceLock<DashMap<Eip712TypeSpec, [u8; 32]>> = OnceLock::new();
    let cache = CACHE.get_or_init(DashMap::new);
    if let Some(existing) = cache.get(spec) {
        return *existing;
    }

    let mut encoded = String::with_capacity(128 + spec.fields.len() * 24);
    encoded.push_str(spec.primary_type);
    encoded.push('(');
    // Field 0: hyperliquidChain
    let first = &spec.fields[0];
    encoded.push_str(first.field_type);
    encoded.push(' ');
    encoded.push_str(first.name);
    encoded.push_str(",address payloadMultiSigUser,address outerSigner");
    for field in &spec.fields[1..] {
        encoded.push(',');
        encoded.push_str(field.field_type);
        encoded.push(' ');
        encoded.push_str(field.name);
    }
    encoded.push(')');

    let hash = keccak256(encoded.as_bytes());
    cache.insert(*spec, hash);
    hash
}

/// Encode a single string value into its 32-byte EIP-712 hashed word, fast-pathing
/// `"Mainnet"` and `"Testnet"`.
#[inline]
fn hash_string_word(s: &str) -> [u8; 32] {
    if s == "Mainnet" {
        HYPERLIQUID_CHAIN_HASH_MAINNET
    } else if s == "Testnet" {
        HYPERLIQUID_CHAIN_HASH_TESTNET
    } else {
        keccak256(s.as_bytes())
    }
}

/// Decode a dynamic `bytes` value from a `0x`-prefixed even-length hex string and hash it.
fn hash_dynamic_bytes_word(hex_str: &str) -> Result<[u8; 32]> {
    let raw = hex_str
        .strip_prefix("0x")
        .or_else(|| hex_str.strip_prefix("0X"))
        .ok_or_else(|| {
            HyperliquidError::validation(format!("Invalid EIP-712 bytes value: {hex_str}"))
        })?;
    if raw.is_empty() {
        return Ok(KECCAK256_EMPTY);
    }
    if raw.len() % 2 != 0 {
        return Err(HyperliquidError::validation(format!(
            "Invalid EIP-712 bytes value (odd hex length): {hex_str}"
        )));
    }
    let bytes = raw.as_bytes();
    let byte_len = bytes.len() / 2;
    if byte_len <= 128 {
        let mut stack = [0u8; 128];
        for i in 0..byte_len {
            let hi = hex_nibble(bytes[i * 2])?;
            let lo = hex_nibble(bytes[i * 2 + 1])?;
            stack[i] = (hi << 4) | lo;
        }
        Ok(keccak256(&stack[..byte_len]))
    } else {
        let mut decoded = Vec::with_capacity(byte_len);
        for i in 0..byte_len {
            let hi = hex_nibble(bytes[i * 2])?;
            let lo = hex_nibble(bytes[i * 2 + 1])?;
            decoded.push((hi << 4) | lo);
        }
        Ok(keccak256(&decoded))
    }
}

/// Parse an unsigned integer bit width (`"uint"` -> 256, `"uintN"` for `8 <= N <= 256`, `N % 8 == 0`).
#[inline]
fn parse_uint_bits(field_type: &str) -> Option<u32> {
    if field_type == "uint" {
        return Some(256);
    }
    let rest = field_type.strip_prefix("uint")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let bits: u32 = rest.parse().ok()?;
    if (8..=256).contains(&bits) && bits.is_multiple_of(8) {
        Some(bits)
    } else {
        None
    }
}

/// Parse a fixed `bytesN` width (`1 <= N <= 32`).
#[inline]
fn parse_fixed_bytes_len(field_type: &str) -> Option<usize> {
    let rest = field_type.strip_prefix("bytes")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: usize = rest.parse().ok()?;
    if (1..=32).contains(&n) {
        Some(n)
    } else {
        None
    }
}

/// Encode a 20-byte Ethereum address string into a zeroed 32-byte word (`12 zero bytes || addr_20`).
#[inline]
fn encode_address_word(word: &mut [u8], addr_str: &str) -> Result<()> {
    if !is_valid_eip55_checksum(addr_str) {
        return Err(HyperliquidError::validation(format!(
            "Invalid EIP-712 address value: {addr_str}"
        )));
    }
    let addr = decode_hex_fixed::<20>(addr_str)?;
    word[12..32].copy_from_slice(&addr);
    Ok(())
}

/// Encode one EIP-712 field value into the zeroed 32-byte slice `word`.
fn encode_field_word(word: &mut [u8], field: &Eip712Field, value: Option<&Value>) -> Result<()> {
    let val = value.ok_or_else(|| {
        HyperliquidError::validation(format!(
            "Missing EIP-712 field `{}` ({})",
            field.name, field.field_type
        ))
    })?;

    match field.field_type {
        "string" => {
            let s = val.as_str().ok_or_else(|| {
                HyperliquidError::validation(format!(
                    "Expected string for EIP-712 field `{}`",
                    field.name
                ))
            })?;
            word.copy_from_slice(&hash_string_word(s));
            Ok(())
        }
        "bytes" => {
            let s = val.as_str().ok_or_else(|| {
                HyperliquidError::validation(format!(
                    "Expected hex string for EIP-712 bytes field `{}`",
                    field.name
                ))
            })?;
            word.copy_from_slice(&hash_dynamic_bytes_word(s)?);
            Ok(())
        }
        "address" => {
            let s = val.as_str().ok_or_else(|| {
                HyperliquidError::validation(format!(
                    "Expected address string for EIP-712 field `{}`",
                    field.name
                ))
            })?;
            encode_address_word(word, s)
        }
        "bool" => {
            let b = val.as_bool().ok_or_else(|| {
                HyperliquidError::validation(format!(
                    "Expected boolean for EIP-712 field `{}`",
                    field.name
                ))
            })?;
            word[31] = u8::from(b);
            Ok(())
        }
        other => {
            if let Some(bits) = parse_uint_bits(other) {
                let n = val.as_u64().ok_or_else(|| {
                    HyperliquidError::validation(format!(
                        "Expected non-negative integer for EIP-712 {other} field `{}`",
                        field.name
                    ))
                })?;
                if bits < 64 && n >= (1u64 << bits) {
                    return Err(HyperliquidError::validation(format!(
                        "Value {n} overflows EIP-712 {other} field `{}`",
                        field.name
                    )));
                }
                word[24..32].copy_from_slice(&n.to_be_bytes());
                return Ok(());
            }
            if let Some(n) = parse_fixed_bytes_len(other) {
                let s = val.as_str().ok_or_else(|| {
                    HyperliquidError::validation(format!(
                        "Expected hex string for EIP-712 {other} field `{}`",
                        field.name
                    ))
                })?;
                let raw = s
                    .strip_prefix("0x")
                    .or_else(|| s.strip_prefix("0X"))
                    .ok_or_else(|| {
                        HyperliquidError::validation(format!(
                            "Invalid EIP-712 {other} value for field `{}`",
                            field.name
                        ))
                    })?;
                if raw.len() != n * 2 {
                    return Err(HyperliquidError::validation(format!(
                        "Expected {n}-byte hex string for EIP-712 {other} field `{}`",
                        field.name
                    )));
                }
                let bytes = raw.as_bytes();
                for i in 0..n {
                    let hi = hex_nibble(bytes[i * 2])?;
                    let lo = hex_nibble(bytes[i * 2 + 1])?;
                    word[i] = (hi << 4) | lo;
                }
                return Ok(());
            }
            Err(HyperliquidError::validation(format!(
                "Unsupported EIP-712 field type `{other}` for field `{}`",
                field.name
            )))
        }
    }
}

/// Finalize `keccak256(0x1901 || domain_separator || struct_hash)` on the stack.
#[inline]
fn finalize_eip712_envelope(domain_separator: &[u8; 32], struct_hash: &[u8; 32]) -> [u8; 32] {
    let mut digest_buf = [0u8; 66];
    digest_buf[0] = 0x19;
    digest_buf[1] = 0x01;
    digest_buf[2..34].copy_from_slice(domain_separator);
    digest_buf[34..66].copy_from_slice(struct_hash);
    keccak256(&digest_buf)
}

/// Compute the 32-byte EIP-712 digest for a user-signed action under `HyperliquidSignTransaction`.
pub fn create_user_signed_digest_bytes(
    action: &Value,
    spec: &Eip712TypeSpec,
    signature_chain_id: &str,
) -> Result<[u8; 32]> {
    validate_user_signed_spec(spec)?;
    let chain_id = parse_hex_chain_id(signature_chain_id)?;
    let obj = action.as_object().ok_or_else(|| {
        HyperliquidError::validation("User-signed action must be a JSON object")
    })?;

    let typehash = cached_typehash(spec);
    let total_words = 1 + spec.fields.len();
    let total_bytes = total_words * 32;

    let struct_hash = if total_words <= 16 {
        let mut stack_buf = [0u8; 16 * 32];
        stack_buf[0..32].copy_from_slice(&typehash);
        for (i, field) in spec.fields.iter().enumerate() {
            let offset = (i + 1) * 32;
            encode_field_word(&mut stack_buf[offset..offset + 32], field, obj.get(field.name))?;
        }
        keccak256(&stack_buf[..total_bytes])
    } else {
        let mut heap_buf = vec![0u8; total_bytes];
        heap_buf[0..32].copy_from_slice(&typehash);
        for (i, field) in spec.fields.iter().enumerate() {
            let offset = (i + 1) * 32;
            encode_field_word(&mut heap_buf[offset..offset + 32], field, obj.get(field.name))?;
        }
        keccak256(&heap_buf)
    };

    let domain_sep = hyperliquid_sign_domain_separator(chain_id);
    Ok(finalize_eip712_envelope(&domain_sep, &struct_hash))
}

/// Compute the `0x`-prefixed 66-char hex EIP-712 digest for a user-signed action.
#[inline]
pub fn create_user_signed_digest_hex(
    action: &Value,
    spec: &Eip712TypeSpec,
    signature_chain_id: &str,
) -> Result<String> {
    let digest = create_user_signed_digest_bytes(action, spec, signature_chain_id)?;
    Ok(bytes32_to_hex0x(&digest))
}

/// Compute the inner multi-sig EIP-712 digest for a user-signed action with `payloadMultiSigUser`
/// and `outerSigner` injected immediately after `hyperliquidChain`, without cloning `action`.
pub(crate) fn create_multi_sig_user_signed_inner_digest_bytes(
    action: &Value,
    spec: &Eip712TypeSpec,
    multi_sig_user_lower: &str,
    outer_signer_lower: &str,
    signature_chain_id: &str,
) -> Result<[u8; 32]> {
    validate_user_signed_spec(spec)?;
    let chain_id = parse_hex_chain_id(signature_chain_id)?;
    let obj = action.as_object().ok_or_else(|| {
        HyperliquidError::validation("User-signed action must be a JSON object")
    })?;

    let typehash = cached_multi_sig_extended_typehash(spec);
    // 1 typehash + field[0] + payloadMultiSigUser + outerSigner + fields[1..]
    let total_words = 1 + spec.fields.len() + 2;
    let total_bytes = total_words * 32;

    let encode_into = |buf: &mut [u8]| -> Result<()> {
        buf[0..32].copy_from_slice(&typehash);
        // Word 1: fields[0] (hyperliquidChain)
        encode_field_word(&mut buf[32..64], &spec.fields[0], obj.get(spec.fields[0].name))?;
        // Word 2: payloadMultiSigUser (address)
        encode_address_word(&mut buf[64..96], multi_sig_user_lower)?;
        // Word 3: outerSigner (address)
        encode_address_word(&mut buf[96..128], outer_signer_lower)?;
        // Words 4..: remaining fields
        for (i, field) in spec.fields[1..].iter().enumerate() {
            let offset = (i + 4) * 32;
            encode_field_word(&mut buf[offset..offset + 32], field, obj.get(field.name))?;
        }
        Ok(())
    };

    let struct_hash = if total_words <= 16 {
        let mut stack_buf = [0u8; 16 * 32];
        encode_into(&mut stack_buf[..total_bytes])?;
        keccak256(&stack_buf[..total_bytes])
    } else {
        let mut heap_buf = vec![0u8; total_bytes];
        encode_into(&mut heap_buf)?;
        keccak256(&heap_buf)
    };

    let domain_sep = hyperliquid_sign_domain_separator(chain_id);
    Ok(finalize_eip712_envelope(&domain_sep, &struct_hash))
}

/// Extract `signatureChainId` from a user-signed action JSON object.
#[inline]
fn extract_signature_chain_id(action: &Value) -> Result<&str> {
    action
        .get("signatureChainId")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            HyperliquidError::validation(
                "Missing string `signatureChainId` in user-signed action",
            )
        })
}

/// Compute the EIP-712 digest and sign a user-signed action with a synchronous [`Wallet`].
pub fn sign_user_signed_action<W: Wallet + ?Sized>(
    wallet: &W,
    action: &Value,
    spec: &Eip712TypeSpec,
) -> Result<Signature> {
    let signature_chain_id = extract_signature_chain_id(action)?;
    let digest = create_user_signed_digest_bytes(action, spec, signature_chain_id)?;
    wallet.sign_digest(&digest)
}

/// Compute the EIP-712 digest and sign a user-signed action with an [`AsyncWallet`].
pub async fn sign_user_signed_action_async<W: AsyncWallet + ?Sized>(
    wallet: &W,
    action: &Value,
    spec: &Eip712TypeSpec,
) -> Result<Signature> {
    let signature_chain_id = extract_signature_chain_id(action)?;
    let digest = create_user_signed_digest_bytes(action, spec, signature_chain_id)?;
    wallet.sign_digest_async(&digest).await
}
