//! Links from YouTube and other sites played through the Diviora player: finds the sound (and,
//! where it can, a picture the in-app video element shows muted) behind a page link, loads the
//! sound into the app's own storage, and the Diviora player plays it with the developer's
//! configuration + watermark (phones; on the PC the sound goes on to the Windows audio engine).
//!
//! Own implementation (no GPL code). Site readers follow the public pages / player services
//! of each site, informed by yt-dlp (Unlicense, public domain). Only the link the user pasted
//! and the site's own media requests go out; nothing about the configuration or the device.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const MAX_BYTES: u64 = 1024 * 1024 * 1024;

/// Where the sound is.
#[derive(Clone, Debug, PartialEq)]
pub enum Audio {
    /// One file (MP4/M4A, MP3, AAC, OGG, FLAC, WAV).
    File(String),
    /// An HLS playlist (.m3u8): segments joined into one sound file.
    Hls(String),
    /// A YouTube video (its own reader, see youtube.rs).
    YouTube(String),
}

#[derive(Clone, Debug)]
pub struct Found {
    pub site: String,
    pub title: String,
    /// Picture (or media) for the in-app player, played muted; empty = sound only.
    pub play_url: String,
    pub audio: Audio,
    /// Headers the site wants on media requests.
    pub headers: Vec<(String, String)>,
}

pub fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(40))
        .redirects(8)
        .build()
}

fn status_text(e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, _) => format!("the site answered with error {}", code),
        other => format!("the site could not be reached ({})", other.kind()),
    }
}

fn get_text(a: &ureq::Agent, url: &str, headers: &[(String, String)]) -> Result<String, String> {
    let mut req = a.get(url).set("User-Agent", BROWSER_UA).set("Accept-Language", "en-US,en;q=0.8");
    for (k, v) in headers { req = req.set(k, v); }
    let r = req.call().map_err(status_text)?;
    let mut s = String::new();
    r.into_reader().take(8 * 1024 * 1024).read_to_string(&mut s).map_err(|e| e.to_string())?;
    Ok(s)
}

fn get_json(a: &ureq::Agent, url: &str, headers: &[(String, String)]) -> Result<serde_json::Value, String> {
    serde_json::from_str(&get_text(a, url, headers)?).map_err(|_| "the site's answer could not be read".to_string())
}

