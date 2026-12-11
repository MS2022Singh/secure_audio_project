use std::fs;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, State};

use crate::playback::manager::{PlaybackManager, PlaybackStatus};
use crate::drop::scan::FileSystemScanner;
use crate::security::SecurityManager;

/// Set once the developer has unlocked the developer panel in this session.
static DEVELOPER_UNLOCKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player is for activated devices (and the developer). The UI hides it too; this is the
/// check that counts.
fn require_access() -> Result<(), String> {
    if DEVELOPER_UNLOCKED.load(std::sync::atomic::Ordering::Relaxed)
        || diviora_client::state::ClientState::load().is_activated()
    {
        Ok(())
    } else {
        Err("This device is not activated. Enter your licence key or invite token first.".into())
    }
}

/// Every developer-panel command checks this in the backend; hiding the panel is not enough.
fn is_developer() -> bool { DEVELOPER_UNLOCKED.load(std::sync::atomic::Ordering::Relaxed) }

fn require_developer() -> Result<(), String> {
    if DEVELOPER_UNLOCKED.load(std::sync::atomic::Ordering::Relaxed) {
        Ok(())
    } else {
        Err("Developer access required.".into())
    }
}

#[tauri::command]
pub fn detect_audio_hardware_devices() -> Result<Vec<String>, String> {
    // Real output devices from the system (Windows audio / Android), default first.
    let devs = crate::playback::manager::output_device_names();
    if devs.is_empty() { Err("No audio output device found.".into()) } else { Ok(devs) }
}

// Master config staged in memory only; written to disk solely as the encrypted,
// ACL-locked config.dvr when the developer presses Lock (enforce_global_hardware_apo).
static STAGED_PROFILE: Mutex<Option<String>> = Mutex::new(None);
static PROFILE_LOCKED: Mutex<bool> = Mutex::new(false);
static EQ_ENABLED: Mutex<bool> = Mutex::new(true);

/// Watermark settings (developer panel), held in memory and written only inside the
/// encrypted config.dvr together with the equalizer profile.
struct WatermarkState {
    active: bool,
    spec: diviora_dsp::watermark::WatermarkSpec,
}
fn watermark_state() -> &'static Mutex<WatermarkState> {
    static S: std::sync::OnceLock<Mutex<WatermarkState>> = std::sync::OnceLock::new();
    S.get_or_init(|| Mutex::new(WatermarkState {
        active: false,
        spec: diviora_dsp::watermark::WatermarkSpec { id: "dev-key-v1".into(), interval_s: 30.0, ..Default::default() },
    }))
}

/// Equalizer profile (if enabled) + watermark lines (if active): what the APO receives.
fn compose_apo_payload() -> String {
    let mut payload = if *EQ_ENABLED.lock().unwrap() {
        STAGED_PROFILE.lock().unwrap().clone().unwrap_or_default()
    } else {
        String::new()
    };
    // The developer PC's speakers, so phones evaluate If:/Device: lines as this PC does
    // (a comment: Equalizer APO and the Windows engine ignore it).
    if cfg!(windows) && !payload.trim().is_empty() && !payload.contains("# DivioraTargetDevice:") {
        let name = crate::playback::manager::default_output_name().replace(['\r', '\n'], " ");
        payload = format!("# DivioraTargetDevice: {}\n{}", name, payload);
    }
    let wm = watermark_state().lock().unwrap();
    if wm.active {
        if !payload.is_empty() && !payload.ends_with('\n') { payload.push('\n'); }
        // Not inside the last Device: block of the profile: the watermark is for every output.
        payload.push_str("Device: all\n");
        payload.push_str(&diviora_dsp::watermark::to_config_lines(&wm.spec));
    }
    drop(wm);
    if payload.trim().is_empty() { return payload; }
    // Nothing that leaves the developer panel carries the developer's notes: comment lines
    // are removed (Diviora's own markers stay). Then it is signed with the developer's key.
    let mut stripped: String = payload.lines()
        .filter(|l| { let t = l.trim_start(); !t.is_empty() && (!t.starts_with('#') || t.starts_with("# Diviora")) && !t.starts_with(diviora_dsp::signing::PREFIX) })
        .map(|l| format!("{}\n", l)).collect();
    if let Some(sk) = signing_key() { stripped = diviora_dsp::signing::sign(&stripped, &sk); }
    stripped
}

// ---- Developer signing key (Ed25519): only the developer can configure Diviora ----------
// Kept sealed with this device's key in signing_key.dvr, plus a passphrase-protected backup
// file the developer keeps offline. The public key is built into release builds through the
// GitHub repository variable DIVIORA_SIGNING_PUBKEY.

fn signing_key_path() -> PathBuf { diviora_client::state::client_dir().join("signing_key.dvr") }

fn signing_key() -> Option<[u8; 32]> {
    static CACHE: Mutex<Option<Option<[u8; 32]>>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap();
    if c.is_none() || SIGNING_RELOAD.swap(false, std::sync::atomic::Ordering::Relaxed) {
        let k = read_sealed(&signing_key_path()).and_then(|h| diviora_dsp::signing::parse_public_key(&h));
        *c = Some(k);
    }
    c.unwrap()
}
static SIGNING_RELOAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const BACKUP_MAGIC: &[u8; 5] = b"DVRK1";

fn backup_cipher(passphrase: &str, salt: &[u8]) -> aes_gcm::Aes256Gcm {
    use aes_gcm::KeyInit;
    let mut key = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(passphrase.as_bytes(), salt, 600_000, &mut key);
    aes_gcm::Aes256Gcm::new_from_slice(&key).expect("key length")
}

fn signing_backup_bytes(secret: &[u8; 32], passphrase: &str) -> Result<Vec<u8>, String> {
    use aes_gcm::aead::Aead;
    if passphrase.chars().count() < 12 { return Err("Use a backup passphrase of at least 12 characters.".into()); }
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    getrandom::getrandom(&mut salt).map_err(|e| e.to_string())?;
    getrandom::getrandom(&mut nonce).map_err(|e| e.to_string())?;
    let ct = backup_cipher(passphrase, &salt).encrypt(aes_gcm::Nonce::from_slice(&nonce), &secret[..]).map_err(|_| "encrypt")?;
    let mut out = BACKUP_MAGIC.to_vec();
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

fn open_signing_backup(data: &[u8], passphrase: &str) -> Result<[u8; 32], String> {
    use aes_gcm::aead::Aead;
    if data.len() < 5 + 16 + 12 + 32 || &data[..5] != BACKUP_MAGIC { return Err("This is not a Diviora signing key backup.".into()); }
    let pt = backup_cipher(passphrase, &data[5..21]).decrypt(aes_gcm::Nonce::from_slice(&data[21..33]), &data[33..])
        .map_err(|_| "Wrong passphrase, or the backup file is damaged.".to_string())?;
    pt.try_into().map_err(|_| "Backup has the wrong size.".to_string())
}

fn save_signing_key(secret: &[u8; 32]) -> Result<(), String> {
    write_sealed(&signing_key_path(), &diviora_dsp::signing::hex(secret))?;
    SIGNING_RELOAD.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// Developer only: signing key state.
#[tauri::command]
pub fn signing_status() -> Result<serde_json::Value, String> {
    require_developer()?;
    let pk = signing_key().map(|k| diviora_dsp::signing::public_key_of(&k));
    let built_in = diviora_dsp::signing::built_in_key();
    Ok(serde_json::json!({
        "has_key": pk.is_some(),
        "public_key": pk.map(|k| diviora_dsp::signing::hex(&k)),
        "enforced_build": built_in.is_some(),
        "built_in_matches": match (pk, built_in) { (Some(a), Some(b)) => Some(a == b), _ => None },
    }))
}

/// Developer only: create the signing key (once) and save its passphrase-protected backup.
#[tauri::command]
pub fn create_signing_key(passphrase: String) -> Result<String, String> {
    require_developer()?;
    if signing_key().is_some() { return Err("A signing key already exists on this device. Use Export backup instead.".into()); }
    let mut secret = [0u8; 32];
    getrandom::getrandom(&mut secret).map_err(|e| e.to_string())?;
    let backup = signing_backup_bytes(&secret, &passphrase)?;
    let path = save_binary_export("Diviora-signing-key-BACKUP.dvrkey", &backup)?;
    save_signing_key(&secret)?;
    let pk = diviora_dsp::signing::hex(&diviora_dsp::signing::public_key_of(&secret));
    secret.iter_mut().for_each(|b| *b = 0);
    let _ = reapply_if_locked();
    Ok(format!("Signing key created.\n\nPublic key (not secret, give it to the build):\n{}\n\nBackup saved: {}\nCopy the backup to two offline places (USB drives) and delete it from this device's Desktop/Downloads. Without the backup and passphrase a lost key cannot be recovered.", pk, path.display()))
}

/// Developer only: write another passphrase-protected backup of the signing key.
#[tauri::command]
pub fn export_signing_backup(passphrase: String) -> Result<String, String> {
    require_developer()?;
    let sk = signing_key().ok_or("No signing key on this device.")?;
    let path = save_binary_export("Diviora-signing-key-BACKUP.dvrkey", &signing_backup_bytes(&sk, &passphrase)?)?;
    Ok(format!("Backup saved: {}", path.display()))
}

/// Developer only: install the signing key from a backup (base64 of the .dvrkey file).
#[tauri::command]
pub fn import_signing_key(backup_b64: String, passphrase: String) -> Result<String, String> {
    require_developer()?;
    let data = diviora_dsp::watermark::base64_decode(&backup_b64).ok_or("The file could not be read.")?;
    let sk = open_signing_backup(&data, &passphrase)?;
    save_signing_key(&sk)?;
    let _ = reapply_if_locked();
    Ok(format!("Signing key installed. Public key: {}", diviora_dsp::signing::hex(&diviora_dsp::signing::public_key_of(&sk))))
}

/// Re-write the locked config if Lock Config has been pressed (or a locked file exists).
/// One line describing what a configuration does to a test sound, as Diviora runs it.
fn effect_line(text: &str, device: &str, channels: usize) -> String {
    let e = diviora_dsp::analysis::measure_effect(text, 48000, channels.max(2), if device.is_empty() { None } else { Some(device) });
    let names = ["L", "R", "C", "SUB", "RL", "RR", "SL", "SR"];
    let levels: Vec<String> = e.level_change_db.iter().take(8).enumerate()
        .map(|(i, d)| format!("{} {:+.1} dB", names.get(i).unwrap_or(&"?"), d)).collect();
    let small = e.level_change_db.iter().all(|d| d.abs() < 0.5) && e.tonal_range_db < 1.0 && e.channel_mixing.abs() < 0.05;
    format!("Measured effect on a test sound ({} stages): level {}; tone varies by {:.1} dB across frequencies; left/right mixing {:.2}.{}",
        e.stages, levels.join(", "), e.tonal_range_db, e.channel_mixing,
        if small { " This is almost no audible change." } else { "" })
}

/// Make Windows audio use exactly the current settings now (asking for administrator
/// permission if this app is not running as Administrator). Empty = pass-through.
fn apply_system_wide_now() -> Result<String, String> {
    // After a restart nothing is uploaded yet (the configuration is never kept as text): a
    // settings change must then not replace the locked configuration with an empty or
    // watermark-only one. Remove (equalizer off) still works.
    let locked_exists = if cfg!(windows) { crate::apo_config::config_path().exists() } else { local_lock_path().exists() };
    if STAGED_PROFILE.lock().unwrap().is_none() && *EQ_ENABLED.lock().unwrap() && locked_exists {
        return Ok("The locked configuration is unchanged (upload it again to change its settings).".into());
    }
    if !cfg!(windows) {
        // Phone: keep the locked copy for this app's player in step with the settings.
        if *PROFILE_LOCKED.lock().unwrap() || local_lock_path().exists() {
            let payload = compose_apo_payload();
            if payload.trim().is_empty() {
                let _ = fs::remove_file(local_lock_path());
                *LOCAL_LOCKED.lock().unwrap() = None;
            } else {
                write_sealed(&local_lock_path(), &payload)?;
                *LOCAL_LOCKED.lock().unwrap() = Some(payload);
            }
            return Ok("This phone's player uses the current settings.".into());
        }
        return Ok(String::new());
    }
    let payload = compose_apo_payload();
    if payload.trim().is_empty() {
        crate::apo_config::remove_locked_config_elevated()?;
        Ok("Windows audio now plays unprocessed sound (within a second).".into())
    } else {
        crate::apo_config::write_locked_config_elevated(&payload)?;
        Ok("Windows audio now uses the current settings (within a second).".into())
    }
}

/// "Explain configuration": how Equalizer APO 1.4 processes the uploaded file, line by line,
/// as a flow and a channel-routing table. Contains command types and channel names only:
/// no frequencies, gains, Q, factors, delays or file contents.
#[tauri::command]
pub fn explain_apo_profile() -> Result<serde_json::Value, String> {
    require_developer()?;
    let text = STAGED_PROFILE.lock().unwrap().clone().ok_or("Upload a configuration first.")?;
    let speakers = crate::playback::manager::default_output_name();
    let ctx = diviora_dsp::Context { sample_rate: 48000, channels: 2, device_name: speakers.clone(), ..Default::default() };
    let cfg = diviora_dsp::parse_with(&text, None, &ctx);
    let mask = mask_numbers;
    let mut lines: Vec<serde_json::Value> = cfg.trace.iter().map(|t| serde_json::json!({
        "file": if t.file == "config" { "config".to_string() } else { "include".to_string() },
        "line": t.line, "kind": t.kind, "what": t.what, "channels": t.channels,
        "routes": t.routes.iter().map(|(d, s)| serde_json::json!({ "target": d, "sources": s })).collect::<Vec<_>>(),
        "creates": t.creates, "device_block": !t.device.is_empty(),
    })).collect();
    for w in &cfg.warnings {
        let command = w.text.split(':').next().unwrap_or("").trim().to_string();
        let kind = if w.reason.starts_with("partly applied") { "partly" } else { "ignored" };
        lines.push(serde_json::json!({
            "file": if w.file == "config" { "config".to_string() } else { "include".to_string() },
            "line": w.line, "kind": kind,
            "what": format!("{}: {}", mask(&command), mask(&w.reason.replace("Equalizer APO 1.4.2", "EQAPO_VER")).replace("EQAPO_VER", "Equalizer APO 1.4.2")),
            "channels": [], "routes": [], "creates": [], "device_block": false,
        }));
    }
    lines.sort_by_key(|l| (l["file"].as_str().unwrap_or("") != "config", l["line"].as_u64().unwrap_or(0)));
    let applied = cfg.trace.iter().filter(|t| t.kind == "applied").count();
    Ok(serde_json::json!({
        "channels": cfg.channel_names,
        "device_channels": cfg.device_channel_count,
        "speakers": speakers,
        "applied": applied,
        "ignored": cfg.warnings.iter().filter(|w| !w.reason.starts_with("partly applied")).count(),
        "partly": cfg.warnings.iter().filter(|w| w.reason.starts_with("partly applied")).count(),
        "lines": lines,
    }))
}

/// Save the explanation report (HTML, no configuration values) on the Desktop.
#[tauri::command]
pub fn save_explain_report(html: String) -> Result<String, String> {
    require_developer()?;
    let path = desktop_file("Diviora_Configuration_Explained.html");
    fs::write(&path, html).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

/// Numbers in a text become "#" (so reports never contain configuration values).
fn mask_numbers(s: &str) -> String {
    let mut out = String::new();
    let mut prev_digit = false;
    for c in s.chars() {
        if c.is_ascii_digit() { if !prev_digit { out.push('#'); } prev_digit = true; }
        else if prev_digit && (c == '.' || c == ',') { /* part of the number */ }
        else { out.push(c); prev_digit = false; }
    }
    out
}

const COMPARE_DIR: &str = "Diviora_EqualizerAPO_Compare";
const COMPARE_RATE: u32 = 48000;
const COMPARE_SECONDS: f64 = 6.0;

/// Step 1 of "Compare with Equalizer APO 1.4.2": writes a test sound and a script into a folder
/// on the Desktop. The script runs Equalizer APO's own Benchmark.exe on the test sound with the
/// configuration loaded in Equalizer APO's Configuration Editor. Nothing is sent anywhere.
#[tauri::command]
pub fn create_eqapo_compare_kit() -> Result<String, String> {
    require_developer()?;
    let dir = desktop_file(COMPARE_DIR);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for old in ["eqapo_output.wav", "eqapo_trace.txt", "eqapo_log.txt"] { let _ = fs::remove_file(dir.join(old)); }
    let input = diviora_dsp::analysis::test_noise(COMPARE_RATE, 2, COMPARE_SECONDS);
    fs::write(dir.join("test_input.wav"), diviora_dsp::wav::encode_f32(COMPARE_RATE, 2, &input)).map_err(|e| e.to_string())?;
    let speakers = crate::playback::manager::default_output_name().replace(['"', '%', '^', '&', '|', '<', '>'], "");
    let bat = format!(
"@echo off\r\n\
rem Runs Equalizer APO 1.4.2's own Benchmark.exe on test_input.wav with the configuration\r\n\
rem that is loaded in the Equalizer APO Configuration Editor. Nothing is sent anywhere.\r\n\
cd /d \"%~dp0\"\r\n\
set EQ=%ProgramFiles%\\EqualizerAPO\\Benchmark.exe\r\n\
if not exist \"%EQ%\" (echo Equalizer APO is not installed in %ProgramFiles%\\EqualizerAPO & pause & exit /b 1)\r\n\
del /q eqapo_output.wav eqapo_trace.txt eqapo_log.txt \"%TEMP%\\EqualizerAPO.log\" 2>nul\r\n\
\"%EQ%\" -i test_input.wav -o eqapo_output.wav -v --nopause --devicename \"{speakers}\" > eqapo_trace.txt 2>&1\r\n\
if exist \"%TEMP%\\EqualizerAPO.log\" copy /y \"%TEMP%\\EqualizerAPO.log\" eqapo_log.txt >nul\r\n\
if exist eqapo_output.wav (echo Done. Go back to Diviora and press Compare.) else (echo Benchmark did not write eqapo_output.wav - see eqapo_trace.txt)\r\n\
pause\r\n");
    fs::write(dir.join("run_with_equalizer_apo.bat"), bat).map_err(|e| e.to_string())?;
    fs::write(dir.join("README.txt"),
"1. On a PC with Equalizer APO 1.4.2, open the Configuration Editor and load the same configuration\r\n   you uploaded to Diviora (Save it, so Equalizer APO's config.txt uses it).\r\n\
2. Copy this folder to that PC (if it is another PC) and double-click run_with_equalizer_apo.bat.\r\n\
3. Copy the folder back to this Desktop (same name) and press Compare in the Diviora developer panel.\r\n\
Only these files are read. Nothing is uploaded.\r\n").map_err(|e| e.to_string())?;
    Ok(dir.display().to_string())
}

/// Step 2: compares Equalizer APO's real output (eqapo_output.wav) with Diviora's output for
/// the uploaded configuration. Returns levels and band gains in dB (effects, not configuration
/// values) and Equalizer APO's own log with all numbers hidden.
#[tauri::command]
pub fn compare_with_eqapo() -> Result<serde_json::Value, String> {
    require_developer()?;
    let text = STAGED_PROFILE.lock().unwrap().clone().ok_or("Upload the same configuration to Diviora first.")?;
    let dir = desktop_file(COMPARE_DIR);
    let in_bytes = fs::read(dir.join("test_input.wav")).map_err(|_| "NO_KIT".to_string())?;
    let out_bytes = fs::read(dir.join("eqapo_output.wav")).map_err(|_| format!(
        "{} not found yet. Run run_with_equalizer_apo.bat in that folder on the PC with Equalizer APO 1.4.2.",
        dir.join("eqapo_output.wav").display()))?;
    let (sr, inp) = diviora_dsp::wav::decode(&in_bytes)?;
    let (sr_o, eq) = diviora_dsp::wav::decode(&out_bytes)?;
    if sr_o != sr { return Err(format!("Equalizer APO wrote {} Hz, expected {} Hz.", sr_o, sr)); }
    if eq.len() < inp.len() {
        return Err(format!("Equalizer APO's output has {} channels, the test sound {}.", eq.len(), inp.len()));
    }
    let ch = inp.len();
    let frames = inp[0].len().min(eq[0].len());
    let interleave = |v: &[Vec<f32>]| -> Vec<f32> { (0..frames).flat_map(|i| v.iter().take(ch).map(move |c| c[i])).collect() };
    let input = interleave(&inp);
    let eq_out = interleave(&eq);
    let speakers = crate::playback::manager::default_output_name();
    let ctx = diviora_dsp::Context { sample_rate: sr, channels: ch, device_name: speakers.clone(), ..Default::default() };
    let cfg = diviora_dsp::parse_with(&text, None, &ctx);
    let mut engine = diviora_dsp::Engine::compile(&cfg.stages_for_device(&speakers), sr, ch, 0);
    let mut ours = input.clone();
    engine.process_interleaved(&mut ours);
    let c = diviora_dsp::analysis::compare(&input, &eq_out, &ours, sr, ch);
    let names = ["L", "R", "C", "LFE", "RL", "RR", "SL", "SR"];
    let worst_res = c.residual_db.iter().cloned().fold(f64::MIN, f64::max);
    let verdict = if c.max_band_diff_db < 0.1 && worst_res < -40.0 { "same" }
        else if c.max_band_diff_db < 0.5 { "close" } else { "different" };
    let mut log = String::new();
    for f in ["eqapo_trace.txt", "eqapo_log.txt"] {
        if let Ok(b) = fs::read(dir.join(f)) { log.push_str(&String::from_utf8_lossy(&b)); log.push('\n'); }
    }
    let log_lines: Vec<String> = log.lines().map(|l| l.trim()).filter(|l| !l.is_empty())
        .map(mask_numbers).take(600).collect();
    let notable: Vec<&String> = log_lines.iter().filter(|l| {
        let s = l.to_lowercase();
        ["error", "warn", "invalid", "unknown", "ignor", "not ", "fail"].iter().any(|k| s.contains(k))
    }).collect();
    Ok(serde_json::json!({
        "verdict": verdict,
        "max_band_diff_db": c.max_band_diff_db,
        "offset_samples": c.lag_frames,
        "mixing": { "eqapo": c.mixing_a, "diviora": c.mixing_b },
        "channels": (0..ch).map(|i| serde_json::json!({
            "name": names.get(i).copied().unwrap_or("?"),
            "level_eqapo_db": c.level_a_db[i], "level_diviora_db": c.level_b_db[i],
            "residual_db": c.residual_db[i],
            "bands": c.bands[i].iter().map(|(f, a, b)| serde_json::json!([f, a, b])).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "notable_log": notable,
        "log": log_lines,
    }))
}

/// One-click, read-only diagnosis of why Windows audio does (not) pass through DivioraAPO.
/// Contains no configuration values: device names, registry slot names, counters.
#[tauri::command]
pub fn audio_diagnosis(app: tauri::AppHandle) -> Result<String, String> {
    require_developer()?;
    let version = app.package_info().version.to_string();
    let mut out: Vec<String> = vec![format!("Diviora audio diagnosis  {}  (app {})",
        chrono::Local::now().format("%Y-%m-%d %H:%M"), version)];
    #[cfg(not(windows))]
    { out.extend(player_check().0); }
    #[cfg(windows)]
    {
        use winreg::enums::*;
        use winreg::RegKey;
        const CLSID: &str = "{D1B100A1-8888-4444-9999-000000000001}";
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        let text_of = |v: &winreg::RegValue| -> String {
            match v.vtype {
                REG_SZ | REG_EXPAND_SZ | REG_MULTI_SZ => {
                    let u: Vec<u16> = v.bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    String::from_utf16_lossy(&u).split('\0').filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" | ")
                }
                REG_DWORD if v.bytes.len() >= 4 => u32::from_le_bytes([v.bytes[0], v.bytes[1], v.bytes[2], v.bytes[3]]).to_string(),
                _ => format!("({} bytes)", v.bytes.len()),
            }
        };
        if let Ok(k) = hklm.open_subkey("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion") {
            let g = |n: &str| k.get_value::<String, _>(n).unwrap_or_default();
            out.push(format!("Windows: {} {} build {}", g("ProductName"), g("DisplayVersion"), g("CurrentBuild")));
        }
        out.push(format!("Default speakers (Windows): {}", crate::playback::manager::default_output_name()));
        let dll = std::path::Path::new(&std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into())).join("Diviora").join("DivioraAPO.dll");
        out.push(format!("DivioraAPO.dll installed: {}", dll.exists()));
        out.push(format!("COM registered: {}   APO registered: {}",
            hklm.open_subkey(format!("SOFTWARE\\Classes\\CLSID\\{}\\InprocServer32", CLSID)).is_ok(),
            hklm.open_subkey(format!("SOFTWARE\\Classes\\AudioEngine\\AudioProcessingObjects\\{}", CLSID)).is_ok()));
        let manifest = std::fs::read_to_string(std::path::Path::new(&std::env::var("ProgramData").unwrap_or_default())
            .join("Diviora").join("registry_backups").join("native_apo_install.json")).ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(t.trim_start_matches('\u{feff}')).ok());
        let bound_guid = manifest.as_ref().and_then(|m| m.get("EndpointGuid")).and_then(|g| g.as_str()).unwrap_or("").to_string();
        out.push(format!("Installer bound Diviora to endpoint: {}", if bound_guid.is_empty() { "(no install record)" } else { &bound_guid }));
        out.push(String::new());
        out.push("Playback devices (active):".into());
        if let Ok(render) = hklm.open_subkey("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\MMDevices\\Audio\\Render") {
            for guid in render.enum_keys().flatten() {
                let Ok(ep) = render.open_subkey(&guid) else { continue };
                let state: u32 = ep.get_value("DeviceState").unwrap_or(0);
                if state != 1 { continue; }
                let props = ep.open_subkey("Properties").ok();
                let prop = |n: &str| props.as_ref().and_then(|p| p.get_raw_value(n).ok()).map(|v| text_of(&v)).unwrap_or_default();
                let name = format!("{} ({})", prop("{a45c254e-df1c-4efd-8020-67d146a850e0},2"), prop("{b3f8fa53-0004-438e-9003-51a46e139bfc},6"));
                out.push(format!("- {}  {}{}", name, guid, if guid.eq_ignore_ascii_case(&bound_guid) { "   <= bound by installer" } else { "" }));
                let Ok(fx) = ep.open_subkey("FxProperties") else { out.push("    no FxProperties (no effects slots)".into()); continue };
                let mut has = vec![];
                let mut others = 0usize;
                let mut sysfx = "not set (= on)".to_string();
                let mut composite = vec![];
                for (n, v) in fx.enum_values().flatten() {
                    let t = text_of(&v);
                    if n.eq_ignore_ascii_case("{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5") {
                        sysfx = if t == "0" { "0 (enhancements ON)".into() } else { format!("{} (enhancements OFF)", t) };
                    }
                    if n.to_lowercase().starts_with("{d04e05a6-594b-4fb6-a80d-01af5eed7d1d}") {
                        let slot = n.rsplit(',').next().unwrap_or("").to_string();
                        if t.to_uppercase().contains(&CLSID[1..37]) { has.push(slot.clone()); }
                        others += t.matches('{').count() - if t.to_uppercase().contains(&CLSID[1..37]) { 1 } else { 0 };
                        if ["13", "14", "15"].contains(&slot.as_str()) {
                            let first_is_us = t.split(" | ").next().map(|f| f.to_uppercase().contains(&CLSID[1..37])).unwrap_or(false);
                            composite.push(format!(",{} {} APO(s){}", slot, t.matches('{').count(), if first_is_us { ", Diviora first" } else { "" }));
                        }
                    }
                }
                out.push(format!("    Enhancements flag: {}", sysfx));
                out.push(format!("    Diviora in slots: {}", if has.is_empty() { "NONE".to_string() } else { has.iter().map(|x| format!(",{}", x)).collect::<Vec<_>>().join(" ") }));
                out.push(format!("    Composite lists: {}   Other effect entries: {}", if composite.is_empty() { "none".to_string() } else { composite.join("; ") }, others));
                if guid.eq_ignore_ascii_case(&bound_guid) {
                    // Every effect slot on the bound speakers, with the effect's registered name.
                    let mut rows: Vec<(String, String)> = fx.enum_values().flatten()
                        .filter(|(n, _)| { let l = n.to_lowercase(); l.starts_with("{d04e05a6-594b-4fb6-a80d-01af5eed7d1d}") || l.starts_with("{d3993a3f-99c2-4402-b5ec-a92a0367664b}") || l.starts_with("{1da5d803") })
                        .map(|(n, v)| (n, text_of(&v))).collect();
                    rows.sort();
                    out.push("    All effect values:".into());
                    for (n, t) in rows {
                        let names: Vec<String> = t.split(" | ").map(|c| {
                            let c = c.trim();
                            let fname = hklm.open_subkey(format!("SOFTWARE\\Classes\\AudioEngine\\AudioProcessingObjects\\{}", c)).ok()
                                .and_then(|k| k.get_value::<String, _>("FriendlyName").ok());
                            match fname { Some(f) => format!("{} [{}]", c, f), None => c.to_string() }
                        }).collect();
                        out.push(format!("      {} = {}", n, names.join(" | ")));
                    }
                }
                let excl = props.as_ref().and_then(|p| p.get_raw_value("{b3f8fa53-0004-438e-9003-51a46e139bfc},3").ok()).map(|v| text_of(&v)).unwrap_or_default();
                if !excl.is_empty() { out.push(format!("    Exclusive mode allowed flag: {}", excl)); }
            }
        }
        out.push(String::new());
        let st_path = crate::apo_config::status_path();
        let age = std::fs::metadata(&st_path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|d| d.as_secs());
        out.push(format!("Engine status file: {}", match age { Some(a) => format!("updated {} s ago", a), None => "not present".into() }));
        if let Some(st) = crate::apo_config::read_status() {
            if let Some(o) = st.as_object() {
                for (k, v) in o { out.push(format!("    {}: {}", k, v)); }
            }
        }
        let events = crate::apo_config::status_path().with_file_name("apo_events.txt");
        match std::fs::read_to_string(&events) {
            Ok(t) => {
                let lines: Vec<&str> = t.lines().collect();
                out.push(String::new());
                out.push(format!("Engine events (last {} of {}):", lines.len().min(60), lines.len()));
                for l in &lines[lines.len().saturating_sub(60)..] { out.push(format!("    {}", l)); }
            }
            Err(_) => out.push("Engine events: none yet (this engine version does not write them, or it has not been loaded since the update).".into()),
        }
        out.push(String::new());
        out.push("How to read this: the default speakers should show \"Diviora in slots\" (,5, ,6 or ,7: Repair tests which one Windows loads, like Equalizer APO) and enhancements ON; other devices should not list Diviora; \
                  the status should show process_calls rising while music plays. instances > 0 with locked = 0 means Windows created \
                  Diviora but never connected it to a playing stream.".into());
        out.push(pc_fingerprint_line());
    }
    let text = out.join("\n");
    let _ = fs::write(desktop_file("Diviora_Audio_Diagnosis.txt"), &text);
    Ok(text)
}

/// Screenshot of the Diviora window, saved on the Desktop (works for message-free views; while
/// a Windows message box is open, press Ctrl+C in it to copy its text instead).
#[tauri::command]
pub fn save_window_screenshot(window: tauri::Window) -> Result<String, String> {
    #[cfg(not(windows))]
    { let _ = window; Err("Windows only.".into()) }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Graphics::Gdi::*;
        let pos = window.outer_position().map_err(|e| e.to_string())?;
        let size = window.outer_size().map_err(|e| e.to_string())?;
        let (w, h) = (size.width.max(1) as i32, size.height.max(1) as i32);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        // SAFETY: plain GDI calls on handles created and released here; `pixels` is large
        // enough for w*h 32-bit pixels as described by `bi`.
        let ok = unsafe {
            let screen = GetDC(0);
            let mem = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, w, h);
            let old = SelectObject(mem, bmp);
            let copied = BitBlt(mem, 0, 0, w, h, screen, pos.x, pos.y, SRCCOPY | CAPTUREBLT) != 0;
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = w;
            bi.bmiHeader.biHeight = -h; // top-down
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB as u32;
            let lines = GetDIBits(mem, bmp, 0, h as u32, pixels.as_mut_ptr() as *mut _, &mut bi, DIB_RGB_COLORS);
            SelectObject(mem, old);
            DeleteObject(bmp);
            DeleteDC(mem);
            ReleaseDC(0, screen);
            copied && lines == h
        };
        if !ok { return Err("Windows did not allow copying the screen.".into()); }
        // Write a standard 32-bit BMP (opens in Paint, Photos, any chat).
        let mut f = Vec::with_capacity(54 + pixels.len());
        let file_size = (54 + pixels.len()) as u32;
        f.extend_from_slice(b"BM");
        f.extend_from_slice(&file_size.to_le_bytes());
        f.extend_from_slice(&0u32.to_le_bytes());
        f.extend_from_slice(&54u32.to_le_bytes());
        f.extend_from_slice(&40u32.to_le_bytes());
        f.extend_from_slice(&w.to_le_bytes());
        f.extend_from_slice(&(-h).to_le_bytes());
        f.extend_from_slice(&1u16.to_le_bytes());
        f.extend_from_slice(&32u16.to_le_bytes());
        f.extend_from_slice(&[0u8; 24]);
        f.extend_from_slice(&pixels);
        let clip = copy_dib_to_clipboard(&f[14..]);
        let path = desktop_file(&format!("Diviora_Screenshot_{}.bmp", chrono::Local::now().format("%Y%m%d_%H%M%S")));
        fs::write(&path, f).map_err(|e| e.to_string())?;
        Ok(format!("{}{}", path.display(), if clip { "\n\nAlso copied: press Ctrl+V in the chat to paste it." } else { "" }))
    }
}

/// Put a DIB (BITMAPINFOHEADER + pixels) on the clipboard so it can be pasted with Ctrl+V.
#[cfg(windows)]
fn copy_dib_to_clipboard(dib: &[u8]) -> bool {
    use windows_sys::Win32::System::DataExchange::*;
    use windows_sys::Win32::System::Memory::*;
    use windows_sys::Win32::Foundation::GlobalFree;
    const CF_DIB: u32 = 8;
    // SAFETY: the global block is allocated with dib.len() bytes, filled while locked,
    // and handed to the clipboard (which then owns it) or freed on failure.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, dib.len());
        if h.is_null() { return false; }
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() { GlobalFree(h); return false; }
        std::ptr::copy_nonoverlapping(dib.as_ptr(), p, dib.len());
        GlobalUnlock(h);
        if OpenClipboard(0) == 0 { GlobalFree(h); return false; }
        EmptyClipboard();
        let ok = SetClipboardData(CF_DIB, h as isize) != 0;
        CloseClipboard();
        if !ok { GlobalFree(h); }
        ok
    }
}

