//! Frequency-signature watermark, mixed into every stream the APO processes.
//!
//! Tone mode: a sine carrier (e.g. 16 kHz at amplitude 0.0008, about -62 dBFS) is on/off
//! keyed with a 48-bit pattern: an 8-bit sync word followed by a 40-bit code derived from
//! the Signature ID. Each bit lasts 40 ms, with 5 ms raised-cosine edges (no clicks).
//! One burst is 1.92 s; bursts repeat every `interval_s` seconds (0 = continuously).
//!
//! Clip mode: a developer-uploaded clip (mono) is mixed in WHOLE, unchanged (its peak at the
//! amplitude): once at the start of every interval (interval 0 = looped continuously), so a
//! spectral picture in the clip shows in a spectrogram exactly as designed. No on/off keying.
//!
//! "Auto" gating: the watermark follows the programme level, so it is only present
//! (and masked) while audio is playing, never as a tone in silence.
//!
//! `detect` recovers the code from a recording, so a leaked file can be traced.

use std::f64::consts::PI;

pub const SYNC: [bool; 8] = [true, false, true, true, false, false, true, false];
pub const CODE_BITS: usize = 40;
pub const BIT_SECONDS: f64 = 0.040;
pub const EDGE_SECONDS: f64 = 0.005;
pub const MAX_CLIP_SECONDS: f64 = 10.0;

#[derive(Debug, Clone, PartialEq)]
pub struct WatermarkSpec {
    pub id: String,
    pub freq: f64,
    pub amp: f64,
    /// Active from `start_s` to `end_s` seconds into each stream (end <= start: always).
    pub start_s: f64,
    pub end_s: f64,
    /// Seconds between the starts of two bursts (0 = continuous).
    pub interval_s: f64,
    /// Only add the watermark while programme audio is present.
    pub gate_on_signal: bool,
    /// Optional uploaded clip, mono, at `clip_rate`.
    pub clip: Option<Vec<f32>>,
    pub clip_rate: u32,
}

impl Default for WatermarkSpec {
    fn default() -> Self {
        WatermarkSpec {
            id: "diviora".into(), freq: 16000.0, amp: 0.0008, start_s: 0.0, end_s: 0.0,
            interval_s: 0.0, gate_on_signal: true, clip: None, clip_rate: 48000,
        }
    }
}

/// 40-bit code from the Signature ID (FNV-1a 64, folded). Stable across builds and platforms.
pub fn id_code(id: &str) -> [bool; CODE_BITS] {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in id.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let folded = h ^ (h >> 40);
    let mut out = [false; CODE_BITS];
    for (i, bit) in out.iter_mut().enumerate() {
        *bit = (folded >> i) & 1 == 1;
    }
    out
}

pub fn pattern(id: &str) -> Vec<bool> {
    let mut p = SYNC.to_vec();
    p.extend_from_slice(&id_code(id));
    p
}

/// Real-time state, created off the audio thread by `Watermarker::new`.
pub struct Watermarker {
    amp: f32,
    phase: f64,
    phase_inc: f64,
    tone_ok: bool,
    clip: Vec<f32>,
    pattern: Vec<bool>,
    spb: u64,           // samples per bit
    edge: u64,          // samples per edge ramp
    burst_len: u64,
    period: u64,        // 0 = continuous
    start: u64,
    end: u64,           // 0 = no end
    frame: u64,
    gate: bool,
    env: f32,
    env_release: f32,
}

