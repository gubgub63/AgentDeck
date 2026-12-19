//! Working-tree snapshot and unified diffs via the system `git` binary.

use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
}

impl FileStatus {
    pub fn badge(self) -> &'static str {
        match self {
            FileStatus::Modified => "M",
            FileStatus::Added | FileStatus::Untracked => "A",
            FileStatus::Deleted => "D",
            FileStatus::Renamed => "R",
        }
    }
}

#[derive(Debug, Clone)]
pub struct GitFile {
    pub path: String,
    pub status: FileStatus,
    pub staged: bool,
    pub adds: u32,
    pub dels: u32,
}

#[derive(Debug, Clone, Default)]
pub struct GitSnapshot {
    pub files: Vec<GitFile>,
    pub adds: u32,
    pub dels: u32,
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).current_dir(cwd).output().ok()?;
    if !out.status.success() && out.stdout.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn parse_status_char(c: char) -> FileStatus {
    match c {
        'A' => FileStatus::Added,
        'D' => FileStatus::Deleted,
        'R' => FileStatus::Renamed,
        '?' => FileStatus::Untracked,
        _ => FileStatus::Modified,
    }
}

/// Unstaged + staged + untracked files, with numstat totals when git can provide them.
pub fn snapshot(cwd: &Path) -> GitSnapshot {
    let mut files = Vec::new();
    if let Some(porc) = git(cwd, &["status", "--porcelain=v1", "-uall"]) {
        for line in porc.lines() {
            if line.len() < 4 {
                continue;
            }
            let x = line.chars().next().unwrap_or(' ');
            let y = line.chars().nth(1).unwrap_or(' ');
            let path = line[3..].split(" -> ").last().unwrap_or("").trim().to_string();
            if path.is_empty() {
                continue;
            }
            if x != ' ' && x != '?' {
                files.push(GitFile {
                    path: path.clone(),
                    status: parse_status_char(x),
                    staged: true,
                    adds: 0,
                    dels: 0,
                });
            }
            if y != ' ' {
                files.push(GitFile {
                    path,
                    status: parse_status_char(if y == '?' { '?' } else { y }),
                    staged: false,
                    adds: 0,
                    dels: 0,
                });
            }
        }
    }
    apply_numstat(cwd, &mut files, false);
    apply_numstat(cwd, &mut files, true);
    let adds = files.iter().map(|f| f.adds).sum();
    let dels = files.iter().map(|f| f.dels).sum();
    GitSnapshot { files, adds, dels }
}

fn apply_numstat(cwd: &Path, files: &mut [GitFile], staged: bool) {
    let args: &[&str] = if staged { &["diff", "--cached", "--numstat"] } else { &["diff", "--numstat"] };
    let Some(text) = git(cwd, args) else { return };
    for line in text.lines() {
        let mut parts = line.split('\t');
        let adds = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let dels = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let Some(path) = parts.next() else { continue };
        for f in files.iter_mut().filter(|f| f.path == path && f.staged == staged) {
            f.adds = adds;
            f.dels = dels;
        }
    }
}

pub fn diff(cwd: &Path, path: &str, staged: bool) -> String {
    let mut args = vec!["diff", "--no-color", "-U3"];
    if staged {
        args.push("--cached");
    }
    args.push("--");
    args.push(path);
    git(cwd, &args).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_badges() {
        assert_eq!(FileStatus::Modified.badge(), "M");
        assert_eq!(FileStatus::Untracked.badge(), "A");
        assert_eq!(FileStatus::Deleted.badge(), "D");
        assert_eq!(FileStatus::Renamed.badge(), "R");
    }
}