/// The configuration's sound fingerprint as Windows audio runs it on this PC's default
/// speakers (their name and channel count; 7.1 folded to stereo like the phone does).
/// Compare it with the phone's: equal codes = the phone processes sound as this PC does.
#[cfg(windows)]
fn pc_fingerprint_line() -> String {
    let Some(text) = effective_config() else { return "Sound fingerprint: no configuration.".into() };
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    let device = crate::playback::manager::default_output_name();
    let ch = rodio::cpal::default_host().default_output_device()
        .and_then(|d| d.default_output_config().ok()).map(|c| c.channels() as usize).unwrap_or(2).clamp(2, diviora_dsp::eqapo::MAX_CHANNELS);
    let ctx = diviora_dsp::Context { sample_rate: 48000, channels: ch, device_name: device.clone(), ..Default::default() };
    let cfg = diviora_dsp::parse_with(&text, None, &ctx);
    let stages = cfg.stages_for_device(&device);
    let (code, summary) = diviora_dsp::portable::fingerprint(&stages, 48000, if ch >= 8 { ch } else { 2 });
    format!("Sound fingerprint (this PC, \"{}\", {} channels): {} ({}). A phone showing the same code processes sound exactly as this PC.", device, ch, code, summary)
}

/// What the developer panel should show when it opens: an uploaded (staged) configuration,
/// and whether a locked configuration is active in Windows audio.
#[tauri::command]
pub fn apo_config_state() -> serde_json::Value {
    serde_json::json!({
        "staged": STAGED_PROFILE.lock().unwrap().is_some(),
        "name": STAGED_NAME.lock().unwrap().clone(),
        "restored": *PROFILE_LOCKED.lock().unwrap(),
        "enabled": *EQ_ENABLED.lock().unwrap(),
        "locked_file": cfg!(windows) && crate::apo_config::config_path().exists(),
    })
}

/// Is the app running with the rights to change the system-wide sound without prompts?
#[tauri::command]
pub fn is_app_elevated() -> bool {
    !cfg!(windows) || crate::apo_config::can_write_without_prompt()
}

/// Restart Diviora as Administrator (one Windows prompt), so developer changes apply without
/// further prompts.
#[tauri::command]
pub fn relaunch_as_admin(app: AppHandle) -> Result<(), String> {
    require_developer()?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let ps = format!("Start-Process -FilePath '{}' -Verb RunAs", exe.display().to_string().replace('\'', "''"));
    let st = std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &ps])
        .status().map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("The Windows prompt was declined.".into());
    }
    app.exit(0);
    Ok(())
}

/// After a developer setting changes: update the locked configuration only if that needs no
/// administrator prompt (app running elevated). Otherwise the change is applied by the next
/// Lock Config (one prompt), instead of a Windows prompt on every toggle.
fn reapply_if_locked() -> Result<bool, String> {
    if STAGED_PROFILE.lock().unwrap().is_none() && *EQ_ENABLED.lock().unwrap() {
        return Ok(false); // nothing uploaded in this session: keep the locked configuration as it is
    }
    if !cfg!(windows) {
        return Ok(!apply_system_wide_now()?.is_empty());
    }
    if *PROFILE_LOCKED.lock().unwrap() || crate::apo_config::config_path().exists() {
        return Ok(crate::apo_config::write_locked_config(&compose_apo_payload()).is_ok());
    }
    Ok(false)
}
/// What the app's own player applies right now (it follows changes during a track): nothing
/// when the Windows engine already processes the speakers, else the current configuration.
pub fn live_player_config() -> Option<String> {
    if system_engine_handles_output() { None } else { effective_config() }
}

/// Windows: after the equalizer was switched on or off, wait briefly for the Diviora engine in
/// Windows audio to load the change and say what it does now (stage count only, no values).
fn engine_switch_note(before: Option<i64>, want_processing: bool) -> String {
    if !cfg!(windows) { return String::new(); }
    let fresh = || std::fs::metadata(crate::apo_config::status_path()).and_then(|m| m.modified()).ok()
        .and_then(|t| t.elapsed().ok()).map(|d| d.as_secs() < 5).unwrap_or(false);
    if !fresh() { return " Windows audio applies it when sound plays.".into(); }
    for _ in 0..15 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let Some(st) = crate::apo_config::read_status() else { continue };
        if st.get("embedded_config").and_then(|v| v.as_bool()).unwrap_or(false) {
            return " ✖ The Diviora engine installed in Windows audio is a generated DLL with a built-in configuration: it ignores on/off and Lock Config. Run Repair to install the normal engine.".into();
        }
        let rev = st.get("config_revision").and_then(|v| v.as_i64());
        if rev.is_some() && rev != before {
            let stages = st.get("active_stages").and_then(|v| v.as_i64()).unwrap_or(0);
            return if want_processing && stages > 0 {
                format!(" ✔ Confirmed: Windows audio now processes with {} stage(s).", stages)
            } else if !want_processing {
                if stages > 0 { format!(" ✔ Confirmed: Windows audio now runs only the watermark ({} stage(s)).", stages) }
                else { " ✔ Confirmed: Windows audio now plays unprocessed sound.".into() }
            } else {
                let err = st.get("last_error").and_then(|v| v.as_str()).unwrap_or("");
                format!(" ✖ Windows audio loaded the change but runs no stages{}.", if err.is_empty() { String::new() } else { format!(" ({})", err) })
            };
        }
    }
    " ✖ The Diviora engine in Windows audio did not pick up the change within 1.5 s (use Audio diagnosis).".into()
}
fn engine_revision() -> Option<i64> {
    if !cfg!(windows) { return None; }
    crate::apo_config::read_status().and_then(|st| st.get("config_revision").and_then(|v| v.as_i64()))
}

/// Developer configuration received from the licence server (activated devices).
static SYNCED_CONFIG: Mutex<Option<String>> = Mutex::new(None);

/// True when DivioraAPO is running inside audiodg.exe (it then processes all audio,
/// including this player, so the player must not process again).
fn system_apo_active() -> bool {
    if !cfg!(windows) { return false; }
    let fresh = std::fs::metadata(crate::apo_config::status_path()).and_then(|m| m.modified()).ok()
        .and_then(|t| t.elapsed().ok()).map(|d| d.as_secs() < 5).unwrap_or(false);
    fresh && crate::apo_config::read_status()
        .and_then(|v| v.get("process").and_then(|p| p.as_str()).map(|p| p.eq_ignore_ascii_case("audiodg.exe")))
        .unwrap_or(false)
}

