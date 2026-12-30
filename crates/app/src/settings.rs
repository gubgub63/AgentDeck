//! User settings, saved as `settings.json` (see `default_path`): language, theme, default models, Master
//! options, verification and notifications. Loaded once at startup into a process-wide value that the
//! rest of the app reads through the functions below; unknown or invalid values fall back to defaults.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use serde::{Deserialize, Deserializer, Serialize};

use crate::i18n::Language;

/// Default background opacity, dark and light.
const DEFAULT_ALPHA_DARK: f32 = 0.55;
const DEFAULT_ALPHA_LIGHT: f32 = 0.58;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserBubbleColor {
    None,
    Neutral,
    #[default]
    RustRed,
    Blue,
    Amber,
    Green,
    Violet,
}

pub const USER_BUBBLE_ORDER: [UserBubbleColor; 7] = [
    UserBubbleColor::None,
    UserBubbleColor::Neutral,
    UserBubbleColor::RustRed,
    UserBubbleColor::Blue,
    UserBubbleColor::Amber,
    UserBubbleColor::Green,
    UserBubbleColor::Violet,
];

/// Colors of the window panels. Each theme has a dark and a light version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorTheme {
    #[default]
    Blur,
    Grok,
    Claude,
    Codex,
}

pub const COLOR_THEME_ORDER: [ColorTheme; 4] =
    [ColorTheme::Blur, ColorTheme::Grok, ColorTheme::Claude, ColorTheme::Codex];

fn default_on() -> bool {
    true
}

fn default_master_model() -> String {
    crate::master::DEFAULT_MODEL.into()
}

fn default_claude_model() -> String {
    DEFAULT_CLAUDE_MODEL.into()
}

fn default_codex_model() -> String {
    DEFAULT_CODEX_MODEL.into()
}

/// Claude models AgentDeck always offers. Unversioned ids are CLI aliases: the installed CLI
/// decides which release they mean, and may lag behind or omit the versioned ones.
pub const CLAUDE_MODELS: [SessionModel; 5] = [
    SessionModel { id: "claude-opus-5-6", label: "Opus 5.6" },
    SessionModel { id: "claude-sonnet-5-6", label: "Sonnet 5.6" },
    SessionModel { id: "opus", label: "Opus" },
    SessionModel { id: "sonnet", label: "Sonnet" },
    SessionModel { id: "haiku", label: "Haiku" },
];

/// Built-in Codex models AgentDeck offers before a session reports its catalog.
/// Codex has no built-in model list: "default" lets Codex pick, its live catalog fills the switcher.
pub const CODEX_MODELS: [SessionModel; 1] = [SessionModel { id: "default", label: "Défaut Codex" }];

pub const DEFAULT_CLAUDE_MODEL: &str = "opus";
pub const DEFAULT_CODEX_MODEL: &str = "default";

/// One selectable default model in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionModel {
    pub id: &'static str,
    pub label: &'static str,
}

impl SessionModel {
    /// `label` as shown: only Codex's own default has words to translate.
    pub fn name(self) -> &'static str {
        if self.id == "default" { crate::i18n::t(self.label, "Codex default") } else { self.label }
    }
}

pub fn claude_model(id: &str) -> SessionModel {
    let find = |id: &str| CLAUDE_MODELS.iter().copied().find(|m| m.id == id);
    find(id).or_else(|| find(DEFAULT_CLAUDE_MODEL)).unwrap_or(CLAUDE_MODELS[0])
}

pub fn codex_model(id: &str) -> SessionModel {
    CODEX_MODELS.iter().copied().find(|m| m.id == id).unwrap_or(CODEX_MODELS[0])
}

pub fn known_claude_model(id: &str) -> bool {
    CLAUDE_MODELS.iter().any(|m| m.id == id)
}

pub fn known_codex_model(id: &str) -> bool {
    CODEX_MODELS.iter().any(|m| m.id == id)
}

/// Saved default for `kind`, always a known catalog id (never `"unknown"`).
pub fn default_model_for(kind: agentdeck_core::AgentKind) -> String {
    let s = current();
    match kind {
        agentdeck_core::AgentKind::Claude => claude_model(&s.default_claude_model).id.to_string(),
        agentdeck_core::AgentKind::Codex => codex_model(&s.default_codex_model).id.to_string(),
        // Their own choice, made in their own settings.
        agentdeck_core::AgentKind::Cursor | agentdeck_core::AgentKind::Copilot => "default".into(),
    }
}

