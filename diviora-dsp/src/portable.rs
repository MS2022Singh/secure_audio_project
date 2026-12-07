//! Playing a configuration on a stereo device that has no Windows device name (a phone).
//!
//! A configuration written for the developer's PC may keep its main settings in one of
//! several `Device:` blocks, and may route sound into centre / surround / LFE channels that
//! the PC's 7.1 speakers play but a stereo phone would drop. The plan picks, by measuring
//! test noise, the device block and layout (stereo, or 7.1 folded down to stereo) in which
//! the configuration changes the sound most — what the developer hears on the PC.

use crate::eqapo::{self, DeviceSel, Stage};
use crate::Engine;

/// Channels used for the "7.1 folded to stereo" layout: L R C SUB RL RR SL SR.
pub const SURROUND: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct PortablePlan {
    /// Channels the engine runs with (input channels, or 8 = 7.1 folded down afterwards).
    pub process_channels: usize,
    /// 1-based number of the `Device:` block used (None = only lines for all devices).
    pub block: Option<usize>,
    /// How many different `Device:` blocks the configuration has.
    pub blocks: usize,
    /// Measured change of the sound with this plan (average |band gain| in dB + mixing).
    pub effect: f64,
}

fn selectors(cfg: &eqapo::EqApoConfig) -> Vec<DeviceSel> {
    let mut v: Vec<DeviceSel> = Vec::new();
    for (d, _) in &cfg.stages {
        if matches!(d, DeviceSel::Matching(_)) && !v.contains(d) {
            v.push(d.clone());
        }
    }
    v
}

/// Stages of block `block` (1-based; None = all-device lines only) in a parsed configuration.
pub fn stages_of(cfg: &eqapo::EqApoConfig, block: Option<usize>) -> Vec<Stage> {
    let sel = block.and_then(|b| selectors(cfg).get(b - 1).cloned());
    cfg.stages.iter()
        .filter(|(d, _)| *d == DeviceSel::All || Some(d) == sel.as_ref())
        .map(|(_, s)| s.clone())
        .collect()
}

/// Stereo-from-7.1: the usual fold-down (centre and surrounds at -3 dB, LFE at -6 dB).
#[inline]
pub fn fold_to_stereo(f: &[f32]) -> (f32, f32) {
    let g = |i: usize| f.get(i).copied().unwrap_or(0.0);
    const H: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let common = H * g(2) + 0.5 * g(3);
    (g(0) + common + H * (g(4) + g(6)), g(1) + common + H * (g(5) + g(7)))
}

/// Run `seconds` of independent noise (stereo in) through the stages and return the stereo
/// result after fold-down.
fn run(stages: &[Stage], sr: u32, proc_ch: usize, input: &[f32]) -> Vec<f32> {
    let mut engine = Engine::compile(stages, sr, proc_ch, 0);
    let mut out = Vec::with_capacity(input.len());
    let mut frame = vec![0.0f32; proc_ch];
    for st in input.chunks_exact(2) {
        frame.iter_mut().for_each(|x| *x = 0.0);
        frame[0] = st[0];
        if proc_ch > 1 { frame[1] = st[1]; } else { frame[0] = 0.5 * (st[0] + st[1]); }
        engine.process_frame(&mut frame);
        if proc_ch >= SURROUND {
            let (l, r) = fold_to_stereo(&frame);
            out.push(l);
            out.push(r);
        } else if proc_ch == 1 {
            out.push(frame[0]);
            out.push(frame[0]);
        } else {
            out.push(frame[0]);
            out.push(frame[1]);
        }
    }
    out
}

