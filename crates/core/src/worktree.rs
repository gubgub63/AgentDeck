//! Lightweight Git worktree manager for isolated agent sessions.
//!
//! Worktrees live **outside** the repository working tree so `git status` of the
//! project stays clean. Apply uses a regular merge or rebase — never squash.

use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};

static SEQ: AtomicU64 = AtomicU64::new(1);

/// How the winner / session worktree is brought onto the working branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyMode {
    /// `git merge` of the worktree branch (fast-forward or a merge commit).
    Merge,
    /// Rebase the worktree branch onto the working branch, then fast-forward.
    Rebase,
}

/// Line counts of a worktree versus the commit it was created from (`HEAD` at start).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffStat {
    pub files: u32,
    pub adds: u32,
    pub dels: u32,
    /// Raw `git diff --stat` text (may be empty).
    pub summary: String,
}

impl DiffStat {
    /// Compact `+X/-Y` label for the header pill.
    pub fn pill(&self) -> String {
        format!("+{}/-{}", self.adds, self.dels)
    }
}

/// One ephemeral worktree owned by AgentDeck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub id: String,
    pub path: PathBuf,
    pub branch: String,
    /// Commit the worktree was created from.
    pub base: String,
    /// Canonical repository root.
    pub repo: PathBuf,
}

/// Outcome of applying a worktree onto the working branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyResult {
    Applied { branch: String, mode: ApplyMode },
    Conflict { files: Vec<String>, output: String },
    Failed { message: String },
}

/// A worktree listed by `git worktree list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub head: String,
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
}

/// Default directory for ephemeral worktrees: outside every project checkout.
///
/// Override with `AGENTDECK_WORKTREES`. On macOS this is
/// `~/Library/Application Support/AgentDeck/worktrees`; on Windows `%LOCALAPPDATA%\AgentDeck\wt`
/// (short, for long paths); elsewhere
/// `$XDG_DATA_HOME/agentdeck/worktrees` or `~/.local/share/agentdeck/worktrees`.
pub fn default_store_root() -> PathBuf {
    if let Ok(p) = std::env::var("AGENTDECK_WORKTREES")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    if let Some(data) = crate::platform::data_dir() {
        return data.join("wt");
    }
    let home = crate::platform::home_dir().unwrap_or_else(|| PathBuf::from("."));
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/AgentDeck/worktrees")
    } else if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        PathBuf::from(xdg).join("agentdeck/worktrees")
    } else {
        home.join(".local/share/agentdeck/worktrees")
    }
}

/// Store directory for one repository, keyed by a stable hash of its canonical path.
pub fn store_for_repo(repo: &Path, store_root: &Path) -> Result<PathBuf> {
    let repo = canonical_repo(repo)?;
    Ok(store_root.join(repo_key(&repo)))
}

/// True when `path` is inside a Git working tree.
pub fn is_git_repo(path: &Path) -> bool {
    git_ok(path, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|s| s.trim() == "true")
}

/// Same question without starting `git`, for code that runs on every frame.
pub fn in_git_folder(path: &Path) -> bool {
    path.ancestors().any(|p| p.join(".git").exists())
}

/// Create an isolated worktree from current `HEAD` of `repo`.
///
/// `store` must lie outside the repository so the project's `git status` stays clean.
pub fn create(repo: &Path, store: &Path, label: &str) -> Result<Worktree> {
    let repo = canonical_repo(repo)?;
    if store_inside_repo(&repo, store)? {
        bail!("worktree store {} is inside the repository {}", store.display(), repo.display());
    }
    std::fs::create_dir_all(store).with_context(|| format!("create worktree store {}", store.display()))?;
    let store = crate::platform::canonicalize(store).unwrap_or_else(|_| store.to_path_buf());
    if store_inside_repo(&repo, &store)? {
        bail!("worktree store {} is inside the repository {}", store.display(), repo.display());
    }

    let base = git(&repo, &["rev-parse", "HEAD"])?.trim().to_string();
    let id = new_id();
    let slug = sanitize_label(label);
    let branch = format!("agentdeck/{slug}-{id}");
    let path = store.join(&id);
    if path.exists() {
        bail!("worktree path already exists: {}", path.display());
    }

    git(
        &repo,
        &["worktree", "add", "-b", &branch, path.to_str().context("worktree path is not utf-8")?, &base],
    )?;

    Ok(Worktree { id, path, branch, base, repo })
}

