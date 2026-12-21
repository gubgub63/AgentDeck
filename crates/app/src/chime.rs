//! Call chimes, synthesized at runtime (original sounds, no asset to ship).

use std::f32::consts::TAU;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chime {
    /// Rising pair: the call opens.
    Start,
    /// Falling pair: the call closes.
    End,
}

pub const RATE: u32 = 22_050;
const NOTE_MS: u32 = 150;
const ATTACK_MS: f32 = 8.0;
const PEAK: f32 = 0.35;
/// Weight of the 2nd harmonic relative to the fundamental.
const HARMONIC: f32 = 0.25;

fn notes(kind: Chime) -> [f32; 2] {
    match kind {
        Chime::Start => [659.0, 880.0],
        Chime::End => [880.0, 587.0],
    }
}

/// Two sine notes, 8 ms attack then an exponential release; peak `PEAK`.
pub fn synth(kind: Chime) -> Vec<f32> {
    let n = (RATE * NOTE_MS / 1000) as usize;
    let attack = (RATE as f32 * ATTACK_MS / 1000.0) as usize;
    let norm = PEAK / (1.0 + HARMONIC);
    let mut out = Vec::with_capacity(n * 2);
    for freq in notes(kind) {
        for i in 0..n {
            let t = i as f32 / RATE as f32;
            let env = if i < attack {
                i as f32 / attack as f32
            } else {
                // e^-6 at the end of the note: silent, so no click at the join or the tail.
                (-6.0 * (i - attack) as f32 / (n - attack) as f32).exp()
            };
            let wave = (TAU * freq * t).sin() + HARMONIC * (TAU * 2.0 * freq * t).sin();
            out.push(norm * env * wave);
        }
    }
    out
}

/// 16-bit PCM mono WAV file bytes.
pub fn wav_i16_mono(samples: &[f32], rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16).to_le_bytes());
    }
    b
}

/// The chime as a WAV in the temp dir, written once per run.
pub fn path(kind: Chime) -> std::io::Result<PathBuf> {
    static START: OnceLock<PathBuf> = OnceLock::new();
    static END: OnceLock<PathBuf> = OnceLock::new();
    let (slot, name) = match kind {
        Chime::Start => (&START, "call_start.wav"),
        Chime::End => (&END, "call_end.wav"),
    };
    if let Some(p) = slot.get() {
        return Ok(p.clone());
    }
    let dir = std::env::temp_dir().join("agentdeck-sounds");
    std::fs::create_dir_all(&dir)?;
    let p = dir.join(name);
    std::fs::write(&p, wav_i16_mono(&synth(kind), RATE))?;
    Ok(slot.get_or_init(|| p).clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_has_a_riff_header_and_matching_lengths() {
        let s = synth(Chime::Start);
        let w = wav_i16_mono(&s, RATE);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(&w[36..40], b"data");
        let data = u32::from_le_bytes(w[40..44].try_into().unwrap()) as usize;
        assert_eq!(data, s.len() * 2);
        assert_eq!(w.len(), 44 + data);
        assert_eq!(u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize, w.len() - 8);
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), RATE);
    }

    #[test]
    fn duration_and_peak_stay_in_range() {
        for kind in [Chime::Start, Chime::End] {
            let s = synth(kind);
            let ms = s.len() as f32 * 1000.0 / RATE as f32;
            assert!((250.0..=400.0).contains(&ms), "{ms}");
            let peak = s.iter().fold(0.0f32, |m, x| m.max(x.abs()));
            assert!(peak > 0.1 && peak <= 0.5, "{peak}");
        }
    }

    #[test]
    fn edges_are_silent_to_avoid_clicks() {
        for kind in [Chime::Start, Chime::End] {
            let s = synth(kind);
            let edge = (RATE * 2 / 1000) as usize;
            assert!(s[0].abs() < 0.01);
            assert!(s[s.len() - edge..].iter().all(|x| x.abs() < 0.01));
        }
    }

    #[test]
    fn start_and_end_differ() {
        assert_ne!(synth(Chime::Start), synth(Chime::End));
    }

    #[test]
    fn path_writes_a_readable_wav() {
        let p = path(Chime::End).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(path(Chime::End).unwrap(), p);
    }
}