/// How much the sound changed: mean |gain| over 16 octave-ish bands for L and R, plus the
/// level difference, plus channel mixing (crossfeed / mono-isation) scaled to dB-like units.
fn change(input: &[f32], out: &[f32], sr: u32) -> f64 {
    let skip = (sr as usize / 2) * 2; // settle 0.5 s
    // A layout that loses most of the sound (it went to channels this layout does not have)
    // is not what the developer hears.
    let energy = |v: &[f32]| v.iter().skip(skip).map(|x| (*x as f64).powi(2)).sum::<f64>();
    if energy(out) < energy(input) * 0.01 {
        return -1.0;
    }
    let mut total = 0.0;
    for c in 0..2 {
        let i: Vec<f64> = input.iter().skip(skip + c).step_by(2).map(|v| *v as f64).collect();
        let o: Vec<f64> = out.iter().skip(skip + c).step_by(2).map(|v| *v as f64).collect();
        let bands = crate::analysis::band_gains(&i, &o, sr);
        let n = bands.len().max(1) as f64;
        total += bands.iter().map(|(_, g)| g.abs().min(40.0)).sum::<f64>() / n;
    }
    let corr = {
        let a: Vec<f64> = out.iter().skip(skip).step_by(2).map(|v| *v as f64).collect();
        let b: Vec<f64> = out.iter().skip(skip + 1).step_by(2).map(|v| *v as f64).collect();
        let cov: f64 = a.iter().zip(&b).map(|(x, y)| x * y).sum();
        let (va, vb): (f64, f64) = (a.iter().map(|x| x * x).sum(), b.iter().map(|y| y * y).sum());
        if va > 0.0 && vb > 0.0 { (cov / (va * vb).sqrt()).abs() } else { 0.0 }
    };
    total / 2.0 + corr * 6.0
}

/// Choose the device block and layout for a player with `in_channels` (usually 2).
pub fn plan(text: &str, sample_rate: u32, in_channels: usize) -> PortablePlan {
    let sr = sample_rate.max(8000);
    let in_ch = in_channels.clamp(1, eqapo::MAX_CHANNELS);
    let frames = sr as usize * 2;
    let mut seed: u64 = 0x2545F4914F6CDD1D;
    let mut rnd = || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; ((seed >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0 };
    let input: Vec<f32> = (0..frames * 2).map(|_| (rnd() * 0.1) as f32).collect();

    let mut layouts = vec![in_ch];
    if in_ch == 2 { layouts.push(SURROUND); }
    let mut best: Option<PortablePlan> = None;
    for &pc in &layouts {
        let ctx = eqapo::Context { sample_rate: sr, channels: pc, ..Default::default() };
        let cfg = eqapo::parse_with(text, None, &ctx);
        let blocks = selectors(&cfg).len();
        let candidates: Vec<Option<usize>> = if blocks == 0 { vec![None] } else { (1..=blocks).map(Some).collect() };
        for b in candidates {
            let stages = stages_of(&cfg, b);
            let effect = if in_ch == 2 { change(&input, &run(&stages, sr, pc, &input), sr) } else { 0.0 };
            // The surround layout must clearly do more than plain stereo to be chosen.
            let margin = if pc == SURROUND && pc != in_ch { 0.5 } else { 0.0 };
            let better = match &best {
                None => true,
                Some(cur) => effect > cur.effect + margin + 1e-9,
            };
            if better {
                best = Some(PortablePlan { process_channels: pc, block: b, blocks, effect });
            }
        }
    }
    best.unwrap_or(PortablePlan { process_channels: in_ch, block: None, blocks: 0, effect: 0.0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_block_that_does_something() {
        // Block 1 does nothing audible, block 2 is the real profile.
        let text = "Device: Other Device\nPreamp: 0 dB\nDevice: Realtek Speakers\nFilter: ON PK Fc 1000 Hz Gain 9 dB Q 1\n";
        let p = plan(text, 48000, 2);
        assert_eq!(p.block, Some(2));
        assert_eq!(p.process_channels, 2);
    }

    #[test]
    fn surround_routing_is_folded_down() {
        // Everything goes to the centre channel: inaudible on plain stereo, audible after fold-down.
        let text = "Copy: C=0.5*L+0.5*R L=0 R=0\nChannel: C\nFilter: ON PK Fc 1000 Hz Gain 9 dB Q 1\n";
        let p = plan(text, 48000, 2);
        assert_eq!(p.process_channels, SURROUND, "{:?}", p);
    }

    #[test]
    fn plain_stereo_stays_stereo() {
        let p = plan("Filter: ON PK Fc 1000 Hz Gain 6 dB Q 1\n", 48000, 2);
        assert_eq!((p.process_channels, p.block), (2, None));
    }
}
