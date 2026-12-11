//! YouTube links played through the Diviora player (phones): the app asks YouTube's own
//! player service for the video's streams (the way NewPipe-type apps do), plays the picture
//! muted and the sound through the Diviora player (configuration + watermark).
//!
//! Own implementation of the public "player" request (no GPL code). Only the link the user
//! pasted is sent to YouTube; nothing about the configuration or the device.

use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

#[derive(serde::Serialize, Clone, Debug)]
pub struct Streams {
    pub title: String,
    pub duration: f64,
    /// Picture for the in-app video element (muted).
    pub video_url: String,
    /// Sound (MP4 / AAC, which the Diviora player decodes).
    pub audio_url: String,
    pub audio_size: u64,
    /// The client the streams were asked for (its app identity is used for the download).
    #[serde(skip)]
    pub user_agent: String,
}

struct Client {
    name: &'static str,
    id: &'static str,
    version: &'static str,
    ua: &'static str,
    extra: &'static [(&'static str, serde_json::Value)],
}

fn clients() -> Vec<Client> {
    vec![
        Client {
            name: "ANDROID_VR",
            id: "28",
            version: "1.62.27",
            ua: "com.google.android.apps.youtube.vr.oculus/1.62.27 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
            extra: &[],
        },
        Client {
            name: "IOS",
            id: "5",
            version: "20.10.4",
            ua: "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
            extra: &[],
        },
        Client {
            name: "ANDROID_VR",
            id: "28",
            version: "1.57.29",
            ua: "com.google.android.apps.youtube.vr.oculus/1.57.29 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
            extra: &[],
        },
    ]
}

/// The 11-character video ID of a YouTube link, if it is one.
pub fn video_id(link: &str) -> Option<String> {
    let l = link.trim();
    let rest = l.strip_prefix("https://").or_else(|| l.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.trim_start_matches("www.").trim_start_matches("m.").trim_start_matches("music.");
    let id = if host == "youtu.be" {
        path.split(['?', '/', '#']).next().unwrap_or("").to_string()
    } else if host == "youtube.com" || host == "youtube-nocookie.com" {
        let (p, q) = path.split_once('?').unwrap_or((path, ""));
        if let Some(v) = q.split('&').find_map(|kv| kv.strip_prefix("v=")) {
            v.split('#').next().unwrap_or("").to_string()
        } else {
            let mut parts = p.split('/');
            match parts.next() {
                Some("embed" | "shorts" | "live" | "v") => parts.next().unwrap_or("").split('#').next().unwrap_or("").to_string(),
                _ => String::new(),
            }
        }
    } else {
        return None;
    };
    (id.len() == 11 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')).then_some(id)
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(15)).timeout_read(Duration::from_secs(30)).build()
}

fn ask_player(id: &str, c: &Client) -> Result<serde_json::Value, String> {
    let mut client = if c.name == "IOS" {
        serde_json::json!({
            "clientName": c.name, "clientVersion": c.version,
            "deviceMake": "Apple", "deviceModel": "iPhone16,2", "osName": "iPhone", "osVersion": "18.3.2.22D82",
            "hl": "en", "gl": "US", "timeZone": "UTC", "utcOffsetMinutes": 0
        })
    } else {
        serde_json::json!({
            "clientName": c.name, "clientVersion": c.version,
            "deviceMake": "Oculus", "deviceModel": "Quest 3",
            "androidSdkVersion": 32, "osName": "Android", "osVersion": "12L",
            "hl": "en", "gl": "US", "timeZone": "UTC", "utcOffsetMinutes": 0
        })
    };
    for (k, v) in c.extra {
        client[*k] = v.clone();
    }
    let body = serde_json::json!({
        "context": { "client": client },
        "videoId": id,
        "playbackContext": { "contentPlaybackContext": { "html5Preference": "HTML5_PREF_WANTS" } },
        "contentCheckOk": true, "racyCheckOk": true
    });
    agent()
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .set("User-Agent", c.ua)
        .set("X-YouTube-Client-Name", c.id)
        .set("X-YouTube-Client-Version", c.version)
        .set("Origin", "https://www.youtube.com")
        .send_json(body)
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => format!("YouTube answered with error {}.", code),
            other => format!("YouTube could not be reached: {}", other),
        })?
        .into_json()
        .map_err(|e| e.to_string())
}

/// Picks the streams from a player answer.
pub fn pick(v: &serde_json::Value) -> Result<Streams, String> {
    let status = v["playabilityStatus"]["status"].as_str().unwrap_or("");
    if status != "OK" {
        let reason = v["playabilityStatus"]["reason"].as_str().unwrap_or("not playable");
        return Err(format!("YouTube: {} ({}).", reason, status.to_lowercase()));
    }
    let sd = &v["streamingData"];
    let empty = vec![];
    let adaptive = sd["adaptiveFormats"].as_array().unwrap_or(&empty);
    let muxed = sd["formats"].as_array().unwrap_or(&empty);
    let num = |f: &serde_json::Value, k: &str| -> u64 {
        f[k].as_u64().or_else(|| f[k].as_str().and_then(|s| s.parse().ok())).unwrap_or(0)
    };
    let mime = |f: &serde_json::Value| f["mimeType"].as_str().unwrap_or("").to_string();
    let has_url = |f: &&serde_json::Value| f["url"].as_str().is_some_and(|u| u.starts_with("https://"));

    let audio = adaptive.iter().filter(has_url)
        .filter(|f| mime(f).starts_with("audio/mp4"))
        .max_by_key(|f| num(f, "bitrate"))
        .ok_or("YouTube did not offer a sound stream the player can read.")?;
    // Picture: an MP4 the phone's WebView plays (muxed 360p first: it always plays; else
    // the best H.264 video up to 720p).
    let video = muxed.iter().filter(has_url).find(|f| mime(f).starts_with("video/mp4"))
        .or_else(|| adaptive.iter().filter(has_url)
            .filter(|f| mime(f).starts_with("video/mp4") && mime(f).contains("avc1") && num(f, "height") <= 720)
            .max_by_key(|f| num(f, "height")));
    let duration = v["videoDetails"]["lengthSeconds"].as_str().and_then(|s| s.parse::<f64>().ok())
        .or_else(|| audio["approxDurationMs"].as_str().and_then(|s| s.parse::<f64>().ok()).map(|ms| ms / 1000.0))
        .unwrap_or(0.0);
    Ok(Streams {
        title: v["videoDetails"]["title"].as_str().unwrap_or("YouTube").to_string(),
        duration,
        // (The picture is shown by YouTube's own player; this link is informational.)
        video_url: video.and_then(|v| v["url"].as_str()).unwrap_or("").to_string(),
        audio_url: audio["url"].as_str().unwrap_or("").to_string(),
        audio_size: num(audio, "contentLength"),
        user_agent: String::new(),
    })
}