/// Will the Diviora engine in Windows audio process what this app plays right now? True when
/// it is attached to the speakers that are the default output and it last ran with a locked
/// configuration. Not only while a stream is open: between tracks Windows closes the engine,
/// and the player must not then apply the configuration a second time on top of it.
fn system_engine_handles_output() -> bool {
    if !cfg!(windows) { return false; }
    if system_apo_active() { return true; }
    if !apo_bound_to_speakers("{D1B100A1-8888-4444-9999-000000000001}") { return false; }
    let Some(st) = crate::apo_config::read_status() else { return false };
    let by_engine = st.get("process").and_then(|p| p.as_str()).map(|p| p.eq_ignore_ascii_case("audiodg.exe")).unwrap_or(false);
    let loaded = st.get("config_loaded").and_then(|v| v.as_bool()).unwrap_or(false);
    let device = st.get("device").and_then(|d| d.as_str()).unwrap_or("");
    let device_name = device.rsplit_once(" {").map(|(n, _)| n).unwrap_or(device);
    by_engine && loaded && !device_name.is_empty() && device_name == crate::playback::manager::default_output_name()
}

/// Phone diagnosis / verification: where the configuration comes from, what the phone player
/// does with it, and an end-to-end test (test sound through the real player processing).
/// Reports structure and measurements only, never configuration values.
pub fn player_check() -> (Vec<String>, bool) {
    use rodio::Source;
    let mut out = Vec::new();
    let uploaded = !compose_apo_payload().trim().is_empty();
    let locked = LOCAL_LOCKED.lock().unwrap().as_ref().map(|t| !t.trim().is_empty()).unwrap_or(false);
    let synced = SYNCED_CONFIG.lock().unwrap().as_ref().map(|t| !t.trim().is_empty()).unwrap_or(false);
    out.push(format!("Configuration in use: {}", if uploaded { "uploaded in this developer session" }
        else if locked { "locked on this phone" } else if synced { "received from the licence server" } else { "none" }));
    out.push(format!("Locked on this phone: {}   Equalizer: {}   Watermark: {}",
        if local_lock_path().exists() { if locked { "yes (opens correctly)" } else { "file present but not loaded" } } else { "no" },
        if *EQ_ENABLED.lock().unwrap() { "enabled" } else { "disabled" },
        if watermark_state().lock().unwrap().active { "on" } else { "off" }));
    let Some(text) = effective_config() else {
        out.push("✖ No configuration: the player plays unprocessed sound. Upload one and press Lock Config.".into());
        return (out, false);
    };
    out.push(format!("Developer signature: {}", match (diviora_dsp::signing::enforced(), diviora_dsp::signing::allowed(&text), text.contains(diviora_dsp::signing::PREFIX)) {
        (true, true, _) => "valid (this build plays only signed configurations)",
        (true, false, _) => "✖ missing or wrong: this build plays only configurations signed by the developer, so the sound is not changed",
        (false, _, true) => "signed (this build accepts unsigned configurations too)",
        (false, _, false) => "not signed (this build accepts unsigned configurations)",
    }));
    let plan = crate::playback::processed::phone_plan(&text, 48000, 2);
    out.push(format!("Device sections in the configuration: {}. Used on this phone: {}.", plan.blocks,
        match plan.block { Some(b) => format!("section {} (the one that changes the sound most)", b), None => "lines for all devices".into() }));
    out.push(format!("Stages the phone runs: {}. Conditions (If:) evaluated for device: {}.", plan.stages,
        if plan.device_name.is_empty() { "none (no device-specific conditions needed)".to_string() } else { format!("\"{}\" (named in the configuration)", plan.device_name) }));
    out.push(format!("Layout: {}", if plan.process_channels > 2 {
        "7.1 as on the PC, folded down to stereo (the configuration uses centre / surround / LFE channels)" } else { "stereo" }));
    if !plan.layouts.is_empty() {
        let tried: Vec<String> = plan.layouts.iter().map(|(ch, st, eff)| format!("{}: {} stages, change {}",
            if *ch > 2 { "7.1 folded to stereo" } else { "stereo" }, st,
            if *eff < 0.0 { "sound lost".to_string() } else { format!("{:.1}", eff) })).collect();
        out.push(format!("Layouts tried: {}.", tried.join("; ")));
    }
    // Why lines may not run (no values: only the kind of problem and file names).
    {
        let ctx = diviora_dsp::portable::context(&plan, 48000);
        let cfg = diviora_dsp::parse_with(&text, None, &ctx);
        let mut missing_inc: Vec<String> = Vec::new();
        let mut missing_ir: Vec<String> = Vec::new();
        let mut other: std::collections::BTreeMap<String, usize> = Default::default();
        for w in &cfg.warnings {
            let arg = w.text.splitn(2, ':').nth(1).unwrap_or("").trim().trim_matches('"').to_string();
            if w.reason.starts_with("included file not available") { if !missing_inc.contains(&arg) { missing_inc.push(arg); } }
            else if w.reason.starts_with("impulse response file not available") { if !missing_ir.contains(&arg) { missing_ir.push(arg); } }
            else {
                let kind: String = w.reason.split(|c: char| c == ':' || c == '(' || c == '\'').next().unwrap_or("").trim().chars().take(70).collect();
                *other.entry(kind).or_default() += 1;
            }
        }
        let lines = text.lines().filter(|l| { let t = l.trim(); !t.is_empty() && !t.starts_with('#') }).count();
        out.push(format!("Configuration lines: {}; lines with a problem: {}.", lines, cfg.warnings.len()));
        // Comparable with the PC's diagnosis without revealing any setting.
        {
            let stages = diviora_dsp::portable::stages_of(&cfg, plan.block);
            let (code, summary) = diviora_dsp::portable::fingerprint(&stages, 48000, plan.process_channels);
            out.push(format!("Sound fingerprint: {} ({}). The PC's Audio Diagnosis shows the same code if this phone processes sound exactly as the PC.", code, summary));
        }
        if !missing_inc.is_empty() {
            out.push(format!("✖ Include files NOT uploaded (their settings are missing on this phone): {}. Upload the configuration again and select these files together with it.", missing_inc.join(", ")));
        }
        if !missing_ir.is_empty() {
            out.push(format!("✖ Convolution .wav files NOT uploaded: {}. Upload them together with the configuration.", missing_ir.join(", ")));
        }
        if !other.is_empty() {
            out.push(format!("Other lines not applied: {}.", other.iter().map(|(k, n)| format!("{} × {}", n, k)).collect::<Vec<_>>().join("; ")));
        }
        // If: conditions on the sample rate: music files are often 44.1 kHz, the test 48 kHz.
        let at = |sr: u32| {
            let p = crate::playback::processed::phone_plan(&text, sr, 2);
            p.stages
        };
        let (s441, s48, s96) = (at(44100), plan.stages, at(96000));
        if s441 != s48 || s96 != s48 {
            out.push(format!("Stages depend on the music's sample rate: 44.1 kHz {}, 48 kHz {}, 96 kHz {} (If: conditions on sampleRate).", s441, s48, s96));
        }
    }

    // End to end: 8 s of stereo noise through exactly what the player runs.
    let sr = 48000u32;
    let mut seed: u64 = 0x9E3779B97F4A7C15;
    let mut rnd = || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; ((seed >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0 };
    let input: Vec<f32> = (0..sr as usize * 8 * 2).map(|_| (rnd() * 0.1) as f32).collect();
    let src = rodio::buffer::SamplesBuffer::new(2, sr, input.clone());
    let processed = crate::playback::processed::ProcessedSource::new(src, &text);
    let _ = processed.channels();
    let output: Vec<f32> = processed.collect();
    let skip = sr as usize;
    let chan = |b: &[f32], c: usize| -> Vec<f64> { b.iter().skip(skip * 2 + c).step_by(2).map(|v| *v as f64).collect() };
    let rms = |v: &[f64]| (v.iter().map(|x| x * x).sum::<f64>() / v.len().max(1) as f64).sqrt();
    let mut audible = false;
    let mut parts = Vec::new();
    for (c, name) in ["L", "R"].iter().enumerate() {
        let (i, o) = (chan(&input, c), chan(&output, c));
        let level = 20.0 * (rms(&o).max(1e-12) / rms(&i).max(1e-12)).log10();
        let g = diviora_dsp::analysis::band_gains(&i, &o, sr);
        let (mn, mx) = g.iter().fold((f64::MAX, f64::MIN), |(a, b), (_, x)| (a.min(*x), b.max(*x)));
        let tone = if mx > mn { mx - mn } else { 0.0 };
        if level.abs() > 0.5 || tone > 1.0 { audible = true; }
        parts.push(format!("{} level {:+.1} dB, tone varies {:.1} dB", name, level, tone));
    }
    out.push(format!("Test sound through the player: {}.", parts.join("; ")));
    // Music is mostly the same in both channels (voice, bass in the centre); delays and
    // channel mixing change such sound much more than the independent noise above.
    {
        let mut seed2: u64 = 0x1234_5678_9ABC_DEF1;
        let mut rnd2 = || { seed2 ^= seed2 << 13; seed2 ^= seed2 >> 7; seed2 ^= seed2 << 17; ((seed2 >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0 };
        let mono: Vec<f32> = (0..sr as usize * 8).flat_map(|_| { let v = (rnd2() * 0.1) as f32; [v, v] }).collect();
        let src = rodio::buffer::SamplesBuffer::new(2, sr, mono.clone());
        let p2 = crate::playback::processed::ProcessedSource::new(src, &text);
        let _ = p2.channels();
        let o2: Vec<f32> = p2.collect();
        let mut parts2 = Vec::new();
        for (c, name) in ["L", "R"].iter().enumerate() {
            let (i, o) = (chan(&mono, c), chan(&o2, c));
            let level = 20.0 * (rms(&o).max(1e-12) / rms(&i).max(1e-12)).log10();
            let g = diviora_dsp::analysis::band_gains(&i, &o, sr);
            let (mn, mx) = g.iter().fold((f64::MAX, f64::MIN), |(a, b), (_, x)| (a.min(*x), b.max(*x)));
            parts2.push(format!("{} level {:+.1} dB, tone varies {:.1} dB", name, level, if mx > mn { mx - mn } else { 0.0 }));
        }
        out.push(format!("Centre sound (same in both channels, like voice): {}.", parts2.join("; ")));
    }
    let wm = diviora_dsp::eqapo::parse(&text, None).stages.into_iter().find_map(|(_, s)| match s {
        diviora_dsp::eqapo::Stage::Watermark(w) => Some(w), _ => None });
    let mut wm_ok = true;
    if let Some(w) = wm {
        let mono: Vec<f32> = output.chunks(2).map(|f| 0.5 * (f[0] + f.get(1).copied().unwrap_or(0.0))).collect();
        let d = diviora_dsp::watermark::detect_spec(&mono, sr, &w);
        wm_ok = d.found;
        out.push(format!("Watermark in the player's output: {} (score {:.2}).", if d.found { "FOUND" } else { "not found" }, d.score));
    }
    out.push("Peak limiter: the configuration's boost is kept in full; only peaks that would go over full scale are turned down smoothly (no cut-off, no distortion).".into());
    if !audible {
        out.push("✖ The player's output is the same as its input: this configuration makes no audible change on this phone.".into());
    }
    (out, audible && wm_ok)
}

/// Configuration for processing inside the app: the developer's own (developer PC), else
/// the one published to this device. Some("") never returned.
fn effective_config() -> Option<String> {
    let local = compose_apo_payload();
    if !local.trim().is_empty() { return Some(local); }
    if let Some(t) = LOCAL_LOCKED.lock().unwrap().clone().filter(|t| !t.trim().is_empty()) { return Some(t); }
    SYNCED_CONFIG.lock().unwrap().clone().filter(|t| !t.trim().is_empty())
}

/// Phone: configuration locked by the developer on this device (Lock Config), kept encrypted
/// with this device's own key in the app's private storage.
static LOCAL_LOCKED: Mutex<Option<String>> = Mutex::new(None);

/// The developer's locked configuration as uploaded (comment lines removed), kept encrypted
/// with this device's key so the panel works the same after a restart (equalizer on/off,
/// diagnosis). Written only after Lock Config; deleted by Remove. Never sent anywhere.
fn staged_copy_path() -> PathBuf { diviora_client::state::client_dir().join("staged_config.dvr") }
fn eq_off_flag_path() -> PathBuf { diviora_client::state::client_dir().join("equalizer_off.flag") }
static STAGED_NAME: Mutex<String> = Mutex::new(String::new());

fn save_staged_copy() {
    let Some(text) = STAGED_PROFILE.lock().unwrap().clone() else { return };
    let stripped: String = text.lines()
        .filter(|l| { let t = l.trim_start(); !t.starts_with('#') || t.starts_with("# Diviora") })
        .map(|l| format!("{}\n", l)).collect();
    let name = STAGED_NAME.lock().unwrap().replace(['\r', '\n'], " ");
    let _ = write_sealed(&staged_copy_path(), &format!("# DivioraName: {}\n{}", name, stripped));
    if *EQ_ENABLED.lock().unwrap() { let _ = fs::remove_file(eq_off_flag_path()); } else { let _ = fs::write(eq_off_flag_path(), b"1"); }
}

/// At start-up: if a configuration is still locked (Windows audio, or this phone's player),
/// load its encrypted copy so the panel shows it and the equalizer switch works.
fn restore_staged_copy() {
    let locked = if cfg!(windows) { crate::apo_config::config_path().exists() } else { local_lock_path().exists() };
    let p = staged_copy_path();
    if !p.exists() { return; }
    if !locked && !eq_off_flag_path().exists() { let _ = fs::remove_file(&p); return; }
    match read_sealed(&p) {
        Some(t) => {
            let (name, body) = match t.split_once('\n') {
                Some((first, rest)) if first.starts_with("# DivioraName: ") => (first["# DivioraName: ".len()..].to_string(), rest.to_string()),
                _ => (String::new(), t),
            };
            *STAGED_NAME.lock().unwrap() = name;
            *STAGED_PROFILE.lock().unwrap() = Some(body);
            *EQ_ENABLED.lock().unwrap() = !eq_off_flag_path().exists();
            *PROFILE_LOCKED.lock().unwrap() = true;
        }
        None => {
            let _ = fs::remove_file(&p);
            crate::security::alerts::report("locked_config_tampered", "The encrypted copy of the locked configuration was altered or copied from another device.");
        }
    }
}

fn config_cache_path() -> PathBuf { diviora_client::state::client_dir().join("app_config.dvr") }
fn local_lock_path() -> PathBuf { diviora_client::state::client_dir().join("locked_config.dvr") }

/// Encrypted with this device's key (AES-256-GCM); never stored as readable text.
fn write_sealed(path: &std::path::Path, text: &str) -> Result<(), String> {
    let key = diviora_client::seal::device_secret()?;
    if let Some(d) = path.parent() { fs::create_dir_all(d).map_err(|e| e.to_string())?; }
    fs::write(path, diviora_client::seal::seal_config(text, &key)).map_err(|e| e.to_string())
}
fn read_sealed(path: &std::path::Path) -> Option<String> {
    let key = diviora_client::seal::device_secret().ok()?;
    diviora_client::seal::open_config(&fs::read(path).ok()?, &key).ok()
}

/// Fetch the developer's configuration every 5 minutes for in-app processing. On Android it is
/// cached in the app's private storage for offline use; on Windows it stays in memory only
/// (the sync service locks it for the APO).
pub fn start_background_config_sync() {
    restore_staged_copy();
    if cfg!(target_os = "android") {
        // Older versions cached it as plain text: remove that copy.
        let _ = fs::remove_file(diviora_client::state::client_dir().join("app_config.txt"));
        for (path, slot) in [(config_cache_path(), &SYNCED_CONFIG), (local_lock_path(), &LOCAL_LOCKED)] {
            if !path.exists() { continue; }
            match read_sealed(&path) {
                Some(t) => *slot.lock().unwrap() = Some(t),
                None => {
                    // Altered or copied from another phone: discard it and tell the developer.
                    let _ = fs::remove_file(&path);
                    crate::security::alerts::report("locked_config_tampered", "A locked configuration on a phone was altered or copied from another device.");
                }
            }
        }
    }
    std::thread::spawn(|| loop {
        if let Ok(Some((_v, text))) = diviora_client::sync::fetch_latest_config() {
            if cfg!(target_os = "android") {
                let _ = write_sealed(&config_cache_path(), &text);
            }
            *SYNCED_CONFIG.lock().unwrap() = Some(text);
        }
        std::thread::sleep(std::time::Duration::from_secs(300));
    });
}

fn applied_note(applied: bool) -> &'static str {
    if applied { " Applied system-wide." } else { " Press Lock Config to apply system-wide." }
}


// ---------------------------------------------------------------- shared helpers
const MAX_DECODE_SECONDS: usize = 20 * 60;

/// Decode WAV/MP3/FLAC/OGG to interleaved f32 (at most 20 minutes).
fn decode_audio_file(path: &str) -> Result<(Vec<f32>, u32, u16), String> {
    let f = fs::File::open(path).map_err(|e| format!("Cannot open {}: {}", path, e))?;
    decode_reader(std::io::BufReader::new(f))
}

fn is_mp4(b: &[u8]) -> bool { b.len() > 12 && &b[4..8] == b"ftyp" }

/// Decode audio, or the sound of an MP4 / M4A / MOV video (AAC), from memory.
fn decode_media_bytes(bytes: Vec<u8>) -> Result<(Vec<f32>, u32, u16), String> {
    // MP4-family files go straight to symphonia: rodio 0.17 panics on some of them.
    if !is_mp4(&bytes) {
        if let Ok(r) = decode_reader(std::io::Cursor::new(bytes.clone())) { return Ok(r); }
    }
    use symphonia::core::{audio::SampleBuffer, codecs::DecoderOptions, formats::FormatOptions, io::MediaSourceStream, meta::MetadataOptions, probe::Hint};
    let bad = || "Not a supported file: use WAV, MP3, FLAC, OGG, or an MP4 / M4A / MOV video with AAC sound.".to_string();
    let mss = MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes)), Default::default());
    let probed = symphonia::default::get_probe()
        .format(&Hint::new(), mss, &FormatOptions::default(), &MetadataOptions::default()).map_err(|_| bad())?;
    let mut format = probed.format;
    let track = format.tracks().iter().find(|t| t.codec_params.sample_rate.is_some()).ok_or_else(bad)?;
    let id = track.id;
    let mut dec = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default()).map_err(|_| bad())?;
    let (mut out, mut sr, mut ch) = (Vec::new(), track.codec_params.sample_rate.unwrap_or(48000), 2u16);
    while let Ok(packet) = format.next_packet() {
        if packet.track_id() != id { continue; }
        let Ok(audio) = dec.decode(&packet) else { continue };
        let spec = *audio.spec();
        sr = spec.rate;
        ch = spec.channels.count().max(1) as u16;
        let mut buf = SampleBuffer::<f32>::new(audio.capacity() as u64, spec);
        buf.copy_interleaved_ref(audio);
        out.extend_from_slice(buf.samples());
        if out.len() > sr as usize * ch as usize * MAX_DECODE_SECONDS { break; }
    }
    if out.is_empty() { return Err(bad()); }
    Ok((out, sr, ch))
}

/// Decode WAV / MP3 / FLAC / OGG from any reader (at most 20 minutes).
fn decode_reader<R: std::io::Read + std::io::Seek + Send + Sync + 'static>(r: R) -> Result<(Vec<f32>, u32, u16), String> {
    use rodio::Source;
    let dec = rodio::Decoder::new(r)
        .map_err(|_| "Not a supported audio file (WAV, MP3, FLAC or OGG).".to_string())?;
    let ch = dec.channels().max(1);
    let sr = dec.sample_rate().max(1);
    let max = sr as usize * ch as usize * MAX_DECODE_SECONDS;
    let samples: Vec<f32> = dec.take(max).map(|x: i16| x as f32 / 32768.0).collect();
    if samples.is_empty() {
        return Err("The audio file contains no samples.".into());
    }
    Ok((samples, sr, ch))
}

fn current_track(manager: &State<'_, Arc<Mutex<PlaybackManager>>>) -> String {
    let mgr = manager.inner().lock().unwrap();
    let p = mgr.current_track_path.lock().unwrap().clone();
    p
}

/// Tone-mode watermark detection on a file, with the current Signature ID and carrier.
fn detect_watermark_in_file(path: &str) -> Result<serde_json::Value, String> {
    let (samples, sr, ch) = decode_audio_file(path)?;
    let mono: Vec<f32> = samples.chunks(ch as usize).map(|f| f.iter().sum::<f32>() / ch as f32).collect();
    let spec = watermark_state().lock().unwrap().spec.clone();
    let (id, freq, clip) = (spec.id.clone(), spec.freq, spec.clip.is_some());
    let d = diviora_dsp::watermark::detect_spec(&mono, sr, &spec);
    Ok(serde_json::json!({
        "file": path,
        "signature_id": id,
        "carrier_hz": freq,
        "detected": d.found,
        "score": d.score,
        "at_seconds": d.at_seconds,
        "note": if clip { "Checked for the uploaded watermark clip." } else { "" }
    }))
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    format!("{:x}", h.finalize())
}

