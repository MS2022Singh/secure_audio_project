//! Configuration sealed inside a copy of `DivioraAPO.dll` (developer "Generate DLL").
//!
//! The engine DLL is unchanged; the sealed configuration is appended after the last PE
//! section, where the Windows loader ignores it:
//!
//! ```text
//! [DivioraAPO.dll as built][version u8 | nonce 12 | AES-256-GCM ciphertext + tag][blob length u32 LE]["DVREMBD1"]
//! ```
//!
//! The DLL reads this block from its own file when Windows loads it and then ignores
//! `config.dvr`. Any changed byte fails the GCM tag, and the DLL plays normal sound.
//! The key is built into the code: this keeps the text unreadable to ordinary tools and
//! makes the file unchangeable without the source code, but anyone who reverse
//! engineers the DLL itself could recover it (no software that has to run a
//! configuration can make that impossible).

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use sha2::{Digest, Sha256};

const TRAILER: &[u8; 8] = b"DVREMBD1";
const VERSION: u8 = 1;
const AAD: &[u8] = b"Diviora.EmbeddedConfig.v1";
/// Upper limit for a sealed configuration (include and impulse files are embedded in it).
pub const MAX_BLOB: usize = 64 * 1024 * 1024;

fn key() -> [u8; 32] {
    // Spread over several parts so the key is not one readable string in the binary.
    let parts: [&[u8]; 4] = [b"dvr\x17apo", b"\x93embedded\x05", b"config\xa1seal", b"\x5cv1\xee"];
    let mut h = Sha256::new();
    for (i, p) in parts.iter().enumerate() {
        h.update([i as u8 ^ 0x5a]);
        h.update(p);
    }
    h.finalize().into()
}

/// The engine DLL without any configuration previously sealed into it.
pub fn strip(dll: &[u8]) -> &[u8] {
    match locate(dll) {
        Some((start, _)) => &dll[..start],
        None => dll,
    }
}

fn locate(file: &[u8]) -> Option<(usize, usize)> {
    let n = file.len();
    if n < 12 || &file[n - 8..] != TRAILER { return None; }
    let len = u32::from_le_bytes(file[n - 12..n - 8].try_into().ok()?) as usize;
    if len < 1 + 12 + 16 || len > MAX_BLOB || len > n - 12 { return None; }
    Some((n - 12 - len, n - 12))
}

/// A copy of the engine DLL with `text` sealed into it. `nonce` must be random.
pub fn embed(dll: &[u8], text: &str, nonce: [u8; 12]) -> Result<Vec<u8>, String> {
    let base = strip(dll);
    if base.len() < 1024 || &base[..2] != b"MZ" {
        return Err("The engine file is not a Windows DLL.".into());
    }
    if text.trim().is_empty() {
        return Err("There is no configuration to seal.".into());
    }
    let cipher = Aes256Gcm::new_from_slice(&key()).map_err(|_| "cipher")?;
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: text.as_bytes(), aad: AAD })
        .map_err(|_| "The configuration could not be sealed.".to_string())?;
    let blob_len = 1 + 12 + ct.len();
    if blob_len > MAX_BLOB { return Err("The configuration is too large to seal.".into()); }
    let mut out = Vec::with_capacity(base.len() + blob_len + 12);
    out.extend_from_slice(base);
    out.push(VERSION);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    out.extend_from_slice(&(blob_len as u32).to_le_bytes());
    out.extend_from_slice(TRAILER);
    Ok(out)
}

/// The sealed block alone (as the DLL reads it from the end of its own file).
pub fn open_blob(blob: &[u8]) -> Result<String, String> {
    if blob.len() < 1 + 12 + 16 || blob[0] != VERSION {
        return Err("sealed configuration has an unknown format".into());
    }
    let cipher = Aes256Gcm::new_from_slice(&key()).map_err(|_| "cipher")?;
    let pt = cipher
        .decrypt(Nonce::from_slice(&blob[1..13]), Payload { msg: &blob[13..], aad: AAD })
        .map_err(|_| "sealed configuration was changed or damaged".to_string())?;
    String::from_utf8(pt).map_err(|_| "sealed configuration is not text".into())
}

/// `None`: the file has no sealed configuration. `Some(Err)`: it has one that was altered.
pub fn extract(file: &[u8]) -> Option<Result<String, String>> {
    let (s, e) = locate(file)?;
    Some(open_blob(&file[s..e]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_dll() -> Vec<u8> {
        let mut d = vec![0u8; 4096];
        d[0] = b'M';
        d[1] = b'Z';
        d
    }

    #[test]
    fn round_trip_and_reseal() {
        let dll = fake_dll();
        let a = embed(&dll, "Preamp: -3 dB\n", [7; 12]).unwrap();
        assert_eq!(&a[..dll.len()], &dll[..]);
        assert_eq!(extract(&a).unwrap().unwrap(), "Preamp: -3 dB\n");
        // Sealing again replaces the old configuration instead of stacking it.
        let b = embed(&a, "Preamp: -6 dB\n", [8; 12]).unwrap();
        assert_eq!(b.len(), a.len());
        assert_eq!(extract(&b).unwrap().unwrap(), "Preamp: -6 dB\n");
        assert!(extract(&dll).is_none());
        assert_eq!(strip(&b), &dll[..]);
    }

    #[test]
    fn any_changed_byte_is_rejected() {
        let dll = fake_dll();
        let a = embed(&dll, "Preamp: -3 dB\nFilter: ON PK Fc 1000 Hz Gain 3 dB Q 1\n", [1; 12]).unwrap();
        let blob_start = dll.len();
        for i in blob_start..a.len() - 12 {
            let mut t = a.clone();
            t[i] ^= 0x01;
            assert!(matches!(extract(&t), Some(Err(_)) | None), "byte {} accepted", i);
        }
        // The text never appears in the file.
        assert!(!a.windows(6).any(|w| w == b"Preamp"));
    }

    #[test]
    fn refuses_non_dll() {
        assert!(embed(b"not a dll", "Preamp: 0 dB", [0; 12]).is_err());
        assert!(embed(&fake_dll(), "  ", [0; 12]).is_err());
    }
}
