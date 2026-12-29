//! Non-invasive git checkpoints for 1-click turn rewind.
//!
//! Capture writes a tree via a temporary index (`git add -A` + `git write-tree`).
//! That never moves `HEAD`, never creates a branch, and never touches
//! `git stash list`. Restore rewrites the working tree from that tree.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub tree: String,
    pub head: String,
}

pub fn is_git_repo(cwd: &Path) -> bool {
    git_stdout(cwd, &["rev-parse", "--is-inside-work-tree"], None)
        .map(|s| s.trim() == "true")
        .unwrap_or(false)
}

/// Snapshot the working tree, including untracked files that are not ignored.
pub fn capture(cwd: &Path) -> Option<Checkpoint> {
    if !is_git_repo(cwd) {
        return None;
    }
    let head = git_stdout(cwd, &["rev-parse", "HEAD"], None).unwrap_or_default().trim().to_string();
    let index = temp_index_path();
    if let Some(existing) = git_index_path(cwd)
        && existing.is_file()
    {
        let _ = std::fs::copy(&existing, &index);
    }
    let added = git_ok(cwd, &["add", "-A"], Some(&index));
    let tree = if added { git_stdout(cwd, &["write-tree"], Some(&index)) } else { None };
    let _ = std::fs::remove_file(&index);
    let tree = tree?.trim().to_string();
    if tree.is_empty() {
        return None;
    }
    Some(Checkpoint { tree, head })
}