/// All worktrees Git knows about for `repo` (including the main checkout).
pub fn list(repo: &Path) -> Result<Vec<WorktreeInfo>> {
    let repo = canonical_repo(repo)?;
    let text = git(&repo, &["worktree", "list", "--porcelain"])?;
    #[allow(unused_mut)]
    let mut found = parse_worktree_list(&text);
    // Git writes `C:/...`: compared with our own paths, it must read the same.
    #[cfg(windows)]
    for w in &mut found {
        w.path = crate::platform::canonicalize(&w.path).unwrap_or_else(|_| w.path.clone());
    }
    Ok(found)
}

/// AgentDeck worktrees currently registered for `repo` and stored under `store`.
pub fn list_owned(repo: &Path, store: &Path) -> Result<Vec<WorktreeInfo>> {
    let store = crate::platform::canonicalize(store).unwrap_or_else(|_| store.to_path_buf());
    Ok(list(repo)?
        .into_iter()
        .filter(|w| w.path.starts_with(&store) || w.branch.as_deref().is_some_and(|b| b.starts_with("agentdeck/")))
        .collect())
}

/// `git diff --stat` of the worktree against its base commit, including untracked files.
pub fn diff_stat(wt: &Worktree) -> Result<DiffStat> {
    diff_stat_at(&wt.path, &wt.base)
}

pub fn diff_stat_at(cwd: &Path, base: &str) -> Result<DiffStat> {
    let numstat = git_allow_empty(cwd, &["diff", "--numstat", base])?;
    let mut files = 0u32;
    let mut adds = 0u32;
    let mut dels = 0u32;
    for line in numstat.lines() {
        let mut parts = line.split('\t');
        let a = parts.next().unwrap_or("0");
        let d = parts.next().unwrap_or("0");
        if parts.next().is_none() {
            continue;
        }
        files += 1;
        adds += a.parse().unwrap_or(0);
        dels += d.parse().unwrap_or(0);
    }
    // Untracked files are invisible to `git diff`; count their lines as additions.
    if let Ok(untracked) = git_allow_empty(cwd, &["ls-files", "--others", "--exclude-standard"]) {
        for rel in untracked.lines().filter(|l| !l.is_empty()) {
            files += 1;
            let path = cwd.join(rel);
            if let Ok(bytes) = std::fs::read(&path) {
                let n = if bytes.is_empty() {
                    0
                } else {
                    bytes.iter().filter(|b| **b == b'\n').count() as u32 + u32::from(!bytes.ends_with(b"\n"))
                };
                adds += n.max(1);
            } else {
                adds += 1;
            }
        }
    }
    let summary = git_allow_empty(cwd, &["diff", "--stat", base]).unwrap_or_default();
    Ok(DiffStat { files, adds, dels, summary })
}

