//! Developer-signed configurations (Ed25519): only the developer can configure Diviora.
//!
//! The developer's private key never leaves the developer's devices (sealed with that
//! device's key, plus a passphrase-protected backup). Every configuration the developer
//! locks, publishes or seals into a DLL ends with
//!
//! ```text
//! # DivioraSignature: ed25519:<128 hex digits>
//! ```
//!
//! over all text before that line (trailing whitespace removed, plus one newline). A
//! comment to Equalizer APO and other parsers.
//!
//! Builds made with the developer's public key (`DIVIORA_SIGNING_PUBKEY`, 64 hex digits, a
//! GitHub repository variable; public, not a secret) play only configurations with a valid
//! signature: the Windows engine and the phone player treat anything else as "no
//! configuration" (normal sound). Builds without it accept every configuration.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};

pub const PREFIX: &str = "# DivioraSignature: ed25519:";

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 { return None; }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

pub fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{:02x}", x)).collect() }

/// The developer's public key built into this program, if any.
pub fn built_in_key() -> Option<[u8; 32]> {
    let h = option_env!("DIVIORA_SIGNING_PUBKEY")?;
    hex_decode(h)?.try_into().ok()
}

/// True when this build plays only developer-signed configurations.
pub fn enforced() -> bool { built_in_key().is_some() }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status { Unsigned, Valid, Invalid }

/// (signed body, signature hex) — the signature must be the last non-empty line.
fn split(text: &str) -> Option<(String, &str)> {
    let start = text.rfind(PREFIX)?;
    if start > 0 && text.as_bytes()[start - 1] != b'\n' { return None; }
    let rest = &text[start + PREFIX.len()..];
    let line_end = rest.find('\n').unwrap_or(rest.len());
    if !rest[line_end..].trim().is_empty() { return None; } // lines added after the signature
    let body = format!("{}\n", text[..start].trim_end());
    Some((body, rest[..line_end].trim()))
}

/// The configuration without its signature line.
pub fn unsigned_body(text: &str) -> String {
    match text.rfind(PREFIX) {
        Some(i) if i == 0 || text.as_bytes()[i - 1] == b'\n' => format!("{}\n", text[..i].trim_end()),
        _ => text.to_string(),
    }
}

pub fn verify_with(text: &str, public_key: &[u8; 32]) -> Status {
    if !text.contains(PREFIX) { return Status::Unsigned; }
    let Some((body, sig_hex)) = split(text) else { return Status::Invalid };
    let (Some(sig), Ok(vk)) = (hex_decode(sig_hex), VerifyingKey::from_bytes(public_key)) else { return Status::Invalid };
    let Ok(sig) = Signature::from_slice(&sig) else { return Status::Invalid };
    if vk.verify(body.as_bytes(), &sig).is_ok() { Status::Valid } else { Status::Invalid }
}

/// May this build play `text`? Always true without a built-in key.
pub fn allowed(text: &str) -> bool {
    match built_in_key() {
        None => true,
        Some(pk) => verify_with(text, &pk) == Status::Valid,
    }
}

/// Signed copy of `text` (any earlier signature replaced).
pub fn sign(text: &str, secret: &[u8; 32]) -> String {
    let body = unsigned_body(text);
    let body = format!("{}\n", body.trim_end());
    let sig = SigningKey::from_bytes(secret).sign(body.as_bytes());
    format!("{}{}{}\n", body, PREFIX, hex(&sig.to_bytes()))
}

pub fn public_key_of(secret: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(secret).verifying_key().to_bytes()
}

/// Accepts a public key as typed by a person (64 hex digits, spaces ignored).
pub fn parse_public_key(s: &str) -> Option<[u8; 32]> {
    let clean: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    hex_decode(&clean)?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SK: [u8; 32] = [42; 32];

    #[test]
    fn signed_text_verifies_and_any_change_fails() {
        let pk = public_key_of(&SK);
        let t = sign("Preamp: -3 dB\nFilter: ON PK Fc 1000 Hz Gain 3 dB Q 1\n", &SK);
        assert_eq!(verify_with(&t, &pk), Status::Valid);
        assert_eq!(verify_with(&t.replace("-3 dB", "-4 dB"), &pk), Status::Invalid);
        assert_eq!(verify_with(&format!("{}Preamp: 9 dB\n", t), &pk), Status::Invalid);
        assert_eq!(verify_with("Preamp: -3 dB\n", &pk), Status::Unsigned);
        // Another developer's key is not accepted.
        assert_eq!(verify_with(&sign("Preamp: -3 dB\n", &[7; 32]), &pk), Status::Invalid);
        // Re-signing replaces the signature instead of stacking.
        let t2 = sign(&t, &SK);
        assert_eq!(t2.matches(PREFIX).count(), 1);
        assert_eq!(verify_with(&t2, &pk), Status::Valid);
        assert_eq!(unsigned_body(&t2), "Preamp: -3 dB\nFilter: ON PK Fc 1000 Hz Gain 3 dB Q 1\n");
    }

    #[test]
    fn signature_line_is_a_comment_to_the_parser() {
        let t = sign("Preamp: -6 dB\n", &SK);
        let cfg = crate::eqapo::parse(&t, None);
        assert_eq!(cfg.stages.len(), 1);
    }

    #[test]
    fn key_parsing() {
        let pk = public_key_of(&SK);
        let h = hex(&pk);
        assert_eq!(parse_public_key(&format!(" {} ", h)), Some(pk));
        assert_eq!(parse_public_key("abc"), None);
    }
}
