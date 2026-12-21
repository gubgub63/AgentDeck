//! `cargo run -p agentdeck-voice-io --example meter -- [raw]`: 5 s of microphone level in dB
//! while a short tone plays through the engine. Voice processing (the call's setting) is on
//! unless `raw` is given; `AGENTDECK_AUDIO_DEBUG=1` prints the device formats.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agentdeck_voice_io::{authorize_mic, Engine, EngineEvent};

fn tone_wav(path: &std::path::Path) {
    let rate = 22_050u32;
    let samples: Vec<i16> = (0..rate)
        .map(|i| {
            let t = i as f32 / rate as f32;
            let env = (1.0 - t).max(0.0);
            ((t * 440.0 * std::f32::consts::TAU).sin() * env * 0.3 * i16::MAX as f32) as i16
        })
        .collect();
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, b).expect("write tone");
}

fn main() {
    let voice_processing = std::env::args().nth(1).as_deref() != Some("raw");
    authorize_mic().expect("microphone");
    let started = std::time::Instant::now();
    let level = Arc::new(AtomicU32::new(0));
    let l = level.clone();
    let engine = Engine::start(
        voice_processing,
        move |frames, _rate| {
            let rms = (frames.iter().map(|s| s * s).sum::<f32>() / frames.len() as f32).sqrt();
            l.store(rms.to_bits(), Ordering::Relaxed);
        },
        |event| match event {
            EngineEvent::PlaybackDone { id } => println!("playback {id} done"),
            other => println!("{other:?}"),
        },
    )
    .expect("engine");
    println!("started in {:?}", started.elapsed());
    println!("voice processing: {}", engine.voice_processing_active());
    let path = std::env::temp_dir().join("agentdeck-meter-tone.wav");
    tone_wav(&path);
    engine.play_file(&path, 1).expect("play");
    for _ in 0..25 {
        std::thread::sleep(Duration::from_millis(200));
        let rms = f32::from_bits(level.load(Ordering::Relaxed));
        let db = if rms <= 1e-5 { -100.0 } else { 20.0 * rms.log10() };
        println!("mic {db:6.1} dB  pos {:?}", engine.position_secs());
    }
}