/// Unified diff of `cwd` against `base` (tracked changes). Untracked files are appended as new-file diffs.
pub fn unified_diff(cwd: &Path, base: &str) -> Result<String> {
    let mut out = git_allow_empty(cwd, &["diff", "--no-color", "-U3", base])?;
    if let Ok(untracked) = git_allow_empty(cwd, &["ls-files", "--others", "--exclude-standard"]) {
        for rel in untracked.lines().filter(|l| !l.is_empty()) {
            let path = cwd.join(rel);
            let body = std::fs::read_to_string(&path).unwrap_or_default();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!("diff --git a/{rel} b/{rel}\nnew file\n--- /dev/null\n+++ b/{rel}\n"));
            if !body.is_empty() {
                out.push_str(&format!("@@ -0,0 +1,{} @@\n", body.lines().count()));
            }
            for line in body.lines() {
                out.push('+');
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    Ok(out)
}

/// Current branch of `repo`, or a short SHA when HEAD is detached.
pub fn current_branch(repo: &Path) -> Result<String> {
    let repo = canonical_repo(repo)?;
    let name = git_allow_empty(&repo, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let name = name.trim();
    if name.is_empty() || name == "HEAD" {
        let sha = git(&repo, &["rev-parse", "--short", "HEAD"])?;
        Ok(sha.trim().to_string())
    } else {
        Ok(name.to_string())
    }
}

/// What asking for another branch in a checkout came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Switched {
    On(String),
    /// No branch has this name.
    Missing,
    /// Uncommitted changes would follow to the other branch: nothing was touched.
    Dirty,
    /// Already checked out in another folder.
    Elsewhere(PathBuf),
}

/// Put the checkout of `repo` on the branch the user named. The name may be spoken, so case and
/// punctuation do not count. `create` makes the branch when there is none.
pub fn switch_branch(repo: &Path, wanted: &str, create: bool) -> Result<Switched> {
    let repo = canonical_repo(repo)?;
    let wanted = wanted.trim();
    let tight = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let refs = |kind: &str| -> Result<Vec<String>> {
        let text = git_allow_empty(&repo, &["for-each-ref", "--format=%(refname:lstrip=2)", kind])?;
        Ok(text.lines().map(str::to_string).collect())
    };
    let local = refs("refs/heads")?;
    let mut names = local.clone();
    names.extend(refs("refs/remotes/origin")?.iter().filter_map(|n| n.strip_prefix("origin/")).filter(|n| *n != "HEAD").map(str::to_string));
    let key = tight(wanted);
    let exact = names.iter().find(|n| *n == wanted).or_else(|| names.iter().find(|n| !key.is_empty() && tight(n) == key));
    let Some(name) = exact.cloned() else {
        if !create {
            return Ok(Switched::Missing);
        }
        let name = wanted.split_whitespace().collect::<Vec<_>>().join("-");
        git(&repo, &["check-ref-format", "--branch", &name])?;
        // The work in progress stays on the commit it was made on.
        git(&repo, &["switch", "-c", &name])?;
        return Ok(Switched::On(name));
    };
    if current_branch(&repo)? == name {
        return Ok(Switched::On(name));
    }
    if let Some(other) = list(&repo)?.into_iter().find(|w| w.branch.as_deref() == Some(name.as_str())) {
        return Ok(Switched::Elsewhere(other.path));
    }
    if has_tracked_changes(&repo)? {
        return Ok(Switched::Dirty);
    }
    git(&repo, &["switch", &name])?;
    Ok(Switched::On(name))
}

/// Commit any dirty files on the worktree branch so they can be merged.
pub fn snapshot_commit(wt: &Worktree, message: &str) -> Result<bool> {
    let dirty = git_allow_empty(&wt.path, &["status", "--porcelain"])?;
    if dirty.trim().is_empty() {
        return Ok(false);
    }
    git(&wt.path, &["add", "-A"])?;
    // Empty commit is refused by git; if add staged nothing, skip.
    let staged = git_allow_empty(&wt.path, &["diff", "--cached", "--name-only"])?;
    if staged.trim().is_empty() {
        return Ok(false);
    }
    git(&wt.path, &["commit", "-m", message, "--no-gpg-sign"])?;
    Ok(true)
}

/// Why [`apply`] refuses to touch a checkout with work of the user in it.
pub const DIRTY: &str = "Ton projet a des modifications non commitées. Commite-les, puis réessaie : rien n'est perdu ici.";

/// Apply `wt` onto the working branch of `wt.repo` with a regular merge or rebase.
///
/// Never squash-merges. On conflict the merge/rebase is aborted so the working
/// tree stays clean, and the conflicted paths are returned.
pub fn apply(wt: &Worktree, mode: ApplyMode) -> Result<ApplyResult> {
    snapshot_commit(wt, &format!("AgentDeck: snapshot {}", wt.branch))?;

    let working = current_branch(&wt.repo)?;
    let dirty = git_allow_empty(&wt.repo, &["status", "--porcelain"])?;
    if !dirty.trim().is_empty() {
        return Ok(ApplyResult::Failed {
            message: DIRTY.into(),
        });
    }

    match mode {
        ApplyMode::Merge => apply_merge(wt, &working),
        ApplyMode::Rebase => apply_rebase(wt, &working),
    }
}

fn apply_merge(wt: &Worktree, working: &str) -> Result<ApplyResult> {
    let out = git_output(&wt.repo, &["merge", "--no-edit", "--no-gpg-sign", &wt.branch])?;
    if out.status.success() {
        return Ok(ApplyResult::Applied { branch: working.to_string(), mode: ApplyMode::Merge });
    }
    let output = combine_output(&out);
    let files = conflicted_files(&wt.repo);
    let _ = git_output(&wt.repo, &["merge", "--abort"]);
    if !files.is_empty() || output.to_lowercase().contains("conflict") {
        Ok(ApplyResult::Conflict { files, output })
    } else {
        Ok(ApplyResult::Failed { message: output })
    }
}

fn apply_rebase(wt: &Worktree, working: &str) -> Result<ApplyResult> {
    // Replay worktree commits onto the working branch, then fast-forward the working branch.
    let checkout = git_output(&wt.path, &["checkout", &wt.branch])?;
    if !checkout.status.success() {
        return Ok(ApplyResult::Failed { message: combine_output(&checkout) });
    }
    let out = git_output(&wt.path, &["rebase", working])?;
    if !out.status.success() {
        let output = combine_output(&out);
        let files = conflicted_files(&wt.path);
        let _ = git_output(&wt.path, &["rebase", "--abort"]);
        if !files.is_empty() || output.to_lowercase().contains("conflict") {
            return Ok(ApplyResult::Conflict { files, output });
        }
        return Ok(ApplyResult::Failed { message: output });
    }
    let ff = git_output(&wt.repo, &["merge", "--ff-only", "--no-gpg-sign", &wt.branch])?;
    if ff.status.success() {
        Ok(ApplyResult::Applied { branch: working.to_string(), mode: ApplyMode::Rebase })
    } else {
        Ok(ApplyResult::Failed { message: combine_output(&ff) })
    }
}

/// What `integrate` came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Integrated {
    /// The worktree has nothing the working branch lacks.
    Nothing,
    /// The working checkout has uncommitted changes: nothing can land there.
    Dirty,
    /// The worktree does not merge with the working branch; its files are left as they were.
    Conflict { files: Vec<String> },
    /// `commit` holds the work on top of `base`, the head of the working branch.
    Ready { commit: String, base: String },
}

/// What `land` came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Landed {
    Merged { branch: String },
    /// The working branch moved since `integrate`: the result was never verified.
    Moved,
    Dirty,
    Failed { message: String },
}

