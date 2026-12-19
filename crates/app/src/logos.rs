//! Agent logos, taken from the apps installed on this Mac (never bundled in the repo).
//!
//! Claude's icon comes from `/Applications/Claude.app`, Codex's from the ChatGPT app.
//! On first launch they are converted with `sips` into PNGs cached under
//! `~/Library/Caches/AgentDeck/logos/`. If an app is missing, callers fall back to
//! the letter monogram.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use agentdeck_core::AgentKind;

/// Pixel size of the cached PNGs (enough for retina at the sizes we draw).
const SIZE: u32 = 128;

/// Share of the macOS icon canvas kept when cropping away its transparent margin.
const CROP: u32 = 832;

static LOGOS: OnceLock<(Option<PathBuf>, Option<PathBuf>)> = OnceLock::new();

fn sources(kind: AgentKind) -> &'static [&'static str] {
    match kind {
        AgentKind::Claude => &["/Applications/Claude.app/Contents/Resources/electron.icns"],
        AgentKind::Codex => &[
            "/Applications/ChatGPT.app/Contents/Resources/icon-codex-dark-color.png",
            "/Applications/Codex.app/Contents/Resources/electron.icns",
        ],
    }
}

fn cache_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join("Library/Caches/AgentDeck/logos"))
}

/// Convert `src` (icns or png) into a cropped `SIZE`px PNG at `dst`.
fn convert(src: &Path, dst: &Path) -> bool {
    let tmp = dst.with_extension("tmp.png");
    let ok = Command::new("sips")
        .args(["-s", "format", "png"])
        .arg(src)
        .arg("--out")
        .arg(&tmp)
        .output()
        .is_ok_and(|o| o.status.success())
        && Command::new("sips")
            .args(["-c", &CROP.to_string(), &CROP.to_string(), "-Z", &SIZE.to_string()])
            .arg(&tmp)
            .arg("--out")
            .arg(dst)
            .output()
            .is_ok_and(|o| o.status.success());
    let _ = std::fs::remove_file(&tmp);
    ok && dst.exists()
}

fn resolve(kind: AgentKind) -> Option<PathBuf> {
    let dir = cache_dir()?;
    let dst = dir.join(format!("{kind}.png"));
    if dst.exists() {
        return Some(dst);
    }
    std::fs::create_dir_all(&dir).ok()?;
    let src = sources(kind).iter().map(Path::new).find(|p| p.exists())?;
    convert(src, &dst).then_some(dst)
}

/// Prepare the cached logos. Call once at startup (cheap after the first run).
pub fn init() {
    LOGOS.get_or_init(|| (resolve(AgentKind::Claude), resolve(AgentKind::Codex)));
}

/// Cached PNG of the agent's logo, if the app it comes from is installed.
pub fn path(kind: AgentKind) -> Option<&'static Path> {
    let (claude, codex) = LOGOS.get()?;
    match kind {
        AgentKind::Claude => claude.as_deref(),
        AgentKind::Codex => codex.as_deref(),
    }
}
