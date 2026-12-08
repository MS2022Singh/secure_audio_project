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
    /// Device name used for `If:` / `Eval:` conditions (deviceName, connectionName,
    /// deviceGuid), taken from the configuration itself; empty = none.
    pub device_name: String,
    /// Stages the player runs.
    pub stages: usize,
    /// Best result per layout tried: (channels, stages, measured change) for the diagnosis.
    pub layouts: Vec<(usize, usize, f64)>,
}

/// The evaluation context the plan uses (sample rate and channels of the stream).
pub fn context(plan: &PortablePlan, sample_rate: u32) -> eqapo::Context {
    let guid = if plan.device_name.starts_with('{') { plan.device_name.clone() } else { String::new() };
    eqapo::Context {
        sample_rate,
        channels: plan.process_channels,
        device_name: plan.device_name.clone(),
        connection_name: plan.device_name.clone(),
        device_guid: guid,
    }
}

/// Device names the configuration itself refers to: `Device:` patterns and the quoted
/// strings of `If:` / `ElseIf:` / `Eval:` lines (e.g. `If: deviceName == "Speakers"`), so
/// conditions written for the developer's PC are evaluated as they are there.
pub fn device_name_candidates(text: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    // Written by the developer's PC (a comment for every other parser): its speakers.
    let target = text.lines().find_map(|l| l.trim().strip_prefix("# DivioraTargetDevice:").map(|t| t.trim().to_string()));
    let mut add = |s: &str| {
        let t = s.trim().trim_matches('"').trim();
        if !t.is_empty() && t.len() <= 200 && !out.iter().any(|o| o == t) { out.push(t.to_string()); }
    };
    for line in text.lines() {
        let l = line.trim();
        let lower = l.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("device:") {
            let orig = &l[l.len() - rest.len()..];
            for p in orig.split(';') { if !p.trim().eq_ignore_ascii_case("all") { add(p); } }
        } else if lower.starts_with("if:") || lower.starts_with("elseif:") || lower.starts_with("eval:") {
            for q in ['"', '\''] {
                let parts: Vec<&str> = l.split(q).collect();
                for (i, part) in parts.iter().enumerate() {
                    if i % 2 == 1 { add(part); }
                }
            }
        }
    }
    if let Some(t) = target.filter(|t| !t.is_empty()) {
        out.retain(|o| o != &t);
        out.insert(1, t);
    }
    out.truncate(12);
    out
}