/// Model for a session start. Explicit wins; resume keeps the conversation's own
/// model (`None`); a fresh session uses the saved default for that backend.
pub fn resolve_session_model(
    kind: agentdeck_core::AgentKind,
    explicit: Option<&str>,
    resume: bool,
) -> Option<String> {
    if let Some(id) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(id.to_string());
    }
    if resume {
        return None;
    }
    Some(default_model_for(kind)).filter(|id| id != "default")
}

/// Master call model: saved Master picker when valid, else the saved Claude
/// default when that id is a Master model, else Sonnet. Always a known id.
pub fn resolve_master_model(master_model: &str, default_claude: &str) -> crate::master::MasterModel {
    if crate::master::MODELS.iter().any(|m| m.id == master_model) {
        return crate::master::model(master_model);
    }
    if crate::master::MODELS.iter().any(|m| m.id == default_claude) {
        return crate::master::model(default_claude);
    }
    crate::master::model(crate::master::DEFAULT_MODEL)
}

fn default_master_speed() -> f32 {
    1.0
}

fn default_master_cap() -> u64 {
    crate::master::DEFAULT_CAP
}

/// Whether talking over the Master cuts it off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Interrupt {
    /// Only when echo cancellation is running.
    #[default]
    Auto,
    /// The user wears headphones: no echo to fear.
    Headphones,
    Off,
}

impl Interrupt {
    pub const ALL: [Interrupt; 3] = [Interrupt::Auto, Interrupt::Headphones, Interrupt::Off];

    pub fn barge_allowed(self, voice_processing_active: bool) -> bool {
        match self {
            Interrupt::Auto => voice_processing_active,
            Interrupt::Headphones => true,
            Interrupt::Off => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// Language of the app. French for who never chose.
    #[serde(default, deserialize_with = "lenient")]
    pub language: Language,
    #[serde(default)]
    pub chat_alpha: Option<f32>,
    #[serde(default, deserialize_with = "lenient")]
    pub color_theme: ColorTheme,
    #[serde(default, deserialize_with = "lenient")]
    pub user_bubble: UserBubbleColor,
    /// Skip the local verify gate entirely.
    #[serde(default)]
    pub verify_disabled: bool,
    /// Per-project override of the auto-detected verification command.
    #[serde(default)]
    pub verify_commands: HashMap<String, String>,
    /// Native desktop notifications for background sessions. Default on.
    #[serde(default = "default_on")]
    pub notifications: bool,
    /// Agents may use the browser panel. Default on.
    #[serde(default = "default_on")]
    pub browser_tools: bool,
    /// A paired phone may connect. Off unless the user turned it on.
    #[serde(default)]
    pub remote: bool,
    /// Model of the Master (`claude --model` value).
    #[serde(default = "default_master_model")]
    pub master_model: String,
    /// `say -v` voice name; `None` picks the best installed natural voice.
    #[serde(default)]
    pub master_voice: Option<String>,
    #[serde(default = "default_master_speed")]
    pub master_speed: f32,
    /// Speak when a session the Master follows finishes or asks for approval.
    #[serde(default = "default_on")]
    pub master_announce: bool,
    /// Play a short chime when a Master call starts and ends.
    #[serde(default = "default_on")]
    pub master_call_sounds: bool,
    /// Barge-in during a Master call.
    #[serde(default, deserialize_with = "lenient_interrupt")]
    pub master_interrupt: Interrupt,
    /// Daily cap of the Master's own tokens (0 = none).
    #[serde(default = "default_master_cap")]
    pub master_daily_cap: u64,
    /// `(day, tokens)` spent by the Master that day.
    #[serde(default)]
    pub master_usage: (String, u64),
    /// Default Claude model for new sessions (`opus` / `sonnet` / `haiku`).
    #[serde(default = "default_claude_model")]
    pub default_claude_model: String,
    /// Default Codex model for new sessions.
    #[serde(default = "default_codex_model")]
    pub default_codex_model: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: Language::Fr,
            chat_alpha: None,
            color_theme: ColorTheme::Blur,
            user_bubble: UserBubbleColor::RustRed,
            verify_disabled: false,
            verify_commands: HashMap::new(),
            notifications: true,
            browser_tools: true,
            remote: false,
            master_model: default_master_model(),
            master_voice: None,
            master_speed: 1.0,
            master_announce: true,
            master_call_sounds: true,
            master_interrupt: Interrupt::Auto,
            master_daily_cap: crate::master::DEFAULT_CAP,
            master_usage: (String::new(), 0),
            default_claude_model: default_claude_model(),
            default_codex_model: default_codex_model(),
        }
    }
}

