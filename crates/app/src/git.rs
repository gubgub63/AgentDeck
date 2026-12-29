//! Working-tree snapshot, unified diffs, blast-radius stats and safe file revert.

use std::path::{Component, Path};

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

/// Header counts for the Changes drawer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlastRadius {
    pub modified: u32,
    pub added: u32,
    pub deleted: u32,
    pub insertions: u32,
    pub deletions: u32,
    pub source_changed: bool,
    pub tests_touched: u32,
}

impl BlastRadius {
    /// Source files changed and no test file is in the dirty set.
    pub fn missing_tests(&self) -> bool {
        self.source_changed && self.tests_touched == 0
    }
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = agentdeck_core::platform::command("git").args(args).current_dir(cwd).output().ok()?;
    if !out.status.success() && out.stdout.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_ok(cwd: &Path, args: &[&str]) -> bool {
    agentdeck_core::platform::command("git").args(args).current_dir(cwd).status().map(|s| s.success()).unwrap_or(false)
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
    apply_untracked_counts(cwd, &mut files);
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
        let path = path.split(" -> ").last().unwrap_or(path);
        for f in files.iter_mut().filter(|f| f.path == path && f.staged == staged) {
            f.adds = adds;
            f.dels = dels;
        }
    }
}

fn apply_untracked_counts(cwd: &Path, files: &mut [GitFile]) {
    for f in files.iter_mut().filter(|f| f.status == FileStatus::Untracked) {
        f.adds = count_lines(&cwd.join(&f.path));
        f.dels = 0;
    }
}

fn count_lines(path: &Path) -> u32 {
    std::fs::read_to_string(path).map(|s| s.lines().count() as u32).unwrap_or(0)
}

pub fn diff(cwd: &Path, path: &str, staged: bool) -> String {
    if !safe_rel_path(path) {
        return String::new();
    }
    let untracked = snapshot(cwd).files.iter().any(|f| f.path == path && f.status == FileStatus::Untracked);
    if untracked {
        return git(cwd, &["diff", "--no-color", "--no-index", "-U3", "--", "/dev/null", path]).unwrap_or_default();
    }
    let mut args = vec!["diff", "--no-color", "-U3"];
    if staged {
        args.push("--cached");
    }
    args.push("--");
    args.push(path);
    git(cwd, &args).unwrap_or_default()
}

pub fn blast_radius(snapshot: &GitSnapshot) -> BlastRadius {
    let mut radius = BlastRadius {
        insertions: snapshot.adds,
        deletions: snapshot.dels,
        ..BlastRadius::default()
    };
    let mut seen = std::collections::HashSet::new();
    for file in &snapshot.files {
        if !seen.insert(file.path.clone()) {
            continue;
        }
        match file.status {
            FileStatus::Added | FileStatus::Untracked => radius.added += 1,
            FileStatus::Deleted => radius.deleted += 1,
            FileStatus::Modified | FileStatus::Renamed => radius.modified += 1,
        }
        if is_test_path(&file.path) {
            radius.tests_touched += 1;
        } else if is_source_path(&file.path) {
            radius.source_changed = true;
        }
    }
    radius
}

pub fn is_test_path(path: &str) -> bool {
    let norm = path.replace('\\', "/");
    let lower = norm.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    lower.starts_with("tests/")
        || lower.starts_with("test/")
        || lower.contains("/tests/")
        || lower.contains("/test/")
        || lower.contains("/__tests__/")
        || name.ends_with("_test.rs")
        || name.ends_with("_test.go")
        || name.ends_with("_test.py")
        || name.starts_with("test_") && (name.ends_with(".py") || name.ends_with(".rs"))
        || name.contains(".test.")
        || name.contains(".spec.")
        || name == "tests.rs"
}

pub fn is_source_path(path: &str) -> bool {
    if is_test_path(path) {
        return false;
    }
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_ascii_lowercase();
    const EXTS: &[&str] = &[
        ".rs", ".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".java", ".kt", ".c", ".cc", ".cpp", ".h", ".hpp", ".swift",
        ".rb", ".php", ".cs", ".m", ".mm",
    ];
    EXTS.iter().any(|ext| name.ends_with(ext))
}

pub fn safe_rel_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.starts_with('\\') {
        return false;
    }
    Path::new(path).components().all(|c| matches!(c, Component::Normal(_)))
}