fn target_device(text: &str) -> Option<String> {
    text.lines().find_map(|l| l.trim().strip_prefix("# DivioraTargetDevice:").map(|t| t.trim().to_string())).filter(|t| !t.is_empty())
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

/// A short code describing what `stages` do to two test sounds (independent stereo noise,
/// and the same noise in both channels), plus a coarse summary. It reveals no setting: two
/// devices that show the same code process sound the same way. `proc_ch` > 2 is folded to
/// stereo like the phone does with 7.1.
pub fn fingerprint(stages: &[Stage], sr: u32, proc_ch: usize) -> (String, String) {
    use sha2::{Digest, Sha256};
    // The watermark is far below hearing and depends on the time; it is not part of the sound.
    let stages: Vec<Stage> = stages.iter().filter(|s| !matches!(s, Stage::Watermark(_))).cloned().collect();
    let stages = &stages[..];
    let frames = sr as usize * 3;
    let mut seed: u64 = 0xD1B1_0AA5_5EED_0001;
    let mut rnd = || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; ((seed >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0 };
    let stereo: Vec<f32> = (0..frames * 2).map(|_| (rnd() * 0.1) as f32).collect();
    let mono: Vec<f32> = (0..frames).flat_map(|_| { let v = (rnd() * 0.1) as f32; [v, v] }).collect();
    let pc = proc_ch.max(2);
    let skip = sr as usize; // 1 s settle
    let mut h = Sha256::new();
    let (mut level, mut tone, mut mixing) = (0.0f64, 0.0f64, 0.0f64);
    for (k, input) in [stereo, mono].iter().enumerate() {
        // Fresh engine per test (no state carried over).
        let out = run(stages, sr, pc, input);
        for c in 0..2 {
            let i: Vec<f64> = input.iter().skip(skip * 2 + c).step_by(2).map(|v| *v as f64).collect();
            let o: Vec<f64> = out.iter().skip(skip * 2 + c).step_by(2).map(|v| *v as f64).collect();
            let bands = crate::analysis::band_gains(&i, &o, sr);
            for (_, g) in &bands { h.update([(g.clamp(-60.0, 60.0)).round() as i8 as u8]); }
            let (mn, mx) = bands.iter().fold((f64::MAX, f64::MIN), |(a, b), (_, x)| (a.min(*x), b.max(*x)));
            if mx > mn { tone = tone.max(mx - mn); }
            let rms = |v: &[f64]| (v.iter().map(|x| x * x).sum::<f64>() / v.len().max(1) as f64).sqrt();
            if k == 0 { level += 10.0 * (rms(&o).max(1e-12) / rms(&i).max(1e-12)).log10(); }
        }
        if k == 0 {
            let a: Vec<f64> = out.iter().skip(skip * 2).step_by(2).map(|v| *v as f64).collect();
            let b: Vec<f64> = out.iter().skip(skip * 2 + 1).step_by(2).map(|v| *v as f64).collect();
            let cov: f64 = a.iter().zip(&b).map(|(x, y)| x * y).sum();
            let (va, vb): (f64, f64) = (a.iter().map(|x| x * x).sum(), b.iter().map(|y| y * y).sum());
            mixing = if va > 0.0 && vb > 0.0 { (cov / (va * vb).sqrt()).abs() } else { 0.0 };
            h.update([(mixing * 10.0).round() as u8]);
        }
    }
    let d = h.finalize();
    let code = format!("{:02X}{:02X}-{:02X}{:02X}", d[0], d[1], d[2], d[3]);
    let word = |x: f64, a: f64, b: f64| if x < a { "none" } else if x < b { "small" } else { "large" };
    let summary = format!("loudness {:+.0} dB, tone change {}, left/right mixing {}",
        level, word(tone, 1.0, 4.0), word(mixing, 0.1, 0.4));
    (code, summary)
}

/// How much the sound changed: the tone (how far the bands differ from the overall level,
/// in dB), plus channel mixing (crossfeed / mono-isation) scaled to dB-like units. A plain
/// level change counts only a little: a configuration is chosen for what it does to the
/// sound, not for being louder.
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
        let mean = bands.iter().map(|(_, g)| g.clamp(-40.0, 40.0)).sum::<f64>() / n;
        let tone = bands.iter().map(|(_, g)| (g.clamp(-40.0, 40.0) - mean).abs()).sum::<f64>() / n;
        total += tone + 0.1 * mean.abs();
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
    let names = device_name_candidates(text);
    let target = target_device(text);
    let mut best: Option<PortablePlan> = None;
    // Stages the stereo layout runs for each (device name, block): a configuration that runs
    // more of its lines in 7.1 was written for 7.1 speakers.
    let mut stereo_stages: std::collections::HashMap<(String, Option<usize>), usize> = Default::default();
    let mut per_layout: Vec<(usize, usize, f64)> = Vec::new();
    for &pc in &layouts {
        for name in &names {
            let probe = PortablePlan { process_channels: pc, block: None, blocks: 0, effect: 0.0, device_name: name.clone(), stages: 0, layouts: vec![] };
            let cfg = eqapo::parse_with(text, None, &context(&probe, sr));
            let blocks = selectors(&cfg).len();
            let candidates: Vec<Option<usize>> = if blocks == 0 { vec![None] } else { (1..=blocks).map(Some).collect() };
            for b in candidates {
                let stages = stages_of(&cfg, b);
                let effect = if in_ch == 2 { change(&input, &run(&stages, sr, pc, &input), sr) } else { 0.0 };
                if pc == in_ch { stereo_stages.insert((name.clone(), b), stages.len()); }
                match per_layout.iter_mut().find(|l| l.0 == pc) {
                    Some(l) if effect > l.2 => { l.1 = stages.len(); l.2 = effect; }
                    Some(_) => {}
                    None => per_layout.push((pc, stages.len(), effect)),
                }
                // A wider layout or an assumed device name must clearly do more to be chosen,
                // unless the configuration runs more of its lines in the wider layout (written
                // for 7.1) and keeps the sound.
                let wider_runs_more = pc == SURROUND && effect >= 0.0
                    && stages.len() > stereo_stages.get(&(name.clone(), b)).copied().unwrap_or(usize::MAX);
                let layout_margin = if pc == SURROUND && pc != in_ch { if wider_runs_more { -0.5 } else { 0.5 } } else { 0.0 };
                let margin = layout_margin + if name.is_empty() || Some(name) == target.as_ref() { 0.0 } else { 0.3 };
                // The developer's own speakers win over guesses when they do anything at all.
                let is_target = Some(name) == target.as_ref() && effect > 0.0;
                let better = match &best {
                    None => true,
                    Some(cur) if is_target && Some(&cur.device_name) != target.as_ref() => true,
                    Some(cur) if !is_target && Some(&cur.device_name) == target.as_ref() && cur.effect > 0.0 => false,
                    Some(cur) => effect > cur.effect + margin + 1e-9,
                };
                if better {
                    best = Some(PortablePlan { process_channels: pc, block: b, blocks, effect, device_name: name.clone(), stages: stages.len(), layouts: vec![] });
                }
            }
        }
    }
    let mut p = best.unwrap_or(PortablePlan { process_channels: in_ch, block: None, blocks: 0, effect: 0.0, device_name: String::new(), stages: 0, layouts: vec![] });
    p.layouts = per_layout;
    p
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
    fn conditions_on_the_device_name_are_met() {
        // Everything is inside an If: for the developer's speakers.
        let text = "Preamp: 5 dB\nIf: regexSearch(deviceName, \"Realtek\")\nFilter: ON PK Fc 1000 Hz Gain 9 dB Q 1\nCopy: L=0.6*L+0.4*R R=0.6*R+0.4*L\nEndIf:\n";
        let p = plan(text, 48000, 2);
        assert_eq!(p.device_name, "Realtek", "{:?}", p);
        assert_eq!(p.stages, 3, "{:?}", p);
    }

    #[test]
    fn a_7_1_configuration_is_not_reduced_to_its_level_change() {
        // Like a configuration written for 7.1 speakers: a loud preamp for every channel, the
        // tone shaping on the centre and surround channels.
        let text = "Preamp: 6 dB\nCopy: C=0.5*L+0.5*R RL=L RR=R SL=L SR=R\nChannel: C\nFilter: ON PK Fc 2000 Hz Gain 8 dB Q 1\nChannel: RL RR SL SR\nFilter: ON LS Fc 200 Hz Gain 9 dB\nChannel: all\n";
        let p = plan(text, 48000, 2);
        assert_eq!(p.process_channels, SURROUND, "{:?}", p);
        assert_eq!(p.layouts.len(), 2);
    }

    #[test]
    fn fingerprint_is_stable_and_tells_configurations_apart() {
        let st = |t: &str| eqapo::parse(t, None).stages.into_iter().map(|(_, s)| s).collect::<Vec<_>>();
        let a = fingerprint(&st("Preamp: -3 dB\nFilter: ON PK Fc 1000 Hz Gain 6 dB Q 1\n"), 48000, 2);
        let a2 = fingerprint(&st("Preamp: -3 dB\nFilter: ON PK Fc 1000 Hz Gain 6 dB Q 1\n"), 48000, 2);
        let b = fingerprint(&st("Preamp: -3 dB\nFilter: ON PK Fc 1000 Hz Gain 9 dB Q 1\n"), 48000, 2);
        assert_eq!(a, a2);
        assert_ne!(a.0, b.0);
        // A watermark does not change the code.
        let w = fingerprint(&st("Preamp: -3 dB\nFilter: ON PK Fc 1000 Hz Gain 6 dB Q 1\nDivioraWatermark: Id x Freq 16000 Amp 0.0008 Start 0 End 0 Interval 30 Auto 0\n"), 48000, 2);
        assert_eq!(a.0, w.0);
    }

    #[test]
    fn plain_stereo_stays_stereo() {
        let p = plan("Filter: ON PK Fc 1000 Hz Gain 6 dB Q 1\n", 48000, 2);
        assert_eq!((p.process_channels, p.block), (2, None));
    }
}
