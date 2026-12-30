//! Master voice output: the system `say` voices, picked and paced by the user.
//!
//! Nothing is bundled: macOS speaks, AgentDeck only spawns `say` and kills it to
//! interrupt. Listing parses `say -v ?` once and keeps the natural voices.

use crate::i18n::t;
use std::io::Write as _;
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;

/// Words per minute of `say` at 1x.
pub const BASE_WPM: f32 = 185.0;

/// Speeds offered in the Master settings, Grok-style.
pub const SPEEDS: [f32; 5] = [0.75, 1.0, 1.25, 1.5, 2.0];

/// One installed system voice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Voice {
    /// Exact name passed to `say -v`.
    pub name: String,
    /// `fr_FR`, `en_US`...
    pub locale: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Quality {
    Premium,
    Enhanced,
    Standard,
}

impl Voice {
    pub fn quality(&self) -> Quality {
        let n = self.name.to_lowercase();
        if n.contains("premium") {
            Quality::Premium
        } else if n.contains("enhanced") || n.contains("améliorée") || n.contains("amelioree") || n.contains("optimis")
        {
            Quality::Enhanced
        } else {
            Quality::Standard
        }
    }

    /// Short display name: "Eddy (Français (France))" -> "Eddy".
    pub fn short_name(&self) -> String {
        let base = self.name.split(" (").next().unwrap_or(&self.name).trim();
        match self.quality() {
            Quality::Premium => format!("{base} Premium"),
            Quality::Enhanced => tr!("{base} Améliorée", "{base} Enhanced"),
            Quality::Standard => base.to_string(),
        }
    }

    /// "France", "Canada", "États-Unis"... from the locale.
    pub fn region(&self) -> &'static str {
        match self.locale.as_str() {
            "fr_FR" => t("France", "France"),
            "fr_CA" => t("Canada", "Canada"),
            "fr_BE" => t("Belgique", "Belgium"),
            "fr_CH" => t("Suisse", "Switzerland"),
            "en_US" => t("États-Unis", "United States"),
            "en_GB" => t("Royaume-Uni", "United Kingdom"),
            "en_AU" => t("Australie", "Australia"),
            "en_IE" => t("Irlande", "Ireland"),
            "en_IN" => t("Inde", "India"),
            "en_ZA" => t("Afrique du Sud", "South Africa"),
            _ => "",
        }
    }

    fn lang(&self) -> &str {
        self.locale.split('_').next().unwrap_or("")
    }
}

/// Novelty and legacy voices that sound robotic; never offered.
const NOVELTY: &[&str] = &[
    "albert", "bad news", "bahh", "bells", "boing", "bubbles", "cellos", "wobble", "good news", "jester", "organ",
    "superstar", "trinoids", "whisper", "zarvox", "fred", "junior", "ralph", "kathy", "grandma", "grandpa",
    "rocko", "shelley", "sandy",
];

fn is_locale(token: &str) -> bool {
    let mut parts = token.split('_');
    let (Some(lang), Some(region), None) = (parts.next(), parts.next(), parts.next()) else { return false };
    (2..=3).contains(&lang.len())
        && lang.chars().all(|c| c.is_ascii_lowercase())
        && !region.is_empty()
        && region.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// Parse `say -v ?` output: `Name with spaces   fr_FR    # sample`.
pub fn parse_voices(raw: &str) -> Vec<Voice> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let head = line.split('#').next().unwrap_or("").trim_end();
        let Some(split) = head.rfind(char::is_whitespace) else { continue };
        let locale = head[split..].trim();
        let name = head[..split].trim();
        if name.is_empty() || !is_locale(locale) {
            continue;
        }
        out.push(Voice { name: name.to_string(), locale: locale.to_string() });
    }
    out
}

/// Natural voices in `langs` (in order of preference), best quality first.
pub fn natural_voices(all: &[Voice], langs: &[&str]) -> Vec<Voice> {
    let mut keep: Vec<Voice> = all
        .iter()
        .filter(|v| langs.contains(&v.lang()))
        .filter(|v| {
            let base = v.name.split(" (").next().unwrap_or(&v.name).to_lowercase();
            !NOVELTY.contains(&base.as_str())
        })
        .cloned()
        .collect();
    keep.sort_by_key(|v| {
        let lang_rank = langs.iter().position(|l| *l == v.lang()).unwrap_or(usize::MAX);
        let region_rank = usize::from(!v.locale.ends_with("_FR") && !v.locale.ends_with("_US"));
        (lang_rank, v.quality(), region_rank, v.name.clone())
    });
    keep.dedup_by(|a, b| a.name == b.name);
    keep
}

