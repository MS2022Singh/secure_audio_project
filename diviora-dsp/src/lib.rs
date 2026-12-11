//! Diviora DSP core.
//!
//! * [`eqapo`]   – parse Equalizer APO 1.4.x configuration files.
//! * [`engine`]  – compile them into a real-time-safe biquad/gain/delay/mixer engine.
//! * [`camilla`] – export them as CamillaDSP YAML.
//! * [`ffi`]     – C ABI for the native Windows APO.

#[macro_use]
pub mod obf;
pub mod analysis;
pub mod camilla;
pub mod engine;
pub mod eqapo;
pub mod expr;
pub mod ffi;
pub mod portable;
pub mod embedded;
pub mod signing;
pub mod limiter;
pub mod watermark;
pub mod wav;
pub mod conv;

pub use engine::Engine;
pub use eqapo::{parse, parse_with, Context, EqApoConfig};
