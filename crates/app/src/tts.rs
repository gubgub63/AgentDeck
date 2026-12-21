//! Master voice for calls: `say` renders to a WAV that the call engine plays, so the
//! meter can follow the voice and echo cancellation hears what is played.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::audio_dsp;
use crate::voice;

/// Envelope resolution: one level per 20 ms.
pub const FRAME_MS: u32 = 20;
const RATE: u32 = 22_050;

/// One rendered utterance. The WAV is deleted when this is dropped, so keep it alive while it plays.
#[derive(Debug)]
pub struct Rendered {
    pub path: PathBuf,
    pub secs: f64,
    pub env: Vec<f32>,
    pub text: String,
}

impl Drop for Rendered {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// `say` arguments: voice, pace and a 22 050 Hz mono 16-bit WAV written to `out`; text on stdin.
pub fn args(voice: Option<&str>, wpm: u32, out: &Path) -> Vec<String> {
    let mut a = Vec::new();
    if let Some(v) = voice {
        a.extend(["-v".to_string(), v.to_string()]);
    }
    a.extend([
        "-r".to_string(),
        wpm.to_string(),
        "-o".to_string(),
        out.to_string_lossy().into_owned(),
        "--file-format=WAVE".to_string(),
        format!("--data-format=LEI16@{RATE}"),
        "-f".to_string(),
        "-".to_string(),
    ]);
    a
}

/// Render `text` to a WAV and compute its level envelope. Blocking: run it off the main thread.
pub fn render(text: &str, voice: Option<&str>, speed: f32) -> Result<Rendered, String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let spoken = voice::speakable(text);
    if spoken.is_empty() {
        return Err("rien à dire".into());
    }
    let dir = std::env::temp_dir().join("agentdeck-tts");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("say_{}_{}.wav", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let mut child = Command::new("/usr/bin/say")
        .args(args(voice, voice::words_per_minute(speed), &path))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(spoken.as_bytes()).map_err(|e| e.to_string())?;
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    // From here the guard removes the file on any early return.
    let mut out = Rendered { path, secs: 0.0, env: Vec::new(), text: text.to_string() };
    if !status.success() {
        return Err("say a échoué".into());
    }
    let bytes = std::fs::read(&out.path).map_err(|e| e.to_string())?;
    let (samples, rate) = audio_dsp::read_wav_mono(&bytes)?;
    out.secs = samples.len() as f64 / rate.max(1) as f64;
    out.env = audio_dsp::envelope(&samples, rate, FRAME_MS);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_pick_voice_pace_and_a_wav_file() {
        let a = args(Some("Thomas"), 185, Path::new("/tmp/x.wav"));
        assert_eq!(
            a,
            [
                "-v",
                "Thomas",
                "-r",
                "185",
                "-o",
                "/tmp/x.wav",
                "--file-format=WAVE",
                "--data-format=LEI16@22050",
                "-f",
                "-"
            ]
        );
    }

    #[test]
    fn args_without_a_voice_use_the_system_default() {
        let a = args(None, 278, Path::new("/tmp/y.wav"));
        assert!(!a.contains(&"-v".to_string()));
        assert_eq!(a[..2], ["-r", "278"]);
    }

    #[test]
    fn empty_text_is_refused_before_spawning() {
        assert!(render("```\ncode\n```", None, 1.0).is_err());
    }
}
