//! Inline images in the conversation: any image file a message points at (an
//! attachment, a path the model wrote, a file it read) is shown as a thumbnail.

use std::path::{Path, PathBuf};

use gpui_kit::component::StyledExt as _;
use gpui_kit::*;

use crate::theme;

const EXTS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "bmp"];
const MAX_IMAGES: usize = 6;

fn is_image_name(s: &str) -> bool {
    s.rsplit_once('.').is_some_and(|(_, ext)| EXTS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Text pieces that may be a path: whole lines, `code spans`, markdown `(targets)`, words.
fn candidates(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for line in text.lines() {
        out.push(line);
        out.extend(line.split('`').skip(1).step_by(2));
        out.extend(line.split("](").skip(1).filter_map(|s| s.split(')').next()));
        out.extend(line.split(|c: char| c.is_whitespace() || "()[]<>\"'`,;".contains(c)));
    }
    out
}

fn resolve(raw: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    let s = raw.trim().trim_end_matches(['.', ':', '!', '?']);
    let s = s.strip_prefix("file://").unwrap_or(s);
    if s.is_empty() || !is_image_name(s) || s.contains("://") {
        return None;
    }
    let path = if let Some(rest) = s.strip_prefix("~/") {
        PathBuf::from(std::env::var_os("HOME")?).join(rest)
    } else if s.starts_with('/') {
        PathBuf::from(s)
    } else {
        cwd?.join(s)
    };
    path.is_file().then_some(path)
}

/// Existing image files referenced in `text`, in order, without duplicates.
pub fn paths_in(text: &str, cwd: Option<&Path>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for c in candidates(text) {
        if out.len() >= MAX_IMAGES {
            break;
        }
        if let Some(p) = resolve(c, cwd)
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    out
}

/// `text` without the lines that are only an image path (shown as thumbnails instead).
pub fn without_path_lines(text: &str, cwd: Option<&Path>) -> String {
    text.lines().filter(|l| resolve(l, cwd).is_none()).collect::<Vec<_>>().join("\n")
}

/// Row of clickable thumbnails (click opens the image in the default viewer).
pub fn thumbnails(id: usize, paths: &[PathBuf]) -> Option<AnyElement> {
    if paths.is_empty() {
        return None;
    }
    let row = div().h_flex().flex_wrap().gap_2().children(paths.iter().enumerate().map(|(i, p)| {
        let open = p.clone();
        div()
            .id(("chat-image", id * 16 + i))
            .cursor_pointer()
            .rounded(px(8.))
            .overflow_hidden()
            .border_1()
            .border_color(theme::border_faint())
            .on_click(move |_, _, _| {
                let _ = std::process::Command::new("open").arg(&open).spawn();
            })
            .child(img(p.clone()).max_w(px(360.)).max_h(px(260.)).object_fit(ObjectFit::Contain))
    }));
    Some(row.into_any_element())
}

#[cfg(test)]
mod tests {
    use super::paths_in;

    #[test]
    fn finds_paths_in_lines_code_markdown_and_words() {
        let dir = std::env::temp_dir().join(format!("agentdeck-img-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let spaced = dir.join("Capture d’écran 1.png");
        let plain = dir.join("shot.JPG");
        std::fs::write(&spaced, b"x").unwrap();
        std::fs::write(&plain, b"x").unwrap();
        let text = format!(
            "[2 images]\n{}\nVoir ![x]({}) et `shot.JPG`, puis {}.",
            spaced.display(),
            plain.display(),
            plain.display()
        );
        assert_eq!(paths_in(&text, Some(&dir)), vec![spaced.clone(), plain.clone()]);
        assert!(paths_in("rien ici /nope/a.png https://x.y/a.png", None).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
