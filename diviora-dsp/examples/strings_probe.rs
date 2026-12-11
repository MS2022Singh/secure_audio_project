//! Stand-in for the engine DLL (same entry points), used to check which words a built engine
//! exposes: `cargo build --release --no-default-features --example strings_probe`.
fn main() {
    let t = std::env::args().nth(1).unwrap_or_default();
    let mut n = 0u32;
    let mut w = 0u32;
    let e = diviora_dsp::ffi::dvr_engine_create(t.as_ptr(), t.len(), std::ptr::null(), 48000, 2, &mut n, &mut w);
    let mut buf = [0f32; 64];
    diviora_dsp::ffi::dvr_engine_process(e, buf.as_mut_ptr(), 32, 2);
    diviora_dsp::ffi::dvr_engine_destroy(e);
    let mut len = 0usize;
    let p = diviora_dsp::ffi::dvr_embedded_open_on(t.as_ptr(), t.len(), t.as_ptr(), 0, &mut len);
    diviora_dsp::ffi::dvr_bytes_free(p, len);
    let p = diviora_dsp::ffi::dvr_embedded_open(t.as_ptr(), t.len(), &mut len);
    diviora_dsp::ffi::dvr_bytes_free(p, len);
    println!("{} {}", n, diviora_dsp::ffi::dvr_config_allowed(t.as_ptr(), t.len()));
}
