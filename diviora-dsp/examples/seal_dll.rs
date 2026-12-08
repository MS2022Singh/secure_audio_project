//! CI helper: seal_dll <engine.dll> <config text> <out.dll> [--tamper | --guid <MachineGuid>]
//! Makes a DLL the way the developer panel's "Generate DLL" does (used by the APO self-test).
fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 { eprintln!("usage: seal_dll <engine.dll> <config text> <out.dll> [--tamper]"); std::process::exit(2); }
    let dll = std::fs::read(&a[1]).expect("read dll");
    let text = a[2].replace("\\n", "\n");
    let nonce: [u8; 12] = std::array::from_fn(|i| (std::process::id() as usize + i * 31) as u8);
    let device = if a.get(4).map(|s| s == "--guid").unwrap_or(false) {
        Some(diviora_dsp::embedded::device_id_from_machine_guid(a.get(5).expect("guid")))
    } else { None };
    let mut out = diviora_dsp::embedded::embed_for(&dll, &text, nonce, device.as_deref()).expect("seal");
    if a.get(4).map(|s| s == "--tamper").unwrap_or(false) {
        let i = dll.len() + 20;
        out[i] ^= 0x40;
    }
    std::fs::write(&a[3], out).expect("write");
    println!("wrote {}", a[3]);
}