/// Installed natural voices, those of the app's language first, then the other. Read once.
pub fn installed() -> &'static [Voice] {
    static ALL: OnceLock<Vec<Voice>> = OnceLock::new();
    static FRENCH_FIRST: OnceLock<Vec<Voice>> = OnceLock::new();
    static ENGLISH_FIRST: OnceLock<Vec<Voice>> = OnceLock::new();
    let all = ALL.get_or_init(|| {
        let raw = Command::new("/usr/bin/say")
            .args(["-v", "?"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        parse_voices(&raw)
    });
    if crate::i18n::is_en() {
        ENGLISH_FIRST.get_or_init(|| natural_voices(all, &["en", "fr"]))
    } else {
        FRENCH_FIRST.get_or_init(|| natural_voices(all, &["fr", "en"]))
    }
}

/// The voice to use: the saved one when still installed, else the best installed.
pub fn resolve(saved: Option<&str>, voices: &[Voice]) -> Option<Voice> {
    saved
        .and_then(|name| voices.iter().find(|v| v.name == name))
        .or_else(|| voices.first())
        .cloned()
}

pub fn words_per_minute(speed: f32) -> u32 {
    let speed = if speed.is_finite() { speed.clamp(0.5, 2.5) } else { 1.0 };
    (BASE_WPM * speed).round() as u32
}

/// "1,25x" in French, "1.25x" in English; no trailing zero.
pub fn speed_label(speed: f32) -> String {
    let s = format!("{speed:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if crate::i18n::is_en() { format!("{s}x") } else { format!("{}x", s.replace('.', ",")) }
}

/// `[label](target)` read as its label, bare web addresses as "un lien".
fn without_links(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let link = rest[open..].find("](").map(|i| open + i).and_then(|mid| {
            let close = mid + rest[mid..].find(')')?;
            // The label starts at the bracket nearest to its end.
            let open = rest[..mid].rfind('[')?;
            Some((open, mid, close))
        });
        let Some((open, mid, close)) = link else { break };
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..mid]);
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    let words = out.split_whitespace().map(|word| {
        let Some(at) = word.find("https://").or_else(|| word.find("http://")) else { return word.to_string() };
        let end = word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '>', '"', '»']).len().max(at);
        tr!("{}un lien{}", "{}a link{}", &word[..at], &word[end..])
    });
    words.collect::<Vec<_>>().join(" ")
}

