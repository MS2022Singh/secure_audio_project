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
    /// Device kind, which decides the context shape: "ios", "androidvr" or "tvembed".
    kind: &'static str,
    extra: &'static [(&'static str, serde_json::Value)],
}

fn clients() -> Vec<Client> {
    vec![
        Client {
            name: "ANDROID_VR",
            id: "28",
            version: "1.62.27",
            ua: "com.google.android.apps.youtube.vr.oculus/1.62.27 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
            kind: "androidvr",
            extra: &[],
        },
        Client {
            name: "IOS",
            id: "5",
            version: "20.10.4",
            ua: "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
            kind: "ios",
            extra: &[],
        },
        // TV embedded player: a different request path that often still returns direct stream
        // URLs when the app clients are turned away ("sign in to confirm you're not a bot").
        Client {
            name: "TVHTML5_SIMPLY_EMBEDDED_PLAYER",
            id: "85",
            version: "2.0",
            ua: "Mozilla/5.0 (PlayStation; PlayStation 4/12.00) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.0 Safari/605.1.15",
            kind: "tvembed",
            extra: &[],
        },
        Client {
            name: "ANDROID_VR",
            id: "28",
            version: "1.57.29",
            ua: "com.google.android.apps.youtube.vr.oculus/1.57.29 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
            kind: "androidvr",
            extra: &[],
        },
    ]
}

fn label(c: &Client) -> String { format!("{} {}", c.name, c.version) }

/// Clients in order, the one that worked last time first (the resolver's memory).
fn ordered_clients() -> Vec<Client> {
    let mut v = clients();
    if let Some(r) = crate::links::remembered("youtube_client") {
        if let Some(i) = v.iter().position(|c| label(c) == r) {
            let c = v.remove(i);
            v.insert(0, c);
        }
    }
    v
}

/// Inspector: whether each YouTube method still works (a short public test video; only the
/// first 64 KB of its sound are loaded).
pub fn inspect() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let visitor = visitor_data();
    out.push(("visitor ID".to_string(), if visitor.is_some() { "✔ received".into() } else { "✖ not received (YouTube may refuse streams)".into() }));
    let a = agent();
    for c in clients() {
        let r = ask_player("jNQXAC9IVRw", &c, visitor.as_deref()).and_then(|v| pick(&v)).and_then(|mut s| {
            s.user_agent = c.ua.to_string();
            let b = get_piece(&a, &s, 0, 65535).map_err(|e| format!("sound stream refused ({})", e))?;
            if b.len() < 1024 { return Err("sound stream empty".into()); }
            Ok(())
        });
        out.push((label(&c), match r { Ok(()) => "✔ works".into(), Err(e) => format!("✖ {}", e) }));
    }
    out.push(("method used first".into(), crate::links::remembered("youtube_client").unwrap_or_else(|| "(none yet)".into())));
    out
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

