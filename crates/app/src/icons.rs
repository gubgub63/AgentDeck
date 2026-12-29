//! The app's icons: Phosphor in its filled weight, or bold where a shape is only strokes (a cross, an
//! arrow). They keep the names the UI kit looks up, so its own widgets get them too; what is not here
//! falls back to the kit's set.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

pub struct Assets;

macro_rules! icons {
    ($($name:literal,)*) => {
        const ICONS: &[(&str, &[u8])] =
            &[$((concat!("icons/", $name, ".svg"), include_bytes!(concat!("../../../assets/icons/", $name, ".svg"))),)*];
    };
}

icons![
    "agent-claude",
    "agent-codex",
    "agent-copilot",
    "agent-cursor",
    "activity",
    "arrow-down",
    "arrow-left",
    "arrow-right",
    "arrow-up",
    "arrow-up-right",
    "audio-lines",
    "ban",
    "bell",
    "bot",
    "bug",
    "camera",
    "check",
    "chevron-down",
    "chevron-left",
    "chevron-right",
    "chevron-up",
    "chevrons-down-up",
    "chevrons-up-down",
    "circle-alert",
    "circle-check",
    "circle-dashed",
    "circle-slash",
    "circle-x",
    "clock-3",
    "columns-2",
    "copy",
    "cpu",
    "crosshair",
    "download",
    "ellipsis",
    "eye",
    "eye-off",
    "file",
    "file-diff",
    "file-pen",
    "file-text",
    "flask-conical",
    "folder",
    "folder-git-2",
    "folder-plus",
    "git-branch",
    "git-compare",
    "git-merge",
    "globe",
    "hand",
    "image",
    "info",
    "layout-dashboard",
    "list-checks",
    "loader",
    "loader-circle",
    "maximize-2",
    "message-square",
    "mic",
    "mic-off",
    "minimize-2",
    "minus",
    "monitor",
    "palette",
    "panel-left",
    "panel-right",
    "pencil",
    "phone",
    "phone-off",
    "play",
    "plug",
    "plus",
    "refresh-cw",
    "rows-2",
    "scale",
    "scan-search",
    "search",
    "send",
    "server",
    "settings",
    "shield-alert",
    "shield-check",
    "ship",
    "shuffle",
    "slash",
    "smartphone",
    "sparkles",
    "square",
    "square-check",
    "square-pen",
    "swords",
    "tablet",
    "terminal",
    "trash",
    "triangle-alert",
    "trophy",
    "undo-2",
    "upload",
    "user",
    "users",
    "wrench",
    "x",
    "zap",
];

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match ICONS.iter().find(|(name, _)| *name == path) {
            Some((_, svg)) => Ok(Some(Cow::Borrowed(svg))),
            None => gpui_kit::assets::AllAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::AllAssets.list(path)
    }
}

#[cfg(test)]
mod tests {
    use super::ICONS;

    /// An icon left out would be drawn from the kit's outlined set, next to filled ones.
    #[test]
    fn every_icon_named_in_the_code_is_in_the_set() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut folders = vec![src];
        let mut missing = Vec::new();
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                for part in text.split("icon(\"").skip(1) {
                    let name = part.split('"').next().unwrap();
                    let plain = name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
                    if plain && !name.is_empty() && !ICONS.iter().any(|(p, _)| *p == format!("icons/{name}.svg")) {
                        missing.push(format!("{name} in {}", path.display()));
                    }
                }
            }
        }
        assert!(missing.is_empty(), "{missing:?}");
    }
}
