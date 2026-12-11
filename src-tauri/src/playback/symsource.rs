//! Streaming decoder for MP4 / M4A / MOV sound (AAC), which rodio's own decoder does not
//! read: lets the player (and the phone's video player) play video sound through Diviora.
use rodio::Source;
use std::time::Duration;
use symphonia::core::{
    audio::SampleBuffer, codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL},
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo}, io::MediaSourceStream,
    meta::MetadataOptions, probe::Hint, units::Time,
};

pub struct SymSource {
    format: Box<dyn FormatReader>,
    dec: Box<dyn Decoder>,
    track: u32,
    buf: Vec<f32>,
    pos: usize,
    sr: u32,
    ch: u16,
    /// Frames still to drop after an accurate seek.
    skip: u64,
    /// Seconds to drop by decoding, where the file cannot seek (e.g. ADTS sound from a link).
    skip_secs: f64,
}

fn open_reader(path: &str) -> Result<(Box<dyn FormatReader>, u32, Box<dyn Decoder>), String> {
    let bad = || "This file has no sound Diviora can read (MP4 / M4A / MOV with AAC sound, or WAV, MP3, FLAC, OGG).".to_string();
    let f = std::fs::File::open(path).map_err(|e| format!("Failed to open file: {}", e))?;
    let mss = MediaSourceStream::new(Box::new(f), Default::default());
    let probed = symphonia::default::get_probe()
        .format(&Hint::new(), mss, &FormatOptions::default(), &MetadataOptions::default()).map_err(|_| bad())?;
    let format = probed.format;
    let track = format.tracks().iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL && t.codec_params.sample_rate.is_some())
        .ok_or_else(bad)?;
    let id = track.id;
    let dec = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default()).map_err(|_| bad())?;
    Ok((format, id, dec))
}

impl SymSource {
    pub fn open(path: &str, start_at: f64) -> Result<SymSource, String> {
        let (mut format, track, mut dec) = open_reader(path)?;
        let (mut skip, mut skip_secs) = (0, 0.0);
        if start_at > 0.05 {
            match format.seek(SeekMode::Accurate, SeekTo::Time { time: Time::from(start_at), track_id: Some(track) }) {
                Ok(s) => skip = s.required_ts.saturating_sub(s.actual_ts),
                Err(_) => skip_secs = start_at,
            }
            dec.reset();
        }
        let mut me = SymSource { format, dec, track, buf: Vec::new(), pos: 0, sr: 0, ch: 0, skip, skip_secs };
        if !me.refill() { return Err("This file has no sound.".into()); }
        Ok(me)
    }

    /// Length in seconds, if the file says.
    pub fn duration(path: &str) -> Option<f64> {
        let (format, track, _) = open_reader(path).ok()?;
        let p = &format.tracks().iter().find(|t| t.id == track)?.codec_params;
        let n = p.n_frames?;
        match (p.time_base, p.sample_rate) {
            (Some(tb), _) => { let t = tb.calc_time(n); Some(t.seconds as f64 + t.frac) }
            (None, Some(sr)) => Some(n as f64 / sr as f64),
            _ => None,
        }
    }

    fn refill(&mut self) -> bool {
        loop {
            let Ok(packet) = self.format.next_packet() else { return false };
            if packet.track_id() != self.track { continue; }
            let Ok(audio) = self.dec.decode(&packet) else { continue };
            let spec = *audio.spec();
            let ch = spec.channels.count().max(1) as u16;
            if self.ch != 0 && (ch != self.ch || spec.rate != self.sr) { return false; } // format change: stop
            self.sr = spec.rate;
            self.ch = ch;
            let mut b = SampleBuffer::<f32>::new(audio.capacity() as u64, spec);
            b.copy_interleaved_ref(audio);
            self.buf.clear();
            self.buf.extend_from_slice(b.samples());
            self.pos = 0;
            if self.skip_secs > 0.0 {
                self.skip = (self.skip_secs * spec.rate as f64) as u64;
                self.skip_secs = 0.0;
            }
            if self.skip > 0 {
                let frames = (self.buf.len() / ch as usize) as u64;
                let drop = self.skip.min(frames);
                self.pos = drop as usize * ch as usize;
                self.skip -= drop;
            }
            if self.pos < self.buf.len() { return true; }
        }
    }
}

impl Iterator for SymSource {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.pos >= self.buf.len() && !self.refill() { return None; }
        let s = self.buf[self.pos];
        self.pos += 1;
        Some(s)
    }
}

impl Source for SymSource {
    fn current_frame_len(&self) -> Option<usize> { None }
    fn channels(&self) -> u16 { self.ch.max(1) }
    fn sample_rate(&self) -> u32 { self.sr.max(1) }
    fn total_duration(&self) -> Option<Duration> { None }
}

/// MP4-family file (ISO base media: "ftyp" box), or raw AAC (ADTS) sound from a link: read
/// with this decoder (the other player decoder reads neither).
pub fn is_mp4_file(path: &str) -> bool {
    let mut head = [0u8; 12];
    std::fs::File::open(path).ok().map(|mut f| { use std::io::Read; let _ = f.read(&mut head); });
    &head[4..8] == b"ftyp" || (head[0] == 0xFF && (head[1] & 0xF6) == 0xF0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plays_and_seeks_mp4_sound() {
        let p = "/tmp/claude-0/-home-user-secure-audio-project/f499a07c-0b80-5e87-94b0-bff467c0ca3f/scratchpad/long.mp4";
        if !std::path::Path::new(p).exists() { return; }
        assert!(is_mp4_file(p));
        let d = SymSource::duration(p).expect("duration");
        assert!((d - 20.0).abs() < 0.2, "duration {}", d);
        let all: Vec<f32> = SymSource::open(p, 0.0).unwrap().collect();
        let s = SymSource::open(p, 10.0).unwrap();
        let (sr, ch) = (s.sample_rate() as f64, s.channels() as f64);
        let rest = s.count() as f64 / sr / ch;
        let total = all.len() as f64 / sr / ch;
        assert!((total - 20.0).abs() < 0.2, "total {}", total);
        assert!((rest - 10.0).abs() < 0.1, "after seek {}", rest);
    }
}