/// Unknown or malformed values fall back to the default instead of failing the whole file.
fn lenient<'de, D: Deserializer<'de>, T: serde::de::DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

fn lenient_interrupt<'de, D: Deserializer<'de>>(d: D) -> Result<Interrupt, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

static SAVED: OnceLock<RwLock<Settings>> = OnceLock::new();

fn saved() -> &'static RwLock<Settings> {
    SAVED.get_or_init(|| RwLock::new(Settings::default()))
}

/// Background opacity of the window when the user has not chosen one.
pub fn default_alpha(dark: bool) -> f32 {
    if dark { DEFAULT_ALPHA_DARK } else { DEFAULT_ALPHA_LIGHT }
}

pub fn clamp_alpha(a: f32) -> f32 {
    if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 }
}

pub fn effective_alpha(saved: Option<f32>, dark: bool) -> f32 {
    match saved {
        Some(a) if a.is_finite() => clamp_alpha(a),
        _ => default_alpha(dark),
    }
}

pub fn default_path() -> Option<PathBuf> {
    Some(agentdeck_core::platform::data_dir()?.join("settings.json"))
}

fn sanitize(mut settings: Settings) -> Settings {
    settings.chat_alpha = settings.chat_alpha.filter(|a| a.is_finite()).map(clamp_alpha);
    settings.verify_commands.retain(|_, cmd| !cmd.trim().is_empty());
    for cmd in settings.verify_commands.values_mut() {
        *cmd = cmd.trim().to_string();
    }
    if !crate::master::MODELS.iter().any(|m| m.id == settings.master_model) {
        settings.master_model = default_master_model();
    }
    if !known_claude_model(&settings.default_claude_model) {
        settings.default_claude_model = default_claude_model();
    }
    if !known_codex_model(&settings.default_codex_model) {
        settings.default_codex_model = default_codex_model();
    }
    if !settings.master_speed.is_finite() || !(0.5..=2.5).contains(&settings.master_speed) {
        settings.master_speed = 1.0;
    }
    settings
}

/// Master tokens spent `today` (0 when the saved day is another one).
pub fn master_tokens_today(today: &str) -> u64 {
    saved()
        .read()
        .ok()
        .filter(|s| s.master_usage.0 == today)
        .map(|s| s.master_usage.1)
        .unwrap_or(0)
}

/// Add `tokens` to today's Master counter and persist.
pub fn add_master_tokens(today: &str, tokens: u64) {
    let cur = current();
    let base = if cur.master_usage.0 == today { cur.master_usage.1 } else { 0 };
    persist(Settings { master_usage: (today.to_string(), base + tokens), ..cur });
}

pub fn verify_disabled() -> bool {
    saved().read().map(|s| s.verify_disabled).unwrap_or(false)
}

pub fn verify_override(project: &Path) -> Option<String> {
    let key = project_key(project);
    saved().read().ok().and_then(|s| s.verify_commands.get(&key).cloned()).filter(|c| !c.is_empty())
}

pub fn project_key(project: &Path) -> String {
    project.to_string_lossy().into_owned()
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
    saved().read().ok().and_then(|s| s.chat_alpha)
}

pub fn user_bubble() -> UserBubbleColor {
    saved().read().map(|s| s.user_bubble).unwrap_or_default()
}

pub fn language() -> Language {
    saved().read().map(|s| s.language).unwrap_or_default()
}

pub fn color_theme() -> ColorTheme {
    saved().read().map(|s| s.color_theme).unwrap_or_default()
}

pub fn browser_tools_enabled() -> bool {
    saved().read().map(|s| s.browser_tools).unwrap_or(true)
}

pub fn notifications_enabled() -> bool {
    saved().read().map(|s| s.notifications).unwrap_or(true)
}

/// Runtime settings. Build updates as `Settings { field: x, ..current() }` so one
/// preference never resets the others.
pub fn current() -> Settings {
    saved().read().map(|s| s.clone()).unwrap_or_default()
}

pub fn persist(settings: Settings) {
    persist_to(default_path().as_deref(), settings);
}

fn persist_to(path: Option<&Path>, settings: Settings) {
    let settings = sanitize(settings);
    set_runtime(settings.clone());
    if let Some(path) = path {
        let _ = save_to(path, &settings);
    }
}

fn set_runtime(settings: Settings) {
    crate::i18n::set_language(settings.language);
    if let Ok(mut slot) = saved().write() {
        *slot = settings;
    }
}

