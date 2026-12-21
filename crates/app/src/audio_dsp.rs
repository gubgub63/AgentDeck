//! Pure audio math for the call meter: levels, smoothing, envelopes, WAV decoding.
#![allow(dead_code)]

use std::collections::VecDeque;

/// Bars shown by the call meter.
pub const BARS: usize = 24;
/// Quietest level shown (dBFS); anything below reads as silence.
const FLOOR_DB: f32 = -50.0;

pub fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
}

/// RMS to dBFS, floored at -100 dB so silence stays finite.
pub fn dbfs(rms: f32) -> f32 {
    if rms <= 1e-5 { -100.0 } else { 20.0 * rms.log10() }
}

/// -50..0 dB mapped to 0..1.
pub fn norm_level(db: f32) -> f32 {
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

/// The RMS behind a `norm_level`; the bottom of the scale reads as silence.
pub fn level_rms(level: f32) -> f32 {
    if level <= 0.0 { 0.0 } else { 10f32.powf((FLOOR_DB - level * FLOOR_DB) / 20.0) }
}

/// The meter bars: newest on the right, fast attack and slow release.
#[derive(Debug, Clone)]
pub struct LevelRing {
    bars: VecDeque<f32>,
    smooth: f32,
}

impl LevelRing {
    pub fn new() -> Self {
        Self { bars: VecDeque::from(vec![0.0; BARS]), smooth: 0.0 }
    }

    pub fn push(&mut self, level: f32) {
        let level = level.clamp(0.0, 1.0);
        let k = if level > self.smooth { 0.6 } else { 0.15 };
        self.smooth += (level - self.smooth) * k;
        self.bars.push_back(self.smooth);
        while self.bars.len() > BARS {
            self.bars.pop_front();
        }
    }

    pub fn bars(&self) -> impl Iterator<Item = f32> + '_ {
        self.bars.iter().copied()
    }
}

impl Default for LevelRing {
    fn default() -> Self {
        Self::new()
    }
}

/// One normalized level (0..1) per `frame_ms` of audio.
pub fn envelope(samples: &[f32], rate: u32, frame_ms: u32) -> Vec<f32> {
    let frame = (rate as usize * frame_ms as usize / 1000).max(1);
    samples.chunks(frame).map(|c| norm_level(dbfs(rms(c)))).collect()
}

/// Decode a PCM16 WAV (mono or stereo, any extra chunks) to mono f32 and its rate.
pub fn read_wav_mono(bytes: &[u8]) -> Result<(Vec<f32>, u32), String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("pas un fichier WAV".into());
    }
    let mut fmt: Option<(u16, u16, u32, u16)> = None;
    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = pos + 8;
        // A streamed WAV may declare an oversized data chunk: take what is there.
        let end = (body + size).min(bytes.len());
        match id {
            b"fmt " if end - body >= 16 => {
                let b = &bytes[body..end];
                fmt = Some((
                    u16::from_le_bytes([b[0], b[1]]),
                    u16::from_le_bytes([b[2], b[3]]),
                    u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
                    u16::from_le_bytes([b[14], b[15]]),
                ));
            }
            b"data" => {
                let (tag, channels, rate, bits) = fmt.ok_or("WAV sans bloc fmt")?;
                if tag != 1 || bits != 16 || !(1..=2).contains(&channels) {
                    return Err("WAV non pris en charge (PCM 16 bits mono ou stéréo)".into());
                }
                let step = channels as usize;
                let samples = bytes[body..end]
                    .chunks_exact(2 * step)
                    .map(|f| {
                        let sum: f32 = (0..step).map(|c| i16::from_le_bytes([f[2 * c], f[2 * c + 1]]) as f32).sum();
                        sum / step as f32 / 32768.0
                    })
                    .collect();
                return Ok((samples, rate));
            }
            _ => {}
        }
        pos = body + size + (size & 1);
    }
    Err("WAV sans données".into())
}

