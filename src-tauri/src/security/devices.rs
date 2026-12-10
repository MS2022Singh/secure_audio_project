//! Approved developer devices: only the devices on the developer's list may open the
//! developer panel, whatever password is typed.
//!
//! The list is signed with the developer's Ed25519 signing key (see diviora_dsp::signing),
//! so nobody can add a device to it without that key. It holds the number of devices the
//! developer allows ("Limit") and one line per device: a one-way code of its Device ID
//! (not the ID itself) and a short label.
//!
//! * Enforced when the build carries a signed list (`src-tauri/developer_devices.txt`) and
//!   the developer's public key (`DIVIORA_SIGNING_PUBKEY`).
//! * Devices added later get the newer list as a file ("device pass", imported on the
//!   login screen); the newest valid list (highest Revision) wins, so a new build with a
//!   newer list also removes devices.
//! * The device that holds the signing key is always allowed (it could sign itself anyway).

use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;

const HEADER: &str = "# DivioraDevices: 1";
const BUILT_IN_LIST: &str = include_str!("../../developer_devices.txt");

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DeviceEntry {
    pub tag: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DeviceList {
    pub limit: u32,
    pub revision: u64,
    pub devices: Vec<DeviceEntry>,
}

/// One-way code of a Device ID used in the list (32 hex digits).
pub fn tag_of(device_id: &str) -> String {
    let d = Sha256::digest(format!("DIVIORA-DEV-DEVICE|{}", device_id.trim().to_uppercase()).as_bytes());
    d.iter().take(16).map(|b| format!("{:02x}", b)).collect()
}

fn is_tag(s: &str) -> bool {
    s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn clean_label(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(40).collect()
}

/// Accepts a Device ID ("DIVIORA-HWID-…") or a code already in a list.
pub fn entry_from(id_or_tag: &str, label: &str) -> Option<DeviceEntry> {
    let t = id_or_tag.trim();
    let tag = if is_tag(t) { t.to_string() } else if t.to_uppercase().starts_with("DIVIORA-HWID-") && t.len() >= 20 { tag_of(t) } else { return None };
    Some(DeviceEntry { tag, label: clean_label(label) })
}

/// The unsigned text of a list.
pub fn to_text(l: &DeviceList) -> String {
    let mut s = format!("{}\nLimit: {}\nRevision: {}\n", HEADER, l.limit, l.revision);
    for d in &l.devices {
        s.push_str(&format!("Device: {} {}\n", d.tag, d.label));
    }
    s
}

/// A list, if `text` is one signed with `public_key` and within its own limit.
pub fn parse_signed(text: &str, public_key: &[u8; 32]) -> Option<DeviceList> {
    if diviora_dsp::signing::verify_with(text, public_key) != diviora_dsp::signing::Status::Valid {
        return None;
    }
    let body = diviora_dsp::signing::unsigned_body(text);
    let mut lines = body.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next()? != HEADER {
        return None;
    }
    let (mut limit, mut revision, mut devices) = (None, None, Vec::new());
    for l in lines {
        if let Some(v) = l.strip_prefix("Limit:") {
            limit = v.trim().parse::<u32>().ok();
        } else if let Some(v) = l.strip_prefix("Revision:") {
            revision = v.trim().parse::<u64>().ok();
        } else if let Some(v) = l.strip_prefix("Device:") {
            let v = v.trim();
            let (tag, label) = v.split_once(' ').unwrap_or((v, ""));
            if !is_tag(tag) {
                return None;
            }
            devices.push(DeviceEntry { tag: tag.to_string(), label: clean_label(label) });
        } else {
            return None;
        }
    }
    let list = DeviceList { limit: limit?, revision: revision?, devices };
    (list.limit >= 1 && list.devices.len() as u32 <= list.limit).then_some(list)
}

fn stored_file() -> PathBuf {
    super::SecurityManager::get_sec_dir().join("developer_devices.txt")
}

/// True when this build limits the developer panel to approved devices.
pub fn enforced() -> bool {
    !BUILT_IN_LIST.trim().is_empty() && diviora_dsp::signing::built_in_key().is_some()
}

/// The newest valid list this device knows (built into the app or imported).
pub fn current() -> Option<DeviceList> {
    let pk = diviora_dsp::signing::built_in_key()?;
    let built = parse_signed(BUILT_IN_LIST, &pk);
    let stored = fs::read_to_string(stored_file()).ok().and_then(|t| parse_signed(&t, &pk));
    match (built, stored) {
        (Some(a), Some(b)) => Some(if b.revision > a.revision { b } else { a }),
        (a, b) => a.or(b),
    }
}

/// Is this device on the list? (`holds_key`: this device holds the developer's signing key
/// matching the build.)
pub fn this_device_approved(holds_key: bool) -> bool {
    if !enforced() || holds_key {
        return true;
    }
    let tag = tag_of(&super::SecurityManager::generate_hwid());
    current().is_some_and(|l| l.devices.iter().any(|d| d.tag == tag))
}

/// Save a signed list on this device (only a valid one, and only if it is not older than
/// the one already known).
pub fn import(text: &str) -> Result<DeviceList, String> {
    let pk = diviora_dsp::signing::built_in_key()
        .ok_or("This app version has no developer key built in, so device lists cannot be checked.")?;
    let list = parse_signed(text, &pk).ok_or("This is not a valid developer device list (wrong file, altered, or signed with another key).")?;
    if let Some(cur) = current() {
        if list.revision < cur.revision {
            return Err("This device list is older than the one already on this device.".into());
        }
    }
    store(text)?;
    Ok(list)
}

/// Write a signed list (already checked) to this device's storage.
pub fn store(text: &str) -> Result<(), String> {
    fs::write(stored_file(), text).map_err(|e| format!("Cannot save the device list: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SK: [u8; 32] = [9; 32];

    fn signed(l: &DeviceList) -> String {
        diviora_dsp::signing::sign(&to_text(l), &SK)
    }

    #[test]
    fn signed_list_round_trip_and_tamper() {
        let pk = diviora_dsp::signing::public_key_of(&SK);
        let a = entry_from("DIVIORA-HWID-0123456789ABCDEF0123456789ABCDEF", "PC 1").unwrap();
        let b = entry_from("DIVIORA-HWID-FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF", "Phone\n2").unwrap();
        assert_eq!(b.label, "Phone2");
        assert_eq!(a.tag, tag_of("diviora-hwid-0123456789abcdef0123456789abcdef"));
        let l = DeviceList { limit: 4, revision: 7, devices: vec![a.clone(), b] };
        let t = signed(&l);
        assert_eq!(parse_signed(&t, &pk), Some(l.clone()));
        // A device added by hand, a raised limit, or another key: rejected.
        let extra = t.replacen("Limit: 4", "Limit: 4\nDevice: 00000000000000000000000000000000 X", 1);
        assert_eq!(parse_signed(&extra, &pk), None);
        assert_eq!(parse_signed(&t.replace("Limit: 4", "Limit: 9"), &pk), None);
        assert_eq!(parse_signed(&diviora_dsp::signing::sign(&to_text(&l), &[1; 32]), &pk), None);
        // More devices than the limit: rejected even when signed.
        let over = DeviceList { limit: 1, ..l.clone() };
        assert_eq!(parse_signed(&signed(&over), &pk), None);
        // Codes are kept as given.
        assert_eq!(entry_from(&a.tag, "x").unwrap().tag, a.tag);
        assert!(entry_from("not an id", "").is_none());
    }
}