/// Serialises tests that touch the runtime settings slot.
#[cfg(test)]
pub fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub fn set_chat_alpha_for_test(alpha: Option<f32>) {
    set_runtime(Settings { chat_alpha: alpha, ..Settings::default() });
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
    fn missing_file_uses_default_alphas() {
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
        save_to(&path, &Settings { chat_alpha: Some(0.42), ..Settings::default() }).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.chat_alpha, Some(0.42));
        assert_eq!(effective_alpha(loaded.chat_alpha, true), 0.42);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn restore_default_returns_to_default_alpha() {
        let path = temp_settings();
        save_to(&path, &Settings { chat_alpha: Some(0.9), ..Settings::default() }).unwrap();
        save_to(&path, &Settings { chat_alpha: None, ..Settings::default() }).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.chat_alpha, None);
        assert_eq!(effective_alpha(loaded.chat_alpha, true), 0.55);
        assert_eq!(effective_alpha(loaded.chat_alpha, false), 0.58);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn opaque_one_is_stored_and_read_back() {
        let path = temp_settings();
        save_to(&path, &Settings { chat_alpha: Some(1.0), ..Settings::default() }).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.chat_alpha, Some(1.0));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn values_outside_unit_interval_clamp() {
        let path = temp_settings();
        save_to(&path, &Settings { chat_alpha: Some(1.7), ..Settings::default() }).unwrap();
        assert_eq!(load_from(&path).chat_alpha, Some(1.0));
        save_to(&path, &Settings { chat_alpha: Some(-0.4), ..Settings::default() }).unwrap();
        assert_eq!(load_from(&path).chat_alpha, Some(0.0));
        std::fs::write(&path, br#"{"chat_alpha": 2.5}"#).unwrap();
        assert_eq!(load_from(&path).chat_alpha, Some(1.0));
        std::fs::write(&path, br#"{"chat_alpha": -3.0}"#).unwrap();
        assert_eq!(load_from(&path).chat_alpha, Some(0.0));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_key_defaults_to_rust_red() {
        let path = temp_settings();
        std::fs::write(&path, br#"{"chat_alpha":0.4}"#).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.user_bubble, UserBubbleColor::RustRed);
        assert_eq!(loaded.chat_alpha, Some(0.4));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_file_defaults_to_rust_red() {
        let path = temp_settings();
        assert_eq!(load_from(&path).user_bubble, UserBubbleColor::RustRed);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn user_bubble_roundtrips_all_presets() {
        let path = temp_settings();
        for c in USER_BUBBLE_ORDER {
            save_to(&path, &Settings { chat_alpha: Some(0.3), user_bubble: c, ..Settings::default() }).unwrap();
            let loaded = load_from(&path);
            assert_eq!(loaded.user_bubble, c);
            assert_eq!(loaded.chat_alpha, Some(0.3));
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn unknown_value_falls_back_to_rust_red() {
        let path = temp_settings();
        std::fs::write(&path, br#"{"chat_alpha":0.25,"user_bubble":"pink"}"#).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.user_bubble, UserBubbleColor::RustRed);
        assert_eq!(loaded.chat_alpha, Some(0.25));
        std::fs::write(&path, br#"{"user_bubble":"pink"}"#).unwrap();
        assert_eq!(load_from(&path).user_bubble, UserBubbleColor::RustRed);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn color_theme_defaults_to_blur_and_roundtrips() {
        let path = temp_settings();
        std::fs::write(&path, br#"{"chat_alpha":0.4}"#).unwrap();
        assert_eq!(load_from(&path).color_theme, ColorTheme::Blur);
        std::fs::write(&path, br#"{"chat_alpha":0.4,"color_theme":"neon"}"#).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.color_theme, ColorTheme::Blur);
        assert_eq!(loaded.chat_alpha, Some(0.4));
        for theme in COLOR_THEME_ORDER {
            save_to(&path, &Settings { color_theme: theme, ..Settings::default() }).unwrap();
            assert_eq!(load_from(&path).color_theme, theme);
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn serde_names_are_stable() {
        assert_eq!(serde_json::to_string(&UserBubbleColor::RustRed).unwrap(), "\"rust_red\"");
        assert_eq!(serde_json::to_string(&UserBubbleColor::None).unwrap(), "\"none\"");
    }

    #[test]
    fn alpha_change_keeps_bubble() {
        let _guard = test_lock();
        let path = temp_settings();
        set_runtime(Settings { chat_alpha: Some(0.3), user_bubble: UserBubbleColor::Blue, ..Settings::default() });
        persist_to(Some(&path), Settings { chat_alpha: Some(0.7), ..current() });
        assert_eq!(user_bubble(), UserBubbleColor::Blue);
        let loaded = load_from(&path);
        assert_eq!(loaded.user_bubble, UserBubbleColor::Blue);
        assert_eq!(loaded.chat_alpha, Some(0.7));
        persist_to(Some(&path), Settings { chat_alpha: None, ..current() });
        assert_eq!(load_from(&path).user_bubble, UserBubbleColor::Blue);
        set_runtime(Settings::default());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn bubble_change_keeps_alpha() {
        let _guard = test_lock();
        let path = temp_settings();
        set_runtime(Settings { chat_alpha: Some(0.42), user_bubble: UserBubbleColor::RustRed, ..Settings::default() });
        persist_to(Some(&path), Settings { user_bubble: UserBubbleColor::Violet, ..current() });
        assert_eq!(chat_alpha_override(), Some(0.42));
        let loaded = load_from(&path);
        assert_eq!(loaded.chat_alpha, Some(0.42));
        assert_eq!(loaded.user_bubble, UserBubbleColor::Violet);
        set_runtime(Settings::default());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn verify_override_roundtrips_and_blank_is_dropped() {
        let path = temp_settings();
        let mut commands = HashMap::new();
        commands.insert("/tmp/proj".into(), "  cargo test --lib  ".into());
        commands.insert("/tmp/empty".into(), "   ".into());
        save_to(
            &path,
            &Settings { verify_disabled: true, verify_commands: commands, ..Settings::default() },
        )
        .unwrap();
        let loaded = load_from(&path);
        assert!(loaded.verify_disabled);
        assert_eq!(loaded.verify_commands.get("/tmp/proj").map(String::as_str), Some("cargo test --lib"));
        assert!(!loaded.verify_commands.contains_key("/tmp/empty"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn master_defaults_and_sanitizing() {
        let path = temp_settings();
        std::fs::write(&path, br#"{"chat_alpha":0.4}"#).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.master_model, "claude-sonnet-5-6");
        assert_eq!(loaded.master_speed, 1.0);
        assert!(loaded.master_announce);
        assert!(loaded.master_call_sounds);
        assert_eq!(loaded.master_daily_cap, 50_000);
        assert_eq!(loaded.master_voice, None);
        std::fs::write(&path, br#"{"master_model":"gpt","master_speed":9.0,"master_voice":"Thomas"}"#).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.master_model, "claude-sonnet-5-6");
        assert_eq!(loaded.master_speed, 1.0);
        assert_eq!(loaded.master_voice.as_deref(), Some("Thomas"));
        std::fs::write(&path, br#"{"master_model":"haiku"}"#).unwrap();
        assert_eq!(load_from(&path).master_model, "claude-sonnet-5-6");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn call_sounds_setting_roundtrips_and_defaults_on() {
        let path = temp_settings();
        std::fs::write(&path, br#"{"master_model":"opus"}"#).unwrap();
        assert!(load_from(&path).master_call_sounds);
        save_to(&path, &Settings { master_call_sounds: false, ..Settings::default() }).unwrap();
        assert!(!load_from(&path).master_call_sounds);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn interrupt_setting_is_lenient_and_gates_barge_in() {
        let path = temp_settings();
        std::fs::write(&path, br#"{"master_model":"opus"}"#).unwrap();
        assert_eq!(load_from(&path).master_interrupt, Interrupt::Auto);
        std::fs::write(&path, br#"{"master_model":"opus","master_interrupt":"loud"}"#).unwrap();
        let loaded = load_from(&path);
        assert_eq!((loaded.master_model.as_str(), loaded.master_interrupt), ("opus", Interrupt::Auto));
        save_to(&path, &Settings { master_interrupt: Interrupt::Headphones, ..Settings::default() }).unwrap();
        assert_eq!(load_from(&path).master_interrupt, Interrupt::Headphones);
        assert!(Interrupt::Headphones.barge_allowed(false));
        assert!(Interrupt::Auto.barge_allowed(true) && !Interrupt::Auto.barge_allowed(false));
        assert!(!Interrupt::Off.barge_allowed(true));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn master_tokens_reset_on_a_new_day() {
        let _guard = test_lock();
        set_runtime(Settings { master_usage: ("2026-12-20".into(), 900), ..Settings::default() });
        assert_eq!(master_tokens_today("2026-12-20"), 900);
        assert_eq!(master_tokens_today("2026-12-21"), 0);
        set_runtime(Settings::default());
    }

    #[test]
    fn missing_notifications_key_defaults_on() {
        let path = temp_settings();
        std::fs::write(&path, br#"{"chat_alpha":0.4}"#).unwrap();
        let loaded = load_from(&path);
        assert!(loaded.notifications);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn default_models_roundtrip_custom_claude_and_codex() {
        let path = temp_settings();
        save_to(
            &path,
            &Settings {
                default_claude_model: "sonnet".into(),
                default_codex_model: "default".into(),
                ..Settings::default()
            },
        )
        .unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.default_claude_model, "sonnet");
        assert_eq!(loaded.default_codex_model, "default");
        assert_eq!(claude_model(&loaded.default_claude_model).label, "Sonnet");
        assert_ne!(claude_model(&loaded.default_claude_model).label, "unknown");
        assert_ne!(codex_model(&loaded.default_codex_model).label, "unknown");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_default_model_fields_fall_back_without_error() {
        let path = temp_settings();
        std::fs::write(&path, br#"{"chat_alpha":0.4,"master_model":"haiku"}"#).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.default_claude_model, "opus");
        assert_eq!(loaded.default_codex_model, "default");
        assert_eq!(loaded.chat_alpha, Some(0.4));
        std::fs::write(&path, br#"{"default_claude_model":"gpt","default_codex_model":"unknown"}"#).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.default_claude_model, "opus");
        assert_eq!(loaded.default_codex_model, "default");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn new_session_and_master_resolve_saved_defaults() {
        let _guard = test_lock();
        set_runtime(Settings {
            default_claude_model: "haiku".into(),
            default_codex_model: "default".into(),
            master_model: "sonnet".into(),
            ..Settings::default()
        });
        assert_eq!(
            resolve_session_model(agentdeck_core::AgentKind::Claude, None, false).as_deref(),
            Some("haiku")
        );
        assert_eq!(
            resolve_session_model(agentdeck_core::AgentKind::Codex, None, false).as_deref(),
            None
        );
        assert_eq!(resolve_session_model(agentdeck_core::AgentKind::Claude, None, true), None);
        assert_eq!(
            resolve_session_model(agentdeck_core::AgentKind::Claude, Some("opus"), false).as_deref(),
            Some("opus")
        );
        assert_eq!(default_model_for(agentdeck_core::AgentKind::Claude), "haiku");
        let master = resolve_master_model("sonnet", "haiku");
        assert_eq!(master.id, "sonnet");
        assert_eq!(master.label, "Sonnet");
        let fallback = resolve_master_model("nope", "opus");
        assert_eq!(fallback.id, "opus");
        assert_ne!(fallback.label, "unknown");
        set_runtime(Settings::default());
    }

    #[test]
    fn notifications_toggle_roundtrips_and_keeps_other_fields() {
        let _guard = test_lock();
        let path = temp_settings();
        set_runtime(Settings { chat_alpha: Some(0.3), user_bubble: UserBubbleColor::Blue, ..Settings::default() });
        persist_to(Some(&path), Settings { notifications: false, ..current() });
        assert!(!notifications_enabled());
        assert_eq!(user_bubble(), UserBubbleColor::Blue);
        assert_eq!(chat_alpha_override(), Some(0.3));
        let loaded = load_from(&path);
        assert!(!loaded.notifications);
        persist_to(Some(&path), Settings { notifications: true, ..current() });
        assert!(load_from(&path).notifications);
        set_runtime(Settings::default());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn the_language_survives_a_restart_and_old_files_stay_french() {
        let _runtime = test_lock();
        let path = temp_settings();
        std::fs::write(&path, br#"{"notifications":false}"#).unwrap();
        assert_eq!(load_from(&path).language, Language::Fr);
        std::fs::write(&path, br#"{"language":"klingon","notifications":false}"#).unwrap();
        let loaded = load_from(&path);
        assert_eq!((loaded.language, loaded.notifications), (Language::Fr, false));
        save_to(&path, &Settings { language: Language::En, ..Settings::default() }).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains(r#""language": "en""#));
        assert_eq!(load_from(&path).language, Language::En);
        // Applied at once, to what is asked next.
        persist_to(None, load_from(&path));
        assert_eq!((language(), crate::i18n::language()), (Language::En, Language::En));
        persist_to(None, Settings::default());
        assert_eq!(crate::i18n::language(), Language::Fr);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