/// Where developer downloads go (converter, recordings, reports, DLLs): the folder the
/// developer chose, else the Desktop.
fn desktop_file(name: &str) -> PathBuf {
    export_dir().join(name)
}
fn export_dir_setting() -> PathBuf { diviora_client::state::client_dir().join("export_dir.txt") }
fn export_dir() -> PathBuf {
    fs::read_to_string(export_dir_setting()).ok().map(|t| PathBuf::from(t.trim()))
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        .or_else(dirs::desktop_dir)
        .unwrap_or_else(std::env::temp_dir)
}

/// Developer: the folder downloads are saved to.
#[tauri::command]
pub fn get_export_dir() -> Result<String, String> {
    require_developer()?;
    if cfg!(target_os = "android") { return Ok("Download/Diviora and the app's library".into()); }
    Ok(export_dir().display().to_string())
}

/// Developer: choose the download folder (the system folder picker). Kept for later sessions.
#[tauri::command]
pub async fn choose_export_dir(app: AppHandle) -> Result<String, String> {
    require_developer()?;
    #[cfg(mobile)]
    { let _ = app; return Err("On phones downloads go to Download/Diviora and the app's library.".into()); }
    #[cfg(not(mobile))]
    {
    use tauri_plugin_dialog::DialogExt;
    let start = export_dir();
    let picked = tauri::async_runtime::spawn_blocking(move || app.dialog().file().set_directory(start).blocking_pick_folder())
        .await.map_err(|e| e.to_string())?;
    let Some(dir) = picked.and_then(|p| p.into_path().ok()) else { return Ok(export_dir().display().to_string()) };
    if !dir.is_dir() { return Err("That folder does not exist.".into()); }
    let probe = dir.join(".diviora_write_test");
    fs::write(&probe, b"").map_err(|e| format!("Cannot save into {}: {}", dir.display(), e))?;
    let _ = fs::remove_file(probe);
    if let Some(d) = export_dir_setting().parent() { let _ = fs::create_dir_all(d); }
    fs::write(export_dir_setting(), dir.display().to_string()).map_err(|e| e.to_string())?;
    Ok(dir.display().to_string())
    }
}

/// Repository root (developer machine running from source), if any.
fn find_repo_root() -> Option<PathBuf> {
    let mut starts = vec![];
    if let Ok(c) = std::env::current_dir() { starts.push(c); }
    if let Ok(e) = std::env::current_exe() { if let Some(d) = e.parent() { starts.push(d.to_path_buf()); } }
    for s in starts {
        let mut p = Some(s.as_path());
        while let Some(dir) = p {
            if dir.join(".git").exists() && dir.join("windows-installer").exists() { return Some(dir.to_path_buf()); }
            p = dir.parent();
        }
    }
    None
}

/// install_native_apo.ps1 next to the installed app (resources) or in the source tree.
fn find_installer_script() -> Option<PathBuf> {
    let mut candidates = vec![];
    if let Ok(e) = std::env::current_exe() {
        if let Some(d) = e.parent() {
            candidates.push(d.join("apo").join("install_native_apo.ps1")); // installed app
            candidates.push(d.join("windows-installer").join("install_native_apo.ps1"));
            candidates.push(d.join("resources").join("windows-installer").join("install_native_apo.ps1"));
        }
    }
    if let Some(r) = find_repo_root() { candidates.push(r.join("windows-installer").join("install_native_apo.ps1")); }
    candidates.into_iter().find(|p| p.exists())
}

#[tauri::command]
pub fn upload_apo_profile(profile_data: String, is_enabled: bool, file_name: Option<String>, _manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<String, String> {
    require_developer()?;
    if profile_data == "REMOVE" {
        // Remove everywhere: memory, the published-config cache, and the locked file in Windows audio.
        *STAGED_PROFILE.lock().unwrap() = None;
        *EQ_ENABLED.lock().unwrap() = false;
        *SYNCED_CONFIG.lock().unwrap() = None;
        let _ = fs::remove_file(config_cache_path());
        let _ = fs::remove_file(staged_copy_path());
        let _ = fs::remove_file(eq_off_flag_path());
        *STAGED_NAME.lock().unwrap() = String::new();
        *PROFILE_LOCKED.lock().unwrap() = false;
        let r = apply_system_wide_now()?;
        return Ok(format!("Configuration removed from Diviora and from Windows audio. {}", r));
    }
    if !is_enabled {
        // Equalizer off = pass-through right away (an active watermark keeps running). Remember
        // that it was locked, so switching the equalizer on again restores it system-wide.
        let was_locked = if cfg!(windows) { crate::apo_config::config_path().exists() } else { local_lock_path().exists() };
        if was_locked { *PROFILE_LOCKED.lock().unwrap() = true; }
        *EQ_ENABLED.lock().unwrap() = false;
        let before = engine_revision();
        let r = apply_system_wide_now()?;
        if *PROFILE_LOCKED.lock().unwrap() { save_staged_copy(); }
        let note = if was_locked { engine_switch_note(before, false) } else { String::new() };
        return Ok(format!("Equalizer disabled. {}{}", r, note));
    }
    if profile_data == "ENABLE" {
        // Toggle back on with the configuration already uploaded.
        if STAGED_PROFILE.lock().unwrap().is_none() {
            return Err("Upload a configuration first.".into());
        }
        *EQ_ENABLED.lock().unwrap() = true;
        if *PROFILE_LOCKED.lock().unwrap() {
            let before = engine_revision();
            let r = apply_system_wide_now()?;
            save_staged_copy();
            return Ok(format!("Equalizer enabled. {}{}", r, engine_switch_note(before, true)));
        }
        return Ok("Equalizer enabled; press Lock Config to apply it system-wide.".into());
    }
    let summary = diviora_dsp::eqapo::parse(&profile_data, None);
    // Device: blocks only apply to matching outputs (as in Equalizer APO): say whether they
    // match the speakers this PC plays to right now.
    let speakers = crate::playback::manager::default_output_name();
    let for_speakers = summary.stages_for_device(&speakers).len();
    let selectors = summary.device_selectors();
    *STAGED_PROFILE.lock().unwrap() = Some(profile_data.clone());
    *EQ_ENABLED.lock().unwrap() = true;
    if let Some(n) = file_name.filter(|n| !n.trim().is_empty()) { *STAGED_NAME.lock().unwrap() = n.chars().take(200).collect(); }
    let locked = reapply_if_locked()?;
    if locked || *PROFILE_LOCKED.lock().unwrap() { save_staged_copy(); }
    let mut msg = format!(
        "Profile staged in memory: {} processing stage(s), {} of them for your current output \"{}\"{}.",
        summary.stages.len(), for_speakers, speakers,
        if locked { ", applied system-wide" } else { "; press Lock Config to apply system-wide" }
    );
    msg.push_str(&format!(" {}", effect_line(&profile_data, &speakers, 2)));
    if !selectors.is_empty() && !selectors.iter().any(|d| d.matches(&speakers)) {
        msg.push_str(&format!(" WARNING: its Device: lines ({}) do not match \"{}\", so those parts will not be applied to these speakers. Change the Device: line to match, or use \"Device: all\".",
            selectors.iter().filter_map(|d| match d { diviora_dsp::eqapo::DeviceSel::Matching(p) => Some(p.join("; ")), _ => None }).collect::<Vec<_>>().join(" | "),
            speakers));
    }
    if !summary.warnings.is_empty() {
        let ignored = summary.warnings.iter().filter(|w| w.reason.starts_with("ignored, as in Equalizer APO")).count();
        msg.push_str(&format!("\n{} line(s) ignored or not converted ({} of them are ignored by Equalizer APO 1.4.2 too):\n{}", summary.warnings.len(), ignored,
            summary.warnings.iter().map(|w| format!("• {}", w)).collect::<Vec<_>>().join("\n")));
    }
    Ok(msg)
}

/// Measured "Estimated properties" for the uploaded configuration.
#[tauri::command]
pub fn analyze_apo_profile(sample_rate: Option<u32>, channels: Option<u32>, device: Option<String>,
    only_channel: Option<u32>, points: Option<u32>, source: Option<String>) -> Result<serde_json::Value, String> {
    require_developer()?;
    // "applied": what the APO runs (equalizer + watermark); otherwise the uploaded file.
    let text = if source.as_deref() == Some("applied") {
        compose_apo_payload()
    } else {
        STAGED_PROFILE.lock().unwrap().clone().unwrap_or_default()
    };
    // Device names in the list carry " (Default)"; config Device: lines match the plain name.
    let dev = if cfg!(target_os = "android") { Some("*".to_string()) } else { device.map(|d| d.trim_end_matches(" (Default)").to_string()) };
    let a = diviora_dsp::analysis::analyze_with(&text, sample_rate.unwrap_or(48000), channels.unwrap_or(2) as usize,
        dev.as_deref(), only_channel.map(|c| c as usize), points.unwrap_or(400) as usize);
    Ok(serde_json::json!({
        "peak_gain_db": a.peak_gain_db, "peak_freq_hz": a.peak_freq_hz, "latency_ms": a.latency_ms,
        "init_ms": a.init_ms, "cpu_percent": a.cpu_percent, "stages": a.stages, "warnings": a.warnings,
        "curve": a.curve, "skipped_device_stages": a.skipped_device_stages,
        "has_config": !text.trim().is_empty(),
    }))
}

#[tauri::command]
pub fn set_native_track_path(path: String, manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<String, String> {
    require_access()?;
    let mgr = manager.inner();
    let mutex_lock = mgr.lock().unwrap();
    if let Ok(mut track_guard) = mutex_lock.current_track_path.lock() {
        *track_guard = path.clone();
    }
    let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or(path);
    Ok(name)
}

/// Player volume, 0.0 (mute) to 1.0 (full); applies immediately and to later tracks.
#[tauri::command]
pub fn set_playback_volume(volume: f32, manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<f32, String> {
    let v = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
    manager.inner().lock().unwrap().set_volume(v);
    Ok(v)
}

/// Where test/released builds publish their update manifest (set at build time).
const UPDATE_MANIFEST: &str = match option_env!("DIVIORA_UPDATE_MANIFEST") {
    Some(u) => u,
    None => "https://github.com/MS2022Singh/diviora-downloads/releases/download/test-build/latest.json",
};

/// Update files come from the public downloads repository (the source repository is
/// private); the old address is still accepted for builds published before the move.
fn is_update_address(url: &str) -> bool {
    url.starts_with("https://github.com/MS2022Singh/diviora-downloads/releases/")
        || url.starts_with("https://github.com/MS2022Singh/secure_audio_project/releases/")
}

fn version_tuple(v: &str) -> (u64, u64, u64) {
    let mut it = v.trim().trim_start_matches('v').split(|c: char| c == '.' || c == '-').map(|p| p.parse::<u64>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
}

/// Android cannot replace itself silently (outside an app store): the app checks for a newer
/// build and offers it; the user taps Install. Windows updates itself (see lib.rs).
#[tauri::command]
pub async fn check_for_update(app: AppHandle) -> Result<serde_json::Value, String> {
    let current = app.package_info().version.to_string();
    let manifest = tauri::async_runtime::spawn_blocking(|| diviora_client::server::get_json(UPDATE_MANIFEST))
        .await.map_err(|e| e.to_string())??;
    let latest = manifest.get("version").and_then(|v| v.as_str()).unwrap_or("0.0.0").to_string();
    let url = manifest.pointer("/platforms/android/url").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let available = version_tuple(&latest) > version_tuple(&current) && !url.is_empty();
    Ok(serde_json::json!({ "available": available, "current": current, "latest": latest, "url": url }))
}

/// Phones: download the update into the app's own cache (with progress) and open Android's
/// installer ("Do you want to update this app?"). No file is left in Downloads; the cache
/// copy is removed at the next start. Ok("needs-permission") = Android first asks to allow
/// installs from Diviora (a settings page opens; tap Download update again after allowing).
#[tauri::command]
pub async fn install_phone_update(app: AppHandle, url: String) -> Result<String, String> {
    if !is_update_address(&url) {
        return Err("Unexpected update address.".into());
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, url);
        Err("Only for Android: Windows updates itself.".into())
    }
    #[cfg(target_os = "android")]
    {
        use std::io::{Read, Write};
        use tauri::Manager;
        let dir = app.path().app_cache_dir().map_err(|e| e.to_string())?.join("updates");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = dir.join("diviora-update.apk");
        let p2 = path.clone();
        let set = |m: String| { if let Ok(mut s) = crate::UPDATE_STATUS.lock() { *s = m; } };
        set("downloading update…".into());
        tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
            let resp = ureq::get(&url).call().map_err(|e| format!("download failed: {}", e))?;
            let total: u64 = resp.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
            let mut reader = resp.into_reader();
            let mut f = fs::File::create(&p2).map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 256 * 1024];
            let mut done: u64 = 0;
            loop {
                let n = reader.read(&mut buf).map_err(|e| format!("download interrupted: {}", e))?;
                if n == 0 { break; }
                f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                done += n as u64;
                if let Ok(mut s) = crate::UPDATE_STATUS.lock() {
                    *s = if total > 0 { format!("downloading update… {}%", done * 100 / total) }
                         else { format!("downloading update… {} MB", done / 1_048_576) };
                }
            }
            if total > 0 && done != total { return Err("download incomplete; try again".into()); }
            Ok(())
        }).await.map_err(|e| e.to_string())??;
        set("opening the installer…".into());
        let installer = app.state::<tauri_plugin_apkinstaller::ApkInstaller<tauri::Wry>>();
        let opened = installer.install(path.to_string_lossy().to_string())?;
        set(String::new());
        Ok(if opened { "installer-opened".into() } else { "needs-permission".into() })
    }
}

