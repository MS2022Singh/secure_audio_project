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
/// Sealed for one PC: the key also depends on that PC's Device ID.
const VERSION_BOUND: u8 = 2;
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

/// The Diviora Device ID of a Windows PC from its MachineGuid (same as the licence's
/// Device ID, diviora-client/src/device.rs).
pub fn device_id_from_machine_guid(guid: &str) -> String {
    let d = Sha256::digest(format!("DIVIORA-HWID-v2|{}", guid.trim().to_lowercase()).as_bytes());
    let hex: String = d.iter().map(|b| format!("{:02X}", b)).collect();
    format!("DIVIORA-HWID-{}", &hex[..32])
}

/// Normalises a Device ID as a person may type it.
pub fn normalise_device_id(id: &str) -> Option<String> {
    let t: String = id.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_uppercase();
    let hex = t.strip_prefix("DIVIORA-HWID-").unwrap_or(&t);
    (hex.len() == 32 && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| format!("DIVIORA-HWID-{}", hex))
}

fn key_for(device: Option<&str>) -> [u8; 32] {
    let base = key();
    match device {
        None => base,
        Some(id) => {
            let mut h = Sha256::new();
            h.update(base);
            h.update(b"|bound|");
            h.update(id.as_bytes());
            h.finalize().into()
        }
    }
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
    embed_for(dll, text, nonce, None)
}

/// As `embed`, optionally sealed for one PC (`device_id`: its Diviora Device ID); such a DLL
/// plays normal sound on every other PC.
pub fn embed_for(dll: &[u8], text: &str, nonce: [u8; 12], device_id: Option<&str>) -> Result<Vec<u8>, String> {
    let device = match device_id {
        Some(d) => Some(normalise_device_id(d).ok_or("The Device ID is not valid (DIVIORA-HWID- followed by 32 characters).")?),
        None => None,
    };
    let base = strip(dll);
    if base.len() < 1024 || &base[..2] != b"MZ" {
        return Err("The engine file is not a Windows DLL.".into());
    }
    if text.trim().is_empty() {
        return Err("There is no configuration to seal.".into());
    }
    let cipher = Aes256Gcm::new_from_slice(&key_for(device.as_deref())).map_err(|_| "cipher")?;
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: text.as_bytes(), aad: AAD })
        .map_err(|_| "The configuration could not be sealed.".to_string())?;
    let blob_len = 1 + 12 + ct.len();
    if blob_len > MAX_BLOB { return Err("The configuration is too large to seal.".into()); }
    let mut out = Vec::with_capacity(base.len() + blob_len + 12);
    out.extend_from_slice(base);
    out.push(if device.is_some() { VERSION_BOUND } else { VERSION });
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    out.extend_from_slice(&(blob_len as u32).to_le_bytes());
    out.extend_from_slice(TRAILER);
    Ok(out)
}

/// The sealed block alone (as the DLL reads it from the end of its own file).
pub fn open_blob(blob: &[u8]) -> Result<String, String> {
    open_blob_on(blob, None)
}

/// As `open_blob` on the PC with this MachineGuid (needed for a DLL sealed for one PC).
pub fn open_blob_on(blob: &[u8], machine_guid: Option<&str>) -> Result<String, String> {
    if blob.len() < 1 + 12 + 16 || (blob[0] != VERSION && blob[0] != VERSION_BOUND) {
        return Err("sealed configuration has an unknown format".into());
    }
    let device = if blob[0] == VERSION_BOUND {
        Some(device_id_from_machine_guid(machine_guid.ok_or("sealed for another PC")?))
    } else { None };
    let cipher = Aes256Gcm::new_from_slice(&key_for(device.as_deref())).map_err(|_| "cipher")?;
    let pt = cipher
        .decrypt(Nonce::from_slice(&blob[1..13]), Payload { msg: &blob[13..], aad: AAD })
        .map_err(|_| if device.is_some() { "sealed for another PC, or changed".to_string() } else { "sealed configuration was changed or damaged".to_string() })?;
    String::from_utf8(pt).map_err(|_| "sealed configuration is not text".into())
}

/// `None`: the file has no sealed configuration. `Some(Err)`: it has one that was altered.
pub fn extract(file: &[u8]) -> Option<Result<String, String>> {
    extract_on(file, None)
}

pub fn extract_on(file: &[u8], machine_guid: Option<&str>) -> Option<Result<String, String>> {
    let (s, e) = locate(file)?;
    Some(open_blob_on(&file[s..e], machine_guid))
}

/// Device ID a DLL is sealed for: None = no sealed configuration, Some(None) = any PC.
pub fn bound_to(file: &[u8]) -> Option<bool> {
    let (s, _) = locate(file)?;
    Some(file[s] == VERSION_BOUND)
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
    fn bound_dll_opens_only_on_its_pc() {
        let guid = "4c4c4544-0042-3510-8048-b7c04f4e3732";
        let id = device_id_from_machine_guid(guid);
        let a = embed_for(&fake_dll(), "Preamp: -3 dB\n", [3; 12], Some(&id.to_lowercase())).unwrap();
        assert_eq!(bound_to(&a), Some(true));
        assert_eq!(extract_on(&a, Some(guid)).unwrap().unwrap(), "Preamp: -3 dB\n");
        assert_eq!(extract_on(&a, Some(&guid.to_uppercase())).unwrap().unwrap(), "Preamp: -3 dB\n");
        assert!(extract_on(&a, Some("00000000-0000-0000-0000-000000000000")).unwrap().is_err());
        assert!(extract(&a).unwrap().is_err());
        assert!(embed_for(&fake_dll(), "Preamp: 0 dB", [0; 12], Some("not-an-id")).is_err());
    }

    #[test]
    fn refuses_non_dll() {
        assert!(embed(b"not a dll", "Preamp: 0 dB", [0; 12]).is_err());
        assert!(embed(&fake_dll(), "  ", [0; 12]).is_err());
    }
}