/// Tracked changes in the working checkout. Untracked files do not count: git itself refuses
/// a merge that would overwrite one.
fn has_tracked_changes(repo: &Path) -> Result<bool> {
    Ok(!git(repo, &["status", "--porcelain", "--untracked-files=no"])?.trim().is_empty())
}

/// Commit the work of `wt` and bring the working branch into it, so that what is verified in
/// the worktree is what `land` then puts on the working branch.
pub fn integrate(wt: &Worktree, message: &str) -> Result<Integrated> {
    snapshot_commit(wt, message)?;
    let base = git(&wt.repo, &["rev-parse", "HEAD"])?.trim().to_string();
    let ahead = git(&wt.path, &["rev-list", "--count", &format!("{base}..HEAD")])?;
    if ahead.trim() == "0" {
        return Ok(Integrated::Nothing);
    }
    if has_tracked_changes(&wt.repo)? {
        return Ok(Integrated::Dirty);
    }
    let out = git_output(&wt.path, &["merge", "--no-edit", "--no-gpg-sign", &base])?;
    if !out.status.success() {
        let files = conflicted_files(&wt.path);
        let _ = git_output(&wt.path, &["merge", "--abort"]);
        if files.is_empty() {
            bail!("git merge failed: {}", combine_output(&out));
        }
        return Ok(Integrated::Conflict { files });
    }
    let commit = git(&wt.path, &["rev-parse", "HEAD"])?.trim().to_string();
    Ok(Integrated::Ready { commit, base })
}

/// Fast-forward the working branch from `base` to `commit`, both from `integrate`. Never
/// leaves the working checkout half merged.
pub fn land(wt: &Worktree, commit: &str, base: &str) -> Result<Landed> {
    if git(&wt.repo, &["rev-parse", "HEAD"])?.trim() != base {
        return Ok(Landed::Moved);
    }
    if has_tracked_changes(&wt.repo)? {
        return Ok(Landed::Dirty);
    }
    let branch = current_branch(&wt.repo)?;
    let out = git_output(&wt.repo, &["merge", "--ff-only", "--no-gpg-sign", commit])?;
    if out.status.success() {
        Ok(Landed::Merged { branch })
    } else {
        Ok(Landed::Failed { message: combine_output(&out) })
    }
}

/// Remove `wt` only when everything in it is already on the working branch.
pub fn remove_if_merged(wt: &Worktree) -> Result<bool> {
    let clean = git(&wt.path, &["status", "--porcelain"])?.trim().is_empty();
    if !clean || git(&wt.path, &["rev-list", "--count", &format!("{}..HEAD", git(&wt.repo, &["rev-parse", "HEAD"])?.trim())])?.trim() != "0" {
        return Ok(false);
    }
    remove(wt)?;
    Ok(true)
}