/// `https://host/path?q` → (host without www./m., path without query).
fn host_path(link: &str) -> Option<(String, String)> {
    let rest = link.trim().strip_prefix("https://").or_else(|| link.trim().strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next().unwrap_or("").to_lowercase();
    let host = host.trim_start_matches("www.").trim_start_matches("m.").trim_start_matches("mobile.").to_string();
    Some((host, format!("/{}", path.split(['?', '#']).next().unwrap_or(""))))
}

/// Joins a (possibly relative) link found in a page or playlist to its base.
pub fn join(base: &str, rel: &str) -> String {
    let rel = rel.trim();
    if rel.starts_with("https://") || rel.starts_with("http://") { return rel.to_string(); }
    let scheme = if base.starts_with("http://") { "http:" } else { "https:" };
    if let Some(r) = rel.strip_prefix("//") { return format!("{}//{}", scheme, r); }
    let after = base.find("://").map(|i| i + 3).unwrap_or(0);
    let origin_end = base[after..].find('/').map(|i| after + i).unwrap_or(base.len());
    if rel.starts_with('/') { return format!("{}{}", &base[..origin_end], rel); }
    let no_q = base.split(['?', '#']).next().unwrap_or(base);
    let dir_end = no_q.rfind('/').filter(|&i| i >= origin_end).map(|i| i + 1).unwrap_or(no_q.len());
    if dir_end == no_q.len() && !no_q.ends_with('/') { return format!("{}/{}", no_q, rel); }
    format!("{}{}", &no_q[..dir_end], rel)
}

/// Undoes the escaping of links inside scripts / JSON in a page (`\/`, `&`, `&amp;`).
pub fn unescape(s: &str) -> String {
    let mut t = s.to_string();
    for _ in 0..2 {
        t = t.replace("\\\\/", "/").replace("\\/", "/").replace("\\u0026", "&").replace("\\u002F", "/")
            .replace("\\u002f", "/").replace("\\u003d", "=").replace("\\u003D", "=").replace("\\\"", "\"");
    }
    t.replace("&amp;", "&").replace("&quot;", "\"").replace("&#x2F;", "/").replace("&#47;", "/")
}

const MEDIA_EXT: [&str; 11] = ["mp4", "m4a", "m4v", "mov", "mp3", "aac", "ogg", "oga", "flac", "wav", "m3u8"];

fn ext_of(url: &str) -> String {
    url.split(['?', '#']).next().unwrap_or("").rsplit('/').next().unwrap_or("")
        .rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
}

pub fn is_direct_media(url: &str) -> bool { MEDIA_EXT.contains(&ext_of(url).as_str()) }

fn media_of(url: &str) -> Audio {
    if ext_of(url) == "m3u8" || url.contains(".m3u8") { Audio::Hls(url.to_string()) } else { Audio::File(url.to_string()) }
}

/// Whether the in-app video element is expected to play this link (HLS only on phones).
fn playable_picture(url: &str) -> bool {
    !url.is_empty() && (cfg!(target_os = "android") || !(ext_of(url) == "m3u8" || url.contains(".m3u8")))
}

// ---- Site readers ---------------------------------------------------------------------------

fn found(site: &str, title: &str, play: &str, audio: Audio) -> Found {
    Found {
        site: site.into(),
        title: if title.trim().is_empty() { site.to_string() } else { title.trim().chars().take(200).collect() },
        play_url: if playable_picture(play) { play.to_string() } else { String::new() },
        audio,
        headers: Vec::new(),
    }
}

fn vimeo(a: &ureq::Agent, id: &str, link: &str) -> Result<Found, String> {
    let v = get_json(a, &format!("https://player.vimeo.com/video/{}/config", id), &[("Referer".into(), link.into())])?;
    let title = v["video"]["title"].as_str().unwrap_or("");
    let files = &v["request"]["files"];
    let mut prog: Vec<&serde_json::Value> = files["progressive"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    prog.sort_by_key(|f| f["height"].as_u64().unwrap_or(0));
    let hls = files["hls"]["cdns"].as_object().and_then(|cdns| {
        let def = files["hls"]["default_cdn"].as_str().unwrap_or("");
        cdns.get(def).or_else(|| cdns.values().next()).and_then(|c| c["url"].as_str()).map(str::to_string)
    });
    let small = prog.iter().find(|f| f["height"].as_u64().unwrap_or(0) >= 360).or(prog.first()).and_then(|f| f["url"].as_str());
    match (small, hls) {
        (Some(p), _) => Ok(found("Vimeo", title, p, Audio::File(prog[0]["url"].as_str().unwrap_or(p).into()))),
        (None, Some(h)) => Ok(found("Vimeo", title, &h, Audio::Hls(h.clone()))),
        _ => Err("Vimeo did not offer a stream (the video may be private or need a login)".into()),
    }
}

fn dailymotion(a: &ureq::Agent, id: &str) -> Result<Found, String> {
    let v = get_json(a, &format!("https://www.dailymotion.com/player/metadata/video/{}", id), &[])?;
    if let Some(e) = v["error"]["title"].as_str() { return Err(format!("Dailymotion: {}", e)); }
    let url = v["qualities"]["auto"][0]["url"].as_str().ok_or("Dailymotion did not offer a stream")?;
    Ok(found("Dailymotion", v["title"].as_str().unwrap_or(""), url, Audio::Hls(url.into())))
}

fn streamable(a: &ureq::Agent, id: &str) -> Result<Found, String> {
    let v = get_json(a, &format!("https://api.streamable.com/videos/{}", id), &[])?;
    let url = v["files"]["mp4"]["url"].as_str().or(v["files"]["mp4-mobile"]["url"].as_str()).ok_or("Streamable did not offer a stream")?;
    let url = join("https://cdn.streamable.com/", url);
    Ok(found("Streamable", v["title"].as_str().unwrap_or(""), &url, Audio::File(url.clone())))
}

fn archive_org(a: &ureq::Agent, id: &str) -> Result<Found, String> {
    let v = get_json(a, &format!("https://archive.org/metadata/{}", id), &[])?;
    let files = v["files"].as_array().ok_or("archive.org: no files")?;
    let name = |pred: &dyn Fn(&str) -> bool| files.iter().filter_map(|f| f["name"].as_str()).find(|n| pred(&n.to_lowercase())).map(str::to_string);
    let video = name(&|n| n.ends_with(".mp4"));
    let sound = name(&|n| n.ends_with(".mp3")).or(name(&|n| n.ends_with(".m4a"))).or(name(&|n| n.ends_with(".ogg"))).or(video.clone())
        .ok_or("archive.org: no sound file in this item")?;
    let dl = |n: &str| format!("https://archive.org/download/{}/{}", id, n.split('/').map(pct).collect::<Vec<_>>().join("/"));
    let title = v["metadata"]["title"].as_str().unwrap_or("");
    Ok(found("archive.org", title, &dl(video.as_deref().unwrap_or(&sound)), Audio::File(dl(&sound))))
}

fn pct(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) }).collect()
}

/// The token X's embed service expects for a post ID (as its own embed script makes it).
fn x_token(id: &str) -> String {
    let n: f64 = id.parse::<f64>().unwrap_or(0.0) / 1e15 * std::f64::consts::PI;
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let (mut int, mut frac) = (n.trunc() as u64, n.fract());
    let mut s = Vec::new();
    loop { s.push(digits[(int % 36) as usize]); int /= 36; if int == 0 { break; } }
    s.reverse();
    let mut out: String = String::from_utf8(s).unwrap();
    out.push('.');
    for _ in 0..11 { frac *= 36.0; let d = frac.trunc() as usize; out.push(digits[d.min(35)] as char); frac -= d as f64; if frac <= 0.0 { break; } }
    out.chars().filter(|&c| c != '0' && c != '.').collect()
}

fn x_post(a: &ureq::Agent, id: &str) -> Result<Found, String> {
    let v = get_json(a, &format!("https://cdn.syndication.twimg.com/tweet-result?id={}&lang=en&token={}", id, x_token(id)), &[])?;
    let media = v["mediaDetails"].as_array().cloned().unwrap_or_default();
    let mut variants: Vec<(u64, String)> = media.iter()
        .flat_map(|m| m["video_info"]["variants"].as_array().cloned().unwrap_or_default())
        .filter(|x| x["content_type"].as_str() == Some("video/mp4"))
        .filter_map(|x| Some((x["bitrate"].as_u64().unwrap_or(0), x["url"].as_str()?.to_string())))
        .collect();
    variants.sort();
    let (_, low) = variants.first().cloned().ok_or("X: this post has no video (or it needs a login)")?;
    let pic = variants.iter().rev().find(|(b, _)| *b <= 2_200_000).map(|(_, u)| u.clone()).unwrap_or(low.clone());
    let title = v["text"].as_str().unwrap_or("").lines().next().unwrap_or("");
    Ok(found("X", title, &pic, Audio::File(low)))
}