/// Streams of a YouTube link.
pub fn resolve(link: &str) -> Result<Streams, String> {
    let id = video_id(link).ok_or("This is not a YouTube video link.")?;
    let mut last = String::from("YouTube did not answer.");
    for c in clients() {
        match ask_player(&id, &c).and_then(|v| pick(&v)) {
            Ok(mut s) => {
                s.user_agent = c.ua.to_string();
                // A stream the client may not fetch is refused at once: try the next client.
                if probe(&s) { return Ok(s); }
                last = "YouTube refused the sound stream.".into();
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Can the first bytes of the sound stream be read?
fn probe(s: &Streams) -> bool {
    let sep = if s.audio_url.contains('?') { '&' } else { '?' };
    agent().get(&format!("{}{}range=0-1023", s.audio_url, sep)).set("User-Agent", &s.user_agent).call().is_ok()
}

/// Downloads the sound stream to `path` in pieces (YouTube slows down single large
/// requests). `progress(done, total)`.
pub fn download_audio(s: &Streams, path: &Path, mut progress: impl FnMut(u64, u64)) -> Result<(), String> {
    const PIECE: u64 = 4 * 1024 * 1024;
    const MAX: u64 = 1024 * 1024 * 1024;
    let total = s.audio_size;
    if total > MAX {
        return Err("The sound of this video is too large.".into());
    }
    let mut out = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let a = agent();
    let mut done: u64 = 0;
    loop {
        let end = if total > 0 { (done + PIECE).min(total) - 1 } else { done + PIECE - 1 };
        let sep = if s.audio_url.contains('?') { '&' } else { '?' };
        let url = format!("{}{}range={}-{}", s.audio_url, sep, done, end);
        let mut tries = 0;
        let resp = loop {
            match a.get(&url).set("User-Agent", &s.user_agent).call() {
                Ok(r) => break r,
                Err(e) if tries < 3 => {
                    tries += 1;
                    let _ = e;
                    std::thread::sleep(Duration::from_millis(600 * tries));
                }
                Err(ureq::Error::Status(code, _)) => return Err(format!("YouTube refused the sound stream (error {}).", code)),
                Err(e) => return Err(format!("The sound stream stopped: {}", e)),
            }
        };
        let mut buf = Vec::with_capacity(PIECE as usize);
        resp.into_reader().take(PIECE + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        if buf.is_empty() {
            break;
        }
        out.write_all(&buf).map_err(|e| e.to_string())?;
        done += buf.len() as u64;
        progress(done, total);
        if (total > 0 && done >= total) || (total == 0 && (buf.len() as u64) < PIECE) || done > MAX {
            break;
        }
    }
    if done == 0 {
        return Err("The sound stream was empty.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_video_ids() {
        let id = "dQw4w9WgXcQ";
        for l in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://m.youtube.com/watch?feature=share&v=dQw4w9WgXcQ&t=3",
            "https://youtu.be/dQw4w9WgXcQ?si=abc",
            "https://youtube.com/shorts/dQw4w9WgXcQ",
            "https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=x",
            "https://www.youtube.com/live/dQw4w9WgXcQ?feature=x",
        ] {
            assert_eq!(video_id(l).as_deref(), Some(id), "{}", l);
        }
        assert_eq!(video_id("https://example.com/watch?v=dQw4w9WgXcQ"), None);
        assert_eq!(video_id("https://www.youtube.com/watch?v=short"), None);
    }

    #[test]
    fn picks_aac_sound_and_playable_picture() {
        let v = serde_json::json!({
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {"title": "T", "lengthSeconds": "212"},
            "streamingData": {
                "formats": [{"itag": 18, "url": "https://v/18", "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\""}],
                "adaptiveFormats": [
                    {"itag": 251, "url": "https://a/251", "mimeType": "audio/webm; codecs=\"opus\"", "bitrate": 160000},
                    {"itag": 139, "url": "https://a/139", "mimeType": "audio/mp4; codecs=\"mp4a.40.5\"", "bitrate": 50000},
                    {"itag": 140, "url": "https://a/140", "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "bitrate": 130000, "contentLength": "3433000"}
                ]
            }
        });
        let s = pick(&v).unwrap();
        assert_eq!(s.audio_url, "https://a/140");
        assert_eq!(s.video_url, "https://v/18");
        assert_eq!(s.audio_size, 3433000);
        assert_eq!(s.duration, 212.0);
        let bad = serde_json::json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in"}});
        assert!(pick(&bad).unwrap_err().contains("Sign in"));
    }
}