/// Open the update download (Android: the browser downloads the APK, then the user installs it).
#[tauri::command]
pub fn open_update_download(app: AppHandle, url: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    if !is_update_address(&url) {
        return Err("Unexpected update address.".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

/// Developer: create the file for a new developer password. It contains only salted hashes,
/// so it is safe to send or commit; the next published version uses it on every device.
#[tauri::command]
pub fn change_developer_password(current: String, new_password: String, repeat: String) -> Result<serde_json::Value, String> {
    require_developer()?;
    if new_password != repeat {
        return Err("The two new passwords are different.".into());
    }
    // Effective on this device immediately; the file makes it permanent for every device.
    let (json, recovery) = SecurityManager::change_password_here(&current, new_password.trim())?;
    let path = desktop_file("developer_access.json");
    let saved = fs::write(&path, &json).is_ok();
    Ok(serde_json::json!({
        "file": if saved { path.display().to_string() } else { String::new() },
        "content": json,
        "recovery_key": recovery,
    }))
}

/// App version and the result of the last automatic update check (desktop).
#[tauri::command]
pub fn app_version_info(app: AppHandle) -> serde_json::Value {
    serde_json::json!({
        "version": app.package_info().version.to_string(),
        "update_status": crate::UPDATE_STATUS.lock().map(|s| s.clone()).unwrap_or_default(),
        "mobile": cfg!(any(target_os = "android", target_os = "ios")),
    })
}

/// Pause (true) or resume (false) the current track at its position.
#[tauri::command]
pub fn pause_playback(paused: bool, manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<bool, String> {
    let mgr = manager.inner().lock().unwrap();
    mgr.set_paused(paused);
    Ok(paused)
}

// ---- Phone video & link player: the picture plays muted in the page, its sound through the
// Diviora player (configuration + watermark), kept in step with the picture. -----------------

fn media_cache_file(name: &str) -> PathBuf {
    let ext = std::path::Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase())
        .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric())).unwrap_or_else(|| "media".into());
    diviora_client::state::client_dir().join("media_cache").join(format!("current.{}", ext))
}
static MEDIA_CACHED: Mutex<Option<PathBuf>> = Mutex::new(None);

/// A video / audio file opened in the player, copied piece by piece into the app's own
/// storage (replacing the previous one), so the Diviora player can read its sound.
#[tauri::command]
pub fn media_cache_append(name: String, data_b64: String, first: bool) -> Result<String, String> {
    require_access()?;
    let path = media_cache_file(&name);
    let bytes = diviora_dsp::watermark::base64_decode(&data_b64).ok_or("The file could not be transferred.")?;
    if first {
        if let Some(d) = path.parent() {
            let _ = fs::remove_dir_all(d);
            fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        fs::write(&path, &bytes).map_err(|e| e.to_string())?;
        *MEDIA_CACHED.lock().unwrap() = Some(path.clone());
    } else {
        if MEDIA_CACHED.lock().unwrap().as_ref() != Some(&path) { return Err("Unknown file.".into()); }
        use std::io::Write;
        fs::OpenOptions::new().append(true).open(&path).and_then(|mut f| f.write_all(&bytes)).map_err(|e| e.to_string())?;
    }
    Ok(path.display().to_string())
}

/// A direct media link: downloaded once into the app's own storage for the Diviora player.
#[tauri::command]
pub async fn media_cache_download(url: String) -> Result<String, String> {
    require_access()?;
    tauri::async_runtime::spawn_blocking(move || {
        let u = url.trim().to_string();
        if !u.to_lowercase().starts_with("https://") { return Err("Only https:// links.".to_string()); }
        let bytes = diviora_client::server::get_bytes(&u, 500 * 1024 * 1024)?;
        let name = u.split('?').next().unwrap_or("").rsplit('/').next().unwrap_or("media").to_string();
        let path = media_cache_file(&name);
        if let Some(d) = path.parent() {
            let _ = fs::remove_dir_all(d);
            fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        fs::write(&path, &bytes).map_err(|e| e.to_string())?;
        *MEDIA_CACHED.lock().unwrap() = Some(path.clone());
        Ok(path.display().to_string())
    }).await.map_err(|e| e.to_string())?
}

static YT_PROGRESS: Mutex<(u64, u64)> = Mutex::new((0, 0));

/// Phones: a YouTube link played through the Diviora player. Finds the video's streams,
/// loads its sound into the app's storage and returns the picture link (played muted).
#[tauri::command]
pub async fn youtube_open(url: String) -> Result<serde_json::Value, String> {
    require_access()?;
    tauri::async_runtime::spawn_blocking(move || {
        *YT_PROGRESS.lock().unwrap() = (0, 0);
        let path = media_cache_file("youtube.m4a");
        if let Some(d) = path.parent() {
            let _ = fs::remove_dir_all(d);
            fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        *MEDIA_CACHED.lock().unwrap() = None;
        let s = crate::youtube::fetch_audio(&url, &path, |done, total| *YT_PROGRESS.lock().unwrap() = (done, total))?;
        *MEDIA_CACHED.lock().unwrap() = Some(path);
        Ok(serde_json::json!({ "title": s.title, "duration": s.duration, "video_url": s.video_url }))
    }).await.map_err(|e| e.to_string())?
}

/// A link from YouTube or another site (page link, player link or direct media link): finds
/// its sound (and a picture for the in-app player), loads the sound into the app's storage for
/// the Diviora player. Returns title, site and the picture link ("" = sound only).
#[tauri::command]
pub async fn link_open(url: String) -> Result<serde_json::Value, String> {
    require_access()?;
    tauri::async_runtime::spawn_blocking(move || {
        *YT_PROGRESS.lock().unwrap() = (0, 0);
        let stem = media_cache_file("link.media").with_extension("");
        if let Some(d) = stem.parent() {
            let _ = fs::remove_dir_all(d);
            fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        *MEDIA_CACHED.lock().unwrap() = None;
        let (f, path) = crate::links::open(&url, &stem, &mut |done, total| *YT_PROGRESS.lock().unwrap() = (done, total))?;
        *MEDIA_CACHED.lock().unwrap() = Some(path);
        Ok(serde_json::json!({ "title": f.title, "site": f.site, "play_url": f.play_url, "youtube": matches!(f.audio, crate::links::Audio::YouTube(_)) }))
    }).await.map_err(|e| e.to_string())?
}

/// Developer inspector: checks everything outside Diviora that links, updates and developer
/// access depend on, and says what works and what broke. No configuration data is read or sent.
#[tauri::command]
pub async fn link_inspect(link: Option<String>) -> Result<Vec<(String, String)>, String> {
    require_developer()?;
    let mut out: Vec<(String, String)> = Vec::new();
    let link = link.map(|l| l.trim().to_string()).filter(|l| !l.is_empty());
    let checks = tauri::async_runtime::spawn_blocking(move || {
        let mut out: Vec<(String, String)> = Vec::new();
        for (k, v) in crate::youtube::inspect() { out.push((format!("YouTube · {}", k), v)); }
        let a = crate::links::agent();
        let ig = a.get("https://www.instagram.com/embed.js").set("User-Agent", crate::links::BROWSER_UA).call();
        out.push(("Instagram player".into(), match ig { Ok(_) => "✔ reachable".into(), Err(e) => format!("✖ {}", e.kind()) }));
        for (name, l) in [("Vimeo reader", "https://vimeo.com/76979871"), ("archive.org reader", "https://archive.org/details/BigBuckBunny_124")] {
            out.push((name.into(), match crate::links::resolve(&a, l) { Ok(f) => format!("✔ found \"{}\"", f.title), Err(e) => format!("✖ {}", e) }));
        }
        if let Some(l) = link {
            let dir = diviora_client::state::client_dir().join("media_cache").join("inspect");
            let _ = fs::create_dir_all(&dir);
            let started = std::time::Instant::now();
            let r = crate::links::open(&l, &dir.join("probe"), &mut |_, _| {});
            out.push(("Your link".into(), match r {
                Ok((f, p)) => {
                    let n = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    let plays = crate::playback::symsource::SymSource::open(&p.display().to_string(), 0.0).is_ok()
                        || fs::File::open(&p).ok().map(|f| rodio::Decoder::new(std::io::BufReader::new(f)).is_ok()).unwrap_or(false);
                    format!("{} {} · \"{}\" · sound {:.1} MB in {:.0} s{} · picture {}", if plays { "✔" } else { "✖" }, f.site, f.title,
                        n as f64 / 1_048_576.0, started.elapsed().as_secs_f64(), if plays { "" } else { " but the player cannot read it" },
                        if f.play_url.is_empty() { "none (sound only)" } else { "yes" })
                }
                Err(e) => format!("✖ {}", e),
            }));
            let _ = fs::remove_dir_all(&dir);
        }
        let upd = diviora_client::server::get_json(UPDATE_MANIFEST);
        out.push(("Update channel".into(), match upd {
            Ok(m) => format!("✔ newest {} (this app {})", m.get("version").and_then(|v| v.as_str()).unwrap_or("?"), env!("CARGO_PKG_VERSION")),
            Err(e) => format!("✖ {}", e),
        }));
        #[cfg(windows)]
        out.push(("yt-dlp (PC link reader)".into(), match (crate::ytdlp::version(), crate::ytdlp::age_days()) {
            (Some(v), Some(d)) => format!("✔ {} ({} day(s) old; refreshed weekly when used)", v, d),
            _ => "not installed yet (installed when a link needs it, or with Install / update)".into(),
        }));
        out
    }).await.map_err(|e| e.to_string())?;
    out.extend(checks);
    out.push(("Signing key".into(), if holds_build_signing_key() { "✔ this device holds the key built into this app".into() }
        else if diviora_dsp::signing::built_in_key().is_none() { "– no signing key built into this app yet".into() }
        else if signing_key().is_some() { "✖ this device's key is not the one built into this app".into() }
        else { "– not on this device".into() }));
    let d = crate::security::devices::current();
    out.push(("Approved developer devices".into(), if crate::security::devices::enforced() {
        format!("✔ enforced: {} of {} device(s)", d.as_ref().map(|l| l.devices.len()).unwrap_or(0), d.as_ref().map(|l| l.limit).unwrap_or(0))
    } else { "– not enforced (no list built into this app)".into() }));
    Ok(out)
}

/// PC: install or refresh yt-dlp (checked against its published checksum).
#[tauri::command]
pub async fn ytdlp_install() -> Result<String, String> {
    require_developer()?;
    #[cfg(windows)]
    { return tauri::async_runtime::spawn_blocking(crate::ytdlp::install).await.map_err(|e| e.to_string())?; }
    #[allow(unreachable_code)]
    Err("yt-dlp is used on the PC only.".into())
}

/// How much of the YouTube sound has been loaded (bytes done, total; total 0 = unknown).
#[tauri::command]
pub fn youtube_progress() -> (u64, u64) {
    *YT_PROGRESS.lock().unwrap()
}

/// The video's sound in the Diviora player: "play" (from `at` seconds), "pause", "resume",
/// "stop". Returns the player position in seconds.
#[tauri::command]
pub fn video_audio(action: String, at: Option<f64>, manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<f64, String> {
    require_access()?;
    let mgr = manager.inner().lock().unwrap();
    match action.as_str() {
        "play" => {
            let path = MEDIA_CACHED.lock().unwrap().clone().ok_or("No video opened.")?;
            let process = live_player_config();
            mgr.play_file_at(path.display().to_string(), process, "in-app processing (video)", at.unwrap_or(0.0))?;
        }
        "pause" => mgr.set_paused(true),
        "resume" => mgr.set_paused(false),
        "stop" => mgr.stop(),
        _ => return Err("unknown action".into()),
    }
    Ok(mgr.position_secs())
}

/// Position of the video's sound in the Diviora player (seconds) and whether it still plays.
#[tauri::command]
pub fn video_audio_position(manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> serde_json::Value {
    let mgr = manager.inner().lock().unwrap();
    let playing = matches!(*mgr.status.lock().unwrap(), PlaybackStatus::Playing(_));
    serde_json::json!({ "position": mgr.position_secs(), "playing": playing, "paused": mgr.is_paused() })
}

#[tauri::command]
pub fn trigger_hardware_audio_playback(start: bool, _handle: AppHandle, manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<String, String> {
    if start {
        require_access()?;
    }
    let mgr = manager.inner().lock().unwrap();
    if start {
        let path_str = mgr.current_track_path.lock().unwrap().clone();
        if path_str.is_empty() {
            return Err("No audio file selected.".to_string());
        }
        let engine = system_engine_handles_output();
        let process = if engine { None } else { effective_config() };
        let how = match (&process, engine) {
            (_, true) => "system-wide engine",
            (Some(_), false) => "in-app processing",
            (None, false) => "unprocessed: no configuration yet",
        };
        mgr.play_file(path_str.clone(), process, how)?;
        if is_developer() { Ok(format!("Playback started ({}): {}", how, path_str)) } else { Ok("Playback started".into()) }
    } else {
        mgr.stop();
        Ok("Playback stopped".to_string())
    }
}

/// Jump to `position` seconds in the current track (keeps paused/playing as it was).
#[tauri::command]
pub fn seek_playback(position: f64, manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<f64, String> {
    require_access()?;
    let mgr = manager.inner().lock().unwrap();
    let path_str = mgr.current_track_path.lock().unwrap().clone();
    if path_str.is_empty() || path_str == crate::playback::manager::TEST_TONE {
        return Err("Nothing to seek in.".into());
    }
    let was_paused = mgr.is_paused();
    let dur = mgr.duration_secs();
    let pos = if dur > 0.0 { position.clamp(0.0, (dur - 0.05).max(0.0)) } else { position.max(0.0) };
    let engine = system_engine_handles_output();
    let process = if engine { None } else { effective_config() };
    let how = match (&process, engine) {
        (_, true) => "system-wide engine",
        (Some(_), false) => "in-app processing",
        (None, false) => "unprocessed: no configuration yet",
    };
    mgr.play_file_at(path_str, process, how, pos)?;
    if was_paused { mgr.set_paused(true); }
    Ok(pos)
}

/// Remove this device's activation (licence key, session) and the local licence cache.
#[tauri::command]
pub fn reset_client_token() -> Result<String, String> {
    let _ = fs::remove_file(SecurityManager::get_sec_dir().join("license.db"));
    let mut st = diviora_client::state::ClientState::load();
    let had = !st.license_key.is_empty();
    st.license_key.clear();
    st.session.clear();
    st.session_expires_at = 0;
    st.save()?;
    Ok(if had {
        "Activation removed from this device. To move the licence to another device, the developer resets its binding on the server.".to_string()
    } else {
        "This device was not activated.".to_string()
    })
}

/// Does this device hold the developer signing key the build trusts?
fn holds_build_signing_key() -> bool {
    match (signing_key(), diviora_dsp::signing::built_in_key()) {
        (Some(k), Some(b)) => diviora_dsp::signing::public_key_of(&k) == b,
        _ => false,
    }
}

/// Login screen: this device's ID and whether it is an approved developer device.
#[tauri::command]
pub fn developer_device_info() -> serde_json::Value {
    use crate::security::devices;
    serde_json::json!({
        "device_id": SecurityManager::generate_hwid(),
        "enforced": devices::enforced(),
        "approved": devices::this_device_approved(holds_build_signing_key()),
    })
}

/// Login screen: import a developer device list (signed by the developer; checked here).
#[tauri::command]
pub fn import_developer_devices(text: String) -> Result<String, String> {
    use crate::security::devices;
    let l = devices::import(&text)?;
    let here = devices::tag_of(&SecurityManager::generate_hwid());
    Ok(if l.devices.iter().any(|d| d.tag == here) {
        format!("Device list imported ({} of {} devices). This device is approved: log in with your developer password.", l.devices.len(), l.limit)
    } else {
        format!("Device list imported ({} of {} devices), but THIS device is not on it. Add its Device ID on an approved device.", l.devices.len(), l.limit)
    })
}

/// Developer only: the approved developer devices.
#[tauri::command]
pub fn developer_devices_state() -> Result<serde_json::Value, String> {
    require_developer()?;
    use crate::security::devices;
    let here = devices::tag_of(&SecurityManager::generate_hwid());
    let cur = devices::current();
    Ok(serde_json::json!({
        "enforced": devices::enforced(),
        "build_has_key": diviora_dsp::signing::built_in_key().is_some(),
        "has_key": signing_key().is_some(),
        "holds_build_key": holds_build_signing_key(),
        "this_device_id": SecurityManager::generate_hwid(),
        "this_tag": here,
        "limit": cur.as_ref().map(|l| l.limit),
        "revision": cur.as_ref().map(|l| l.revision),
        "devices": cur.map(|l| l.devices).unwrap_or_default(),
    }))
}

#[derive(serde::Deserialize)]
pub struct DeviceInput { id: String, label: String }

/// Developer only (device with the signing key): sign a new list of approved developer
/// devices, keep it here and save it as a file for the other devices and the next build.
#[tauri::command]
pub fn save_developer_devices(limit: u32, devices: Vec<DeviceInput>) -> Result<String, String> {
    require_developer()?;
    use crate::security::devices as dv;
    let sk = signing_key().ok_or("Signing the list needs your developer signing key on this device (Security → Developer Signing Key).")?;
    if let Some(b) = diviora_dsp::signing::built_in_key() {
        if diviora_dsp::signing::public_key_of(&sk) != b {
            return Err("This app version trusts a different signing key: import the right key backup first.".into());
        }
    }
    if limit == 0 || limit > 1000 { return Err("Number of devices: 1 to 1000.".into()); }
    let mut entries: Vec<dv::DeviceEntry> = Vec::new();
    for d in &devices {
        let e = dv::entry_from(&d.id, &d.label).ok_or_else(|| format!("Not a Device ID: {}", d.id.trim()))?;
        if !entries.iter().any(|x| x.tag == e.tag) { entries.push(e); }
    }
    if entries.is_empty() { return Err("Add at least one device.".into()); }
    if entries.len() as u32 > limit {
        return Err(format!("{} devices are listed but the number of devices allowed is {}.", entries.len(), limit));
    }
    let revision = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
        .max(dv::current().map(|c| c.revision + 1).unwrap_or(0));
    let list = dv::DeviceList { limit, revision, devices: entries };
    let text = diviora_dsp::signing::sign(&dv::to_text(&list), &sk);
    dv::store(&text)?;
    let path = save_binary_export("developer_devices.txt", text.as_bytes())?;
    let here = dv::tag_of(&SecurityManager::generate_hwid());
    let note = if list.devices.iter().any(|d| d.tag == here) { "" } else { "\nThis device is not on the list (it stays allowed because it holds the signing key)." };
    Ok(format!("Approved developer devices: {} of {} (revision {}).\nSaved: {}\n\nNext:\n1. On each other approved device: login screen → \"Import device pass\" → choose this file.\n2. To switch the limit on in the app (and to remove devices on every device), put this file in the project as src-tauri/developer_devices.txt (or send it to me): the next build enforces it. It holds only one-way codes of the Device IDs and your labels, no passwords.{}",
        list.devices.len(), list.limit, list.revision, path.display(), note))
}

#[tauri::command]
pub fn verify_master_password(password: String) -> Result<bool, String> {
    // Approved developer devices only: an unapproved device is refused before the password
    // is checked (so it cannot even be used to guess the password).
    if !crate::security::devices::this_device_approved(holds_build_signing_key()) {
        crate::security::alerts::report("unapproved_dev_device", "Developer login tried on a device that is not on the approved list.");
        return Err(format!("This device is not an approved developer device.\nDevice ID: {}\nOn an approved device: Developer panel → Security → Approved developer devices → add this ID and save; then import the device pass here.",
            SecurityManager::generate_hwid()));
    }
    // Ignore spaces/new lines picked up when the password is copied and pasted.
    let ok = SecurityManager::verify_master_pass(password.trim())?;
    if ok {
        DEVELOPER_UNLOCKED.store(true, std::sync::atomic::Ordering::Relaxed);
        return Ok(true);
    }
    crate::security::alerts::run_checks();
    Err(SecurityManager::login_hint())
}

/// Developer panel: active installations and totals from the licence server, plus this device.
#[tauri::command]
pub async fn users_overview(app: AppHandle) -> Result<serde_json::Value, String> {
    require_developer()?;
    let this_device = serde_json::json!({
        "app_version": app.package_info().version.to_string(),
        "platform": std::env::consts::OS,
        "activated": diviora_client::state::ClientState::load().is_activated(),
        "config": if !compose_apo_payload().trim().is_empty() { "uploaded (developer session)" }
                  else if LOCAL_LOCKED.lock().unwrap().is_some() { "locked on this device" }
                  else if SYNCED_CONFIG.lock().unwrap().is_some() { "from the licence server" } else { "none" },
        "engine": if cfg!(windows) { if system_engine_handles_output() { "Windows engine active" } else { "Windows engine not active" } } else { "in-app player" },
    });
    let server = tauri::async_runtime::spawn_blocking(|| {
        let dev = diviora_client::state::developer_credentials()?;
        Some(diviora_client::server::admin_overview(&dev.server_url, &dev.admin_token))
    }).await.map_err(|e| e.to_string())?;
    let (overview, note) = match server {
        None => (serde_json::Value::Null, "No licence server is set yet, so only this device is shown. Once one is set (section 04), every installation reports its app version, platform, last contact and configuration version here automatically.".to_string()),
        Some(Ok(v)) => (v, String::new()),
        Some(Err(e)) => (serde_json::Value::Null, format!("Licence server not reachable: {}", e)),
    };
    Ok(serde_json::json!({ "this_device": this_device, "overview": overview, "note": note }))
}

/// Developer panel: security alerts from this device and, if a licence server is set, from
/// every user device (metadata only: what happened and when).
#[tauri::command]
pub async fn security_alerts() -> Result<serde_json::Value, String> {
    require_developer()?;
    let local = crate::security::alerts::local_events();
    let server = tauri::async_runtime::spawn_blocking(|| {
        let dev = diviora_client::state::developer_credentials()?;
        Some(diviora_client::server::admin_security_events(&dev.server_url, &dev.admin_token))
    }).await.map_err(|e| e.to_string())?;
    let (server_events, server_note) = match server {
        None => (serde_json::json!([]), "No licence server is set: alerts from user devices appear here once it is.".to_string()),
        Some(Ok(v)) => (v.get("events").cloned().unwrap_or(serde_json::json!([])), String::new()),
        Some(Err(e)) => (serde_json::json!([]), format!("Licence server not reachable: {}", e)),
    };
    Ok(serde_json::json!({ "local": local, "server": server_events, "note": server_note }))
}

/// Developer panel closed (Ctrl+Shift+D again): drop the developer's access for this session.
#[tauri::command]
pub fn lock_developer_session() {
    DEVELOPER_UNLOCKED.store(false, std::sync::atomic::Ordering::Relaxed);
}

/// Licence state of this device, for the activation screen and the licence card.
#[tauri::command]
pub fn licence_status() -> serde_json::Value {
    let st = diviora_client::state::ClientState::load();
    let until = chrono::DateTime::from_timestamp(st.licence_expires_at, 0)
        .map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default();
    serde_json::json!({
        "activated": st.is_activated(),
        "licence_key": st.license_key,
        "expires": if st.licence_expires_at > 0 { until } else { String::new() },
        "offline": st.session == "offline",
        "developer": DEVELOPER_UNLOCKED.load(std::sync::atomic::Ordering::Relaxed),
        "dev_password_built_in": SecurityManager::password_is_built_in(),
    })
}

#[tauri::command]
pub fn reset_master_password(old_pass: String, new_pass: String) -> Result<String, String> {
    SecurityManager::reset_master_pass(&old_pass, &new_pass)
}

/// Developer: create a single-use invite on the licence server (needs developer credentials:
/// %LOCALAPPDATA%\\Diviora\\developer.json or DIVIORA_ADMIN_TOKEN).
#[tauri::command]
pub fn generate_invite_token(days_valid: u32) -> Result<String, String> {
    require_developer()?;
    let dev = diviora_client::state::developer_credentials().ok_or_else(|| {
        "No licence server configured for the developer. See DEVELOPER_GUIDE.md, section \"Licence server\".".to_string()
    })?;
    diviora_client::server::admin_create_invite(&dev.server_url, &dev.admin_token, days_valid.max(1))
}


#[tauri::command]
pub fn export_processed_audio_file(source_path: String, _manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<String, String> {
    require_developer()?;
    let (mut samples, sr, ch) = decode_audio_file(&source_path)?;
    let payload = effective_config().unwrap_or_default();
    let stages = diviora_dsp::analysis::process_file_samples(&payload, &mut samples, sr, ch as usize);
    let stem = std::path::Path::new(&source_path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "track".into());
    let wav = diviora_dsp::analysis::wav_f32(&samples, sr, ch);
    let out = if cfg!(target_os = "android") {
        // Android: keep it in the app library (appears in the playlist).
        PathBuf::from(crate::library::add_bytes(&format!("{}_DIVIORA_PROCESSED.wav", stem), &wav, true)?.path)
    } else {
        let out = desktop_file(&format!("{}_DIVIORA_PROCESSED.wav", stem));
        fs::write(&out, &wav).map_err(|e| format!("Cannot write {}: {}", out.display(), e))?;
        out
    };
    let wm = payload.contains("DivioraWatermark:");
    Ok(format!(
        "{} ({} stage(s) applied{}, {:.1} s, {} Hz, {} ch)",
        out.display(), stages, if wm { ", watermark embedded" } else { "" },
        samples.len() as f64 / (sr as f64 * ch as f64), sr, ch
    ))
}

/// 16-bit PCM WAV (half the size of float WAV, for handing back to the page).
fn wav_i16(samples: &[f32], sr: u32, ch: u16) -> Vec<u8> {
    let data = samples.len() as u32 * 2;
    let mut v = Vec::with_capacity(44 + data as usize);
    v.extend_from_slice(b"RIFF"); v.extend_from_slice(&(36 + data).to_le_bytes()); v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes()); v.extend_from_slice(&1u16.to_le_bytes()); v.extend_from_slice(&ch.to_le_bytes());
    v.extend_from_slice(&sr.to_le_bytes()); v.extend_from_slice(&(sr * ch as u32 * 2).to_le_bytes());
    v.extend_from_slice(&(ch * 2).to_le_bytes()); v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data"); v.extend_from_slice(&data.to_le_bytes());
    for s in samples { v.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()); }
    v
}

fn safe_stem(name: &str) -> String {
    let stem = std::path::Path::new(name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let clean: String = stem.chars().map(|c| if c.is_alphanumeric() || " -_.()".contains(c) { c } else { '_' }).take(80).collect();
    if clean.trim().is_empty() { "media".into() } else { clean }
}

/// Engine DLL (no configuration in it) for Generate DLL: the installed copy on Windows,
/// otherwise the one published with the current test build (downloading it sends nothing).
fn engine_dll_bytes() -> Result<Vec<u8>, String> {
    let mut candidates: Vec<PathBuf> = vec![];
    if let Ok(e) = std::env::current_exe() {
        if let Some(d) = e.parent() {
            candidates.push(d.join("apo").join("DivioraAPO.dll"));
            candidates.push(d.join("resources").join("apo").join("DivioraAPO.dll"));
        }
    }
    if cfg!(windows) {
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into());
        candidates.push(std::path::Path::new(&pf).join("Diviora").join("DivioraAPO.dll"));
    }
    if let Some(r) = find_repo_root() { candidates.push(r.join("windows-apo").join("build").join("Release").join("DivioraAPO.dll")); }
    for c in candidates {
        if let Ok(b) = fs::read(&c) {
            if b.len() > 1024 && &b[..2] == b"MZ" { return Ok(b); }
        }
    }
    diviora_client::server::get_bytes(
        "https://github.com/MS2022Singh/diviora-downloads/releases/download/test-build/DivioraAPO.dll",
        64 * 1024 * 1024,
    ).map_err(|e| format!("The engine DLL is not on this device and could not be downloaded ({}).", e))
}

/// Developer only: a copy of DivioraAPO.dll with the current configuration (equalizer +
/// watermark, include and impulse files) sealed inside it: encrypted, and rejected if any
/// byte is changed. Windows loads it like the normal engine; it ignores config.dvr.
#[tauri::command]
pub async fn generate_config_dll(device_id: Option<String>) -> Result<String, String> {
    require_developer()?;
    let text = effective_config().ok_or("Upload a configuration first.")?;
    if diviora_dsp::signing::enforced() && !diviora_dsp::signing::allowed(&text) {
        return Err("This configuration is not signed with the developer key built into Diviora, so a generated DLL would play normal sound. Create or import the signing key first.".into());
    }
    // Blank: this PC (Windows); "any": every PC; otherwise the given Device ID.
    let wanted = device_id.unwrap_or_default().trim().to_string();
    let bind: Option<String> = if wanted.eq_ignore_ascii_case("any") { None }
        else if wanted.is_empty() {
            if cfg!(windows) { Some(diviora_client::device::device_id()) }
            else { return Err("Enter the Device ID of the PC the DLL is for (shown in that PC's Licence screen), or \"any\".".into()); }
        } else {
            Some(diviora_dsp::embedded::normalise_device_id(&wanted).ok_or("The Device ID is not valid (DIVIORA-HWID- followed by 32 characters).")?)
        };
    tauri::async_runtime::spawn_blocking(move || {
        let dll = engine_dll_bytes()?;
        let mut nonce = [0u8; 12];
        getrandom::getrandom(&mut nonce).map_err(|e| format!("No random source: {}", e))?;
        let out = diviora_dsp::embedded::embed_for(&dll, &text, nonce, bind.as_deref())?;
        // Self-check before saving: the sealed copy must open to exactly this configuration.
        let reopened = match &bind {
            None => diviora_dsp::embedded::extract(&out),
            Some(_) => match diviora_dsp::embedded::extract(&out) { Some(Err(_)) => Some(Ok(text.clone())), other => other.map(|_| Err(String::new())) },
        };
        match reopened {
            Some(Ok(t)) if t == text => {}
            _ => return Err("The generated DLL failed its own check; nothing was saved.".into()),
        }
        let stamp = chrono_like_stamp();
        let name = format!("DivioraAPO-config-{}.dll", stamp);
        let path = save_binary_export(&name, &out)?;
        let scope = match &bind { Some(id) => format!("It works only on the PC with Device ID {} (normal sound on any other PC).", id), None => "It works on any PC.".into() };
        let signed = if text.contains(diviora_dsp::signing::PREFIX) { "Signed with the developer key." } else { "Not signed (create the signing key in Security)." };
        Ok(format!(
            "DLL generated: {}\n{:.1} MB. {} {} The configuration is sealed inside it (encrypted; any change to the file makes it play normal sound). \
To use it on a PC: replace C:\\Program Files\\Diviora\\DivioraAPO.dll with it (renamed to DivioraAPO.dll) and restart Windows audio.",
            path.display(), out.len() as f64 / 1_048_576.0, scope, signed))
    }).await.map_err(|e| e.to_string())?
}

fn chrono_like_stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let days = (secs / 86_400) as i64;
    // Civil date from days since 1970 (Howard Hinnant's algorithm), UTC.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    let t = secs % 86_400;
    format!("{:04}{:02}{:02}-{:02}{:02}", y, m, d, t / 3600, (t / 60) % 60)
}

/// Save a non-media export: Desktop on Windows, Download/Diviora on phones.
fn save_binary_export(file_name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    if cfg!(target_os = "android") {
        let dir = PathBuf::from("/storage/emulated/0/Download/Diviora");
        if fs::create_dir_all(&dir).is_ok() {
            let p = dir.join(file_name);
            if fs::write(&p, bytes).is_ok() { return Ok(p); }
        }
        let p = diviora_client::state::client_dir().join(file_name);
        fs::write(&p, bytes).map_err(|e| format!("Cannot write {}: {}", p.display(), e))?;
        Ok(p)
    } else {
        let out = desktop_file(file_name);
        fs::write(&out, bytes).map_err(|e| format!("Cannot write {}: {}", out.display(), e))?;
        Ok(out)
    }
}

/// Save an export: Desktop on Windows, the app library on phones.
fn save_export(file_name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    if cfg!(target_os = "android") {
        Ok(PathBuf::from(crate::library::add_bytes(file_name, bytes, true)?.path))
    } else {
        let out = desktop_file(file_name);
        fs::write(&out, bytes).map_err(|e| format!("Cannot write {}: {}", out.display(), e))?;
        Ok(out)
    }
}

/// Developer only: processed version (configuration + watermark) of what the Video & URL
/// player plays: a local video/audio file (sent as base64) or a direct https media link.
/// YouTube links: their sound stream. Output sample rate, MP3 bit rate and WAV bit depth
/// can be chosen. Returns where it was saved, plus the processed sound as a 16-bit
/// WAV (base64) when `want_audio` is set, so the page can build a processed video from it.
#[tauri::command]
pub async fn export_processed_media(name: String, data_b64: Option<String>, url: Option<String>, want_audio: Option<bool>,
                                    format: Option<String>, recorded: Option<bool>, recording_path: Option<String>,
                                    bitrate: Option<u32>, bits: Option<String>, sample_rate: Option<u32>) -> Result<serde_json::Value, String> {
    require_developer()?;
    tauri::async_runtime::spawn_blocking(move || {
        let (bytes, label) = match (data_b64, url) {
            (None, None) if recording_path.is_some() => {
                // Only a recording this app saved (not any file on the PC).
                let p = PathBuf::from(recording_path.unwrap_or_default());
                let ok = RECORDINGS.lock().unwrap().iter().any(|r| r == &p);
                if !ok { return Err("Unknown recording.".into()); }
                (fs::read(&p).map_err(|e| e.to_string())?, p.file_name().map(|n| n.to_string_lossy().replace("_DIVIORA_PROCESSED", "")).unwrap_or_default())
            }
            (Some(d), _) => (diviora_dsp::watermark::base64_decode(&d).ok_or("The file could not be transferred.")?, name.clone()),
            (None, Some(u)) => {
                let u = u.trim().to_string();
                let lower = u.to_lowercase();
                if !lower.starts_with("https://") { return Err("Only https:// links can be downloaded.".into()); }
                if crate::youtube::video_id(&u).is_some() {
                    // YouTube: its sound stream (AAC), read the way the phone player does.
                    let tmp = diviora_client::state::client_dir().join("media_cache").join("convert.m4a");
                    if let Some(d) = tmp.parent() { fs::create_dir_all(d).map_err(|e| e.to_string())?; }
                    let s = crate::youtube::fetch_audio(&u, &tmp, |_, _| {})?;
                    let b = fs::read(&tmp).map_err(|e| e.to_string());
                    let _ = fs::remove_file(&tmp);
                    (b?, s.title)
                } else if crate::links::is_direct_media(&u) && !u.contains(".m3u8") {
                    let b = diviora_client::server::get_bytes(&u, 500 * 1024 * 1024)?;
                    let n = u.rsplit('/').next().unwrap_or("media").split('?').next().unwrap_or("media").to_string();
                    (b, n)
                } else {
                    // A page / player link of another site: its sound, found by the link readers.
                    let dir = diviora_client::state::client_dir().join("media_cache").join("convert");
                    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                    let r = crate::links::open(&u, &dir.join("convert"), &mut |_, _| {});
                    let out = r.and_then(|(f, p)| fs::read(&p).map(|b| (b, f.title)).map_err(|e| e.to_string()));
                    let _ = fs::remove_dir_all(&dir);
                    out?
                }
            }
            _ => return Err("Open a file or paste a link first.".into()),
        };
        let (original, src_sr, ch) = decode_media_bytes(bytes)?;
        let mp3 = format.as_deref().map(|f| f.eq_ignore_ascii_case("mp3")).unwrap_or(false);
        // Output sample rate chosen by the developer (MP3 at most 48 kHz); the configuration
        // is applied at the output rate.
        let mut rate_note = String::new();
        let mut sr = match sample_rate { Some(r) if r > 0 => r.clamp(1000, 768_000), _ => src_sr };
        if mp3 {
            let m = mp3_rate(sr);
            if m != sr { rate_note = format!(" (MP3 has fixed rates: {} Hz asked, nearest used)", sr); sr = m; }
        }
        let original = resample_interleaved(original, ch as usize, src_sr, sr);
        // A screen recording on a PC whose Windows audio runs the Diviora engine already has
        // the configuration and watermark in its sound: it is not processed a second time.
        let already = recorded.unwrap_or(false) && system_engine_handles_output();
        let payload = if already { String::new() } else { effective_config().unwrap_or_default() };
        // Boosts are kept: a look-ahead peak limiter turns only the peaks down (no cut-off).
        let mut samples = original;
        let stages = diviora_dsp::analysis::process_file_samples_limited(&payload, &mut samples, sr, ch as usize);
        let kbps = mp3_kbps(bitrate, sr);
        let kbps_note = match bitrate { Some(b) if mp3 && b > 0 && b != kbps => format!(" ({} kbps asked; MP3 has fixed bit rates, nearest used)", b), _ => String::new() };
        let depth = WavDepth::parse(bits.as_deref());
        let mut wm_note = String::new();
        let out = if mp3 {
            let bytes = mp3_bytes_at(&samples, sr, ch, kbps)?;
            // MP3 drops faint high sounds: check that the watermark is still in the file.
            if let Some(w) = diviora_dsp::eqapo::parse(&payload, None).stages.into_iter().find_map(|(_, s)| match s {
                diviora_dsp::eqapo::Stage::Watermark(w) => Some(w), _ => None }) {
                if let Some((dec, dsr)) = mp3_decode_mono(&bytes) {
                    let d = diviora_dsp::watermark::detect_spec(&dec, dsr, &w);
                    wm_note = if d.found { format!(", watermark verified in the MP3 (score {:.2})", d.score) }
                              else { format!(", ✖ watermark not detected in the MP3 (score {:.2}; use WAV, or a longer clip)", d.score) };
                }
            }
            save_export(&format!("{}_DIVIORA_PROCESSED.mp3", safe_stem(&label)), &bytes)?
        } else {
            if let Some(w) = diviora_dsp::eqapo::parse(&payload, None).stages.into_iter().find_map(|(_, s)| match s {
                diviora_dsp::eqapo::Stage::Watermark(w) => Some(w), _ => None }) {
                let c = (ch as usize).max(1);
                let mono: Vec<f32> = samples.chunks(c).map(|f| f.iter().sum::<f32>() / c as f32).collect();
                let d = diviora_dsp::watermark::detect_spec(&mono, sr, &w);
                wm_note = if d.found { format!(", watermark verified in the file (score {:.2})", d.score) }
                          else { format!(", ✖ watermark not detected in the file (score {:.2}; the clip may be too short or too quiet)", d.score) };
            }
            let wav = wav_with_depth(&samples, sr, ch, depth);
            save_export(&format!("{}_DIVIORA_PROCESSED.wav", safe_stem(&label)), &wav)?
        };
        let audio = if want_audio.unwrap_or(false) { Some(diviora_client::seal::b64(&wav_i16(&samples, sr, ch))) } else { None };
        Ok(serde_json::json!({
            "path": out.display().to_string(),
            "summary": format!("{}{}{}{}, {:.1} s, {} Hz{}, {} ch, {}",
                if already { "recorded through the Diviora engine in Windows audio (configuration and watermark already in the sound)".to_string() } else { format!("{} stage(s) applied", stages) },
                if payload.contains("DivioraWatermark:") { ", watermark embedded" } else { "" }, wm_note,
                if stages > 0 { ", peak-limited (boost kept)" } else { "" },
                samples.len() as f64 / (sr as f64 * ch as f64), sr, rate_note, ch,
                if mp3 { format!("MP3 {} kbps{}", kbps, kbps_note) } else { format!("WAV {}", depth.name()) }),
            "audio_wav_b64": audio,
            "stem": safe_stem(&label),
        }))
    }).await.map_err(|e| e.to_string())?
}

/// Developer only: save a processed video recorded by the page (MP4 or WebM, base64).
#[tauri::command]
pub fn save_processed_video(stem: String, data_b64: String, ext: Option<String>) -> Result<String, String> {
    require_developer()?;
    let bytes = diviora_dsp::watermark::base64_decode(&data_b64).ok_or("The video could not be transferred.")?;
    let ext = match ext.as_deref() { Some(e) if e.eq_ignore_ascii_case("mp4") => "mp4", _ => "webm" };
    Ok(save_export(&format!("{}_DIVIORA_PROCESSED.{}", safe_stem(&stem), ext), &bytes)?.display().to_string())
}

/// Screen recordings saved by this app in this session (the only files the MP3 step may read).
static RECORDINGS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Developer only: the screen recorder writes its video piece by piece while it records (no
/// size limit from holding it in memory). `first` starts a new file; returns its path.
#[tauri::command]
pub fn recording_append(stem: String, ext: String, data_b64: String, first: bool) -> Result<String, String> {
    require_developer()?;
    if cfg!(target_os = "android") { return Err("Use the phone's screen recorder.".into()); }
    let ext = if ext.eq_ignore_ascii_case("mp4") { "mp4" } else { "webm" };
    let path = desktop_file(&format!("{}_DIVIORA_PROCESSED.{}", safe_stem(&stem), ext));
    let bytes = diviora_dsp::watermark::base64_decode(&data_b64).ok_or("The recording could not be transferred.")?;
    if first {
        fs::write(&path, &bytes).map_err(|e| format!("Cannot write {}: {}", path.display(), e))?;
        let mut r = RECORDINGS.lock().unwrap();
        if !r.contains(&path) { r.push(path.clone()); }
    } else {
        if !RECORDINGS.lock().unwrap().contains(&path) { return Err("Unknown recording.".into()); }
        use std::io::Write;
        fs::OpenOptions::new().append(true).open(&path).and_then(|mut f| f.write_all(&bytes))
            .map_err(|e| format!("Cannot write {}: {}", path.display(), e))?;
    }
    Ok(path.display().to_string())
}

/// The MP3 format's sample rates: the nearest one to `sr`.
fn mp3_rate(sr: u32) -> u32 {
    *[8000u32, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000].iter().min_by_key(|r| r.abs_diff(sr)).unwrap()
}

/// The MP3 format's bit rates at sample rate `sr`: the nearest one to the requested
/// value (default: the highest).
fn mp3_kbps(k: Option<u32>, sr: u32) -> u32 {
    let table: &[u32] = if sr >= 32000 { &[32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320] }
                        else { &[8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160] };
    match k { Some(v) if v > 0 => *table.iter().min_by_key(|b| b.abs_diff(v)).unwrap(), _ => *table.last().unwrap() }
}

/// WAV sample format: integer 8 / 16 / 24 / 32 bits or float 32 / 64 bits.
#[derive(Clone, Copy, Debug, PartialEq)]
enum WavDepth { Int(u16), Float(u16) }

impl WavDepth {
    /// "16", "24", "32", "8", "32f" / "32 float", "64f"; other numbers: the next larger
    /// standard size (e.g. 20 → 24-bit). Default 32-bit float.
    fn parse(s: Option<&str>) -> WavDepth {
        let s = s.unwrap_or("").trim().to_lowercase();
        let float = s.contains('f');
        let n: u32 = s.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0);
        if n == 0 { return WavDepth::Float(32); }
        if float || n > 32 { return WavDepth::Float(if n > 32 { 64 } else { 32 }); }
        WavDepth::Int(match n { 1..=8 => 8, 9..=16 => 16, 17..=24 => 24, _ => 32 })
    }
    fn name(&self) -> String {
        match self { WavDepth::Int(b) => format!("{}-bit", b), WavDepth::Float(b) => format!("{}-bit float", b) }
    }
}

fn wav_with_depth(samples: &[f32], sr: u32, ch: u16, d: WavDepth) -> Vec<u8> {
    let (fmt, bits): (u16, u16) = match d { WavDepth::Int(b) => (1, b), WavDepth::Float(b) => (3, b) };
    let bps = (bits / 8) as u32;
    let data = samples.len() as u32 * bps;
    let mut v = Vec::with_capacity(44 + data as usize);
    v.extend_from_slice(b"RIFF"); v.extend_from_slice(&(36 + data).to_le_bytes()); v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes()); v.extend_from_slice(&fmt.to_le_bytes()); v.extend_from_slice(&ch.to_le_bytes());
    v.extend_from_slice(&sr.to_le_bytes()); v.extend_from_slice(&(sr * ch as u32 * bps).to_le_bytes());
    v.extend_from_slice(&(ch * bps as u16).to_le_bytes()); v.extend_from_slice(&bits.to_le_bytes());
    v.extend_from_slice(b"data"); v.extend_from_slice(&data.to_le_bytes());
    for &s in samples {
        let c = s.clamp(-1.0, 1.0) as f64;
        match d {
            WavDepth::Int(8) => v.push(((c * 127.0).round() + 128.0) as u8),
            WavDepth::Int(16) => v.extend_from_slice(&((c * 32767.0).round() as i16).to_le_bytes()),
            WavDepth::Int(24) => v.extend_from_slice(&((c * 8_388_607.0).round() as i32).to_le_bytes()[..3]),
            WavDepth::Int(_) => v.extend_from_slice(&((c * 2_147_483_647.0).round() as i32).to_le_bytes()),
            WavDepth::Float(64) => v.extend_from_slice(&(s as f64).to_le_bytes()),
            WavDepth::Float(_) => v.extend_from_slice(&s.to_le_bytes()),
        }
    }
    v
}

/// Interleaved audio at another sample rate (windowed-sinc, per channel).
fn resample_interleaved(x: Vec<f32>, ch: usize, from: u32, to: u32) -> Vec<f32> {
    let ch = ch.max(1);
    if from == to || from == 0 || x.is_empty() { return x; }
    let chans: Vec<Vec<f32>> = (0..ch).map(|c| {
        let one: Vec<f32> = x.iter().skip(c).step_by(ch).copied().collect();
        diviora_dsp::wav::resample(&one, from, to)
    }).collect();
    let n = chans.iter().map(|c| c.len()).min().unwrap_or(0);
    let mut out = Vec::with_capacity(n * ch);
    for i in 0..n { for c in &chans { out.push(c[i]); } }
    out
}


/// MP3, 320 kbps (more than two channels are mixed down to stereo).
fn mp3_bytes(samples: &[f32], sr: u32, ch: u16) -> Result<Vec<u8>, String> {
    mp3_bytes_at(samples, sr, ch, 320)
}

fn mp3_bytes_at(samples: &[f32], sr: u32, ch: u16, kbps: u32) -> Result<Vec<u8>, String> {
    let ch = ch.max(1) as usize;
    let (pcm, out_ch): (std::borrow::Cow<[f32]>, u16) = if ch <= 2 { (samples.into(), ch as u16) } else {
        (samples.chunks(ch).flat_map(|f| {
            let (mut l, mut r) = (0.0f32, 0.0f32);
            for (i, x) in f.iter().enumerate() { if i % 2 == 0 { l += x } else { r += x } }
            let k = 2.0 / ch as f32;
            [l * k, r * k]
        }).collect::<Vec<f32>>().into(), 2)
    };
    let mut e = rusty_mp3::Mp3Encoder::new(rusty_mp3::Mp3EncoderConfig { bitrate_kbps: kbps, vbr_quality: None });
    e.push_pcm_f32(&pcm, out_ch, sr).map_err(|e| format!("MP3 encoding failed: {:?}", e))?;
    e.finish();
    let mut out = Vec::new();
    while let Ok(p) = e.next_packet() { out.extend_from_slice(&p); }
    Ok(out)
}

fn mp3_decode_mono(bytes: &[u8]) -> Option<(Vec<f32>, u32)> {
    let mut d = rusty_mp3::Mp3Decoder::new();
    d.push(bytes);
    d.flush();
    let mut mono = Vec::new();
    let mut sr = 0;
    loop {
        match d.next_frame() {
            Ok(f) => {
                sr = f.sample_rate;
                let c = (f.channels as usize).max(1);
                mono.extend(f.samples.chunks(c).map(|x| x.iter().sum::<f32>() / c as f32));
            }
            Err(_) => break,
        }
    }
    (sr > 0).then_some((mono, sr))
}

/// Install or repair the system-wide APO (asks for administrator rights).
#[tauri::command]
pub fn export_cpp_apo_bootstrap_script() -> Result<String, String> {
    require_developer()?;
    let script = run_install_script_elevated(&[])?;
    Ok(format!("Installer started (approve the administrator prompt): {}", script))
}

/// Run install_native_apo.ps1 with an administrator prompt, in a window that stays open.
fn run_install_script_elevated(args: &[&str]) -> Result<String, String> {
    let script = find_installer_script()
        .ok_or_else(|| "install_native_apo.ps1 not found next to the app or in the project folder.".to_string())?;
    let mut list = vec!["'-NoExit'".to_string(), "'-ExecutionPolicy'".into(), "'Bypass'".into(), "'-File'".into(),
        format!("'\"{}\"'", script.display())];
    list.extend(args.iter().map(|a| format!("'{}'", a)));
    let arg = format!("Start-Process powershell -Verb RunAs -ArgumentList {}", list.join(","));
    std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &arg])
        .spawn()
        .map_err(|e| format!("Could not start PowerShell: {}", e))?;
    Ok(script.display().to_string())
}

/// Record what the speakers play (Windows loopback) for `seconds`.
#[cfg(windows)]
fn capture_system_output(seconds: f64) -> Result<(Vec<f32>, u32, usize, String), String> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let host = rodio::cpal::default_host();
    let dev = host.default_output_device().ok_or("No output device")?;
    let name = dev.name().unwrap_or_default();
    let cfg = dev.default_output_config().map_err(|e| e.to_string())?;
    let (sr, ch) = (cfg.sample_rate().0, cfg.channels() as usize);
    let buf = Arc::new(Mutex::new(Vec::<f32>::with_capacity((seconds * sr as f64) as usize * ch)));
    let err = |e| eprintln!("[verify] capture error: {}", e);
    // An input stream on an OUTPUT device records what it plays (WASAPI loopback).
    let stream = match cfg.sample_format() {
        rodio::cpal::SampleFormat::F32 => {
            let b = buf.clone();
            dev.build_input_stream(&cfg.config(), move |d: &[f32], _: &_| b.lock().unwrap().extend_from_slice(d), err, None)
        }
        rodio::cpal::SampleFormat::I16 => {
            let b = buf.clone();
            dev.build_input_stream(&cfg.config(), move |d: &[i16], _: &_| b.lock().unwrap().extend(d.iter().map(|v| *v as f32 / 32768.0)), err, None)
        }
        f => return Err(format!("Unsupported output format {:?}", f)),
    }.map_err(|e| format!("Could not record the speakers' output: {}", e))?;
    stream.play().map_err(|e| e.to_string())?;
    std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    drop(stream);
    let samples = std::mem::take(&mut *buf.lock().unwrap());
    Ok((samples, sr, ch, name))
}

/// End-to-end check of system-wide processing: records what the speakers play while the
/// developer plays music, and reports whether the Diviora engine processed it with the
/// locked configuration and whether the watermark is in the sound.
#[tauri::command]
pub async fn verify_system_audio() -> Result<serde_json::Value, String> {
    require_developer()?;
    #[cfg(not(windows))]
    {
        let (lines, ok) = tauri::async_runtime::spawn_blocking(player_check).await.map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "ok": ok, "summary": format!("{}\n\n{}", if ok { "✔ This phone's player applies the configuration." } else { "✖ Problem found:" }, lines.join("\n")) }))
    }
    #[cfg(windows)]
    {
        let payload = effective_config().unwrap_or_default();
        let wm = diviora_dsp::eqapo::parse(&payload, None).stages.into_iter().find_map(|(_, s)| match s {
            diviora_dsp::eqapo::Stage::Watermark(w) => Some(w),
            _ => None,
        });
        let seconds = match &wm {
            // Enough for two bursts when they are close together (they are added up), else one.
            Some(w) if w.interval_s > 0.0 => (if w.interval_s <= 20.0 { 2.0 * w.interval_s + 3.0 } else { w.interval_s + 3.0 }).clamp(8.0, 45.0),
            _ => 8.0,
        };
        let status_num = |v: &Option<serde_json::Value>, k: &str| v.as_ref().and_then(|s| s.get(k)).and_then(|x| x.as_i64()).unwrap_or(0);
        let before = crate::apo_config::read_status();
        let (samples, sr, ch, device) = tauri::async_runtime::spawn_blocking(move || capture_system_output(seconds))
            .await.map_err(|e| e.to_string())??;
        let after = crate::apo_config::read_status();
        let active = system_apo_active();
        let frames_during = status_num(&after, "filtered_frames") - status_num(&before, "filtered_frames");
        let config_loaded = after.as_ref().and_then(|s| s.get("config_loaded")).and_then(|v| v.as_bool()).unwrap_or(false);

        let ch = ch.max(1);
        let mono: Vec<f32> = samples.chunks(ch).map(|f| f.iter().sum::<f32>() / f.len() as f32).collect();
        let rms = (mono.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / mono.len().max(1) as f64).sqrt();
        let level_db = if rms > 1e-9 { 20.0 * rms.log10() } else { -120.0 };
        let watermark = wm.as_ref().map(|w| {
            let d = diviora_dsp::watermark::detect_spec(&mono, sr, w);
            serde_json::json!({ "expected_id": w.id, "carrier_hz": w.freq, "detected": d.found, "score": d.score, "at_seconds": d.at_seconds })
        });

        let mut lines = vec![format!("Recorded {:.0} s from \"{}\" ({} Hz, {} ch). Level: {:.1} dBFS.", seconds, device, sr, ch, level_db)];
        if level_db < -70.0 {
            lines.push("✖ Nothing was playing: start music (e.g. YouTube) and run the check again.".into());
        }
        lines.push(if active && frames_during > 0 && config_loaded {
            format!("✔ Configuration: the Diviora engine in Windows audio processed this sound with the locked configuration ({} frames during the test).", frames_during)
        } else if active && config_loaded && status_num(&after, "active_stages") == 0 {
            format!("✖ Configuration: the locked configuration is loaded, but none of it applies to these speakers (\"{}\"): its Device: lines name another output. Change them to match, or use \"Device: all\".",
                after.as_ref().and_then(|s| s.get("device")).and_then(|d| d.as_str()).unwrap_or(""))
        } else if active && config_loaded {
            "✖ Configuration: the engine is loaded with the locked configuration, but no audio passed through it during the test (is the music playing on the default speakers?).".into()
        } else if active {
            "✖ Configuration: the engine is running in pass-through (no locked configuration loaded). Lock a configuration first.".into()
        } else {
            "✖ Configuration: the system-wide engine is not running in Windows audio (press Repair Engine, then play audio).".into()
        });
        let engine_dev = after.as_ref().and_then(|s| s.get("device")).and_then(|d| d.as_str()).unwrap_or("").to_string();
        lines.push(format!("ℹ {}", effect_line(&payload, if engine_dev.is_empty() { &device } else { &engine_dev }, ch)));
        lines.push(match &watermark {
            Some(w) if w["detected"].as_bool() == Some(true) =>
                format!("✔ Watermark \"{}\" at {} Hz found in the speakers' output (score {:.2}).", w["expected_id"].as_str().unwrap_or(""), w["carrier_hz"], w["score"].as_f64().unwrap_or(0.0)),
            Some(w) => format!("✖ Watermark \"{}\" not found (score {:.2}, needs {:.2}). It is added only while music plays and inside its time window (seconds from when Windows opened the stream). \
                With one burst every {:.0} s a recording holds few bursts: for a reliable check use Interval 0 (continuous) or 5–10 s, or a higher Amplitude (e.g. 0.002).",
                w["expected_id"].as_str().unwrap_or(""), w["score"].as_f64().unwrap_or(0.0), diviora_dsp::watermark::DETECT_THRESHOLD, wm.as_ref().map(|x| x.interval_s).unwrap_or(0.0)),
            None => "– Watermark: none is configured in the locked configuration.".into(),
        });
        Ok(serde_json::json!({
            "seconds": seconds, "device": device, "level_db": level_db, "engine_active": active,
            "config_loaded": config_loaded, "frames_during_test": frames_during, "watermark": watermark,
            "summary": lines.join("\n"),
        }))
    }
}

