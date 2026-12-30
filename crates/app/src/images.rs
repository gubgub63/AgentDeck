//! Images and videos in the conversation: any such file a message points at (an
//! attachment, a path the model wrote, a file it read) is shown as a thumbnail.

use std::path::{Path, PathBuf};

use gpui_kit::component::StyledExt as _;
use gpui_kit::*;

use crate::media_viewer::{self, MediaKind};
use crate::theme;

const MAX_IMAGES: usize = 6;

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
    // `file:///C:/…` leaves a slash before the drive.
    #[cfg(windows)]
    let s = s.strip_prefix('/').filter(|rest| rest.as_bytes().get(1) == Some(&b':')).unwrap_or(s);
    if s.contains("://") {
        return None;
    }
    media_viewer::kind_of(Path::new(s))?;
    let path = if let Some(rest) = s.strip_prefix('~').and_then(|r| r.strip_prefix(std::path::is_separator)) {
        agentdeck_core::platform::home_dir()?.join(rest)
    } else if Path::new(s).is_absolute() {
        PathBuf::from(s)
    } else {
        cwd?.join(s)
    };
    path.is_file().then_some(path)
}

/// `%20` and the like, as links write them.
fn percent_decoded(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        let code = tail.get(..2).filter(|_| b == b'%').and_then(|h| std::str::from_utf8(h).ok());
        match code.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                rest = &tail[2..];
            }
            None => {
                out.push(b);
                rest = tail;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The image or video file a link points at.
pub fn link_target(url: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    let url = url.strip_prefix("file://localhost").unwrap_or(url);
    resolve(url, cwd).or_else(|| resolve(&percent_decoded(url), cwd))
}

/// Existing image and video files referenced in `text`, in order, without duplicates.
pub fn paths_in(text: &str, cwd: Option<&Path>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for c in candidates(text) {
        if out.len() >= MAX_IMAGES {
            break;
        }
        if let Some(p) = link_target(c, cwd)
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    out
}

/// `text` without the lines that are only an image or video path (shown as thumbnails instead).
pub fn without_path_lines(text: &str, cwd: Option<&Path>) -> String {
    text.lines().filter(|l| resolve(l, cwd).is_none()).collect::<Vec<_>>().join("\n")
}

/// Row of clickable thumbnails (click opens the file in the app's viewer).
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
            .debug_selector(|| format!("chat-media-{i}"))
            .on_click(move |_, window, cx| media_viewer::open(&open, window, cx))
            .child(match media_viewer::kind_of(p) {
                Some(kind @ (MediaKind::Video | MediaKind::SystemImage)) => media_viewer::tile(p, kind).into_any_element(),
                _ => img(p.clone()).max_w(px(360.)).max_h(px(260.)).object_fit(ObjectFit::Contain).into_any_element(),
            })
    }));
    Some(row.into_any_element())
}

#[cfg(test)]
mod tests {
    use super::{link_target, paths_in};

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
        let clip = dir.join("ma vidéo.mp4");
        std::fs::write(&clip, b"x").unwrap();
        let url = format!("file://{}", clip.display()).replace(' ', "%20").replace('é', "%C3%A9");
        assert_eq!(link_target(&url, None), Some(clip.clone()));
        assert_eq!(link_target("ma%20vidéo.mp4", Some(&dir)), Some(clip));
        assert_eq!(link_target("https://x.y/shot.JPG", Some(&dir)), None);
        assert_eq!(link_target("100%", Some(&dir)), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
