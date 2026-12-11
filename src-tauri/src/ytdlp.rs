//! PC only: yt-dlp (public domain / Unlicense, https://github.com/yt-dlp/yt-dlp) as the second
//! link reader, for the many sites Diviora's own readers do not know. Downloaded from yt-dlp's
//! official GitHub release into the app's own folder, checked against the release's published
//! SHA-256 list, and refreshed weekly (sites change often). It is only asked where a link's
//! media is; Diviora loads the sound itself and plays it through its player.

use crate::links::{Audio, Found};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::time::Duration;

const NO_WINDOW: u32 = 0x0800_0000;
const RELEASE: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/";

pub fn exe() -> PathBuf { diviora_client::state::client_dir().join("tools").join("yt-dlp.exe") }

pub fn version() -> Option<String> {
    let out = std::process::Command::new(exe()).arg("--version").creation_flags(NO_WINDOW).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Days since yt-dlp was installed or refreshed.
pub fn age_days() -> Option<u64> {
    std::fs::metadata(exe()).ok()?.modified().ok()?.elapsed().ok().map(|d| d.as_secs() / 86_400)
}

/// Downloads the current yt-dlp.exe and checks it against the release's SHA-256 list.
pub fn install() -> Result<String, String> {
    use sha2::Digest;
    let a = crate::links::agent();
    let sums = a.get(&format!("{}SHA2-256SUMS", RELEASE)).call().map_err(|e| format!("yt-dlp's release could not be reached ({})", e.kind()))?
        .into_string().map_err(|e| e.to_string())?;
    let want = sums.lines().find_map(|l| {
        let (h, n) = l.split_once(char::is_whitespace)?;
        (n.trim().trim_start_matches('*') == "yt-dlp.exe").then(|| h.trim().to_lowercase())
    }).ok_or("yt-dlp's checksum list has no yt-dlp.exe")?;
    let r = a.get(&format!("{}yt-dlp.exe", RELEASE)).timeout(Duration::from_secs(300)).call().map_err(|e| format!("yt-dlp could not be downloaded ({})", e.kind()))?;
    let mut bytes = Vec::new();
    r.into_reader().take(100 * 1024 * 1024).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let got: String = sha2::Sha256::digest(&bytes).iter().map(|b| format!("{:02x}", b)).collect();
    if got != want { return Err("the downloaded yt-dlp did not match its published checksum; not installed".into()); }
    let path = exe();
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("new");
    std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(version().unwrap_or_else(|| "installed".into()))
}

fn ensure() -> Result<(), String> {
    match age_days() {
        None => install().map(|_| ()),
        Some(d) if d >= 7 => { let _ = install(); Ok(()) } // keep the old one if refreshing fails
        _ => Ok(()),
    }
}

/// Where the media of a link is, as yt-dlp finds it.
pub fn resolve(link: &str) -> Result<Found, String> {
    ensure()?;
    let mut child = std::process::Command::new(exe())
        .args(["-J", "--no-playlist", "--no-warnings", "--no-progress", "-f",
               "bestaudio[acodec^=mp4a]/bestaudio[ext=m4a]/bestaudio[acodec=mp3]/best[acodec^=mp4a]/best[ext=mp4]/best", link])
        .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .creation_flags(NO_WINDOW).spawn().map_err(|e| e.to_string())?;
    let mut out = String::new();
    let mut err = String::new();
    let (mut so, mut se) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let t = std::thread::spawn(move || { let mut e = String::new(); let _ = se.read_to_string(&mut e); e });
    let _ = so.read_to_string(&mut out);
    let _ = child.wait();
    err.push_str(&t.join().unwrap_or_default());
    let v: serde_json::Value = serde_json::from_str(&out).map_err(|_| {
        let line = err.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("no answer").replace("ERROR: ", "");
        format!("yt-dlp: {}", line.chars().take(200).collect::<String>())
    })?;
    let url = v["url"].as_str().ok_or("yt-dlp found no single stream for this link")?.to_string();
    let proto = v["protocol"].as_str().unwrap_or("https");
    let headers: Vec<(String, String)> = v["http_headers"].as_object().map(|o| o.iter()
        .filter_map(|(k, x)| Some((k.clone(), x.as_str()?.to_string()))).collect()).unwrap_or_default();
    let picture = v["formats"].as_array().and_then(|fs| fs.iter()
        .filter(|f| f["vcodec"].as_str().map(|c| c != "none").unwrap_or(false) && f["acodec"].as_str().map(|c| c != "none").unwrap_or(false)
            && f["ext"].as_str() == Some("mp4") && f["protocol"].as_str().map(|p| p.starts_with("http")).unwrap_or(false)
            && f["height"].as_u64().unwrap_or(0) <= 720)
        .max_by_key(|f| f["height"].as_u64().unwrap_or(0))
        .and_then(|f| f["url"].as_str()).map(str::to_string)).unwrap_or_default();
    Ok(Found {
        site: v["extractor_key"].as_str().unwrap_or("yt-dlp").to_string(),
        title: v["title"].as_str().unwrap_or("").chars().take(200).collect(),
        play_url: picture,
        audio: if proto.contains("m3u8") { Audio::Hls(url) } else { Audio::File(url) },
        headers,
    })
}