/// Level at `pos_secs` of an envelope built with `frame_ms` frames (clamped to its ends).
pub fn level_at(env: &[f32], frame_ms: u32, pos_secs: f64) -> f32 {
    if env.is_empty() || frame_ms == 0 {
        return 0.0;
    }
    let ix = (pos_secs.max(0.0) * 1000.0 / frame_ms as f64) as usize;
    env[ix.min(env.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chime::{self, Chime};

    fn sine(amp: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| amp * (std::f32::consts::TAU * 440.0 * i as f32 / 22_050.0).sin()).collect()
    }

    #[test]
    fn sine_rms_is_amplitude_over_root_two() {
        let r = rms(&sine(0.5, 22_050));
        assert!((r - 0.5 / 2f32.sqrt()).abs() < 0.005, "{r}");
        assert_eq!(rms(&[]), 0.0);
    }

    #[test]
    fn db_and_norm_clamp() {
        assert_eq!(dbfs(0.0), -100.0);
        assert!((dbfs(1.0)).abs() < 1e-6);
        assert!((dbfs(0.1) + 20.0).abs() < 1e-4);
        assert_eq!(norm_level(-100.0), 0.0);
        assert_eq!(norm_level(-50.0), 0.0);
        assert!((norm_level(-25.0) - 0.5).abs() < 1e-6);
        assert_eq!(norm_level(0.0), 1.0);
        assert_eq!(norm_level(12.0), 1.0);
        assert!((dbfs(level_rms(norm_level(-20.0))) + 20.0).abs() < 1e-3);
        assert_eq!(level_rms(0.0), 0.0);
    }

    #[test]
    fn ring_attacks_fast_and_releases_slowly() {
        let mut r = LevelRing::new();
        r.push(1.0);
        let up = r.bars().last().unwrap();
        assert!((up - 0.6).abs() < 1e-6);
        for _ in 0..10 {
            r.push(1.0);
        }
        let top = r.bars().last().unwrap();
        r.push(0.0);
        let down = r.bars().last().unwrap();
        assert!(top > 0.99 && down > top * 0.8, "{top} {down}");
        assert_eq!(r.bars().count(), BARS);
    }

    #[test]
    fn wav_round_trips_with_an_extra_chunk() {
        let src = chime::synth(Chime::Start);
        let mut wav = chime::wav_i16_mono(&src, chime::RATE);
        // Insert an odd-sized LIST chunk between fmt and data.
        let list: Vec<u8> = [b"LIST".as_slice(), &3u32.to_le_bytes(), b"abc", &[0u8]].concat();
        wav.splice(36..36, list);
        let (back, rate) = read_wav_mono(&wav).unwrap();
        assert_eq!(rate, chime::RATE);
        assert_eq!(back.len(), src.len());
        assert!(back.iter().zip(&src).all(|(a, b)| (a - b).abs() < 1e-3));
    }

    #[test]
    fn stereo_is_averaged_and_garbage_is_rejected() {
        let mut wav = chime::wav_i16_mono(&[0.0, 0.0], 8_000);
        wav[22] = 2; // channels = 2: one stereo frame of two zero samples
        let (mono, rate) = read_wav_mono(&wav).unwrap();
        assert_eq!((mono.len(), rate), (1, 8_000));
        assert!(read_wav_mono(b"nope").is_err());
    }

    #[test]
    fn envelope_follows_loudness_and_level_at_clamps() {
        let mut s = vec![0.0; 2_205];
        s.extend(sine(0.5, 2_205));
        let env = envelope(&s, 22_050, 100);
        assert_eq!(env.len(), 2);
        assert!(env[0] < 0.01 && env[1] > 0.5);
        assert_eq!(level_at(&env, 100, 0.05), env[0]);
        assert_eq!(level_at(&env, 100, 0.15), env[1]);
        assert_eq!(level_at(&env, 100, 99.0), env[1]);
        assert_eq!(level_at(&env, 100, -1.0), env[0]);
        assert_eq!(level_at(&[], 100, 1.0), 0.0);
    }
}
