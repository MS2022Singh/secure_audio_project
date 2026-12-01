//! Stand-in for Equalizer APO's Benchmark.exe, used only to test tools/Test_EqualizerAPO_Config.cmd
//! in CI: same command line (-i in.wav -o out.wav [-v] [--nopause]), processes with Diviora's
//! engine using the config.txt in the folder given by DIVIORA_FAKE_CONFIG_DIR.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let arg = |k: &str| a.iter().position(|x| x == k).and_then(|i| a.get(i + 1)).cloned().expect(k);
    let (inp, out) = (arg("-i"), arg("-o"));
    let dir = std::env::var("DIVIORA_FAKE_CONFIG_DIR").expect("DIVIORA_FAKE_CONFIG_DIR");
    let text = std::fs::read_to_string(std::path::Path::new(&dir).join("config.txt")).unwrap();
    let text = text.trim_start_matches('\u{feff}');
    let (sr, chans) = diviora_dsp::wav::decode(&std::fs::read(&inp).unwrap()).unwrap();
    let ch = chans.len();
    let mut buf: Vec<f32> = (0..chans[0].len()).flat_map(|i| chans.iter().map(move |c| c[i])).collect();
    let ctx = diviora_dsp::Context { sample_rate: sr, channels: ch, device_name: "Benchmark".into(), ..Default::default() };
    let cfg = diviora_dsp::parse_with(text, None, &ctx);
    for w in &cfg.warnings { eprintln!("Line {}: invalid or ignored: {}", w.line, w.reason); }
    let mut e = diviora_dsp::Engine::compile(&cfg.stages_for_device("Benchmark"), sr, ch, 0);
    e.process_interleaved(&mut buf);
    std::fs::write(&out, diviora_dsp::wav::encode_f32(sr, ch as u16, &buf)).unwrap();
}
