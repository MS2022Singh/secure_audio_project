//! In-app processing: decoded audio passes through the Diviora engine (equalizer +
//! watermark) before it reaches the speakers. Used on Android, and on Windows when the
//! system-wide APO is not active (so audio is never processed twice).
use rodio::Source;
use std::time::Duration;

pub struct ProcessedSource<S: Source<Item = f32>> {
    inner: S,
    engine: diviora_dsp::Engine,
    /// Watermark only, run after a 7.1 fold-down (so its level stays as set).
    post: Option<diviora_dsp::Engine>,
    channels: usize,
    /// Channels the engine runs with (more than `channels` = 7.1 folded down to stereo).
    proc_channels: usize,
    work: [f32; diviora_dsp::eqapo::MAX_CHANNELS],
    frame: [f32; diviora_dsp::eqapo::MAX_CHANNELS],
    pos: usize, // next sample of `frame` to hand out
    len: usize, // valid samples in `frame`
    live: Option<Live>,
}

/// Phone plans, measured once per configuration / sample rate / channel count.
fn cached_plan(text: &str, sr: u32, ch: usize) -> diviora_dsp::portable::PortablePlan {
    use std::hash::{Hash, Hasher};
    static CACHE: std::sync::Mutex<Vec<(u64, u32, usize, diviora_dsp::portable::PortablePlan)>> = std::sync::Mutex::new(Vec::new());
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    let key = h.finish();
    if let Some((_, _, _, p)) = CACHE.lock().unwrap().iter().find(|(k, r, c, _)| *k == key && *r == sr && *c == ch) {
        return p.clone();
    }
    let p = diviora_dsp::portable::plan(text, sr, ch);
    let mut c = CACHE.lock().unwrap();
    if c.len() > 8 { c.remove(0); }
    c.push((key, sr, ch, p.clone()));
    p
}

/// What the phone player does with a configuration (for the phone diagnosis).
pub fn phone_plan(text: &str, sr: u32, ch: usize) -> diviora_dsp::portable::PortablePlan {
    cached_plan(text, sr, ch)
}

/// The engines for one configuration, at one sample rate and channel count.
struct Built {
    engine: diviora_dsp::Engine,
    post: Option<diviora_dsp::Engine>,
    proc_channels: usize,
}

/// Empty text = pass-through.
fn build(config_text: &str, sr: u32, channels: usize, device: &str, limited: bool) -> Built {
    // Builds with the developer's public key play only configurations the developer signed.
    let signed_ok = !config_text.trim().is_empty() && diviora_dsp::signing::allowed(config_text);
    let (stages, proc_channels) = if !signed_ok {
        (Vec::new(), channels)
    } else if cfg!(target_os = "android") {
        // The phone has no Windows device name: use the device block and layout in which the
        // configuration does what it does on the developer's PC (measured once).
        let plan = cached_plan(config_text, sr, channels);
        let cfg = diviora_dsp::parse_with(config_text, None, &diviora_dsp::portable::context(&plan, sr));
        (diviora_dsp::portable::stages_of(&cfg, plan.block), plan.process_channels)
    } else {
        // If:/Eval: are evaluated for this file's real sample rate and channel count; Device:
        // blocks for the speakers the app plays to (plus everything not device-specific).
        let ctx = diviora_dsp::Context { sample_rate: sr, channels, ..Default::default() };
        let cfg = diviora_dsp::parse_with(config_text, None, &ctx);
        (cfg.stages_for_device(device), channels)
    };
    let fold = proc_channels > channels;
    let (main, post): (Vec<_>, Vec<_>) = if fold {
        stages.into_iter().partition(|s| !matches!(s, diviora_dsp::eqapo::Stage::Watermark(_)))
    } else {
        (stages, Vec::new())
    };
    let mut engine = diviora_dsp::Engine::compile(&main, sr, proc_channels, 0);
    let mut post = (!post.is_empty()).then(|| diviora_dsp::Engine::compile(&post, sr, channels, 0));
    if limited {
        // A peak limiter follows: keep boosts above full scale for it.
        engine = engine.without_safety_clip();
        post = post.map(|p| p.without_safety_clip());
    }
    Built { engine, post, proc_channels }
}

