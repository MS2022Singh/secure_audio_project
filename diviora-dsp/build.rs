// The developer's public signing key is built in from this variable (see src/signing.rs).
fn main() {
    println!("cargo:rerun-if-env-changed=DIVIORA_SIGNING_PUBKEY");
}