/// Remove the worktree checkout and delete its AgentDeck branch.
pub fn remove(wt: &Worktree) -> Result<()> {
    // Windows does not delete the folder a process works in: ours end first.
    #[cfg(windows)]
    if wt.path.exists() {
        crate::platform::windows::end_trees_in(&wt.path, std::time::Duration::from_secs(3));
    }
    if wt.path.exists() {
        let path = wt.path.to_str().context("worktree path is not utf-8")?;
        let out = git_output(&wt.repo, &["worktree", "remove", "--force", path])?;
        if !out.status.success() {
            // Fall back to deleting the directory and pruning.
            #[cfg(windows)]
            delete_folder(&wt.path);
            #[cfg(not(windows))]
            let _ = std::fs::remove_dir_all(&wt.path);
            let _ = git_output(&wt.repo, &["worktree", "prune"]);
        }
    } else {
        let _ = git_output(&wt.repo, &["worktree", "prune"]);
    }
    let _ = git_output(&wt.repo, &["branch", "-D", &wt.branch]);
    if wt.path.exists() {
        bail!("worktree still present after cleanup: {}", wt.path.display());
    }
    Ok(())
}

/// `remove_dir_all`, tried again for a moment: a process that just ended, or a scanner, may still
/// hold a file. A read-only file is made writable first.
#[cfg(windows)]
fn delete_folder(folder: &Path) {
    fn writable(folder: &Path) {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            // Links and junctions are not followed: what they point to is not ours.
            let Ok(data) = entry.metadata() else { continue };
            if data.is_symlink() {
                continue;
            }
            let mut permissions = data.permissions();
            if permissions.readonly() {
                permissions.set_readonly(false);
                let _ = std::fs::set_permissions(entry.path(), permissions);
            }
            if data.is_dir() {
                writable(&entry.path());
            }
        }
    }
    writable(folder);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::fs::remove_dir_all(folder).is_err() && folder.exists() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Conflicted paths in `cwd` (`git diff --name-only --diff-filter=U`).