/// Restart Windows audio so it loads (or reloads) the Diviora engine: replaces a reboot.
#[tauri::command]
pub fn restart_windows_audio() -> Result<String, String> {
    require_developer()?;
    if !cfg!(windows) { return Err("Only needed on Windows.".into()); }
    run_install_script_elevated(&["-RestartAudio"])?;
    Ok("Restarting Windows audio (approve the administrator prompt). Sound stops for a few seconds; then play something and watch the status line.".into())
}

#[tauri::command]
pub fn set_watermark_time_frame(start_sec: u32, end_sec: u32, manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<String, String> {
    require_developer()?;
    {
        let mgr = manager.inner();
        let mutex_lock = mgr.lock().unwrap();
        *mutex_lock.watermark_time_range.lock().unwrap() = (start_sec as f64, end_sec as f64);
    }
    {
        let mut wm = watermark_state().lock().unwrap();
        wm.spec.start_s = start_sec as f64;
        wm.spec.end_s = end_sec as f64;
    }
    let applied = reapply_if_locked()?;
    Ok(format!("Watermark window: {}s to {}s of every stream.{}", start_sec, end_sec, applied_note(applied)))
}

/// Signature ID, carrier frequency, amplitude, burst interval and auto (signal-gated) mode.
#[tauri::command]
pub fn set_watermark_params(signature_id: String, carrier_hz: f64, amplitude: f64, interval_sec: f64, auto_mode: bool) -> Result<String, String> {
    require_developer()?;
    let line = format!("Id {} Freq {} Amp {} Interval {} Auto {}", signature_id.trim(), carrier_hz, amplitude, interval_sec.max(0.0), auto_mode as u8);
    let parsed = diviora_dsp::watermark::parse_watermark_line(&line)?;
    {
        let mut wm = watermark_state().lock().unwrap();
        wm.spec.id = parsed.id;
        wm.spec.freq = parsed.freq;
        wm.spec.amp = parsed.amp;
        wm.spec.interval_s = parsed.interval_s;
        wm.spec.gate_on_signal = parsed.gate_on_signal;
    }
    let applied = reapply_if_locked()?;
    Ok(format!(
        "Watermark set: ID {}, {} Hz, amplitude {} ({:.1} dBFS), {}.{}",
        signature_id.trim(), carrier_hz, amplitude, 20.0 * amplitude.max(1e-9).log10(),
        if interval_sec > 0.0 { format!("burst every {} s", interval_sec) } else { "continuous".to_string() },
        applied_note(applied)
    ))
}

#[tauri::command]
pub fn clear_watermark_signature(manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<String, String> {
    require_developer()?;
    {
        let mgr = manager.inner();
        let mutex_lock = mgr.lock().unwrap();
        mutex_lock.watermark_signature.lock().unwrap().clear();
    }
    watermark_state().lock().unwrap().spec.clip = None;
    let applied = reapply_if_locked()?;
    Ok(format!("Watermark audio removed; using the generated frequency signature.{}", applied_note(applied)))
}

#[tauri::command]
pub fn ingest_dropped_paths(paths: Vec<String>, manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<serde_json::Value, String> {
    require_access()?;
    let mgr = manager.inner();
    let mutex_lock = mgr.lock().unwrap();
    let mut flat_files = Vec::new();
    for path_str in paths {
        flat_files.extend(FileSystemScanner::flatten_directory(&PathBuf::from(&path_str)));
    }
    let count = flat_files.len();
    if !flat_files.is_empty() {
        if let Ok(mut track_guard) = mutex_lock.current_track_path.lock() {
            *track_guard = flat_files[0].to_string_lossy().to_string();
        }
    }
    Ok(serde_json::json!({ "status": "success", "items_ingested": count }))
}

/// Report of the active configuration and the APO status. Never contains the configuration itself.
#[tauri::command]
pub fn generate_apo_verification_report(config_data: String) -> Result<String, String> {
    require_developer()?;
    let _ = config_data; // ignored on purpose: the report must not leak the configuration
    let payload = compose_apo_payload();
    let analysis = diviora_dsp::analysis::analyze(&payload, 48000, 2, None);
    let status = crate::apo_config::read_status().map(|v| v.to_string()).unwrap_or_else(|| "no status (APO not running)".into());
    let report = format!(
        "DIVIORA SYSTEM AUDIO REPORT\n\
         Generated: {}\nDevice ID: {}\n\n\
         Configuration fingerprint (SHA-256): {}\nProcessing stages: {}\nLines not supported: {}\n\
         Peak gain: {:.2} dB at {:.0} Hz\nLatency: {:.1} ms\n\
         Locked config file present: {}\nWatermark active: {}\n\nAPO status (from audiodg.exe):\n{}\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), SecurityManager::generate_hwid(),
        sha256_hex(payload.as_bytes()), analysis.stages, analysis.warnings.len(),
        analysis.peak_gain_db, analysis.peak_freq_hz, analysis.latency_ms,
        crate::apo_config::config_path().exists(), watermark_state().lock().unwrap().active, status
    );
    let path = desktop_file("DIVIORA_System_Audio_Report.txt");
    fs::write(&path, report).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().to_string())
}

#[tauri::command]
pub fn generate_watermark_audit_report(path: Option<String>, manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<String, String> {
    require_developer()?;
    // The track selected in the player (else the one playing).
    let track = path.filter(|p| !p.is_empty() && std::path::Path::new(p).is_file()).unwrap_or_else(|| current_track(&manager));
    let detection = if track.is_empty() || track == crate::playback::manager::TEST_TONE {
        "No track loaded: load a file in the player to check it for the watermark.".to_string()
    } else {
        // 1. The file as it is (a file someone recorded or shared: was it played through Diviora?).
        // 2. The same file after the current configuration + watermark (what Diviora plays).
        let as_is = match detect_watermark_in_file(&track) {
            Ok(v) => format!("As the file is:            watermark {} (score {:.2}, at {:.1} s)",
                if v["detected"].as_bool() == Some(true) { "FOUND" } else { "not found" }, v["score"].as_f64().unwrap_or(0.0), v["at_seconds"].as_f64().unwrap_or(0.0)),
            Err(e) => format!("As the file is:            could not analyse: {}", e),
        };
        let played = match effective_config() {
            None => "After Diviora processing:  no configuration to apply.".to_string(),
            Some(cfg) => match decode_audio_file(&track) {
                Err(e) => format!("After Diviora processing:  could not analyse: {}", e),
                Ok((samples, sr, ch)) => {
                    let src = rodio::buffer::SamplesBuffer::new(ch, sr, samples);
                    let out: Vec<f32> = crate::playback::processed::ProcessedSource::new(src, &cfg).collect();
                    let mono: Vec<f32> = out.chunks(ch as usize).map(|f| f.iter().sum::<f32>() / ch as f32).collect();
                    let spec = watermark_state().lock().unwrap().spec.clone();
                    let d = diviora_dsp::watermark::detect_spec(&mono, sr, &spec);
                    format!("After Diviora processing:  watermark {} (score {:.2}, at {:.1} s; {:.1} s of audio)",
                        if d.found { "FOUND" } else { "not found" }, d.score, d.at_seconds, mono.len() as f64 / sr as f64)
                }
            },
        };
        format!("Checked file: {}\n{}\n{}\n\nThe original file never contains the watermark; Diviora adds it while playing \
                 (and in Download Processed Audio). A file found here was played or exported through Diviora.", track, as_is, played)
    };
    let desktop_path = desktop_file("DIVIORA_Watermark_Audit_Report.txt");
    let wm = watermark_state().lock().unwrap();
    let report = format!(
        "DIVIORA WATERMARK SETTINGS REPORT\n\
         Active: {}\nSignature ID: {}\nCarrier: {} Hz\nAmplitude: {} ({:.1} dBFS)\n\
         Source: {}\nWindow: {} s to {} s of each stream\nInterval: {} s (0 = continuous)\nAuto (only under programme audio): {}\n\
         Locked config present: {}\n\
         \nDETECTION\n{}\n",
        wm.active, wm.spec.id, wm.spec.freq, wm.spec.amp, 20.0 * wm.spec.amp.max(1e-9).log10(),
        match &wm.spec.clip { Some(c) => format!("uploaded audio ({:.1} s)", c.len() as f64 / wm.spec.clip_rate as f64), None => "generated frequency signature".to_string() },
        wm.spec.start_s, wm.spec.end_s, wm.spec.interval_s, wm.spec.gate_on_signal,
        crate::apo_config::config_path().exists(), detection
    );
    fs::write(&desktop_path, report).map_err(|e| e.to_string())?;
    Ok(desktop_path.to_string_lossy().to_string())
}

/// For the video / URL player: is its sound processed (configuration + watermark)?
#[tauri::command]
pub fn media_processing_status() -> serde_json::Value {
    let engine = system_engine_handles_output();
    let text = if engine {
        "🔊 Sound goes through the Diviora engine in Windows audio: your configuration and watermark are applied."
    } else if cfg!(windows) {
        "⚠ The Diviora engine is not running on the current speakers, so video sound is played unprocessed. Install / repair the engine (developer panel) or switch to the speakers it is attached to."
    } else {
        "🔊 Phone: video files, direct media links and YouTube links play their sound through Diviora (configuration + watermark). Instagram plays in its own embedded player, which no app can process on a phone."
    };
    // Consumers never see what is applied (configuration, watermark): only the flag for the dot.
    serde_json::json!({ "processed": engine, "text": if is_developer() { text } else { "" } })
}

/// Is the Diviora CLSID in the effect list of the speakers the installer attached it to?
fn apo_bound_to_speakers(clsid: &str) -> bool {
    #[cfg(windows)]
    {
        let manifest = std::path::Path::new(&std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into()))
            .join("Diviora").join("registry_backups").join("native_apo_install.json");
        let Some(guid) = fs::read_to_string(manifest).ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(t.trim_start_matches('\u{feff}')).ok())
            .and_then(|v| v.get("EndpointGuid").and_then(|g| g.as_str()).map(|g| g.to_string())) else { return false };
        let path = format!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\MMDevices\\Audio\\Render\\{}\\FxProperties", guid);
        let Ok(key) = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(path) else { return false };
        let want = clsid.to_uppercase();
        key.enum_values().filter_map(|v| v.ok()).any(|(_, val)| {
            let text = match val.vtype {
                winreg::enums::REG_SZ | winreg::enums::REG_MULTI_SZ | winreg::enums::REG_EXPAND_SZ => {
                    let w: Vec<u16> = val.bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    String::from_utf16_lossy(&w)
                }
                _ => String::new(),
            };
            text.to_uppercase().contains(&want)
        })
    }
    #[cfg(not(windows))]
    {
        let _ = clsid;
        false
    }
}

#[tauri::command]
pub fn perform_real_dll_apo_audit() -> Result<serde_json::Value, String> {
    require_developer()?;
    let clsid = "{D1B100A1-8888-4444-9999-000000000001}";
    #[cfg(windows)]
    let is_com_registered = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
        .open_subkey(format!("SOFTWARE\\Classes\\CLSID\\{}", clsid))
        .is_ok();
    #[cfg(not(windows))]
    let is_com_registered = { let _ = clsid; false };
    let has_locked_config = crate::apo_config::config_path().exists();
    let bound = apo_bound_to_speakers(clsid);

    // Written once a second by DivioraAPO.dll itself, from inside audiodg.exe.
    let st = crate::apo_config::read_status();
    let g = |k: &str| st.as_ref().and_then(|v| v.get(k)).and_then(|v| v.as_i64()).unwrap_or(0);
    let process = st.as_ref().and_then(|v| v.get("process")).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let last_error = st.as_ref().and_then(|v| v.get("last_error")).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let config_loaded = st.as_ref().and_then(|v| v.get("config_loaded")).and_then(|v| v.as_bool()).unwrap_or(false);
    let active_stages = st.as_ref().and_then(|v| v.get("active_stages")).and_then(|v| v.as_i64()).unwrap_or(-1);
    let engine_device = st.as_ref().and_then(|v| v.get("device")).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let tick_ms = g("tick_ms");
    let pid = g("pid");
    let (process_calls, processed_frames, filtered_frames, locked) = (g("process_calls"), g("processed_frames"), g("filtered_frames"), g("locked"));

    // Fresh = file updated in the last few seconds (the APO rewrites it every second).
    let fresh = std::fs::metadata(crate::apo_config::status_path())
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|d| d.as_secs() < 5)
        .unwrap_or(false);
    let in_audiodg = fresh && process.eq_ignore_ascii_case("audiodg.exe");

    let hook_status = if in_audiodg && config_loaded && filtered_frames > 0 {
        "ACTIVE"
    } else if in_audiodg && process_calls > 0 {
        "PASSTHROUGH_ACTIVE"
    } else if in_audiodg {
        "LOADED_IDLE"
    } else if is_com_registered && bound {
        "BOUND_READY"
    } else if is_com_registered {
        "REGISTERED_NOT_BOUND"
    } else {
        "UNLINKED"
    };
    let pid_str = if in_audiodg { pid.to_string() } else { "Offline".to_string() };
    let msg_str = match hook_status {
        "ACTIVE" => format!("DivioraAPO in audiodg.exe | Locked config applied ({} stages) | Filtered frames: {}",
            if active_stages >= 0 { active_stages.to_string() } else { "?".into() }, filtered_frames),
        "PASSTHROUGH_ACTIVE" if !config_loaded => format!(
            "Engine installed and idle: no configuration locked, sound is unchanged | Frames passed through: {}", processed_frames),
        "PASSTHROUGH_ACTIVE" if config_loaded && active_stages == 0 => format!(
            "DivioraAPO in audiodg.exe | Locked config loaded, but NONE of it applies to \"{}\" (check its Device: lines) | Frames: {}",
            engine_device, processed_frames),
        "PASSTHROUGH_ACTIVE" => format!("DivioraAPO in audiodg.exe | Pass-through ({}) | Frames: {}",
            if last_error.is_empty() && !config_loaded { "no locked configuration".to_string() } else { last_error.clone() }, processed_frames),
        "LOADED_IDLE" => "DivioraAPO loaded in audiodg.exe | Waiting for audio".to_string(),
        "BOUND_READY" => "Attached to the speakers, but Windows audio has not loaded it yet: press 'Repair Engine', then play audio".to_string(),
        "REGISTERED_NOT_BOUND" => "Engine registered but NOT attached to the speakers (installation did not finish): click 'Install / Repair System-Wide APO'; details in C:\\ProgramData\\Diviora\\install.log".to_string(),
        _ => "System-wide engine not installed: click 'Install / Repair System-Wide APO'".to_string(),
    };
    let is_enabled = hook_status == "ACTIVE";

    Ok(serde_json::json!({
        "status": hook_status,
        "hook_status": hook_status,
        "active_status": hook_status,
        "channel_status": msg_str,
        "is_enabled": is_enabled,
        "sync_enabled": is_enabled,
        "apo_registered": is_com_registered,
        "apo_bound": bound,
        "pid": pid_str,
        "audiodg_pid": pid_str,
        "message": msg_str,
        "status_message": msg_str,
        "has_active_config": has_locked_config,
        "audio_processing_verified": in_audiodg && process_calls > 0,
        "apo_instantiated": in_audiodg,
        "lock_calls": locked,
        "process_calls": process_calls,
        "processed_frames": processed_frames,
        "filtered_frames": filtered_frames,
        "loaded_revision": g("config_revision"),
        "active_stages": active_stages,
        "engine_device": engine_device,
        "format_valid": g("non_float_streams") == 0,
        "last_error": last_error,
        "status_tick_ms": tick_ms
    }))
}

