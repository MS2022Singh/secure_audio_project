//! Look-ahead peak limiter. A configuration that boosts the level (e.g. +6 dB) cannot be
//! louder than full scale on its own: a hard clip there cuts the boost away (and distorts).
//! The limiter keeps the boost and only turns the loudest peaks down, smoothly, before they
//! reach full scale, as a mastering limiter does. Below the ceiling it changes nothing.

use std::collections::VecDeque;

pub struct Limiter {
    channels: usize,
    ceiling: f32,
    look: usize,
    /// Delayed audio (interleaved frames).
    delay: VecDeque<f32>,
    /// Sliding minimum of the gain each frame needs (monotonic deque of (index, gain)).
    mins: VecDeque<(u64, f32)>,
    /// Release-smoothed gain, then a moving average over the look-ahead.
    held: f32,
    release: f32,
    avg: VecDeque<f32>,
    avg_sum: f64,
    index: u64,
}

impl Limiter {
    /// `ceiling` in linear full scale (e.g. 0.977 = -0.2 dBFS).
    pub fn new(sample_rate: u32, channels: usize, ceiling: f32) -> Limiter {
        let sr = sample_rate.max(8000) as f32;
        let look = ((0.005 * sr) as usize).max(16); // 5 ms
        let release = (-1.0 / (0.120 * sr)).exp(); // 120 ms
        let channels = channels.max(1);
        let mut delay = VecDeque::with_capacity((look + 1) * channels);
        delay.extend(std::iter::repeat(0.0).take(look * channels));
        let mut avg = VecDeque::with_capacity(look + 1);
        avg.extend(std::iter::repeat(1.0).take(look));
        Limiter { channels, ceiling, look, delay, mins: VecDeque::new(), held: 1.0, release,
                  avg, avg_sum: look as f64, index: 0 }
    }

    /// Frames of delay (the look-ahead).
    pub fn latency(&self) -> usize { self.look }

    /// Limit one interleaved frame in place (the output is `latency()` frames late).
    #[inline]
    pub fn process_frame(&mut self, frame: &mut [f32]) {
        let n = frame.len().min(self.channels);
        let peak = frame[..n].iter().fold(0.0f32, |m, x| m.max(x.abs()));
        let need = if peak > self.ceiling { self.ceiling / peak } else { 1.0 };
        // Sliding minimum over the last `look` frames.
        while let Some(&(_, g)) = self.mins.back() { if g >= need { self.mins.pop_back(); } else { break; } }
        self.mins.push_back((self.index, need));
        while let Some(&(i, _)) = self.mins.front() { if i + self.look as u64 <= self.index { self.mins.pop_front(); } else { break; } }
        let target = self.mins.front().map(|m| m.1).unwrap_or(1.0);
        // Down at once (the moving average below spreads it over the look-ahead), up slowly.
        self.held = if target < self.held { target } else { target + (self.held - target) * self.release };
        self.avg.push_back(self.held);
        self.avg_sum += self.held as f64;
        if let Some(old) = self.avg.pop_front() { self.avg_sum -= old as f64; }
        let gain = (self.avg_sum / self.look as f64) as f32;
        self.index += 1;
        for c in 0..self.channels {
            self.delay.push_back(if c < n { frame[c] } else { 0.0 });
        }
        for c in 0..self.channels {
            let x = self.delay.pop_front().unwrap_or(0.0) * gain;
            if c < n { frame[c] = x.clamp(-self.ceiling, self.ceiling); }
        }
    }

    /// Limit a whole interleaved buffer, without delay (the look-ahead is compensated).
    pub fn process_buffer(&mut self, buf: &mut [f32]) {
        let ch = self.channels;
        if buf.len() < ch { return; }
        let frames = buf.len() / ch;
        let mut out = vec![0.0f32; frames * ch];
        let mut f = vec![0.0f32; ch];
        let total = frames + self.look;
        for i in 0..total {
            if i < frames { f.copy_from_slice(&buf[i * ch..(i + 1) * ch]); } else { f.iter_mut().for_each(|x| *x = 0.0); }
            self.process_frame(&mut f);
            if i >= self.look { let o = i - self.look; out[o * ch..(o + 1) * ch].copy_from_slice(&f); }
        }
        buf[..frames * ch].copy_from_slice(&out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_quiet_audio_and_limits_peaks() {
        let sr = 48000;
        let mut lim = Limiter::new(sr, 1, 0.977);
        // Quiet: unchanged (after the delay).
        let mut buf: Vec<f32> = (0..4800).map(|i| 0.3 * (i as f32 * 0.05).sin()).collect();
        let orig = buf.clone();
        lim.process_buffer(&mut buf);
        assert!(buf.iter().zip(&orig).all(|(a, b)| (a - b).abs() < 1e-6));
        // Boosted 2x: never over the ceiling, and still clearly louder than the original.
        let mut lim = Limiter::new(sr, 1, 0.977);
        let src: Vec<f32> = (0..96000).map(|i| (0.45 + 0.5 * ((i / 24000) % 2) as f32) * (i as f32 * 0.05).sin()).collect();
        let mut boosted: Vec<f32> = src.iter().map(|x| x * 2.0).collect();
        lim.process_buffer(&mut boosted);
        assert!(boosted.iter().all(|x| x.abs() <= 0.977 + 1e-6));
        let rms = |v: &[f32]| (v.iter().map(|x| (x * x) as f64).sum::<f64>() / v.len() as f64).sqrt();
        assert!(rms(&boosted) > rms(&src) * 1.18, "{} vs {}", rms(&boosted), rms(&src));
    }
}