impl Watermarker {
    pub fn new(spec: &WatermarkSpec, sample_rate: u32) -> Watermarker {
        let sr = sample_rate.max(1) as f64;
        let spb = (BIT_SECONDS * sr).round().max(1.0) as u64;
        let pattern = pattern(&spec.id);
        let burst_len = spb * pattern.len() as u64;
        let clip = match &spec.clip {
            Some(c) if !c.is_empty() => resample_linear(c, spec.clip_rate.max(1), sample_rate.max(1)),
            _ => Vec::new(),
        };
        // A clip plays whole: the interval is at least its length.
        let unit = if clip.is_empty() { burst_len } else { clip.len() as u64 };
        let period = if spec.interval_s > 0.0 { ((spec.interval_s * sr) as u64).max(unit) } else { 0 };
        Watermarker {
            amp: spec.amp.clamp(0.0, 0.05) as f32,
            phase: 0.0,
            phase_inc: 2.0 * PI * spec.freq / sr,
            tone_ok: spec.freq > 0.0 && spec.freq < 0.475 * sr,
            clip,
            pattern,
            spb,
            edge: ((EDGE_SECONDS * sr) as u64).clamp(1, spb / 2),
            burst_len,
            period,
            start: (spec.start_s.max(0.0) * sr) as u64,
            end: if spec.end_s > spec.start_s { (spec.end_s * sr) as u64 } else { 0 },
            frame: 0,
            gate: spec.gate_on_signal,
            env: 0.0,
            env_release: (-1.0 / (0.3 * sr)).exp() as f32, // 300 ms release
        }
    }

    /// Keying envelope (0..1) at a position inside the burst.
    fn keying(&self, pos_in_burst: u64) -> f32 {
        if pos_in_burst >= self.burst_len {
            return 0.0;
        }
        let bit = (pos_in_burst / self.spb) as usize;
        if !self.pattern[bit] {
            return 0.0;
        }
        let k = pos_in_burst % self.spb;
        // Ramp up only if the previous bit was off, down only if the next bit is off.
        let prev_on = bit > 0 && self.pattern[bit - 1];
        let next_on = bit + 1 < self.pattern.len() && self.pattern[bit + 1];
        let e = self.edge as f32;
        let mut g = 1.0f32;
        if !prev_on && k < self.edge {
            g = 0.5 - 0.5 * (std::f32::consts::PI * k as f32 / e).cos();
        }
        let rem = self.spb - 1 - k;
        if !next_on && rem < self.edge {
            g = g.min(0.5 - 0.5 * (std::f32::consts::PI * rem as f32 / e).cos());
        }
        g
    }

    /// Add the watermark to one interleaved frame. Real-time safe.
    #[inline]
    pub fn process_frame(&mut self, frame: &mut [f32]) {
        let f = self.frame;
        self.frame = self.frame.wrapping_add(1);

        // Programme envelope (peak follower) for masking.
        let peak = frame.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        self.env = if peak > self.env { peak } else { self.env * self.env_release };

        let active_time = f >= self.start && (self.end == 0 || f < self.end);
        let mut w = 0.0f32;
        if active_time && !self.clip.is_empty() {
            // Clip mode: the whole clip from the start of each interval (or looped).
            let rel = f - self.start;
            let l = self.clip.len() as u64;
            let pos = if self.period > 0 { rel % self.period } else { rel % l };
            if pos < l {
                let gate = if self.gate { (self.env / 0.02).min(1.0) } else { 1.0 };
                w = self.amp * gate * self.clip[pos as usize];
            }
        } else if active_time {
            let rel = f - self.start;
            let pos = if self.period > 0 { rel % self.period } else { rel % self.burst_len };
            let key = self.keying(pos);
            if key > 0.0 {
                let gate = if self.gate { (self.env / 0.02).min(1.0) } else { 1.0 };
                let carrier = if self.tone_ok {
                    self.phase.sin() as f32
                } else {
                    0.0
                };
                w = self.amp * key * gate * carrier;
            }
        }
        self.phase += self.phase_inc;
        if self.phase > 2.0 * PI {
            self.phase -= 2.0 * PI;
        }
        if w != 0.0 {
            for s in frame.iter_mut() {
                *s += w;
            }
        }
    }
}