fn reddit(a: &ureq::Agent, link: &str) -> Result<Found, String> {
    let base = link.split(['?', '#']).next().unwrap_or(link).trim_end_matches('/');
    let v = get_json(a, &format!("{}.json", base), &[])?;
    let d = &v[0]["data"]["children"][0]["data"];
    let rv = [&d["secure_media"]["reddit_video"], &d["media"]["reddit_video"], &d["crosspost_parent_list"][0]["secure_media"]["reddit_video"]]
        .into_iter().find(|r| r["hls_url"].is_string()).ok_or("Reddit: this post has no Reddit video")?;
    let hls = unescape(rv["hls_url"].as_str().unwrap_or(""));
    Ok(found("Reddit", d["title"].as_str().unwrap_or(""), &hls, Audio::Hls(hls.clone())))
}

fn soundcloud(a: &ureq::Agent, link: &str) -> Result<Found, String> {
    let page = get_text(a, link, &[])?;
    let script = regex::Regex::new(r#"<script[^>]+src="(https://a-v2\.sndcdn\.com/assets/[^"]+\.js)""#).unwrap();
    let cid = regex::Regex::new(r#"client_id\s*[:=]\s*"([0-9A-Za-z]{32})""#).unwrap();
    let scripts: Vec<String> = script.captures_iter(&page).map(|c| c[1].to_string()).collect();
    let client_id = scripts.iter().rev().take(8)
        .find_map(|s| get_text(a, s, &[]).ok().and_then(|js| cid.captures(&js).map(|c| c[1].to_string())))
        .ok_or("SoundCloud: its player key was not found")?;
    let t = get_json(a, &format!("https://api-v2.soundcloud.com/resolve?url={}&client_id={}", pct(link.split('?').next().unwrap_or(link)), client_id), &[])?;
    let auth = t["track_authorization"].as_str().unwrap_or("");
    let tc = t["media"]["transcodings"].as_array().cloned().unwrap_or_default();
    let pick = |proto: &str| tc.iter().find(|x| x["format"]["protocol"].as_str() == Some(proto)
        && x["format"]["mime_type"].as_str().map(|m| m.starts_with("audio/mpeg") || m.starts_with("audio/mp4")).unwrap_or(false));
    let (x, hls) = match pick("progressive") { Some(x) => (x, false), None => (pick("hls").ok_or("SoundCloud: no stream this app can read (the track may be a preview / Go+)")?, true) };
    let sep = if x["url"].as_str().unwrap_or("").contains('?') { '&' } else { '?' };
    let s = get_json(a, &format!("{}{}client_id={}&track_authorization={}", x["url"].as_str().unwrap_or(""), sep, client_id, auth), &[])?;
    let url = s["url"].as_str().ok_or("SoundCloud did not give the stream")?.to_string();
    let title = t["title"].as_str().unwrap_or("");
    Ok(found("SoundCloud", title, &url, if hls { Audio::Hls(url.clone()) } else { Audio::File(url.clone()) }))
}

fn instagram(a: &ureq::Agent, code: &str) -> Result<Found, String> {
    let page = get_text(a, &format!("https://www.instagram.com/p/{}/embed/captioned/", code), &[])?;
    let (_, c) = page_candidates(&page, "https://www.instagram.com/");
    let v = c.into_iter().find(|u| u.contains(".mp4")).ok_or("Instagram: the post's video is not public here (it may need a login)")?;
    Ok(found("Instagram", "Instagram", &v, Audio::File(v.clone())))
}

/// Media links written in a page (meta tags, video/audio tags, player data in scripts).
pub fn page_candidates(page: &str, base: &str) -> (String, Vec<String>) {
    let html = unescape(page);
    let mut out: Vec<String> = Vec::new();
    let mut add = |u: &str| {
        let u = join(base, u.trim());
        if u.starts_with("http") && !out.contains(&u) { out.push(u); }
    };
    let meta = regex::Regex::new(r#"(?i)<meta[^>]+(?:property|name)\s*=\s*["'](og:video:secure_url|og:video:url|og:video|twitter:player:stream|og:audio:secure_url|og:audio)["'][^>]*>"#).unwrap();
    let content = regex::Regex::new(r#"(?i)content\s*=\s*["']([^"']+)["']"#).unwrap();
    for m in meta.find_iter(&html) {
        if let Some(c) = content.captures(m.as_str()) { add(&c[1]); }
    }
    // (meta tags with content before property)
    let meta2 = regex::Regex::new(r#"(?i)<meta[^>]+content\s*=\s*["']([^"']+)["'][^>]+(?:property|name)\s*=\s*["'](?:og:video(?::secure_url|:url)?|og:audio(?::secure_url)?|twitter:player:stream)["']"#).unwrap();
    for c in meta2.captures_iter(&html) { add(&c[1]); }
    let tags = regex::Regex::new(r#"(?i)<(?:video|audio|source)[^>]+src\s*=\s*["']([^"']+)["']"#).unwrap();
    for c in tags.captures_iter(&html) { if !c[1].starts_with("blob:") { add(&c[1]); } }
    let keys = regex::Regex::new(r#""(?:contentUrl|video_url|playAddr|downloadAddr|playable_url_quality_hd|playable_url|browser_native_hd_url|browser_native_sd_url|hls_url|hlsUrl|playback_url|stream_url|file|mp4|src)"\s*:\s*"(https?://[^"]+)""#).unwrap();
    for c in keys.captures_iter(&html) {
        let u = &c[1];
        if is_direct_media(u) || u.contains(".m3u8") || u.contains("video") || u.contains("audio") || u.contains("media") { add(u); }
    }
    let any = regex::Regex::new(r#"https?://[^\s"'<>\\]+?\.(?:m3u8|mp4|m4a|mp3|aac|ogg|oga|flac|wav)(?:\?[^\s"'<>\\]*)?"#).unwrap();
    for m in any.find_iter(&html) { add(m.as_str()); }
    let title = regex::Regex::new(r#"(?is)<meta[^>]+property\s*=\s*["']og:title["'][^>]+content\s*=\s*["']([^"']*)["']|<title[^>]*>([^<]*)</title>"#).unwrap()
        .captures(&html).and_then(|c| c.get(1).or(c.get(2)).map(|m| m.as_str().trim().to_string())).unwrap_or_default();
    // Embedded players of known sites first; then direct media; images / page links dropped.
    out.retain(|u| !matches!(ext_of(u).as_str(), "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" | "js" | "css"));
    out.sort_by_key(|u| if crate::youtube::video_id(u).is_some() || known_site(u) { 0 } else if is_direct_media(u) { 1 } else { 2 });
    (title, out)
}

fn known_site(u: &str) -> bool {
    host_path(u).map(|(h, _)| ["vimeo.com", "player.vimeo.com", "dailymotion.com", "dai.ly", "streamable.com", "soundcloud.com"].contains(&h.as_str())).unwrap_or(false)
}

/// The site reader for a link of a known site (None = not a known site).
fn known(a: &ureq::Agent, link: &str) -> Option<Result<Found, String>> {
    let (host, path) = host_path(link)?;
    let seg: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    fn digits(s: &&&str) -> bool { !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) }
    Some(match host.as_str() {
        "vimeo.com" | "player.vimeo.com" => vimeo(a, seg.iter().rev().find(|s| digits(s))?, link),
        "dailymotion.com" if seg.first() == Some(&"video") || seg.first() == Some(&"embed") => {
            dailymotion(a, seg.last()?.split('_').next()?)
        }
        "dai.ly" => dailymotion(a, seg.first()?),
        "streamable.com" => streamable(a, seg.last()?),
        "archive.org" if seg.first() == Some(&"details") || seg.first() == Some(&"embed") => archive_org(a, seg.get(1)?),
        "twitter.com" | "x.com" | "fxtwitter.com" | "vxtwitter.com" => {
            let i = seg.iter().position(|s| *s == "status")?;
            x_post(a, seg.get(i + 1).filter(|s| digits(s))?)
        }
        "reddit.com" | "old.reddit.com" if path.contains("/comments/") => reddit(a, &link.replace("old.reddit.com", "www.reddit.com")),
        "soundcloud.com" if seg.len() >= 2 => soundcloud(a, link),
        "instagram.com" if matches!(seg.first(), Some(&"p" | &"reel" | &"reels" | &"tv")) => instagram(a, seg.get(1)?),
        _ => return None,
    })
}

/// Finds the sound (and picture) behind a link. Direct media links are taken as they are.
pub fn resolve(a: &ureq::Agent, link: &str) -> Result<Found, String> {
    let link = link.trim();
    if !link.to_lowercase().starts_with("https://") { return Err("Only https:// links.".into()); }
    if crate::youtube::video_id(link).is_some() {
        return Ok(Found { site: "YouTube".into(), title: "YouTube".into(), play_url: String::new(), audio: Audio::YouTube(link.into()), headers: vec![] });
    }
    if is_direct_media(link) { return Ok(found("link", "", link, media_of(link))); }
    let mut notes = Vec::new();
    if let Some(r) = known(a, link) {
        match r { Ok(f) => return Ok(f), Err(e) => notes.push(e) }
    }
    // Any other page: look for the media it names.
    let page = get_text(a, link, &[]).map_err(|e| format!("The page could not be read: {}.", e))?;
    let (title, cands) = page_candidates(&page, link);
    let site = host_path(link).map(|(h, _)| h).unwrap_or_default();
    for c in cands.iter().take(12) {
        if crate::youtube::video_id(c).is_some() {
            return Ok(Found { site: "YouTube".into(), title, play_url: String::new(), audio: Audio::YouTube(c.clone()), headers: vec![] });
        }
        if known_site(c) {
            if let Some(Ok(f)) = known(a, c) { return Ok(f); }
            continue;
        }
        let mut f = found(&site, &title, c, media_of(c));
        f.headers.push(("Referer".into(), link.to_string()));
        return Ok(f);
    }
    notes.push("no video or audio was found in the page (it may need a login, or play only in its own app)".into());
    Err(format!("{}.", notes.join("; ")))
}

// ---- Loading the sound -----------------------------------------------------------------------

fn request(a: &ureq::Agent, url: &str, headers: &[(String, String)]) -> ureq::Request {
    let mut req = a.get(url).set("User-Agent", BROWSER_UA);
    for (k, v) in headers { req = req.set(k, v); }
    req
}

/// One file, streamed to `out`.
fn load_file(a: &ureq::Agent, url: &str, headers: &[(String, String)], out: &mut impl Write, progress: &mut dyn FnMut(u64, u64)) -> Result<u64, String> {
    let r = request(a, url, headers).call().map_err(status_text)?;
    let ct = r.header("Content-Type").unwrap_or("").to_lowercase();
    if ct.starts_with("text/html") { return Err("the link is a web page, not media".into()); }
    let total: u64 = r.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if total > MAX_BYTES { return Err("the media is too large".into()); }
    let mut rd = r.into_reader().take(MAX_BYTES);
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        let n = rd.read(&mut buf).map_err(|e| format!("loading stopped: {}", e))?;
        if n == 0 { break; }
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        done += n as u64;
        progress(done, total);
    }
    if done == 0 { return Err("the site sent nothing".into()); }
    Ok(done)
}

fn attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = line.split_once(':').map(|x| x.1).unwrap_or(line);
    while !rest.is_empty() {
        let (k, after) = rest.split_once('=')?;
        let (val, next) = if let Some(q) = after.strip_prefix('"') {
            let end = q.find('"').unwrap_or(q.len());
            (&q[..end], q.get(end + 1..).unwrap_or("").trim_start_matches(','))
        } else {
            let end = after.find(',').unwrap_or(after.len());
            (&after[..end], after.get(end + 1..).unwrap_or(""))
        };
        if k.trim().eq_ignore_ascii_case(key) { return Some(val); }
        rest = next;
    }
    None
}

/// The media playlist with the sound, from a master playlist (or the playlist itself).
pub fn hls_pick(text: &str, base: &str) -> Option<String> {
    if !text.contains("#EXT-X-STREAM-INF") { return None; }
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    // Separate sound renditions first (the default one).
    let audio: Vec<&str> = lines.iter().copied().filter(|l| l.starts_with("#EXT-X-MEDIA:") && attr(l, "TYPE") == Some("AUDIO") && attr(l, "URI").is_some()).collect();
    if let Some(m) = audio.iter().find(|l| attr(l, "DEFAULT") == Some("YES")).or(audio.first()) {
        return Some(join(base, attr(m, "URI")?));
    }
    let mut variants: Vec<(u64, bool, String)> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if !l.starts_with("#EXT-X-STREAM-INF:") { continue; }
        let bw = attr(l, "BANDWIDTH").and_then(|b| b.parse().ok()).unwrap_or(0);
        let codecs = attr(l, "CODECS").unwrap_or("mp4a");
        let audio_only = attr(l, "RESOLUTION").is_none() && !codecs.contains("avc") && !codecs.contains("hvc") && !codecs.contains("vp");
        if !codecs.contains("mp4a") && !codecs.contains("mp3") && attr(l, "CODECS").is_some() { continue; }
        if let Some(uri) = lines[i + 1..].iter().find(|x| !x.is_empty() && !x.starts_with('#')) {
            variants.push((bw, audio_only, join(base, uri)));
        }
    }
    variants.sort_by_key(|v| v.0);
    // Sound-only variant with the best quality; else the smallest picture from ~0.8 Mbit/s
    // (the sound is usually the same in all of them).
    variants.iter().rev().find(|v| v.1).or_else(|| variants.iter().find(|v| v.0 >= 800_000)).or(variants.last()).map(|v| v.2.clone())
}

#[derive(Debug, Default)]
pub struct Segment { pub url: String, pub range: Option<(u64, u64)>, pub key: Option<(String, Option<[u8; 16]>)>, pub seq: u64 }

/// Segments of a media playlist (and its init section). Err for live streams.
pub fn hls_segments(text: &str, base: &str) -> Result<(Option<(String, Option<(u64, u64)>)>, Vec<Segment>), String> {
    if !text.contains("#EXT-X-ENDLIST") { return Err("live streams cannot be played through Diviora yet".into()); }
    let mut seq: u64 = 0;
    let mut key: Option<(String, Option<[u8; 16]>)> = None;
    let mut init = None;
    let mut range: Option<(u64, u64)> = None;
    let mut last_end = 0u64;
    let mut segs = Vec::new();
    let parse_range = |v: &str, last_end: u64| -> Option<(u64, u64)> {
        let (len, off) = v.split_once('@').map(|(l, o)| (l, o.parse().ok())).unwrap_or((v, None));
        let len: u64 = len.trim().parse().ok()?;
        Some((off.unwrap_or(last_end), len))
    };
    for l in text.lines().map(str::trim) {
        if let Some(v) = l.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") { seq = v.trim().parse().unwrap_or(0); }
        else if l.starts_with("#EXT-X-KEY:") {
            key = match attr(l, "METHOD") {
                Some("NONE") | None => None,
                Some("AES-128") => {
                    let iv = attr(l, "IV").and_then(|h| {
                        let h = h.trim_start_matches("0x").trim_start_matches("0X");
                        let mut b = [0u8; 16];
                        (h.len() == 32).then(|| { for i in 0..16 { b[i] = u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap_or(0); } b })
                    });
                    Some((join(base, attr(l, "URI").ok_or("the stream's key link is missing")?), iv))
                }
                Some(_) => return Err("this stream is protected (DRM) and cannot be played".into()),
            };
        } else if l.starts_with("#EXT-X-MAP:") {
            let r = attr(l, "BYTERANGE").and_then(|v| parse_range(v, 0));
            init = Some((join(base, attr(l, "URI").unwrap_or("")), r));
        } else if let Some(v) = l.strip_prefix("#EXT-X-BYTERANGE:") {
            range = parse_range(v, last_end);
        } else if !l.is_empty() && !l.starts_with('#') {
            if let Some((o, n)) = range { last_end = o + n; }
            segs.push(Segment { url: join(base, l), range: range.take(), key: key.clone(), seq });
            seq += 1;
        }
    }
    if segs.is_empty() { return Err("the stream has no parts".into()); }
    Ok((init, segs))
}

fn get_bytes(a: &ureq::Agent, url: &str, range: Option<(u64, u64)>, headers: &[(String, String)]) -> Result<Vec<u8>, String> {
    let mut last = String::new();
    for attempt in 0..3 {
        let mut req = request(a, url, headers);
        if let Some((o, n)) = range { req = req.set("Range", &format!("bytes={}-{}", o, o + n - 1)); }
        match req.call() {
            Ok(r) => {
                let mut b = Vec::new();
                r.into_reader().take(256 * 1024 * 1024).read_to_end(&mut b).map_err(|e| e.to_string())?;
                return Ok(b);
            }
            Err(ureq::Error::Status(c, _)) if c == 403 || c == 404 || c == 410 => return Err(format!("the site answered with error {}", c)),
            Err(e) => last = status_text(e),
        }
        std::thread::sleep(Duration::from_millis(400 * (attempt + 1)));
    }
    Err(last)
}

fn decrypt(data: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Result<Vec<u8>, String> {
    use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
    cbc::Decryptor::<aes::Aes128>::new(key.into(), iv.into())
        .decrypt_padded_vec_mut::<Pkcs7>(data).map_err(|_| "a part of the stream could not be decrypted".to_string())
}

/// Sound packets from an MPEG transport stream (the usual HLS segment format): AAC (ADTS) or
/// MP3 frames, written out in order.
#[derive(Default)]
pub struct TsAudio { pmt: Option<u16>, pid: Option<u16>, pub kind: u8 }

impl TsAudio {
    pub fn feed(&mut self, data: &[u8], out: &mut Vec<u8>) {
        for p in data.chunks_exact(188) {
            if p[0] != 0x47 { continue; }
            let start = p[1] & 0x40 != 0;
            let pid = (((p[1] & 0x1F) as u16) << 8) | p[2] as u16;
            let afc = (p[3] >> 4) & 3;
            if afc & 1 == 0 { continue; }
            let mut off = 4usize;
            if afc & 2 != 0 { off += 1 + p[4] as usize; }
            if off >= 188 { continue; }
            let pl = &p[off..];
            if pid == 0 && start && self.pmt.is_none() {
                let t = &pl[(1 + pl[0] as usize).min(pl.len())..];
                if t.len() < 12 { continue; }
                let len = ((((t[1] & 0x0F) as usize) << 8) | t[2] as usize).min(t.len() - 3);
                let mut i = 8;
                while i + 4 <= 3 + len.saturating_sub(4) {
                    let prog = ((t[i] as u16) << 8) | t[i + 1] as u16;
                    if prog != 0 { self.pmt = Some((((t[i + 2] & 0x1F) as u16) << 8) | t[i + 3] as u16); break; }
                    i += 4;
                }
            } else if Some(pid) == self.pmt && start && self.pid.is_none() {
                let t = &pl[(1 + pl[0] as usize).min(pl.len())..];
                if t.len() < 12 { continue; }
                let len = ((((t[1] & 0x0F) as usize) << 8) | t[2] as usize).min(t.len() - 3);
                let mut i = 12 + ((((t[10] & 0x0F) as usize) << 8) | t[11] as usize);
                while i + 5 <= 3 + len.saturating_sub(4) {
                    let kind = t[i];
                    let es = (((t[i + 1] & 0x1F) as u16) << 8) | t[i + 2] as u16;
                    if matches!(kind, 0x0F | 0x03 | 0x04) { self.pid = Some(es); self.kind = kind; break; }
                    i += 5 + ((((t[i + 3] & 0x0F) as usize) << 8) | t[i + 4] as usize);
                }
            } else if Some(pid) == self.pid {
                if start {
                    if pl.len() < 9 || pl[0..3] != [0, 0, 1] { continue; }
                    let h = 9 + pl[8] as usize;
                    if h < pl.len() { out.extend_from_slice(&pl[h..]); }
                } else {
                    out.extend_from_slice(pl);
                }
            }
        }
    }
}

/// Strips ID3 tags in front of packed-audio segments (raw AAC / MP3 parts).
fn strip_id3(mut b: &[u8]) -> &[u8] {
    while b.len() > 10 && &b[0..3] == b"ID3" {
        let size = ((b[6] as usize & 0x7F) << 21) | ((b[7] as usize & 0x7F) << 14) | ((b[8] as usize & 0x7F) << 7) | (b[9] as usize & 0x7F);
        let total = 10 + size + if b[5] & 0x10 != 0 { 10 } else { 0 };
        b = &b[total.min(b.len())..];
    }
    b
}

/// Loads the sound of an HLS stream into one file next to `stem` (extension by content).
fn load_hls(a: &ureq::Agent, url: &str, headers: &[(String, String)], stem: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<PathBuf, String> {
    let mut text = get_text(a, url, headers)?;
    let mut base = url.to_string();
    if let Some(media) = hls_pick(&text, url) {
        text = get_text(a, &media, headers)?;
        base = media;
    }
    let (init, segs) = hls_segments(&text, &base)?;
    let mut keys: std::collections::HashMap<String, [u8; 16]> = Default::default();
    let mut ts = TsAudio::default();
    let mut body: Vec<u8> = Vec::new();
    let mut kind = "";
    if let Some((u, r)) = &init {
        body.extend(get_bytes(a, u, *r, headers)?);
        kind = "m4a";
    }
    let total = segs.len() as u64;
    let mut size = 0u64;
    for (n, s) in segs.iter().enumerate() {
        let mut data = get_bytes(a, &s.url, s.range, headers).map_err(|e| format!("part {} of {}: {}", n + 1, total, e))?;
        if let Some((ku, iv)) = &s.key {
            if !keys.contains_key(ku) {
                let k = get_bytes(a, ku, None, headers)?;
                let k: [u8; 16] = k.get(..16).and_then(|x| x.try_into().ok()).ok_or("the stream's key could not be read")?;
                keys.insert(ku.clone(), k);
            }
            let iv = iv.unwrap_or_else(|| { let mut b = [0u8; 16]; b[8..].copy_from_slice(&s.seq.to_be_bytes()); b });
            data = decrypt(&data, &keys[ku], &iv)?;
        }
        if kind.is_empty() {
            kind = if data.first() == Some(&0x47) && data.get(188) == Some(&0x47) { "ts" }
                else if data.len() > 8 && matches!(&data[4..8], b"ftyp" | b"styp" | b"moof") { "m4a" }
                else { "packed" };
        }
        match kind {
            "ts" => ts.feed(&data, &mut body),
            "packed" => body.extend_from_slice(strip_id3(&data)),
            _ => body.extend_from_slice(&data),
        }
        size += data.len() as u64;
        if size > MAX_BYTES { return Err("the media is too large".into()); }
        progress(n as u64 + 1, total);
    }
    let ext = match kind {
        "ts" if ts.pid.is_none() => return Err("the stream has no sound this app can read".into()),
        "ts" if ts.kind == 0x0F => "aac",
        "ts" => "mp3",
        "packed" if body.first() == Some(&0xFF) && body.get(1).map(|b| b & 0xF6 == 0xF0).unwrap_or(false) => "aac",
        "packed" => "mp3",
        _ => "m4a",
    };
    let path = stem.with_extension(ext);
    std::fs::write(&path, &body).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Loads the sound of a resolved link into the folder of `stem` (file `stem.<ext>`).
pub fn load(a: &ureq::Agent, f: &Found, stem: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<PathBuf, String> {
    match &f.audio {
        Audio::YouTube(link) => {
            let p = stem.with_extension("m4a");
            crate::youtube::fetch_audio(link, &p, |d, t| progress(d, t))?;
            Ok(p)
        }
        Audio::Hls(u) => load_hls(a, u, &f.headers, stem, progress),
        Audio::File(u) => {
            let e = ext_of(u);
            let p = stem.with_extension(if MEDIA_EXT.contains(&e.as_str()) && e != "m3u8" { e.as_str() } else { "media" });
            let mut out = std::fs::File::create(&p).map_err(|e| e.to_string())?;
            load_file(a, u, &f.headers, &mut out, progress)?;
            Ok(p)
        }
    }
}

/// Resolve + load, then (PC) yt-dlp when the own readers could not do it.
pub fn open(link: &str, stem: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<(Found, PathBuf), String> {
    let a = agent();
    let first = resolve(&a, link).and_then(|f| load(&a, &f, stem, progress).map(|p| (f, p)));
    match first {
        Ok(x) => Ok(x),
        Err(e) => {
            #[cfg(windows)]
            {
                match crate::ytdlp::resolve(link) {
                    Ok(f) => match load(&a, &f, stem, progress) {
                        Ok(p) => return Ok((f, p)),
                        Err(e2) => return Err(format!("{} (yt-dlp: {})", e, e2)),
                    },
                    Err(e2) => return Err(format!("{} ({})", e, e2)),
                }
            }
            #[allow(unreachable_code)]
            Err(e)
        }
    }
}

// ---- Remembered working methods (the resolver) ----------------------------------------------

fn memory_path() -> PathBuf { diviora_client::state::client_dir().join("link_memory.json") }

pub fn remembered(key: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(memory_path()).ok()?).ok()?;
    v[key].as_str().map(str::to_string)
}

pub fn remember(key: &str, value: &str) {
    let mut v: serde_json::Value = std::fs::read_to_string(memory_path()).ok()
        .and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| serde_json::json!({}));
    if v[key].as_str() == Some(value) { return; }
    v[key] = serde_json::Value::String(value.to_string());
    if let Some(d) = memory_path().parent() { let _ = std::fs::create_dir_all(d); }
    let _ = std::fs::write(memory_path(), v.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_links() {
        assert_eq!(join("https://a.b/x/y/list.m3u8?q=1", "seg1.ts"), "https://a.b/x/y/seg1.ts");
        assert_eq!(join("https://a.b/x/y/list.m3u8", "/z/seg.ts"), "https://a.b/z/seg.ts");
        assert_eq!(join("https://a.b/x/list.m3u8", "//c.d/s.ts"), "https://c.d/s.ts");
        assert_eq!(join("https://a.b/x/list.m3u8", "https://e.f/s.ts"), "https://e.f/s.ts");
        assert_eq!(join("https://a.b", "s.ts"), "https://a.b/s.ts");
    }

    #[test]
    fn picks_hls_sound() {
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=400000,RESOLUTION=320x180,CODECS=\"avc1.4d,mp4a.40.2\"\nlow.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1200000,RESOLUTION=640x360,CODECS=\"avc1.4d,mp4a.40.2\"\nmid.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,CODECS=\"avc1.4d,mp4a.40.2\"\nhigh.m3u8\n";
        assert_eq!(hls_pick(master, "https://h/v/master.m3u8").unwrap(), "https://h/v/mid.m3u8");
        let alt = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"en\",DEFAULT=YES,URI=\"audio/en.m3u8\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=900000,AUDIO=\"a\"\nv.m3u8\n";
        assert_eq!(hls_pick(alt, "https://h/master.m3u8").unwrap(), "https://h/audio/en.m3u8");
        let media = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:7\n#EXT-X-KEY:METHOD=AES-128,URI=\"k.bin\"\n#EXTINF:6,\ns7.ts\n#EXTINF:6,\ns8.ts\n#EXT-X-ENDLIST\n";
        let (init, segs) = hls_segments(media, "https://h/a/m.m3u8").unwrap();
        assert!(init.is_none());
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[1].url, "https://h/a/s8.ts");
        assert_eq!(segs[1].seq, 8);
        assert_eq!(segs[0].key.as_ref().unwrap().0, "https://h/a/k.bin");
        assert!(hls_segments("#EXTM3U\n#EXTINF:6,\ns.ts\n", "https://h/").unwrap_err().contains("live"));
        assert!(hls_segments("#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k\"\n#EXTINF:6,\ns.ts\n#EXT-X-ENDLIST", "https://h/").unwrap_err().contains("DRM"));
    }

    #[test]
    fn reads_sound_from_transport_stream() {
        // PAT -> PMT 0x100 -> AAC on 0x101, one PES with an ADTS frame header.
        fn pkt(pid: u16, start: bool, payload: &[u8]) -> Vec<u8> {
            let mut p = vec![0x47, (if start { 0x40 } else { 0 }) | (pid >> 8) as u8, pid as u8, 0x10];
            p.extend_from_slice(payload);
            p.resize(188, 0xFF);
            p
        }
        let pat = [0u8, 0x00, 0xB0, 0x0D, 0, 1, 0xC1, 0, 0, 0, 1, 0xE1, 0x00, 0, 0, 0, 0];
        let pmt = [0u8, 0x02, 0xB0, 0x12, 0, 1, 0xC1, 0, 0, 0xE1, 0x01, 0xF0, 0x00, 0x0F, 0xE1, 0x01, 0xF0, 0x00, 0, 0, 0, 0];
        let mut pes = vec![0, 0, 1, 0xC0, 0, 0, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1];
        pes.extend_from_slice(&[0xFF, 0xF1, 0x50, 0x80, 0x02, 0x1F, 0xFC]);
        let mut data = pkt(0, true, &pat);
        data.extend(pkt(0x100, true, &pmt));
        data.extend(pkt(0x101, true, &pes));
        let mut ts = TsAudio::default();
        let mut out = Vec::new();
        ts.feed(&data, &mut out);
        assert_eq!(ts.kind, 0x0F);
        assert_eq!(&out[..7], &[0xFF, 0xF1, 0x50, 0x80, 0x02, 0x1F, 0xFC]);
    }

    #[test]
    fn finds_media_in_pages() {
        let page = r#"<html><head><title>Clip</title><meta property="og:video" content="https://cdn.x.org/v/clip.mp4?sig=1&amp;e=2">
            <meta property="og:image" content="https://cdn.x.org/i.jpg"></head><body>
            <script>var d = {"playAddr":"https:\/\/v16.site.com\/video\/tos\/abc?x=1&y=2"};</script>
            <iframe src="https://player.vimeo.com/video/76979871"></iframe></body></html>"#;
        let (title, c) = page_candidates(page, "https://x.org/watch/1");
        assert_eq!(title, "Clip");
        assert!(c.contains(&"https://cdn.x.org/v/clip.mp4?sig=1&e=2".to_string()), "{:?}", c);
        assert!(c.contains(&"https://v16.site.com/video/tos/abc?x=1&y=2".to_string()), "{:?}", c);
        assert!(!c.iter().any(|u| u.ends_with(".jpg")));
        assert_eq!(x_token("20"), x_token("20"));
        assert!(!x_token("1767180340040974570").contains('0'));
    }

    /// Live check of the site readers (run by CI with network: `cargo test live_ -- --ignored`).
    #[test]
    #[ignore]
    fn live_sites() {
        let a = agent();
        for l in [
            "https://www.youtube.com/watch?v=jNQXAC9IVRw",
            "https://vimeo.com/76979871",
            "https://archive.org/details/BigBuckBunny_124",
            "https://soundcloud.com/forss/flickermood",
            "https://www.dailymotion.com/video/x8j6fmt",
            "https://x.com/SpaceX/status/1732824684683784516",
            "https://streamable.com/moo",
            "https://www.instagram.com/reel/C5uD4_mS0rN/",
        ] {
            let dir = std::env::temp_dir().join("diviora_live");
            let _ = std::fs::create_dir_all(&dir);
            let r = resolve(&a, l).and_then(|f| {
                let p = load(&a, &f, &dir.join("t"), &mut |_, _| {})?;
                let n = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                let dec = crate::playback::symsource::SymSource::open(&p.display().to_string(), 0.0).map(|_| "decodes").unwrap_or("mp3/other");
                Ok(format!("{} | {} | picture {} | {} bytes | {}", f.site, f.title, !f.play_url.is_empty(), n, dec))
            });
            println!("LIVE {} => {:?}", l, r);
        }
        for (name, r) in crate::youtube::inspect() { println!("LIVE youtube {} => {}", name, r); }
    }
}

#[cfg(test)]
mod local_hls {
    /// HLS loading against local test streams (`DIVIORA_HLS_BASE=http://127.0.0.1:8765`).
    #[test]
    #[ignore]
    fn local_hls_streams() {
        let Ok(base) = std::env::var("DIVIORA_HLS_BASE") else { return };
        let a = super::agent();
        for kind in ["ts", "fmp4", "enc", "packed"] {
            let f = super::Found { site: "t".into(), title: "t".into(), play_url: String::new(),
                audio: super::Audio::Hls(format!("{}/{}/index.m3u8", base, kind)), headers: vec![] };
            let dir = std::env::temp_dir().join(format!("dv_hls_{}", kind));
            let _ = std::fs::create_dir_all(&dir);
            let p = super::load(&a, &f, &dir.join("s"), &mut |_, _| {}).expect(kind);
            let ps = p.display().to_string();
            let n = if crate::playback::symsource::is_mp4_file(&ps) {
                let s = crate::playback::symsource::SymSource::open(&ps, 0.0).expect(kind);
                use rodio::Source;
                let (sr, ch) = (s.sample_rate() as f64, s.channels() as f64);
                let secs = s.count() as f64 / sr / ch;
                let late = crate::playback::symsource::SymSource::open(&ps, 12.0).expect(kind).count() as f64 / sr / ch;
                println!("{} -> {:?} {:.2}s, from 12s: {:.2}s", kind, p.extension(), secs, late);
                assert!((late - (secs - 12.0)).abs() < 0.5, "{} seek", kind);
                secs
            } else { panic!("{} not readable by the player decoder: {:?}", kind, p) };
            assert!((n - 20.0).abs() < 0.6, "{} length {}", kind, n);
        }
    }
}