/// What `say` should read: no markdown, no code fences, no addresses, a pause after each line.
pub fn speakable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let line = without_links(line.trim_start().trim_start_matches(['#', '>', '-', '*']));
        // "nom_de_fichier" is several words, not one.
        let line: String =
            line.chars().filter(|c| !matches!(c, '`' | '*' | '#')).map(|c| if c == '_' { ' ' } else { c }).collect();
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // Titles and list items carry no full stop: without one they are read in one breath.
        if out.trim_end().ends_with(char::is_alphanumeric) {
            out.push('.');
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(line);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The system voice. Tests never make a sound: they use their own fake, or nothing.
fn say_bin() -> std::ffi::OsString {
    if cfg!(test) {
        return std::env::var_os("AGENTDECK_SAY_BIN").unwrap_or_else(|| "/usr/bin/true".into());
    }
    "/usr/bin/say".into()
}

/// A running `say`. Dropping it stops the voice.
pub struct Utterance {
    child: Child,
}

impl Utterance {
    /// Start speaking `text` with `voice` (system default when `None`) at `speed`.
    pub fn start(text: &str, voice: Option<&str>, speed: f32) -> std::io::Result<Self> {
        let mut cmd = Command::new(say_bin());
        if let Some(v) = voice {
            cmd.args(["-v", v]);
        }
        cmd.args(["-r", &words_per_minute(speed).to_string(), "-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = cmd.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(speakable(text).as_bytes())?;
        }
        Ok(Self { child })
    }

    /// True once `say` has finished on its own.
    pub fn finished(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    pub fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Utterance {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            self.stop();
        }
    }
}

/// `0:00`, `0:17`, `12:05` — minutes unpadded, seconds always two digits.
pub fn format_call_timer(elapsed_secs: u64) -> String {
    format!("{}:{:02}", elapsed_secs / 60, elapsed_secs % 60)
}

/// Opens System Settings at Spoken Content, where Premium voices are downloaded.
pub fn open_voice_downloads() {
    #[cfg(windows)]
    let _ = agentdeck_core::platform::windows::open("ms-settings:speech");
    #[cfg(not(windows))]
    let _ = Command::new("/usr/bin/open")
        .arg("x-apple.systempreferences:com.apple.preference.universalaccess?SpokenContent")
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
Albert              en_US    # Hello! My name is Albert.
Amélie              fr_CA    # Bonjour! Je m’appelle Amélie.
Amélie (Premium)    fr_CA    # Bonjour! Je m’appelle Amélie.
Bad News            en_US    # Hello! My name is Bad News.
Daniel              en_GB    # Hello! My name is Daniel.
Eddy (Français (France)) fr_FR    # Bonjour, je m’appelle Eddy.
Grandma (Français (France)) fr_FR    # Bonjour, je m’appelle Grandma.
Thomas (Améliorée)  fr_FR    # Bonjour, je m’appelle Thomas.
Jacques             fr_FR    # Bonjour, je m’appelle Jacques.
Anna                de_DE    # Hallo! Ich heiße Anna.
garbage line without locale
";

    #[test]
    fn parses_names_with_spaces_and_nested_parentheses() {
        let voices = parse_voices(SAMPLE);
        assert_eq!(voices.len(), 10);
        assert!(voices.iter().any(|v| v.name == "Eddy (Français (France))" && v.locale == "fr_FR"));
        assert!(voices.iter().any(|v| v.name == "Bad News" && v.locale == "en_US"));
    }

    #[test]
    fn natural_list_drops_novelty_and_ranks_quality_then_language() {
        let voices = natural_voices(&parse_voices(SAMPLE), &["fr", "en"]);
        let names: Vec<&str> = voices.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names[0], "Amélie (Premium)");
        assert_eq!(names[1], "Thomas (Améliorée)");
        assert!(!names.contains(&"Bad News"));
        assert!(!names.contains(&"Albert"));
        assert!(!names.iter().any(|n| n.starts_with("Grandma")));
        assert!(!names.contains(&"Anna"));
        let fr_last = names.iter().rposition(|n| voices.iter().any(|v| v.name == *n && v.locale.starts_with("fr")));
        let en_first = names.iter().position(|n| *n == "Daniel");
        assert!(fr_last < en_first);
    }

    #[test]
    fn short_names_and_quality_labels() {
        let v = |n: &str, l: &str| Voice { name: n.into(), locale: l.into() };
        assert_eq!(v("Eddy (Français (France))", "fr_FR").short_name(), "Eddy");
        assert_eq!(v("Amélie (Premium)", "fr_CA").short_name(), "Amélie Premium");
        assert_eq!(v("Thomas (Enhanced)", "fr_FR").short_name(), "Thomas Améliorée");
        assert_eq!(v("Thomas (Enhanced)", "fr_FR").region(), "France");
    }

    #[test]
    fn resolve_keeps_saved_voice_or_falls_back_to_best() {
        let voices = natural_voices(&parse_voices(SAMPLE), &["fr", "en"]);
        assert_eq!(resolve(Some("Jacques"), &voices).unwrap().name, "Jacques");
        assert_eq!(resolve(Some("Removed"), &voices).unwrap().name, "Amélie (Premium)");
        assert_eq!(resolve(None, &[]), None);
    }

    #[test]
    fn speed_maps_to_words_per_minute_and_french_label() {
        assert_eq!(words_per_minute(1.0), 185);
        assert_eq!(words_per_minute(1.5), 278);
        assert_eq!(words_per_minute(f32::NAN), 185);
        assert_eq!(words_per_minute(9.0), 463);
        assert_eq!(speed_label(1.0), "1x");
        assert_eq!(speed_label(1.25), "1,25x");
        assert_eq!(speed_label(0.75), "0,75x");
        assert_eq!(speed_label(1.5), "1,5x");
    }

    #[test]
    fn speakable_strips_markdown_and_code() {
        let text = "## Fini\n- **3 fichiers** modifiés\n```rust\nfn main() {}\n```\nTests `verts`.";
        assert_eq!(speakable(text), "Fini. 3 fichiers modifiés. Tests verts.");
    }

    #[test]
    fn speakable_reads_no_address_and_splits_identifiers() {
        assert_eq!(speakable("Voir [la doc](https://a.b/c_d) et [x]."), "Voir la doc et [x].");
        assert_eq!(speakable("C'est sur https://github.com/a/b."), "C'est sur un lien.");
        assert_eq!(speakable("(http://localhost:3000) ok"), "(un lien) ok");
        assert_eq!(speakable("J'ai corrigé `master_call`"), "J'ai corrigé master call");
        assert_eq!(speakable("  - un\n  - deux"), "un. deux");
        assert_eq!(speakable("[a] puis [b](c)"), "[a] puis b");
        assert_eq!(speakable("***"), "");
    }

    #[test]
    fn call_timer_formats_minutes_and_seconds() {
        assert_eq!(format_call_timer(0), "0:00");
        assert_eq!(format_call_timer(17), "0:17");
        assert_eq!(format_call_timer(12 * 60 + 5), "12:05");
        assert_eq!(format_call_timer(60), "1:00");
    }
}