pub fn resample_linear(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.len() < 2 {
        return input.to_vec();
    }
    let ratio = from as f64 / to as f64;
    let out_len = ((input.len() as f64) / ratio).floor() as usize;
    (0..out_len)
        .map(|i| {
            let x = i as f64 * ratio;
            let i0 = x.floor() as usize;
            let i1 = (i0 + 1).min(input.len() - 1);
            let t = (x - i0 as f64) as f32;
            input[i0] * (1.0 - t) + input[i1] * t
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Detection {
    /// Normalised correlation with the expected pattern (1.0 = perfect).
    pub score: f64,
    /// True if score passes the threshold.
    pub found: bool,
    /// Burst start (seconds) where the best match was found.
    pub at_seconds: f64,
}

/// Look for the watermark described by `spec` (tone or uploaded clip) in mono `samples`.
pub fn detect_spec(samples: &[f32], sample_rate: u32, spec: &WatermarkSpec) -> Detection {
    match &spec.clip {
        Some(c) if !c.is_empty() => detect_clip(samples, sample_rate, spec),
        _ => detect_with_period(samples, sample_rate, spec.freq, &spec.id, spec.interval_s),
    }
}

/// Clip mode: whitened matched filter against the exact watermark sequence (the keyed, looped
/// clip that `Watermarker` mixes in). The sequence repeats every lcm(interval, clip length), so
/// correlating over one such cycle finds it wherever the recording starts, and every burst in
/// the recording adds up coherently. Score = peak in noise standard deviations / 11.4, so the
/// usual threshold (0.7) is a peak 8 standard deviations above chance.
pub fn detect_clip(samples: &[f32], sample_rate: u32, spec: &WatermarkSpec) -> Detection {
    use realfft::num_complex::Complex;
    use realfft::RealFftPlanner;
    let none = Detection { score: 0.0, found: false, at_seconds: 0.0 };
    let sr = sample_rate.max(1) as usize;
    let reference_spec = WatermarkSpec { amp: 1.0, gate_on_signal: false, start_s: 0.0, end_s: 0.0, ..spec.clone() };
    let mut wm = Watermarker::new(&reference_spec, sample_rate);
    let l = wm.clip.len();
    if l < 64 || wm.clip.iter().all(|x| *x == 0.0) {
        return none;
    }
    let x = &samples[..samples.len().min(sr * 90)];
    if x.len() < l.min(sr * 2) {
        return none;
    }
    let period = if wm.period > 0 { wm.period as usize } else { l };
    let gcd = |mut a: usize, mut b: usize| { while b != 0 { let t = a % b; a = b; b = t; } a };
    let cycle = (period / gcd(period, l)).saturating_mul(l).min(sr * 120).max(1);
    let r: Vec<f32> = (0..x.len() + cycle).map(|_| { let mut f = [0.0f32]; wm.process_frame(&mut f); f[0] }).collect();

    let n = (r.len() + x.len()).next_power_of_two();
    let mut planner = RealFftPlanner::<f64>::new();
    let fwd = planner.plan_fft_forward(n);
    let inv = planner.plan_fft_inverse(n);
    let spectrum = |v: &[f32]| {
        let mut buf: Vec<f64> = v.iter().map(|s| *s as f64).collect();
        buf.resize(n, 0.0);
        let mut out = fwd.make_output_vec();
        fwd.process(&mut buf, &mut out).ok();
        out
    };
    let xs = spectrum(x);
    let rs = spectrum(&r);
    // Noise power estimate: the recording's power spectrum smoothed over neighbouring bins.
    let p: Vec<f64> = xs.iter().map(|c| c.norm_sqr()).collect();
    let half = 32usize;
    let mut pre = vec![0.0f64; p.len() + 1];
    for (i, v) in p.iter().enumerate() { pre[i + 1] = pre[i] + v; }
    let floor = p.iter().sum::<f64>() / p.len() as f64 * 1e-9 + 1e-30;
    // corr[lag] = sum_n x[n] * r[n + lag]
    let mut g: Vec<Complex<f64>> = (0..xs.len()).map(|k| {
        let (a, b) = (k.saturating_sub(half), (k + half + 1).min(p.len()));
        let psd = (pre[b] - pre[a]) / (b - a) as f64 + floor;
        rs[k] * xs[k].conj() / psd
    }).collect();
    g[0] = Complex::new(0.0, 0.0);
    if let Some(last) = g.last_mut() { last.im = 0.0; }
    let mut corr = inv.make_output_vec();
    inv.process(&mut g, &mut corr).ok();
    let c = &corr[..cycle];
    let m = c.iter().sum::<f64>() / c.len() as f64;
    let sd = (c.iter().map(|y| (y - m).powi(2)).sum::<f64>() / c.len() as f64).sqrt();
    if sd <= 0.0 {
        return none;
    }
    let (z, at) = c.iter().enumerate().fold((0.0, 0), |b, (i, y)| { let z = (y - m) / sd; if z > b.0 { (z, i) } else { b } });
    if std::env::var("DIVIORA_CLIP_DEBUG").is_ok() { eprintln!("clip z {:.2}", z); }
    let score = (z / 11.4).min(1.0);
    Detection { score, found: score > DETECT_THRESHOLD, at_seconds: at as f64 / sr as f64 }
}

/// Look for the tone-mode watermark of `id` at `freq` in mono `samples`.
pub fn detect(samples: &[f32], sample_rate: u32, freq: f64, id: &str) -> Detection {
    detect_with_period(samples, sample_rate, freq, id, 0.0)
}

/// Coherent detection. The carrier keeps one continuous phase, so the per-bit complex
/// amplitudes of all "on" bits point the same way while music at the same frequency points
/// in random directions; adding them up (and adding repeated bursts, `period_s` apart, or
/// back-to-back bursts when 0) lifts the watermark well above busy music.
pub fn detect_with_period(samples: &[f32], sample_rate: u32, freq: f64, id: &str, period_s: f64) -> Detection {
    let sr = sample_rate as f64;
    let spb = (BIT_SECONDS * sr).round() as usize;
    let pat = pattern(id);
    let none = Detection { score: 0.0, found: false, at_seconds: 0.0 };
    if spb == 0 || samples.len() < spb * pat.len() || freq <= 0.0 || freq >= sr / 2.0 {
        return none;
    }
    // Running sum of x[n]·e^(-jωn) with the absolute sample index as phase reference.
    let w = 2.0 * PI * freq / sr;
    let mut pre = Vec::with_capacity(samples.len() + 1);
    pre.push((0.0f64, 0.0f64));
    let (mut re, mut im) = (0.0f64, 0.0f64);
    for (n, &x) in samples.iter().enumerate() {
        let ph = w * n as f64;
        re += x as f64 * ph.cos();
        im -= x as f64 * ph.sin();
        pre.push((re, im));
    }
    let hop = (spb / 4).max(1);
    let bits_in_hops = spb / hop;
    let hops = (samples.len() - spb) / hop + 1;
    let z: Vec<(f64, f64)> = (0..hops).map(|h| {
        let (a, b) = (pre[h * hop], pre[h * hop + spb]);
        (b.0 - a.0, b.1 - a.1)
    }).collect();

    let burst_hops = pat.len() * bits_in_hops;
    let period_hops = if period_s > 0.0 { ((period_s * sr) as usize / hop).max(burst_hops) } else { burst_hops };
    let expected: Vec<f64> = pat.iter().map(|b| if *b { 1.0 } else { 0.0 }).collect();
    let mean_e = expected.iter().sum::<f64>() / expected.len() as f64;
    let wts: Vec<f64> = expected.iter().map(|e| e - mean_e).collect();
    let den_e: f64 = wts.iter().map(|x| x * x).sum();

    let mut best = none;
    let last_start = hops.saturating_sub((pat.len() - 1) * bits_in_hops + 1);
    for off in 0..=last_start.min(period_hops.saturating_sub(1)).min(hops.saturating_sub(1)) {
        // Sum the bursts at off, off+P, off+2P, ... coherently, bit by bit.
        let mut zb = vec![(0.0f64, 0.0f64); pat.len()];
        let mut k = off;
        let mut bursts = 0;
        while k + (pat.len() - 1) * bits_in_hops < hops {
            for (b, acc) in zb.iter_mut().enumerate() {
                let v = z[k + b * bits_in_hops];
                acc.0 += v.0;
                acc.1 += v.1;
            }
            bursts += 1;
            k += period_hops;
        }
        if bursts == 0 {
            continue;
        }
        // Carrier phase that best matches the keying, then project every bit onto it.
        let (sr_, si_) = zb.iter().zip(&wts).fold((0.0, 0.0), |(a, b), (v, w)| (a + w * v.0, b + w * v.1));
        let mag = (sr_ * sr_ + si_ * si_).sqrt();
        if mag <= 0.0 {
            continue;
        }
        let (cr, ci) = (sr_ / mag, si_ / mag);
        let y: Vec<f64> = zb.iter().map(|v| v.0 * cr + v.1 * ci).collect();
        let mean_y = y.iter().sum::<f64>() / y.len() as f64;
        let (mut num, mut den_y) = (0.0, 0.0);
        for (yv, wv) in y.iter().zip(&wts) {
            num += (yv - mean_y) * wv;
            den_y += (yv - mean_y).powi(2);
        }
        let score = if den_y > 0.0 { num / (den_y * den_e).sqrt() } else { 0.0 };
        if score > best.score {
            best = Detection { score, found: score > DETECT_THRESHOLD, at_seconds: (off * hop) as f64 / sr };
        }
    }
    best
}

/// Correlation needed to report a match. Unmarked music stays well below (see tests).
pub const DETECT_THRESHOLD: f64 = 0.7;

#[cfg(test)]
mod tests {
    use super::*;

    /// Music-like programme: a few partials below 5 kHz (like real music, little energy at 16 kHz).
    fn programme(n: usize, sr: f64) -> Vec<f32> {
        (0..n).map(|i| {
            let t = i as f64 / sr;
            (0.25 * (2.0 * PI * 220.0 * t).sin() + 0.15 * (2.0 * PI * 1250.0 * t).sin()
                + 0.08 * (2.0 * PI * 3700.0 * t).sin()) as f32
        }).collect()
    }

    fn run(spec: &WatermarkSpec, input: &[f32], sr: u32) -> Vec<f32> {
        let mut wm = Watermarker::new(spec, sr);
        input.iter().map(|&x| { let mut f = [x]; wm.process_frame(&mut f); f[0] }).collect()
    }

    #[test]
    fn embedded_id_is_detected_and_other_id_is_not() {
        let sr = 48000;
        let input = programme(sr as usize * 4, sr as f64);
        let spec = WatermarkSpec { id: "dev-key-v1".into(), ..Default::default() };
        let out = run(&spec, &input, sr);
        let added_peak = out.iter().zip(&input).map(|(o, i)| (o - i).abs()).fold(0.0f32, f32::max);
        assert!(added_peak <= 0.0008 + 1e-6, "watermark louder than amplitude: {}", added_peak);
        let d = detect(&out, sr, 16000.0, "dev-key-v1");
        assert!(d.found, "{:?}", d);
        assert!(!detect(&out, sr, 16000.0, "someone-else").found);
        assert!(!detect(&input, sr, 16000.0, "dev-key-v1").found);
    }

    #[test]
    fn silent_input_stays_silent_when_gated() {
        let spec = WatermarkSpec::default();
        let out = run(&spec, &vec![0.0f32; 48000], 48000);
        assert!(out.iter().all(|s| *s == 0.0));
        let ungated = WatermarkSpec { gate_on_signal: false, ..Default::default() };
        assert!(run(&ungated, &vec![0.0f32; 48000], 48000).iter().any(|s| *s != 0.0));
    }

    #[test]
    fn time_window_and_interval() {
        let sr = 48000;
        let input = programme(sr as usize * 6, sr as f64);
        let spec = WatermarkSpec { start_s: 2.0, end_s: 4.0, ..Default::default() };
        let out = run(&spec, &input, sr);
        let diff = |a: usize, b: usize| out[a..b].iter().zip(&input[a..b]).any(|(o, i)| o != i);
        assert!(!diff(0, 2 * 48000));
        assert!(diff(2 * 48000, 4 * 48000));
        assert!(!diff(4 * 48000, 6 * 48000));

        let spec = WatermarkSpec { interval_s: 5.0, ..Default::default() };
        let out = run(&spec, &input, sr);
        let d = |a: usize, b: usize| out[a..b].iter().zip(&input[a..b]).any(|(o, i)| o != i);
        assert!(d(0, 96000));               // first burst (1.92 s)
        assert!(!d(96000, 5 * 48000));      // gap until 5 s
        assert!(d(5 * 48000, 6 * 48000));   // next burst
    }

    /// Music with real high-frequency content: broadband noise whose loudness jumps every
    /// 30 ms (drums, cymbals), about -40 dBFS across the whole band, plus the tonal programme.
    fn busy_programme(n: usize, sr: f64, seed: u64) -> Vec<f32> {
        let mut x = seed;
        let mut rnd = move || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x >> 11) as f64 / (1u64 << 53) as f64 };
        let tonal = programme(n, sr);
        let mut env = 1.0;
        (0..n).map(|i| {
            if i % 1440 == 0 { env = 0.2 + 1.6 * rnd(); }
            tonal[i] + (0.01 * env * (rnd() * 2.0 - 1.0)) as f32
        }).collect()
    }

    fn clip_signal(sr: usize) -> Vec<f32> {
        // A 2 s "spectral" clip: a few chirps and noise, normalised to full scale.
        let mut x = 7u64;
        let mut rnd = move || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x >> 11) as f64 / (1u64 << 53) as f64 };
        (0..sr * 2).map(|i| {
            let t = i as f64 / sr as f64;
            (0.5 * (2.0 * PI * (3000.0 + 4000.0 * t) * t).sin() + 0.5 * (rnd() * 2.0 - 1.0)) as f32
        }).collect()
    }

    #[test]
    fn clip_watermark_detected_in_busy_music_and_not_in_clean() {
        let sr = 48000;
        let clip = clip_signal(sr);
        for (interval, seed) in [(0.0, 3u64), (10.0, 4u64)] {
            let input = busy_programme(sr * 25, sr as f64, seed);
            let spec = WatermarkSpec { clip: Some(clip.clone()), clip_rate: sr as u32, amp: 0.0004, interval_s: interval, ..Default::default() };
            let mut wm = Watermarker::new(&spec, sr as u32);
            let marked: Vec<f32> = input.iter().map(|s| { let mut f = [*s]; wm.process_frame(&mut f); f[0] }).collect();
            let d = detect_spec(&marked, sr as u32, &spec);
            assert!(d.found, "interval {}: marked score {}", interval, d.score);
            // A recording that starts in the middle of the stream.
            let late = detect_spec(&marked[sr * 7 + 1234..], sr as u32, &spec);
            assert!(late.found, "interval {}: late-start score {}", interval, late.score);
            let u = detect_spec(&input, sr as u32, &spec);
            assert!(!u.found, "interval {}: unmarked score {}", interval, u.score);
        }
    }

    #[test]
    fn detected_in_busy_music() {
        let sr = 48000;
        for seed in 1..6u64 {
            let input = busy_programme(sr as usize * 6, sr as f64, seed);
            let spec = WatermarkSpec { id: "dev-key-v1".into(), ..Default::default() };
            let out = run(&spec, &input, sr);
            let d = detect(&out, sr, 16000.0, "dev-key-v1");
            assert!(d.found, "seed {}: {:?}", seed, d);
            let other = detect(&out, sr, 16000.0, "someone-else");
            assert!(!other.found, "seed {}: false match {:?}", seed, other);
            let none = detect(&input, sr, 16000.0, "dev-key-v1");
            assert!(!none.found, "seed {}: found in unmarked audio {:?}", seed, none);
        }
    }

    #[test]
    fn clip_is_mixed_whole_and_unchanged() {
        // A "spectral picture" clip must come out exactly as designed (scaled to the amplitude),
        // not chopped: every sample of the clip, at the start of each interval.
        let sr = 48000u32;
        let clip: Vec<f32> = (0..sr as usize).map(|i| (i as f32 * 0.37).sin() * (i as f32 * 0.0011).cos()).collect();
        let peak = clip.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        let clip: Vec<f32> = clip.iter().map(|x| x / peak).collect();
        let spec = WatermarkSpec { clip: Some(clip.clone()), clip_rate: sr, amp: 0.001, interval_s: 3.0, gate_on_signal: false, ..Default::default() };
        let input = vec![0.0f32; sr as usize * 7];
        let out = run(&spec, &input, sr);
        for start in [0usize, 3 * sr as usize, 6 * sr as usize] {
            for (i, c) in clip.iter().enumerate().step_by(97) {
                assert!((out[start + i] - 0.001 * c).abs() < 1e-7, "at {}+{}", start, i);
            }
        }
        // Silent between the clips.
        assert!(out[sr as usize + 10..3 * sr as usize].iter().all(|x| *x == 0.0));
    }

    #[test]
    fn clip_mode_mixes_uploaded_audio() {
        let clip: Vec<f32> = (0..4800).map(|i| if i % 2 == 0 { 1.0 } else { -1.0 }).collect();
        let spec = WatermarkSpec { clip: Some(clip), clip_rate: 48000, gate_on_signal: false, ..Default::default() };
        let out = run(&spec, &vec![0.0f32; 4800], 48000);
        let max = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(max > 0.0007 && max <= 0.0008 + 1e-6);
    }
}