/// A visitor ID like the one a browser gets (YouTube ties stream links to it).
fn visitor_data() -> Option<String> {
    let t = agent().get("https://www.youtube.com/sw.js_data")
        .set("User-Agent", "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Mobile Safari/537.36")
        .call().ok()?.into_string().ok()?;
    let v: serde_json::Value = serde_json::from_str(t.trim_start_matches(")]}'").trim()).ok()?;
    v[0][2][0][0][13].as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

fn ask_player(id: &str, c: &Client, visitor: Option<&str>) -> Result<serde_json::Value, String> {
    let mut client = match c.kind {
        "ios" => serde_json::json!({
            "clientName": c.name, "clientVersion": c.version,
            "deviceMake": "Apple", "deviceModel": "iPhone16,2", "osName": "iPhone", "osVersion": "18.3.2.22D82",
            "hl": "en", "gl": "US", "timeZone": "UTC", "utcOffsetMinutes": 0
        }),
        "tvembed" => serde_json::json!({
            "clientName": c.name, "clientVersion": c.version, "clientScreen": "EMBED",
            "hl": "en", "gl": "US", "timeZone": "UTC", "utcOffsetMinutes": 0
        }),
        _ => serde_json::json!({
            "clientName": c.name, "clientVersion": c.version,
            "deviceMake": "Oculus", "deviceModel": "Quest 3",
            "androidSdkVersion": 32, "osName": "Android", "osVersion": "12L",
            "hl": "en", "gl": "US", "timeZone": "UTC", "utcOffsetMinutes": 0
        }),
    };
    for (k, v) in c.extra {
        client[*k] = v.clone();
    }
    if let Some(vd) = visitor {
        client["visitorData"] = serde_json::Value::String(vd.to_string());
    }
    let mut context = serde_json::json!({ "client": client });
    if c.kind == "tvembed" {
        // The embedded player reports the page it is embedded on.
        context["thirdParty"] = serde_json::json!({ "embedUrl": "https://www.youtube.com/" });
    }
    let body = serde_json::json!({
        "context": context,
        "videoId": id,
        "playbackContext": { "contentPlaybackContext": { "html5Preference": "HTML5_PREF_WANTS" } },
        "contentCheckOk": true, "racyCheckOk": true
    });
    let mut req = agent()
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .set("User-Agent", c.ua);
    if let Some(vd) = visitor {
        req = req.set("X-Goog-Visitor-Id", vd);
    }
    req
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

/// Streams of a YouTube link (first client that answers).
pub fn resolve(link: &str) -> Result<Streams, String> {
    let id = video_id(link).ok_or("This is not a YouTube video link.")?;
    let visitor = visitor_data();
    let mut last = String::from("YouTube did not answer.");
    for c in ordered_clients() {
        match ask_player(&id, &c, visitor.as_deref()).and_then(|v| pick(&v)) {
            Ok(mut s) => { s.user_agent = c.ua.to_string(); return Ok(s); }
            Err(e) => last = format!("{}: {}", c.name, e),
        }
    }
    Err(last)
}

/// One piece of the sound stream: with the `range` link parameter, else with a Range header.
fn get_piece(a: &ureq::Agent, s: &Streams, from: u64, to: u64) -> Result<Vec<u8>, String> {
    let sep = if s.audio_url.contains('?') { '&' } else { '?' };
    let tries: [(String, Option<String>); 2] = [
        (format!("{}{}range={}-{}", s.audio_url, sep, from, to), None),
        (s.audio_url.clone(), Some(format!("bytes={}-{}", from, to))),
    ];
    let mut last = String::new();
    for (url, header) in tries.iter() {
        for attempt in 0..2 {
            let mut req = a.get(url).set("User-Agent", &s.user_agent);
            if let Some(h) = header { req = req.set("Range", h); }
            match req.call() {
                Ok(r) => {
                    let mut buf = Vec::with_capacity((to - from + 1) as usize);
                    r.into_reader().take(to - from + 2).read_to_end(&mut buf).map_err(|e| e.to_string())?;
                    return Ok(buf);
                }
                Err(ureq::Error::Status(code, _)) => { last = format!("error {}", code); if code == 403 || code == 404 { break; } }
                Err(e) => last = e.to_string(),
            }
            std::thread::sleep(Duration::from_millis(500 * (attempt + 1)));
        }
    }
    Err(last)
}

/// Loads the sound of a YouTube link into `path`, in pieces. If YouTube refuses a piece, the
/// stream is asked for again with the next client and loading goes on from the same point.
/// `progress(done, total)`. Returns the streams used.
pub fn fetch_audio(link: &str, path: &Path, mut progress: impl FnMut(u64, u64)) -> Result<Streams, String> {
    const PIECE: u64 = 4 * 1024 * 1024;
    const MAX: u64 = 1024 * 1024 * 1024;
    let id = video_id(link).ok_or("This is not a YouTube video link.")?;
    let visitor = visitor_data();
    let mut out = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let a = agent();
    let mut done: u64 = 0;
    let mut notes: Vec<String> = Vec::new();
    let mut used: Option<Streams> = None;
    for c in ordered_clients() {
        let mut s = match ask_player(&id, &c, visitor.as_deref()).and_then(|v| pick(&v)) {
            Ok(s) => s,
            Err(e) => { notes.push(format!("{}: {}", c.name, e)); continue; }
        };
        s.user_agent = c.ua.to_string();
        // Another client may offer the same sound with another size: only continue a
        // partly loaded stream with the same one.
        if done > 0 && used.as_ref().is_some_and(|u| u.audio_size != s.audio_size) {
            notes.push(format!("{}: different stream", c.name));
            continue;
        }
        let total = s.audio_size;
        if total > MAX { return Err("The sound of this video is too large.".into()); }
        let mut failed = None;
        loop {
            let end = if total > 0 { (done + PIECE).min(total) - 1 } else { done + PIECE - 1 };
            match get_piece(&a, &s, done, end) {
                Ok(buf) if buf.is_empty() => break,
                Ok(buf) => {
                    let n = buf.len().min((end - done + 1) as usize);
                    out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                    done += n as u64;
                    progress(done, total);
                    if (total > 0 && done >= total) || (total == 0 && (n as u64) < PIECE) || done > MAX { break; }
                }
                Err(e) => { failed = Some(e); break; }
            }
        }
        used = Some(s);
        match failed {
            None if done > 0 => { crate::links::remember("youtube_client", &label(&c)); return Ok(used.unwrap()) }
            None => notes.push(format!("{}: empty stream", c.name)),
            Some(e) => notes.push(format!("{}: refused at {:.1} of {:.1} MB ({})", c.name, done as f64 / 1_048_576.0,
                                            total as f64 / 1_048_576.0, e)),
        }
    }
    Err(format!("YouTube refused the sound stream [{}]{}.", notes.join("; "),
        if visitor.is_none() { "; no visitor ID" } else { "" }))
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
