//! Extract and cache the real Claude and Codex app icons as small square PNGs.
//!
//! Never blocks the UI thread: existing cached PNGs are registered immediately,
//! and any missing icons are converted via `sips` on a background thread.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use agentdeck_core::AgentKind;

const SIZE: u32 = 128;
const CROP: u32 = 840;

static CLAUDE_LOGO: OnceLock<PathBuf> = OnceLock::new();
static CODEX_LOGO: OnceLock<PathBuf> = OnceLock::new();

fn slot(kind: AgentKind) -> &'static OnceLock<PathBuf> {
    match kind {
        AgentKind::Claude => &CLAUDE_LOGO,
        AgentKind::Codex => &CODEX_LOGO,
    }
}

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

fn resolve_cached(kind: AgentKind) -> Option<PathBuf> {
    let dst = cache_dir()?.join(format!("{kind}.png"));
    dst.exists().then_some(dst)
}

fn resolve_and_convert(kind: AgentKind) -> Option<PathBuf> {
    let dir = cache_dir()?;
    let dst = dir.join(format!("{kind}.png"));
    if dst.exists() {
        return Some(dst);
    }
    std::fs::create_dir_all(&dir).ok()?;
    let src = sources(kind).iter().map(Path::new).find(|p| p.exists())?;
    convert(src, &dst).then_some(dst)
}

/// Prepare the cached logos without blocking the UI thread.
pub fn init() {
    let mut missing = Vec::new();
    for kind in [AgentKind::Claude, AgentKind::Codex] {
        if let Some(p) = resolve_cached(kind) {
            let _ = slot(kind).set(p);
        } else {
            missing.push(kind);
        }
    }
    if !missing.is_empty() {
        std::thread::Builder::new()
            .name("agentdeck-logos".into())
            .spawn(move || {
                for kind in missing {
                    if let Some(p) = resolve_and_convert(kind) {
                        let _ = slot(kind).set(p);
                    }
                }
            })
            .ok();
    }
}

/// Cached PNG of the agent's logo, if available.
pub fn path(kind: AgentKind) -> Option<&'static Path> {
    slot(kind).get().map(PathBuf::as_path)
}