/// Restore a tracked file from HEAD, or delete an untracked file. Never leaves the repo.
pub fn revert_file(cwd: &Path, path: &str) -> Result<(), String> {
    if !safe_rel_path(path) {
        return Err("refusing to revert a path outside the project".into());
    }
    let snap = snapshot(cwd);
    let entries: Vec<&GitFile> = snap.files.iter().filter(|f| f.path == path).collect();
    if entries.is_empty() {
        return Err(format!("{path} is not in the working-tree change set"));
    }
    let untracked = entries.iter().all(|f| f.status == FileStatus::Untracked);
    if untracked {
        let full = cwd.join(path);
        if full.is_file() || full.is_symlink() {
            std::fs::remove_file(&full).map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    let added_to_index = entries.iter().any(|f| f.status == FileStatus::Added);
    if added_to_index {
        if !git_ok(cwd, &["rm", "-f", "--", path]) {
            let full = cwd.join(path);
            if full.exists() {
                std::fs::remove_file(&full).map_err(|e| e.to_string())?;
            }
            let _ = git_ok(cwd, &["reset", "-q", "HEAD", "--", path]);
        }
        return Ok(());
    }
    if git_ok(cwd, &["restore", "--source=HEAD", "--staged", "--worktree", "--", path]) {
        return Ok(());
    }
    if git_ok(cwd, &["checkout", "HEAD", "--", path]) {
        return Ok(());
    }
    Err(format!("could not revert {path}"))
}

pub fn dirty(cwd: &Path) -> bool {
    !snapshot(cwd).files.is_empty()
}

#[cfg(test)]
pub(crate) fn temp_repo() -> std::path::PathBuf {
    crate::checkpoint::init_temp_repo()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::{run, stdout};
    use std::fs;

    #[test]
    fn status_badges() {
        assert_eq!(FileStatus::Modified.badge(), "M");
        assert_eq!(FileStatus::Untracked.badge(), "A");
        assert_eq!(FileStatus::Deleted.badge(), "D");
        assert_eq!(FileStatus::Renamed.badge(), "R");
    }

    fn seed(dir: &Path) {
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), "fn a() {}\n").unwrap();
        run(dir, &["add", "src/lib.rs"]);
        run(dir, &["commit", "-m", "init"]);
    }

    #[test]
    fn blast_radius_parses_real_repo_stats() {
        let dir = temp_repo();
        seed(&dir);
        fs::write(dir.join("src/lib.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        fs::write(dir.join("src/new.rs"), "fn n() {}\n").unwrap();
        let snap = snapshot(&dir);
        let radius = blast_radius(&snap);
        assert!(radius.modified >= 1, "{radius:?} files={:?}", snap.files);
        assert!(radius.added >= 1, "{radius:?}");
        assert!(radius.insertions >= 2, "{radius:?} snap={snap:?}");
        assert!(radius.source_changed);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn warns_when_source_changes_without_tests() {
        let dir = temp_repo();
        seed(&dir);
        fs::write(dir.join("src/lib.rs"), "fn a() { }\n").unwrap();
        let radius = blast_radius(&snapshot(&dir));
        assert!(radius.missing_tests(), "{radius:?}");

        fs::create_dir_all(dir.join("tests")).unwrap();
        fs::write(dir.join("tests/lib_test.rs"), "#[test] fn t() {}\n").unwrap();
        let radius = blast_radius(&snapshot(&dir));
        assert!(!radius.missing_tests(), "{radius:?}");
        assert!(radius.tests_touched >= 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn revert_restores_tracked_and_removes_untracked() {
        let dir = temp_repo();
        seed(&dir);
        fs::write(dir.join("src/lib.rs"), "fn changed() {}\n").unwrap();
        fs::write(dir.join("scratch.rs"), "fn tmp() {}\n").unwrap();

        revert_file(&dir, "src/lib.rs").expect("revert tracked");
        assert_eq!(fs::read_to_string(dir.join("src/lib.rs")).unwrap(), "fn a() {}\n");

        revert_file(&dir, "scratch.rs").expect("revert untracked");
        assert!(!dir.join("scratch.rs").exists());

        let status = stdout(&dir, &["status", "--porcelain"]);
        assert!(status.trim().is_empty(), "status leftover: {status}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn revert_rejects_parent_paths() {
        let dir = temp_repo();
        seed(&dir);
        assert!(revert_file(&dir, "../outside").is_err());
        assert!(!safe_rel_path("../x"));
        assert!(!safe_rel_path("/etc/passwd"));
        assert!(safe_rel_path("src/lib.rs"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_and_source_path_detection() {
        assert!(is_test_path("tests/foo.rs"));
        assert!(is_test_path("src/foo_test.go"));
        assert!(is_test_path("pkg/app.test.ts"));
        assert!(is_source_path("src/lib.rs"));
        assert!(!is_source_path("tests/foo.rs"));
        assert!(!is_source_path("README.md"));
    }
}