// ---------------------------------------------------------------------------
// Config-file representation (inside the encrypted config.dvr payload):
//   DivioraWatermark: Id dev-key-v1 Freq 16000 Amp 0.0008 Start 0 End 3600 Interval 30 Auto 1
//   DivioraWatermarkClip: Rate 48000 <base64 of mono 16-bit little-endian PCM>
// ---------------------------------------------------------------------------

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b' ' | b'\r' | b'\n' | b'\t' => continue,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// The two config lines for a spec (clip line only when a clip is present).
pub fn to_config_lines(spec: &WatermarkSpec) -> String {
    let mut s = format!(
        "{}{} {}{} {}{} {}{} {}{} {}{} {}{}\n",
        o!("DivioraWatermark: Id "), spec.id, o!("Freq "), spec.freq, o!("Amp "), spec.amp,
        o!("Start "), spec.start_s, o!("End "), spec.end_s, o!("Interval "), spec.interval_s,
        o!("Auto "), spec.gate_on_signal as u8
    );
    if let Some(clip) = &spec.clip {
        let pcm: Vec<u8> = clip.iter().flat_map(|x| ((x.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
        s.push_str(&format!("{}{} {}\n", o!("DivioraWatermarkClip: Rate "), spec.clip_rate, base64_encode(&pcm)));
    }
    s
}

pub fn parse_watermark_line(args: &str) -> Result<WatermarkSpec, String> {
    let t: Vec<&str> = args.split_whitespace().collect();
    let mut spec = WatermarkSpec::default();
    let mut i = 0;
    while i + 1 < t.len() {
        let v = t[i + 1];
        let num = || v.parse::<f64>().map_err(|_| format!("{}'{}'", o!("bad value "), v));
        match crate::obf::hs(t[i]) {
            x if x == kw!("id") => { if !valid_id(v) { return Err(o!("signature ID must be 1-64 letters, digits, '-', '_' or '.'")); } spec.id = v.to_string(); }
            x if x == kw!("freq") => spec.freq = num()?,
            x if x == kw!("amp") => spec.amp = num()?,
            x if x == kw!("start") => spec.start_s = num()?,
            x if x == kw!("end") => spec.end_s = num()?,
            x if x == kw!("interval") => spec.interval_s = num()?,
            x if x == kw!("auto") => spec.gate_on_signal = v != "0",
            _ => return Err(format!("{}'{}'", o!("unknown field "), t[i])),
        }
        i += 2;
    }
    if !(1000.0..=22000.0).contains(&spec.freq) { return Err(o!("carrier frequency must be 1000-22000 Hz")); }
    if !(0.0..=0.05).contains(&spec.amp) { return Err(o!("amplitude must be between 0 and 0.05")); }
    Ok(spec)
}

/// Returns (rate, mono samples).
pub fn parse_clip_line(args: &str) -> Result<(u32, Vec<f32>), String> {
    let mut it = args.split_whitespace();
    if !it.next().map(|k| crate::obf::hs(k) == kw!("rate")).unwrap_or(false) { return Err(o!("expected the clip-rate field first")); }
    let rate: u32 = it.next().and_then(|r| r.parse().ok()).filter(|r| (8000..=192000).contains(r)).ok_or("bad clip rate")?;
    let bytes = base64_decode(it.next().ok_or("missing clip data")?).ok_or("clip data is not valid base64")?;
    let samples: Vec<f32> = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect();
    if samples.len() as f64 > MAX_CLIP_SECONDS * rate as f64 + 1.0 { return Err("watermark clip longer than 10 s".into()); }
    Ok((rate, samples))
}

#[cfg(test)]
mod config_tests {
    use super::*;
    #[test]
    fn base64_roundtrip_and_config_lines() {
        for n in 0..10 {
            let d: Vec<u8> = (0..n).map(|i| (i * 37 + 5) as u8).collect();
            assert_eq!(base64_decode(&base64_encode(&d)).unwrap(), d);
        }
        let spec = WatermarkSpec { id: "dev-key-v1".into(), clip: Some(vec![0.5, -0.5, 0.25]), interval_s: 30.0, ..Default::default() };
        let lines = to_config_lines(&spec);
        let mut l = lines.lines();
        let w = parse_watermark_line(l.next().unwrap().splitn(2, ':').nth(1).unwrap()).unwrap();
        assert_eq!((w.id.as_str(), w.freq, w.amp, w.interval_s, w.gate_on_signal), ("dev-key-v1", 16000.0, 0.0008, 30.0, true));
        let (rate, clip) = parse_clip_line(l.next().unwrap().splitn(2, ':').nth(1).unwrap()).unwrap();
        assert_eq!(rate, 48000);
        assert!((clip[0] - 0.5).abs() < 1e-3 && (clip[1] + 0.5).abs() < 1e-3);
        assert!(parse_watermark_line("Id bad id! Freq 16000").is_err());
        assert!(parse_watermark_line("Freq 50").is_err());
    }
}
#[cfg(test)]
mod calib {
    use super::*;
    #[test]
    #[ignore]
    fn calibrate() {
        let sr = 48000u32;
        for &noise in &[0.035f64, 0.02, 0.01, 0.005] {
            for &(interval, secs) in &[(30.0, 33usize), (0.0, 8usize)] {
                let (mut hit, mut nul, mut oth) = (vec![], vec![], vec![]);
                for seed in 1..9u64 {
                    let mut x = seed;
                    let mut rnd = move || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x >> 11) as f64 / (1u64 << 53) as f64 };
                    let n = sr as usize * secs;
                    let mut env = 1.0;
                    let input: Vec<f32> = (0..n).map(|i| { if i % 1440 == 0 { env = 0.2 + 1.6 * rnd(); }
                        let t = i as f64 / sr as f64;
                        (0.25 * (2.0 * PI * 220.0 * t).sin() + noise * env * (rnd() * 2.0 - 1.0)) as f32 }).collect();
                    let spec = WatermarkSpec { id: "dev-key-v1".into(), interval_s: interval, ..Default::default() };
                    let mut wm = Watermarker::new(&spec, sr);
                    // recording starts 5 s into the stream
                    let mut out = input.clone();
                    for _ in 0..(5 * sr) { let mut f = [0.25f32]; wm.process_frame(&mut f); }
                    for s in out.iter_mut() { let mut f = [*s]; wm.process_frame(&mut f); *s = f[0]; }
                    hit.push(detect_with_period(&out, sr, 16000.0, "dev-key-v1", interval).score);
                    oth.push(detect_with_period(&out, sr, 16000.0, "someone-else", interval).score);
                    nul.push(detect_with_period(&input, sr, 16000.0, "dev-key-v1", interval).score);
                }
                let mn = |v: &Vec<f64>| v.iter().cloned().fold(9.0, f64::min);
                let mx = |v: &Vec<f64>| v.iter().cloned().fold(-9.0, f64::max);
                println!("noise {:.3} interval {:>2} secs {:>2}: marked min {:.2}  unmarked max {:.2}  other-id max {:.2}", noise, interval, secs, mn(&hit), mx(&nul), mx(&oth));
            }
        }
    }
}
