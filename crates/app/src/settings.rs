use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

const LOT_A_DARK: f32 = 0.55;
const LOT_A_LIGHT: f32 = 0.58;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Settings {
    #[serde(default)]
    pub chat_alpha: Option<f32>,
}

static SAVED: RwLock<Settings> = RwLock::new(Settings { chat_alpha: None });

pub fn lot_a_alpha(dark: bool) -> f32 {
    if dark { LOT_A_DARK } else { LOT_A_LIGHT }
}

pub fn clamp_alpha(a: f32) -> f32 {
    if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 }
}

pub fn effective_alpha(saved: Option<f32>, dark: bool) -> f32 {
    match saved {
        Some(a) if a.is_finite() => clamp_alpha(a),
        _ => lot_a_alpha(dark),
    }
}

pub fn default_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/AgentDeck/settings.json"))
}

fn sanitize(mut settings: Settings) -> Settings {
    settings.chat_alpha = settings.chat_alpha.filter(|a| a.is_finite()).map(clamp_alpha);
    settings
}

pub fn load_from(path: &Path) -> Settings {
    let Ok(bytes) = std::fs::read(path) else {
        return Settings::default();
    };
    serde_json::from_slice::<Settings>(&bytes).map(sanitize).unwrap_or_default()
}

pub fn save_to(path: &Path, settings: &Settings) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_vec_pretty(&sanitize(settings.clone())).unwrap_or_else(|_| b"{}".to_vec());
    std::fs::write(path, json)
}

pub fn load_startup() {
    let settings = default_path().map(|p| load_from(&p)).unwrap_or_default();
    set_runtime(settings);
}

pub fn chat_alpha_override() -> Option<f32> {
    SAVED.read().ok().and_then(|s| s.chat_alpha)
}

pub fn persist(settings: Settings) {
    let settings = sanitize(settings);
    set_runtime(settings.clone());
    if let Some(path) = default_path() {
        let _ = save_to(&path, &settings);
    }
}

fn set_runtime(settings: Settings) {
    if let Ok(mut slot) = SAVED.write() {
        *slot = settings;
    }
}

#[cfg(test)]
pub fn set_chat_alpha_for_test(alpha: Option<f32>) {
    set_runtime(Settings { chat_alpha: alpha });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_settings() -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "agentdeck-settings-{}-{}-{}",
            std::process::id(),
            n,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("settings.json")
    }

    #[test]
    fn missing_file_uses_lot_a_alphas() {
        let path = temp_settings();
        let loaded = load_from(&path);
        assert_eq!(loaded.chat_alpha, None);
        assert_eq!(effective_alpha(loaded.chat_alpha, true), 0.55);
        assert_eq!(effective_alpha(loaded.chat_alpha, false), 0.58);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn saved_override_roundtrips() {
        let path = temp_settings();
        save_to(&path, &Settings { chat_alpha: Some(0.42) }).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.chat_alpha, Some(0.42));
        assert_eq!(effective_alpha(loaded.chat_alpha, true), 0.42);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn restore_default_returns_to_lot_a() {
        let path = temp_settings();
        save_to(&path, &Settings { chat_alpha: Some(0.9) }).unwrap();
        save_to(&path, &Settings { chat_alpha: None }).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.chat_alpha, None);
        assert_eq!(effective_alpha(loaded.chat_alpha, true), 0.55);
        assert_eq!(effective_alpha(loaded.chat_alpha, false), 0.58);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn opaque_one_is_stored_and_read_back() {
        let path = temp_settings();
        save_to(&path, &Settings { chat_alpha: Some(1.0) }).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.chat_alpha, Some(1.0));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn values_outside_unit_interval_clamp() {
        let path = temp_settings();
        save_to(&path, &Settings { chat_alpha: Some(1.7) }).unwrap();
        assert_eq!(load_from(&path).chat_alpha, Some(1.0));
        save_to(&path, &Settings { chat_alpha: Some(-0.4) }).unwrap();
        assert_eq!(load_from(&path).chat_alpha, Some(0.0));
        std::fs::write(&path, br#"{"chat_alpha": 2.5}"#).unwrap();
        assert_eq!(load_from(&path).chat_alpha, Some(1.0));
        std::fs::write(&path, br#"{"chat_alpha": -3.0}"#).unwrap();
        assert_eq!(load_from(&path).chat_alpha, Some(0.0));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