// ---- Live settings: the player follows configuration changes while a track plays ----------
// (equalizer on/off, Lock Config, a new upload, the watermark, or the Windows engine taking
// over), instead of only when the next track starts.

static LIVE_PROVIDER: std::sync::OnceLock<fn() -> Option<String>> = std::sync::OnceLock::new();

/// What the player should apply right now (None = play unprocessed). Set once at start-up.
pub fn set_live_provider(f: fn() -> Option<String>) { let _ = LIVE_PROVIDER.set(f); }
pub fn live_available() -> bool { LIVE_PROVIDER.get().is_some() }

fn text_hash(t: &Option<String>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.as_deref().unwrap_or("").trim().hash(&mut h);
    h.finish()
}

struct Live {
    slot: std::sync::Arc<std::sync::Mutex<Option<Built>>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    countdown: usize,
    /// Keeps a configuration's boost audible: only peaks above full scale are turned down.
    limiter: diviora_dsp::limiter::Limiter,
}

impl Drop for Live {
    fn drop(&mut self) { self.stop.store(true, std::sync::atomic::Ordering::Relaxed); }
}

impl<S: Source<Item = f32>> ProcessedSource<S> {
    pub fn new(inner: S, config_text: &str) -> Self {
        let channels = (inner.channels() as usize).clamp(1, diviora_dsp::eqapo::MAX_CHANNELS);
        let b = build(config_text, inner.sample_rate(), channels, &crate::playback::manager::default_output_name(), false);
        ProcessedSource {
            inner, engine: b.engine, post: b.post, channels, proc_channels: b.proc_channels,
            work: [0.0; diviora_dsp::eqapo::MAX_CHANNELS],
            frame: [0.0; diviora_dsp::eqapo::MAX_CHANNELS], pos: 0, len: 0, live: None,
        }
    }

    /// Starts with `initial` (None = unprocessed) and then follows the live settings: a
    /// background thread rebuilds the engine when they change (about twice a second) and the
    /// audio thread switches to it between frames.
    pub fn live(inner: S, initial: Option<String>) -> Self {
        // The speakers are looked up once here (on the playback thread), not in the watcher.
        // (Not in unit tests: the build machine's audio stack can crash when it is asked
        // for speakers right after another test closed its stream.)
        let device = if cfg!(test) { String::new() } else { crate::playback::manager::default_output_name() };
        let channels = (inner.channels() as usize).clamp(1, diviora_dsp::eqapo::MAX_CHANNELS);
        let b = build(initial.as_deref().unwrap_or(""), inner.sample_rate(), channels, &device, true);
        let mut me = ProcessedSource {
            inner, engine: b.engine, post: b.post, channels, proc_channels: b.proc_channels,
            work: [0.0; diviora_dsp::eqapo::MAX_CHANNELS],
            frame: [0.0; diviora_dsp::eqapo::MAX_CHANNELS], pos: 0, len: 0, live: None,
        };
        let Some(provider) = LIVE_PROVIDER.get().copied() else { return me };
        let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (slot2, stop2) = (slot.clone(), stop.clone());
        let (sr, channels) = (me.inner.sample_rate(), me.channels);
        let mut last = text_hash(&initial);
        let _ = std::thread::Builder::new().name("diviora-live-config".into()).spawn(move || {
            while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                if stop2.load(std::sync::atomic::Ordering::Relaxed) { break; }
                let now = provider();
                let h = text_hash(&now);
                if h != last {
                    last = h;
                    let b = build(now.as_deref().unwrap_or(""), sr, channels, &device, true);
                    *slot2.lock().unwrap() = Some(b);
                }
            }
        });
        let limiter = diviora_dsp::limiter::Limiter::new(sr, channels, 0.977);
        me.live = Some(Live { slot, stop, countdown: 0, limiter });
        me
    }

    /// Between frames: switch to a newly built engine, if there is one.
    fn take_update(&mut self) {
        let Some(live) = self.live.as_mut() else { return };
        if live.countdown > 0 { live.countdown -= 1; return; }
        live.countdown = 1024;
        let next = match live.slot.try_lock() { Ok(mut g) => g.take(), Err(_) => None };
        if let Some(b) = next {
            self.engine = b.engine;
            self.post = b.post;
            self.proc_channels = b.proc_channels;
        }
    }
}