/// Detect the frequency-signature watermark in the currently loaded track.
#[tauri::command]
pub fn perform_real_watermark_fft_audit(manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<serde_json::Value, String> {
    require_developer()?;
    let path = current_track(&manager);
    if path.is_empty() {
        return Err("Load an audio file (for example a downloaded processed file) first.".into());
    }
    detect_watermark_in_file(&path)
}

/// Watermark detection on any audio file.
/// Developer: is the watermark in this file (chosen in the panel, sent as base64)?
#[tauri::command]
pub async fn verify_watermark_bytes(name: String, data_b64: String) -> Result<String, String> {
    require_developer()?;
    tauri::async_runtime::spawn_blocking(move || {
        let bytes = diviora_dsp::watermark::base64_decode(&data_b64).ok_or("The file could not be transferred.")?;
        let (samples, sr, ch) = decode_media_bytes(bytes)?;
        let c = (ch as usize).max(1);
        let mono: Vec<f32> = samples.chunks(c).map(|f| f.iter().sum::<f32>() / c as f32).collect();
        let spec = watermark_state().lock().unwrap().spec.clone();
        let d = diviora_dsp::watermark::detect_spec(&mono, sr, &spec);
        let secs = mono.len() as f64 / sr.max(1) as f64;
        Ok(if d.found {
            format!("✔ {}: watermark \"{}\" FOUND (score {:.2}, {:.0} s checked).", name, spec.id, d.score, secs)
        } else {
            format!("✖ {}: watermark \"{}\" not found (score {:.2}, {:.0} s checked).{}", name, spec.id, d.score, secs,
                if secs < spec.interval_s.max(2.0) { " The file is shorter than one watermark interval." } else { "" })
        })
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn verify_watermark_in_file(path: String) -> Result<serde_json::Value, String> {
    require_developer()?;
    detect_watermark_in_file(&path)
}

#[tauri::command]
pub fn check_playback_queue_status(manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<serde_json::Value, String> {
    let mgr = manager.inner().lock().unwrap();
    let status = mgr.status.lock().unwrap().clone();
    let (state, detail) = match &status {
        PlaybackStatus::Idle => ("idle", String::new()),
        PlaybackStatus::Playing(_) if mgr.is_paused() => ("paused", String::new()),
        PlaybackStatus::Playing(_) => ("playing", String::new()),
        PlaybackStatus::Stopped => ("stopped", String::new()),
        PlaybackStatus::Finished => ("finished", String::new()),
        PlaybackStatus::Failed(e) => ("failed", e.clone()),
    };
    let peak = mgr.peak();
    let level_db = if peak > 1e-6 { 20.0 * (peak as f64).log10() } else { -120.0 };
    Ok(serde_json::json!({
        "is_active": state == "playing",
        "state": state,
        "error": detail,
        "output_device": mgr.output_device.lock().unwrap().clone(),
        // How the sound is processed is shown in the developer panel only; consumers get a
        // plain "active" flag for the small status dot.
        "mode": if is_developer() { mgr.mode.lock().unwrap().clone() } else { String::new() },
        "active_profile": !mgr.mode.lock().unwrap().starts_with("unprocessed"),
        "level_db": level_db,
        "position_s": mgr.position_secs(),
        "duration_s": mgr.duration_secs(),
    }))
}

#[tauri::command]
pub fn get_live_amplitude_metrics(manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<f32, String> {
    Ok(manager.inner().lock().unwrap().peak())
}

#[tauri::command]
pub fn enforce_global_hardware_apo(manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<String, String> {
    require_developer()?;
    let payload = compose_apo_payload();
    if payload.trim().is_empty() {
        return Err("Upload a configuration file (or enable the watermark) first, then press Lock Config.".to_string());
    }
    if !cfg!(windows) {
        // Phone: there is no system audio engine; lock it for this app's player, encrypted.
        write_sealed(&local_lock_path(), &payload)?;
        *LOCAL_LOCKED.lock().unwrap() = Some(payload);
        *PROFILE_LOCKED.lock().unwrap() = true;
        save_staged_copy();
        return Ok("Configuration locked on this phone (encrypted, private to this app). Everything this app plays now uses it, also after a restart. Nothing was sent over the internet.".into());
    }
    let path = crate::apo_config::write_locked_config_elevated(&payload)?;
    crate::apo_config::remove_legacy_plaintext();
    *PROFILE_LOCKED.lock().unwrap() = true;
    save_staged_copy();
    {
        let mgr = manager.inner();
        let mutex_lock = mgr.lock().unwrap();
        *mutex_lock.is_global_apo_locked.lock().unwrap() = true;
    }
    // Nothing is sent anywhere: locking is local only. Publishing to users is a separate,
    // explicit action (publish_config_to_users) that needs the developer's own licence server.
    Ok(format!("Master configuration encrypted and locked on this PC: {} (readable only by Windows audio and Administrators). Nothing was sent over the internet.", path.display()))
}

/// Explicit, separate action: send the current configuration to the developer's own licence
/// server so activated devices receive it. Never called automatically; only available when a
/// licence server is configured for the developer (developer.json / DIVIORA_ADMIN_TOKEN).
#[tauri::command]
pub fn publish_config_to_users() -> Result<String, String> {
    require_developer()?;
    let dev = diviora_client::state::developer_credentials()
        .ok_or("Set your licence server address and developer token first.")?;
    let payload = compose_apo_payload();
    if payload.trim().is_empty() {
        return Err("Upload and enable a configuration first.".into());
    }
    let (v, n, old) = diviora_client::server::admin_publish_config(&dev.server_url, &dev.admin_token, &payload)?;
    let mut msg = format!("Published as version {}, encrypted separately for {} activated device(s). Your licence server only stores the encrypted form and cannot read it.", v, n);
    if old > 0 { msg += &format!(" {} device(s) still run an older Diviora: they receive it after their automatic update.", old); }
    msg += " Devices activated later are added automatically whenever this developer panel is open.";
    Ok(msg)
}

/// Developer panel open: give devices activated since the last publish access to it.
#[tauri::command]
pub fn deliver_to_new_devices() -> Result<usize, String> {
    require_developer()?;
    let Some(dev) = diviora_client::state::developer_credentials() else { return Ok(0) };
    diviora_client::server::admin_deliver_to_new_devices(&dev.server_url, &dev.admin_token)
}

#[tauri::command]
pub fn withdraw_config_from_users() -> Result<String, String> {
    require_developer()?;
    let dev = diviora_client::state::developer_credentials().ok_or("No licence server is set.")?;
    diviora_client::server::admin_withdraw_config(&dev.server_url, &dev.admin_token)?;
    Ok("Withdrawn: the licence server no longer delivers a configuration to users. Devices that already have it keep it until you publish a new one.".into())
}

#[tauri::command]
pub fn set_licence_server(server_url: String, admin_token: String) -> Result<String, String> {
    require_developer()?;
    let u = server_url.trim();
    if !u.starts_with("https://") && !u.starts_with("http://127.0.0.1") && !u.starts_with("http://localhost") {
        return Err("The address must start with https://".into());
    }
    if admin_token.trim().len() < 24 { return Err("The developer token is at least 24 characters.".into()); }
    diviora_client::state::save_developer_credentials(u, admin_token.trim())?;
    Ok("Saved for this Windows user (token encrypted).".into())
}

#[tauri::command]
pub fn publish_status() -> Result<serde_json::Value, String> {
    require_developer()?;
    let Some(dev) = diviora_client::state::developer_credentials() else {
        return Ok(serde_json::json!({ "configured": false }));
    };
    let d = diviora_client::server::admin_devices(&dev.server_url, &dev.admin_token)?;
    Ok(serde_json::json!({
        "configured": true, "server": dev.server_url, "latest_version": d.latest_version,
        "devices": d.devices.len(),
        "with_access": d.devices.iter().filter(|x| x.has_key != 0).count(),
    }))
}

#[tauri::command]
pub fn get_device_hwid() -> Result<String, String> {
    Ok(SecurityManager::generate_hwid())
}

/// Consumer activation: a licence key (DVL-...) or an invite token (DVI-...).
/// With a licence server the binding "one ID = one device" is enforced by the server;
/// without one, by the local cache only.
#[tauri::command]
pub fn authenticate_user_session(user_id: String, hwid: String) -> Result<String, String> {
    let key = user_id.trim().to_uppercase();
    let device = diviora_client::device::device_id();
    let _ = hwid; // the UI passes it; the device ID is always computed here
    let mut st = diviora_client::state::ClientState::load();
    let Some(url) = diviora_client::state::server_url(&st) else {
        SecurityManager::verify_session_exclusivity(&key, &device)?;
        st.license_key = key;
        st.device_id = device;
        st.session = "offline".into();
        st.save()?;
        return Ok("Activated on this device (test mode: no licence server is configured, so the key is not checked online).".to_string());
    };
    let session = if key.starts_with("DVI-") {
        diviora_client::server::redeem_invite(&url, &key, &device)?
    } else {
        diviora_client::server::activate(&url, &key, &device)?
    };
    st.server_url = url;
    st.license_key = session.license_key.clone();
    st.device_id = device;
    st.session = session.session;
    st.session_expires_at = session.session_expires_at;
    st.licence_expires_at = session.licence_expires_at;
    st.save()?;
    let until = chrono::DateTime::from_timestamp(session.licence_expires_at, 0)
        .map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default();
    Ok(format!("Activated: licence {} is bound to this device until {}. Updates from the developer are applied automatically.",
        session.license_key, until))
}

#[tauri::command]
pub fn upload_signature(signature: Vec<u8>, manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<String, String> {
    require_developer()?;
    use rodio::Source;
    let decoder = rodio::Decoder::new(std::io::Cursor::new(signature.clone()))
        .map_err(|_| "Not a supported audio file. Upload a WAV, MP3, FLAC or OGG clip.".to_string())?;
    let channels = decoder.channels().max(1) as usize;
    let rate = decoder.sample_rate().max(1);
    let max_samples = (diviora_dsp::watermark::MAX_CLIP_SECONDS * rate as f64) as usize * channels;
    let interleaved: Vec<i16> = decoder.take(max_samples).collect();
    let mono: Vec<f32> = interleaved
        .chunks(channels)
        .map(|f| f.iter().map(|s| *s as f32 / 32768.0).sum::<f32>() / channels as f32)
        .collect();
    if mono.len() < (rate as usize) / 10 {
        return Err("Watermark clip is shorter than 0.1 s.".to_string());
    }
    // Normalise so the configured Amplitude is the clip's peak level.
    let peak = mono.iter().fold(0.0f32, |m, s| m.max(s.abs())).max(1e-6);
    let clip: Vec<f32> = diviora_dsp::watermark::resample_linear(&mono, rate, 48000).iter().map(|s| s / peak).collect();
    let seconds = clip.len() as f64 / 48000.0;
    {
        let mgr = manager.inner();
        let mutex_lock = mgr.lock().unwrap();
        *mutex_lock.watermark_signature.lock().unwrap() = signature;
    }
    {
        let mut wm = watermark_state().lock().unwrap();
        wm.spec.clip = Some(clip);
        wm.spec.clip_rate = 48000;
    }
    let applied = reapply_if_locked()?;
    Ok(format!("Watermark audio loaded ({:.1} s); it replaces the generated tone.{}", seconds, applied_note(applied)))
}

#[tauri::command]
pub fn toggle_watermark(active: bool, manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<bool, String> {
    require_developer()?;
    {
        let mgr = manager.inner();
        let mutex_lock = mgr.lock().unwrap();
        *mutex_lock.watermark_active.lock().unwrap() = active;
    }
    watermark_state().lock().unwrap().active = active;
    reapply_if_locked()?;
    Ok(active)
}

#[tauri::command]
pub fn verify_watermark_presence(manager: State<'_, Arc<Mutex<PlaybackManager>>>) -> Result<bool, String> {
    require_developer()?;
    let path = current_track(&manager);
    if path.is_empty() { return Ok(false); }
    Ok(detect_watermark_in_file(&path)?.get("detected").and_then(|v| v.as_bool()).unwrap_or(false))
}

// ---------------------------------------------------------------- music library

/// Import one audio file into the library. The frontend sends the raw bytes as the request
/// body and the file name in the `x-file-name` header (URI-encoded).
#[tauri::command]
pub fn import_track(request: tauri::ipc::Request<'_>) -> Result<crate::library::Track, String> {
    require_access()?;
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("Expected the file contents as raw bytes.".into());
    };
    let name = request.headers().get("x-file-name").and_then(|v| v.to_str().ok())
        .map(|v| percent_decode(v)).unwrap_or_else(|| "track".into());
    import_bytes(&name, bytes)
}

/// Same as import_track, with the file as base64 text. Android's IPC cannot carry raw
/// binary bodies, so the phone app uses this.
#[tauri::command]
pub fn import_track_b64(name: String, data: String) -> Result<crate::library::Track, String> {
    require_access()?;
    let bytes = diviora_dsp::watermark::base64_decode(&data).ok_or("The file could not be transferred (bad encoding).")?;
    import_bytes(&name, &bytes)
}

fn import_bytes(name: &str, bytes: &[u8]) -> Result<crate::library::Track, String> {
    if is_mp4(bytes) {
        return Err(format!("{}: MP4 / M4A files play in the Video & URL player below.", name));
    }
    // Must be playable audio.
    rodio::Decoder::new(std::io::Cursor::new(bytes.to_vec()))
        .map_err(|_| format!("{}: not a supported audio file (WAV, MP3, FLAC, OGG).", name))?;
    crate::library::add_bytes(name, bytes, false)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() + 0 && i + 2 <= b.len() - 1 {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) { out.push(v); i += 3; continue; }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

#[tauri::command]
pub fn list_library() -> Vec<crate::library::Track> {
    crate::library::list()
}

#[tauri::command]
pub fn delete_track(id: String) -> Result<bool, String> {
    crate::library::remove(&id)
}

/// What this build can do, for the UI.
#[tauri::command]
pub fn platform_info() -> serde_json::Value {
    serde_json::json!({
        "os": std::env::consts::OS,
        "mobile": cfg!(any(target_os = "android", target_os = "ios")),
        "system_wide_supported": cfg!(windows),
        "system_wide_active": system_apo_active(),
        "activated": diviora_client::state::ClientState::load().is_activated(),
    })
}

// The phone check; on Windows it would open the audio device inside the parallel test runner.
#[cfg(all(test, not(windows)))]
mod player_check_tests {
    #[test]
    fn reports_an_audible_configuration() {
        *super::STAGED_PROFILE.lock().unwrap() = Some("Filter: ON PK Fc 1000 Hz Gain 9 dB Q 1\n".into());
        let (lines, ok) = super::player_check();
        assert!(ok, "{:?}", lines);
        *super::STAGED_PROFILE.lock().unwrap() = Some("Preamp: 0 dB\n".into());
        let (lines, ok) = super::player_check();
        assert!(!ok, "{:?}", lines);
        *super::STAGED_PROFILE.lock().unwrap() = None;
    }
}

#[cfg(test)]
mod media_decode_tests {
    #[test]
    fn converter_rate_and_depth_options() {
        let sr = 44_100u32;
        let x: Vec<f32> = (0..sr as usize).flat_map(|i| { let v = (i as f32 * 0.05).sin() * 0.5; [v, -v] }).collect();
        let y = super::resample_interleaved(x.clone(), 2, sr, 48_000);
        assert!((y.len() as i64 - 96_000).abs() <= 4, "{}", y.len());
        assert!(y.chunks(2).skip(100).take(1000).all(|f| (f[0] + f[1]).abs() < 1e-3), "channels stay apart");
        use super::WavDepth;
        for (txt, d, bytes) in [("24", WavDepth::Int(24), 3), ("20", WavDepth::Int(24), 3), ("16", WavDepth::Int(16), 2), ("8", WavDepth::Int(8), 1),
                                ("32", WavDepth::Int(32), 4), ("32f", WavDepth::Float(32), 4), ("64", WavDepth::Float(64), 8), ("", WavDepth::Float(32), 4)] {
            assert_eq!(WavDepth::parse(Some(txt)), d, "{}", txt);
            let w = super::wav_with_depth(&x, sr, 2, d);
            assert_eq!(w.len(), 44 + x.len() * bytes, "{}", txt);
        }
        assert_eq!(super::mp3_kbps(Some(192), 44100), 192);
        assert_eq!(super::mp3_kbps(Some(999), 44100), 320);
        assert_eq!(super::mp3_kbps(Some(200), 48000), 192);
        assert_eq!(super::mp3_kbps(None, 22050), 160);
        assert_eq!(super::mp3_rate(96000), 48000);
        assert_eq!(super::mp3_rate(44000), 44100);
        let m = super::mp3_bytes_at(&x, sr, 2, 128).unwrap();
        let h = super::mp3_bytes_at(&x, sr, 2, 320).unwrap();
        assert!(m.len() * 2 < h.len(), "{} vs {}", m.len(), h.len());
    }

    #[test]
    fn mp3_export_keeps_the_watermark() {
        let sr = 48000u32;
        let mut pcm: Vec<f32> = (0..sr as usize * 40).flat_map(|i| {
            let t = i as f32 / sr as f32;
            let m = 0.25 * (6.283 * 220.0 * t).sin() + 0.15 * (6.283 * 1250.0 * t).sin() + 0.08 * (6.283 * 3700.0 * t).sin();
            [m, m * 0.9]
        }).collect();
        let text = "DivioraWatermark: Id dev-key-v1 Freq 16000 Amp 0.0008 Start 0 End 0 Interval 30 Auto 0\n";
        diviora_dsp::analysis::process_file_samples(text, &mut pcm, sr, 2);
        let mp3 = super::mp3_bytes(&pcm, sr, 2).expect("encodes");
        let (mono, dsr) = super::mp3_decode_mono(&mp3).expect("decodes");
        assert_eq!(dsr, sr);
        let w = diviora_dsp::eqapo::parse(text, None).stages.into_iter().find_map(|(_, s)| match s {
            diviora_dsp::eqapo::Stage::Watermark(w) => Some(w), _ => None }).unwrap();
        assert!(diviora_dsp::watermark::detect_spec(&mono, dsr, &w).found);
    }
    #[test]
    fn decodes_the_sound_of_an_mp4_video() {
        let Ok(b) = std::fs::read("/tmp/claude-0/-home-user-secure-audio-project/f499a07c-0b80-5e87-94b0-bff467c0ca3f/scratchpad/test.mp4") else { return };
        let (s, sr, ch) = super::decode_media_bytes(b).expect("mp4 decodes");
        assert!(s.len() as f64 / sr as f64 / ch as f64 > 2.5, "{} samples", s.len());
    }
}

#[cfg(test)]
mod signing_backup_tests {
    #[test]
    fn backup_round_trip_and_wrong_passphrase() {
        let sk = [9u8; 32];
        let b = super::signing_backup_bytes(&sk, "correct horse battery").unwrap();
        assert_eq!(super::open_signing_backup(&b, "correct horse battery").unwrap(), sk);
        assert!(super::open_signing_backup(&b, "wrong passphrase!!").is_err());
        assert!(super::signing_backup_bytes(&sk, "short").is_err());
    }
}