/// Restore the working tree to `checkpoint`. `HEAD` and the stash list stay put.
pub fn restore(cwd: &Path, checkpoint: &Checkpoint) -> Result<(), String> {
    if !is_git_repo(cwd) {
        return Err("not a git repository".into());
    }
    let index = temp_index_path();
    let restored = (|| {
        if !git_ok(cwd, &["read-tree", &checkpoint.tree], Some(&index)) {
            return Err("read-tree failed".into());
        }
        if !git_ok(cwd, &["checkout-index", "-a", "-f"], Some(&index)) {
            return Err("checkout-index failed".into());
        }
        let keep = tree_files(cwd, &checkpoint.tree)?;
        let now = worktree_files(cwd)?;
        for path in now {
            if !keep.iter().any(|k| k == &path) {
                let full = cwd.join(&path);
                if full.is_file() || full.is_symlink() {
                    std::fs::remove_file(&full).map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&index);
    restored
}

fn tree_files(cwd: &Path, tree: &str) -> Result<Vec<String>, String> {
    let out = git_stdout(cwd, &["ls-tree", "-r", "--name-only", tree], None).ok_or("ls-tree failed")?;
    Ok(out.lines().filter(|l| !l.is_empty()).map(str::to_string).collect())
}

fn worktree_files(cwd: &Path) -> Result<Vec<String>, String> {
    let tracked = git_stdout(cwd, &["ls-files"], None).unwrap_or_default();
    let untracked = git_stdout(cwd, &["ls-files", "--others", "--exclude-standard"], None).unwrap_or_default();
    let mut files: Vec<String> = tracked
        .lines()
        .chain(untracked.lines())
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

fn git_index_path(cwd: &Path) -> Option<PathBuf> {
    let dir = git_stdout(cwd, &["rev-parse", "--git-dir"], None)?;
    let dir = dir.trim();
    let path = PathBuf::from(dir);
    let abs = if path.is_absolute() { path } else { cwd.join(path) };
    Some(abs.join("index"))
}

fn temp_index_path() -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("agentdeck-ckpt-{}-{}", std::process::id(), n))
}

fn git_ok(cwd: &Path, args: &[&str], index: Option<&Path>) -> bool {
    git_output(cwd, args, index).map(|o| o.status.success()).unwrap_or(false)
}

fn git_stdout(cwd: &Path, args: &[&str], index: Option<&Path>) -> Option<String> {
    let out = git_output(cwd, args, index)?;
    if !out.status.success() && out.stdout.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_output(cwd: &Path, args: &[&str], index: Option<&Path>) -> Option<std::process::Output> {
    let mut cmd = agentdeck_core::platform::command("git");
    cmd.args(args).current_dir(cwd);
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    cmd.output().ok()
}

#[cfg(test)]
pub(crate) fn init_temp_repo() -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "agentdeck-git-{}-{}-{}",
        std::process::id(),
        n,
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    run(&dir, &["init"]);
    run(&dir, &["config", "user.email", "agentdeck@example.test"]);
    run(&dir, &["config", "user.name", "AgentDeck"]);
    run(&dir, &["config", "commit.gpgsign", "false"]);
    dir
}

#[cfg(test)]
pub(crate) fn run(cwd: &Path, args: &[&str]) {
    let out = agentdeck_core::platform::command("git").args(args).current_dir(cwd).output().expect("git");
    assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
}

#[cfg(test)]
pub(crate) fn stdout(cwd: &Path, args: &[&str]) -> String {
    let out = agentdeck_core::platform::command("git").args(args).current_dir(cwd).output().expect("git");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn capture_leaves_head_and_stash_untouched() {
        let dir = init_temp_repo();
        fs::write(dir.join("readme.txt"), "one\n").unwrap();
        run(&dir, &["add", "readme.txt"]);
        run(&dir, &["commit", "-m", "init"]);
        fs::write(dir.join("readme.txt"), "two\n").unwrap();
        fs::write(dir.join("scratch.txt"), "stash-me\n").unwrap();
        run(&dir, &["stash", "push", "-u", "-m", "keep-me"]);
        // Recreate a dirty tree after stashing so capture has something to record.
        fs::write(dir.join("readme.txt"), "three\n").unwrap();
        fs::write(dir.join("added.txt"), "new\n").unwrap();

        let head_before = stdout(&dir, &["rev-parse", "HEAD"]);
        let stash_before = stdout(&dir, &["stash", "list"]);
        let branch_before = stdout(&dir, &["branch", "--show-current"]);

        let ckpt = capture(&dir).expect("checkpoint");
        assert!(!ckpt.tree.is_empty());

        assert_eq!(stdout(&dir, &["rev-parse", "HEAD"]), head_before);
        assert_eq!(stdout(&dir, &["stash", "list"]), stash_before);
        assert_eq!(stdout(&dir, &["branch", "--show-current"]), branch_before);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rewind_restores_modified_and_added_files() {
        let dir = init_temp_repo();
        fs::write(dir.join("readme.txt"), "one\n").unwrap();
        run(&dir, &["add", "readme.txt"]);
        run(&dir, &["commit", "-m", "init"]);
        fs::write(dir.join("readme.txt"), "before-turn\n").unwrap();
        fs::write(dir.join("kept-untracked.txt"), "keep\n").unwrap();

        let ckpt = capture(&dir).expect("checkpoint");
        let head_before = stdout(&dir, &["rev-parse", "HEAD"]);
        let stash_before = stdout(&dir, &["stash", "list"]);

        fs::write(dir.join("readme.txt"), "after-turn\n").unwrap();
        fs::write(dir.join("brand-new.txt"), "added during turn\n").unwrap();
        fs::remove_file(dir.join("kept-untracked.txt")).unwrap();

        restore(&dir, &ckpt).expect("restore");

        assert_eq!(fs::read_to_string(dir.join("readme.txt")).unwrap(), "before-turn\n");
        assert_eq!(fs::read_to_string(dir.join("kept-untracked.txt")).unwrap(), "keep\n");
        assert!(!dir.join("brand-new.txt").exists());
        assert_eq!(stdout(&dir, &["rev-parse", "HEAD"]), head_before);
        assert_eq!(stdout(&dir, &["stash", "list"]), stash_before);
        let _ = fs::remove_dir_all(&dir);
    }
}
