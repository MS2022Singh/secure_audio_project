//! Security alerts for the developer. When something suspicious happens on a device
//! (developer-password lockout, a debugger attached, a locked configuration altered), it is
//! written to a local log and, if a licence server is configured, reported to it so the
//! developer sees it in the developer panel. Only the kind of event, a fixed description and
//! the time are sent: never configuration data, passwords, tokens or file contents.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct Event {
    pub at: i64,
    pub kind: String,
    pub detail: String,
}

static REPORTED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// Set by the password check when too many wrong passwords start a lockout.
pub static LOCKOUT_STARTED: AtomicBool = AtomicBool::new(false);

fn log_path() -> PathBuf {
    super::SecurityManager::get_sec_dir().join("security_events.json")
}

pub fn local_events() -> Vec<Event> {
    std::fs::read_to_string(log_path()).ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Record an event (once per kind and detail per app run) and send it to the licence server.
pub fn report(kind: &str, detail: &str) {
    {
        let mut r = REPORTED.lock().unwrap();
        let set = r.get_or_insert_with(HashSet::new);
        if !set.insert(format!("{}|{}", kind, detail)) { return; }
    }
    let mut ev = local_events();
    ev.push(Event { at: chrono::Utc::now().timestamp(), kind: kind.into(), detail: detail.into() });
    let skip = ev.len().saturating_sub(200);
    let ev: Vec<Event> = ev.into_iter().skip(skip).collect();
    if let Some(d) = log_path().parent() { let _ = std::fs::create_dir_all(d); }
    if let Ok(t) = serde_json::to_string(&ev) { let _ = std::fs::write(log_path(), t); }

    let (kind, detail) = (kind.to_string(), detail.to_string());
    std::thread::spawn(move || {
        let st = diviora_client::state::ClientState::load();
        if let Some(url) = diviora_client::state::server_url(&st) {
            let device = diviora_client::device::device_id();
            let _ = diviora_client::server::report_security_event(&url, &kind, &detail, &device, &st.license_key);
        }
    });
}

/// Is a debugger attached to this app?
pub fn debugger_attached() -> bool {
    #[cfg(windows)]
    unsafe {
        if windows_sys::Win32::System::Diagnostics::Debug::IsDebuggerPresent() != 0 { return true; }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
            if let Some(pid) = s.lines().find_map(|l| l.strip_prefix("TracerPid:")) {
                return pid.trim() != "0";
            }
        }
    }
    false
}

/// Checks run at start-up and every minute.
pub fn run_checks() {
    if debugger_attached() {
        report("debugger_detected", "A debugger was attached to Diviora.");
    }
    if LOCKOUT_STARTED.swap(false, Ordering::Relaxed) {
        report("dev_password_lockout", "Several wrong developer passwords in a row: developer access paused.");
    }
    #[cfg(windows)]
    if let Some(st) = crate::apo_config::read_status() {
        let e = st.get("last_error").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
        if e.contains("not a diviora") || e.contains("decrypt failed") || e.contains("invalid size") || e.contains("short read") {
            report("locked_config_tampered", "The locked configuration file in Windows audio was altered or replaced.");
        }
    }
}

pub fn start_monitor() {
    std::thread::spawn(|| loop {
        run_checks();
        std::thread::sleep(std::time::Duration::from_secs(60));
    });
}
