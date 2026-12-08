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

impl<S: Source<Item = f32>> ProcessedSource<S> {
    pub fn new(inner: S, config_text: &str) -> Self {
        let channels = (inner.channels() as usize).clamp(1, diviora_dsp::eqapo::MAX_CHANNELS);
        let sr = inner.sample_rate();
        // Builds with the developer's public key play only configurations the developer signed.
        let signed_ok = diviora_dsp::signing::allowed(config_text);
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
            (cfg.stages_for_device(&crate::playback::manager::default_output_name()), channels)
        };
        let fold = proc_channels > channels;
        let (main, post): (Vec<_>, Vec<_>) = if fold {
            stages.into_iter().partition(|s| !matches!(s, diviora_dsp::eqapo::Stage::Watermark(_)))
        } else {
            (stages, Vec::new())
        };
        let engine = diviora_dsp::Engine::compile(&main, sr, proc_channels, 0);
        let post = (!post.is_empty()).then(|| diviora_dsp::Engine::compile(&post, sr, channels, 0));
        ProcessedSource {
            inner, engine, post, channels, proc_channels,
            work: [0.0; diviora_dsp::eqapo::MAX_CHANNELS],
            frame: [0.0; diviora_dsp::eqapo::MAX_CHANNELS], pos: 0, len: 0,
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