impl<S: Source<Item = f32>> Iterator for ProcessedSource<S> {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.pos >= self.len {
            // Pull one whole frame, process it, then hand the samples out one by one.
            let mut n = 0;
            while n < self.channels {
                match self.inner.next() {
                    Some(s) => { self.frame[n] = s; n += 1; }
                    None => break,
                }
            }
            if n == 0 { return None; }
            self.take_update();
            if n == self.channels {
                if self.proc_channels > self.channels {
                    // Stereo into the front pair of a 7.1 stream (as Windows does), process,
                    // then fold all eight channels back to stereo.
                    let w = &mut self.work[..self.proc_channels];
                    w.iter_mut().for_each(|x| *x = 0.0);
                    w[..n].copy_from_slice(&self.frame[..n]);
                    self.engine.process_frame(w);
                    let (l, r) = diviora_dsp::portable::fold_to_stereo(w);
                    self.frame[0] = l;
                    if n > 1 { self.frame[1] = r; }
                    if let Some(p) = self.post.as_mut() { p.process_frame(&mut self.frame[..n]); }
                } else {
                    self.engine.process_frame(&mut self.frame[..n]);
                }
                if let Some(l) = self.live.as_mut() { l.limiter.process_frame(&mut self.frame[..n]); }
            }
            self.len = n;
            self.pos = 0;
        }
        let s = self.frame[self.pos];
        self.pos += 1;
        Some(s)
    }
}

impl<S: Source<Item = f32>> Source for ProcessedSource<S> {
    fn current_frame_len(&self) -> Option<usize> { self.inner.current_frame_len() }
    fn channels(&self) -> u16 { self.inner.channels() }
    fn sample_rate(&self) -> u32 { self.inner.sample_rate() }
    fn total_duration(&self) -> Option<Duration> { self.inner.total_duration() }
}

#[cfg(test)]
mod tests {
    use super::*;
    static NOW: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    fn now() -> Option<String> { NOW.lock().unwrap().clone() }

    #[test]
    fn follows_settings_during_playback() {
        set_live_provider(now);
        let tone = rodio::source::SineWave::new(1000.0).amplify(0.1).take_duration(Duration::from_secs(4));
        let mut src = ProcessedSource::live(tone, None);
        let peak = |s: &mut dyn Iterator<Item = f32>, n: usize| s.take(n).fold(0f32, |m, x| m.max(x.abs()));
        let before = peak(&mut src, 8000);
        *NOW.lock().unwrap() = Some("Preamp: 12 dB\n".into());
        std::thread::sleep(Duration::from_millis(1200));
        let _ = peak(&mut src, 4000); // let the switch happen
        let after = peak(&mut src, 8000);
        assert!(after > before * 3.0, "before {} after {}", before, after);
        *NOW.lock().unwrap() = None;
        std::thread::sleep(Duration::from_millis(1200));
        let _ = peak(&mut src, 4000);
        let back = peak(&mut src, 8000);
        drop(src); // stops the watcher thread
        std::thread::sleep(Duration::from_millis(700));
        assert!((back - before).abs() < 0.01, "before {} back {}", before, back);
    }
}
