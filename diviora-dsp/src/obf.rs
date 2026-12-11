//! Keeps the configuration language out of the compiled engine.
//!
//! The parser used to compare each command word against plain-text keywords ("Preamp",
//! "Filter", "GraphicEQ", "DivioraWatermark", …), so a `strings` scan of the engine DLL
//! listed the whole format. Here the keywords live only as case-folded FNV-1a **hashes**
//! (plain numbers), and developer-facing wording that names the format is stored **XOR-encoded**
//! and decoded only in memory. The developer's own configuration and its values are encrypted
//! separately; this hides the format's vocabulary and structure, not those values.

/// Case-insensitive FNV-1a over ASCII (A–Z folded to a–z). `const fn`, so `kw!` evaluates it at
/// compile time and the source keyword is consumed by the compiler — never emitted into the binary.
pub const fn h(s: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < s.len() {
        let mut c = s[i];
        if c >= b'A' && c <= b'Z' {
            c += 32;
        }
        hash ^= c as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    hash
}

/// Hash of a runtime word (fold to lower-case happens inside `h`).
#[inline]
pub fn hs(s: &str) -> u64 {
    h(s.as_bytes())
}

/// XOR key for the encoded wording. Plain bytes carry nothing readable.
pub const KEY: [u8; 8] = [0x5a, 0x1c, 0x7e, 0x33, 0xa9, 0x44, 0xd0, 0x6b];

/// Decode an `o!`-encoded byte slice back to text (in memory only).
pub fn deo(enc: &[u8]) -> String {
    let b: Vec<u8> = enc.iter().enumerate().map(|(i, c)| c ^ KEY[i % KEY.len()]).collect();
    String::from_utf8(b).unwrap_or_default()
}

/// `kw!("preamp")` → the keyword's hash, folded at compile time.
#[macro_export]
macro_rules! kw {
    ($s:literal) => {
        $crate::obf::h($s.as_bytes())
    };
}

/// `o!("text that names the format")` → a `String`, with the text stored XOR-encoded in the
/// binary and decoded at runtime. Readable in source, absent from a `strings` scan.
#[macro_export]
macro_rules! o {
    ($s:literal) => {{
        const N: usize = $s.len();
        const ENC: [u8; N] = {
            let src = $s.as_bytes();
            let mut out = [0u8; N];
            let mut i = 0;
            while i < N {
                out[i] = src[i] ^ $crate::obf::KEY[i % $crate::obf::KEY.len()];
                i += 1;
            }
            out
        };
        $crate::obf::deo(&ENC)
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_case_insensitive_and_distinct() {
        assert_eq!(h(b"preamp"), h(b"Preamp"));
        assert_eq!(h(b"PREAMP"), kw!("preamp"));
        assert_ne!(h(b"preamp"), h(b"filter"));
        assert_ne!(h(b"filter"), h(b"graphiceq"));
    }

    #[test]
    fn o_round_trips() {
        assert_eq!(o!("Low-shelf filter (LSC)"), "Low-shelf filter (LSC)");
        assert_eq!(o!(""), "");
        assert_eq!(o!("Equalizer APO 1.4.2"), "Equalizer APO 1.4.2");
    }
}