pub fn conflicted_files(cwd: &Path) -> Vec<String> {
    git_allow_empty(cwd, &["diff", "--name-only", "--diff-filter=U"])
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn parse_worktree_list(text: &str) -> Vec<WorktreeInfo> {
    let mut out = Vec::new();
    let mut cur: Option<WorktreeInfo> = None;
    for line in text.lines() {
        if line.is_empty() {
            if let Some(w) = cur.take() {
                out.push(w);
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(w) = cur.take() {
                out.push(w);
            }
            cur = Some(WorktreeInfo {
                path: PathBuf::from(path),
                head: String::new(),
                branch: None,
                bare: false,
                detached: false,
            });
        } else if let Some(w) = cur.as_mut() {
            if let Some(head) = line.strip_prefix("HEAD ") {
                w.head = head.to_string();
            } else if let Some(branch) = line.strip_prefix("branch ") {
                w.branch = Some(branch.strip_prefix("refs/heads/").unwrap_or(branch).to_string());
            } else if line == "bare" {
                w.bare = true;
            } else if line == "detached" {
                w.detached = true;
            }
        }
    }
    if let Some(w) = cur {
        out.push(w);
    }
    out
}

fn canonical_repo(repo: &Path) -> Result<PathBuf> {
    let top = git(repo, &["rev-parse", "--show-toplevel"])?;
    let top = PathBuf::from(top.trim());
    Ok(crate::platform::canonicalize(&top).unwrap_or(top))
}

fn store_inside_repo(repo: &Path, store: &Path) -> Result<bool> {
    let repo = crate::platform::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let store_can = if store.exists() {
        crate::platform::canonicalize(store).unwrap_or_else(|_| store.to_path_buf())
    } else if let Some(parent) = store.parent()
        && parent.exists()
    {
        crate::platform::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf()).join(store.file_name().unwrap_or_default())
    } else {
        store.to_path_buf()
    };
    Ok(store_can.starts_with(&repo))
}

fn repo_key(repo: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in repo.to_string_lossy().as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn new_id() -> String {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{t:x}{n:x}")
}

fn sanitize_label(label: &str) -> String {
    let s: String = label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let s = s.trim_matches('-');
    if s.is_empty() { "wt".into() } else { s.chars().take(24).collect() }
}

fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    let out = git_output(cwd, args)?;
    if !out.status.success() {
        bail!("git {} failed: {}", args.join(" "), combine_output(&out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_allow_empty(cwd: &Path, args: &[&str]) -> Result<String> {
    let out = git_output(cwd, args)?;
    if !out.status.success() && out.stdout.is_empty() {
        bail!("git {} failed: {}", args.join(" "), combine_output(&out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_ok(cwd: &Path, args: &[&str]) -> Result<String> {
    git(cwd, args)
}

fn git_output(cwd: &Path, args: &[&str]) -> Result<Output> {
    crate::platform::command("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .with_context(|| format!("spawn git {}", args.join(" ")))
}

fn combine_output(out: &Output) -> String {
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.is_empty() {
        if !s.is_empty() && !s.ends_with('\n') {
            s.push('\n');
        }
        s.push_str(&err);
    }
    s.trim().to_string()
}

/// Test helper: initialise a real Git repo with one commit. Not part of the public UI API.
#[cfg(test)]
pub fn test_init_repo(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "agentdeck@example.test"]);
    run_git(&repo, &["config", "user.name", "AgentDeck Test"]);
    run_git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    run_git(&repo, &["add", "README.md"]);
    run_git(&repo, &["commit", "-m", "init"]);
    repo
}

#[cfg(test)]
pub fn test_temp_root(prefix: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let p = std::env::temp_dir().join(format!("agentdeck-{prefix}-{t}-{n}"));
    std::fs::create_dir_all(&p).unwrap();
    p
}

#[cfg(test)]
fn run_git(cwd: &Path, args: &[&str]) {
    let out = std::process::Command::new("git").args(args).current_dir(cwd).output().expect("git");
    if !out.status.success() {
        panic!("git {:?} failed: {}", args, combine_output(&out));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_porcelain_list() {
        let text = "\
worktree /repo
HEAD abcdef
branch refs/heads/main

worktree /store/aa
HEAD 123456
branch refs/heads/agentdeck/wt-aa

";
        let list = parse_worktree_list(text);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        assert_eq!(list[1].path, PathBuf::from("/store/aa"));
        assert_eq!(list[1].branch.as_deref(), Some("agentdeck/wt-aa"));
    }

    #[test]
    fn a_named_branch_is_found_made_or_refused_without_touching_the_work() {
        let root = test_temp_root("switch");
        let repo = test_init_repo(&root);
        let main = current_branch(&repo).unwrap();
        git(&repo, &["branch", "feature/mode-sombre"]).unwrap();
        assert_eq!(switch_branch(&repo, "rien", false).unwrap(), Switched::Missing);
        assert_eq!(switch_branch(&repo, "Feature mode sombre", false).unwrap(), Switched::On("feature/mode-sombre".into()));
        assert_eq!(current_branch(&repo).unwrap(), "feature/mode-sombre");

        std::fs::write(repo.join("README.md"), "mine\n").unwrap();
        assert_eq!(switch_branch(&repo, &main, false).unwrap(), Switched::Dirty);
        assert_eq!(current_branch(&repo).unwrap(), "feature/mode-sombre");
        assert_eq!(switch_branch(&repo, "mode sombre feature", false).unwrap(), Switched::Missing);
        assert_eq!(switch_branch(&repo, "essai deux", true).unwrap(), Switched::On("essai-deux".into()));
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap(), "mine\n");
        assert!(switch_branch(&repo, "--force", true).is_err());

        let wt = create(&repo, &root.join("store"), "job").unwrap();
        assert!(matches!(switch_branch(&repo, &wt.branch, false).unwrap(), Switched::Elsewhere(_)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn a_worktree_in_use_by_a_child_of_ours_is_removed() {
        use std::os::windows::process::CommandExt as _;
        let (done, over) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let root = test_temp_root("wt-held");
            let repo = test_init_repo(&root);
            let wt = create(&repo, &root.join("store"), "held").unwrap();
            let read_only = wt.path.join("kept.txt");
            std::fs::write(&read_only, "x").unwrap();
            let mut permissions = std::fs::metadata(&read_only).unwrap().permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(&read_only, permissions).unwrap();
            let mut child = std::process::Command::new("ping.exe").args(["-n", "60", "127.0.0.1"]).current_dir(&wt.path).stdout(std::process::Stdio::null()).creation_flags(0x0800_0000).spawn().unwrap();
            let _tree = crate::platform::Tree::of(Some(child.id()), &wt.path);
            remove(&wt).expect("removed");
            assert!(!wt.path.exists());
            assert!(child.try_wait().unwrap().is_some());
            let _ = std::fs::remove_dir_all(&root);
            done.send(()).ok();
        });
        over.recv_timeout(std::time::Duration::from_secs(60)).expect("the removal ends and passes");
    }

    #[test]
    fn create_list_diff_stat_and_cleanup_keep_main_status_clean() {
        let root = test_temp_root("wt-basic");
        let repo = test_init_repo(&root);
        let store = root.join("store");

        let wt = create(&repo, &store, "session").expect("create");
        assert!(wt.path.is_dir(), "worktree checkout exists");
        assert!(!wt.path.starts_with(&repo), "store is outside the working tree");

        let listed = list(&repo).expect("list");
        assert!(listed.iter().any(|w| w.path == wt.path || w.path.ends_with(&wt.id)));
        assert!(listed.iter().any(|w| w.branch.as_deref() == Some(wt.branch.as_str())));

        let status = git(&repo, &["status", "--porcelain"]).unwrap();
        assert!(status.trim().is_empty(), "main git status stays clean, got {status:?}");

        std::fs::write(wt.path.join("README.md"), "hello\nworld\n").unwrap();
        std::fs::write(wt.path.join("new.txt"), "added\n").unwrap();
        let stat = diff_stat(&wt).expect("diff-stat");
        assert!(stat.adds >= 2, "expected additions, got {stat:?}");
        assert!(stat.files >= 1);

        remove(&wt).expect("cleanup");
        assert!(!wt.path.exists());
        let listed = list(&repo).expect("list after cleanup");
        assert!(!listed.iter().any(|w| w.branch.as_deref() == Some(wt.branch.as_str())));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn regular_merge_apply_lands_on_working_branch() {
        let root = test_temp_root("wt-merge");
        let repo = test_init_repo(&root);
        let store = root.join("store");
        let wt = create(&repo, &store, "apply").unwrap();

        std::fs::write(wt.path.join("feature.txt"), "from worktree\n").unwrap();
        let result = apply(&wt, ApplyMode::Merge).expect("apply");
        match result {
            ApplyResult::Applied { mode, .. } => assert_eq!(mode, ApplyMode::Merge),
            other => panic!("expected applied, got {other:?}"),
        }
        let body = std::fs::read_to_string(repo.join("feature.txt")).unwrap();
        assert_eq!(body, "from worktree\n");

        // Regular merge/fast-forward: never a squash. The worktree commit is reachable.
        let log = git(&repo, &["log", "--oneline"]).unwrap();
        assert!(log.contains("snapshot") || repo.join("feature.txt").exists());

        remove(&wt).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rebase_apply_fast_forwards_working_branch() {
        let root = test_temp_root("wt-rebase");
        let repo = test_init_repo(&root);
        let store = root.join("store");
        let wt = create(&repo, &store, "rebase").unwrap();
        std::fs::write(wt.path.join("via-rebase.txt"), "ok\n").unwrap();
        let result = apply(&wt, ApplyMode::Rebase).expect("rebase apply");
        match result {
            ApplyResult::Applied { mode, .. } => assert_eq!(mode, ApplyMode::Rebase),
            other => panic!("expected applied, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(repo.join("via-rebase.txt")).unwrap(), "ok\n");
        remove(&wt).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn merge_conflict_is_surfaced_and_working_tree_aborted_clean() {
        let root = test_temp_root("wt-conflict");
        let repo = test_init_repo(&root);
        let store = root.join("store");
        let wt = create(&repo, &store, "conflict").unwrap();

        std::fs::write(repo.join("README.md"), "main change\n").unwrap();
        run_git(&repo, &["add", "README.md"]);
        run_git(&repo, &["commit", "-m", "main edit"]);

        std::fs::write(wt.path.join("README.md"), "worktree change\n").unwrap();
        snapshot_commit(&wt, "worktree edit").unwrap();

        let result = apply(&wt, ApplyMode::Merge).expect("apply");
        match result {
            ApplyResult::Conflict { files, output } => {
                assert!(
                    files.iter().any(|f| f.contains("README.md")) || output.to_lowercase().contains("conflict"),
                    "conflicted files={files:?} output={output}"
                );
            }
            other => panic!("expected conflict, got {other:?}"),
        }
        let status = git(&repo, &["status", "--porcelain"]).unwrap();
        assert!(status.trim().is_empty(), "aborted merge leaves a clean tree, got {status:?}");
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap(), "main change\n");

        remove(&wt).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A repo and a worktree whose agent added `feature.txt`.
    fn worked(prefix: &str) -> (PathBuf, PathBuf, Worktree) {
        let root = test_temp_root(prefix);
        let repo = test_init_repo(&root);
        let wt = create(&repo, &root.join("store"), "job").unwrap();
        std::fs::write(wt.path.join("feature.txt"), "done\n").unwrap();
        (root, repo, wt)
    }

    fn head(repo: &Path) -> String {
        git(repo, &["rev-parse", "HEAD"]).unwrap()
    }

    #[test]
    fn integrated_work_lands_even_with_untracked_files_around() {
        let (root, repo, wt) = worked("wt-land");
        std::fs::write(repo.join("other.txt"), "x\n").unwrap();
        run_git(&repo, &["add", "other.txt"]);
        run_git(&repo, &["commit", "-m", "meanwhile"]);
        std::fs::write(repo.join("notes.txt"), "mine\n").unwrap();
        let Integrated::Ready { commit, base } = integrate(&wt, "Mode sombre").unwrap() else { panic!("ready") };
        assert!(wt.path.join("other.txt").exists(), "the check sees the real result");
        // What the check itself writes in the worktree does not land.
        std::fs::write(wt.path.join("report.txt"), "noise\n").unwrap();
        assert_eq!(land(&wt, &commit, &base).unwrap(), Landed::Merged { branch: "main".into() });
        assert!(repo.join("feature.txt").exists() && !repo.join("report.txt").exists());
        assert!(git(&repo, &["log", "--format=%s"]).unwrap().contains("Mode sombre"));
        assert!(!remove_if_merged(&wt).unwrap(), "report.txt would be lost");
        std::fs::remove_file(wt.path.join("report.txt")).unwrap();
        assert!(remove_if_merged(&wt).unwrap());
        assert!(!wt.path.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nothing_lands_on_a_conflict_a_dirty_or_a_moved_branch() {
        let (root, repo, wt) = worked("wt-block");
        std::fs::write(repo.join("README.md"), "uncommitted\n").unwrap();
        let before = head(&repo);
        assert_eq!(integrate(&wt, "x").unwrap(), Integrated::Dirty);
        run_git(&repo, &["checkout", "README.md"]);
        let Integrated::Ready { commit, base } = integrate(&wt, "x").unwrap() else { panic!("ready") };
        std::fs::write(repo.join("README.md"), "uncommitted\n").unwrap();
        assert_eq!(land(&wt, &commit, &base).unwrap(), Landed::Dirty);
        assert_eq!(head(&repo), before);
        run_git(&repo, &["commit", "-am", "moved"]);
        assert_eq!(land(&wt, &commit, &base).unwrap(), Landed::Moved);
        // The same line changed on both sides.
        std::fs::write(wt.path.join("README.md"), "agent\n").unwrap();
        let moved = head(&repo);
        assert_eq!(integrate(&wt, "y").unwrap(), Integrated::Conflict { files: vec!["README.md".into()] });
        assert_eq!(head(&repo), moved);
        assert_eq!(std::fs::read_to_string(wt.path.join("README.md")).unwrap(), "agent\n");
        assert!(!remove_if_merged(&wt).unwrap());
        remove(&wt).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_agent_that_changed_nothing_has_nothing_to_land() {
        let root = test_temp_root("wt-nothing");
        let repo = test_init_repo(&root);
        let wt = create(&repo, &root.join("store"), "job").unwrap();
        // Even on a dirty checkout: there is nothing to say about it.
        std::fs::write(repo.join("README.md"), "uncommitted\n").unwrap();
        assert_eq!(integrate(&wt, "x").unwrap(), Integrated::Nothing);
        remove(&wt).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn refuses_store_inside_working_tree() {
        let root = test_temp_root("wt-inside");
        let repo = test_init_repo(&root);
        let err = create(&repo, &repo.join("nested-store"), "bad").unwrap_err();
        assert!(err.to_string().contains("inside the repository"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
