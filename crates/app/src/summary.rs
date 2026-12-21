//! Per-session change summary: which files a session touched and by how many lines.
//!
//! The baseline is a [`Checkpoint`] taken when the session's first user turn is sent;
//! the end state is a fresh checkpoint. Comparing the two trees ignores whatever was
//! already dirty before the session and never touches `HEAD`, the index or the stash.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use agentdeck_store::{ChangeKind, FileChange, SessionSummary};

use crate::checkpoint::{self, Checkpoint};
use crate::session;

/// Longest recap line kept in the store.
const RECAP_MAX: usize = 140;

/// Compare `baseline` with the working tree now. `None` when `cwd` is not a git repo or
/// git fails, so the UI can tell "unavailable" from "no changes".
pub fn compute(cwd: &Path, baseline: &Checkpoint, last_reply: Option<&str>) -> Option<SessionSummary> {
    let now = checkpoint::capture(cwd)?;
    let status = git(cwd, &["diff", "--no-renames", "--name-status", &baseline.tree, &now.tree])?;
    let numstat = git(cwd, &["diff", "--no-renames", "--numstat", &baseline.tree, &now.tree])?;
    let files = build_files(&parse_name_status(&status), &parse_numstat(&numstat));
    let recap = recap(&files, last_reply);
    Some(SessionSummary { files, recap })
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(["-c", "core.quotepath=false"]).args(args).current_dir(cwd).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `git diff --name-status` lines: `M\tpath`, `A\tpath`, `D\tpath`.
pub fn parse_name_status(text: &str) -> Vec<(String, ChangeKind)> {
    text.lines()
        .filter_map(|line| {
            let (code, path) = line.split_once('\t')?;
            let kind = match code.chars().next()? {
                'A' => ChangeKind::Added,
                'D' => ChangeKind::Deleted,
                _ => ChangeKind::Modified,
            };
            (!path.is_empty()).then(|| (path.to_string(), kind))
        })
        .collect()
}

/// `git diff --numstat` lines: `adds\tdels\tpath`, with `-` for binary files.
pub fn parse_numstat(text: &str) -> HashMap<String, (Option<u32>, Option<u32>)> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let adds = parts.next()?.parse().ok();
            let dels = parts.next()?.parse().ok();
            Some((parts.next()?.to_string(), (adds, dels)))
        })
        .collect()
}

/// Join kinds and counts, sorted by path. A file git gave no count for keeps `None`.
pub fn build_files(
    kinds: &[(String, ChangeKind)],
    counts: &HashMap<String, (Option<u32>, Option<u32>)>,
) -> Vec<FileChange> {
    let mut files: Vec<FileChange> = kinds
        .iter()
        .map(|(path, kind)| {
            let (adds, dels) = counts.get(path).copied().unwrap_or((None, None));
            FileChange { path: path.clone(), kind: *kind, adds, dels }
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// Total added and removed lines (files without a count add nothing).
pub fn totals(files: &[FileChange]) -> (u32, u32) {
    files.iter().fold((0, 0), |(a, d), f| (a + f.adds.unwrap_or(0), d + f.dels.unwrap_or(0)))
}

/// One line on what was done: the agent's last reply when there is one, else the counts.
pub fn recap(files: &[FileChange], last_reply: Option<&str>) -> String {
    if let Some(reply) = last_reply.map(|r| session::one_line(r, RECAP_MAX)).filter(|r| !r.is_empty()) {
        return reply;
    }
    if files.is_empty() {
        return "No file changes.".into();
    }
    let (adds, dels) = totals(files);
    let n = files.len();
    format!("{n} file{} changed, +{adds} -{dels}.", if n == 1 { "" } else { "s" })
}

/// Rows shown in the history table before "+N more".
pub const MAX_ROWS: usize = 6;

/// Single-letter badge, same letters as the Changes drawer.
pub fn kind_badge(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "A",
        ChangeKind::Modified => "M",
        ChangeKind::Deleted => "D",
    }
}

/// The first `max` files and how many were left out.
pub fn visible_rows(files: &[FileChange], max: usize) -> (&[FileChange], usize) {
    let shown = files.len().min(max);
    (&files[..shown], files.len() - shown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::{init_temp_repo, run};
    use std::fs;

    #[test]
    fn long_file_lists_are_cut_with_a_remainder() {
        let files: Vec<FileChange> =
            (0..9).map(|i| change(&format!("f{i}.rs"), ChangeKind::Modified, Some(1), Some(0))).collect();
        let (shown, hidden) = visible_rows(&files, MAX_ROWS);
        assert_eq!((shown.len(), hidden), (MAX_ROWS, 3));
        let (shown, hidden) = visible_rows(&files[..2], MAX_ROWS);
        assert_eq!((shown.len(), hidden), (2, 0));
        assert_eq!(visible_rows(&[], MAX_ROWS).1, 0);
        assert_eq!(kind_badge(ChangeKind::Added), "A");
        assert_eq!(kind_badge(ChangeKind::Deleted), "D");
    }

    fn change(path: &str, kind: ChangeKind, adds: Option<u32>, dels: Option<u32>) -> FileChange {
        FileChange { path: path.into(), kind, adds, dels }
    }

    #[test]
    fn parses_name_status_kinds() {
        let got = parse_name_status("M\tsrc/a.rs\nA\tnew.rs\nD\told.rs\nbogus\n");
        assert_eq!(
            got,
            vec![
                ("src/a.rs".to_string(), ChangeKind::Modified),
                ("new.rs".to_string(), ChangeKind::Added),
                ("old.rs".to_string(), ChangeKind::Deleted),
            ]
        );
    }

    #[test]
    fn parses_numstat_with_binary_files() {
        let got = parse_numstat("3\t1\tsrc/a.rs\n-\t-\timg.png\n");
        assert_eq!(got["src/a.rs"], (Some(3), Some(1)));
        assert_eq!(got["img.png"], (None, None));
    }

    #[test]
    fn build_files_sorts_and_keeps_missing_counts_unknown() {
        let kinds = vec![("b.rs".to_string(), ChangeKind::Added), ("a.rs".to_string(), ChangeKind::Modified)];
        let counts = parse_numstat("2\t0\tb.rs\n");
        let files = build_files(&kinds, &counts);
        assert_eq!(files[0], change("a.rs", ChangeKind::Modified, None, None));
        assert_eq!(files[1], change("b.rs", ChangeKind::Added, Some(2), Some(0)));
        assert_eq!(totals(&files), (2, 0));
    }

    #[test]
    fn recap_prefers_reply_then_counts() {
        let files = vec![change("a.rs", ChangeKind::Modified, Some(4), Some(1))];
        assert_eq!(recap(&files, Some("  Fixed\nthe bug  ")), "Fixed the bug");
        assert_eq!(recap(&files, Some("   ")), "1 file changed, +4 -1.");
        assert_eq!(recap(&[], None), "No file changes.");
        let two = vec![files[0].clone(), change("b.rs", ChangeKind::Added, None, None)];
        assert_eq!(recap(&two, None), "2 files changed, +4 -1.");
    }

    #[test]
    fn recap_truncates_long_replies() {
        let long = "x".repeat(500);
        assert_eq!(recap(&[], Some(&long)).chars().count(), RECAP_MAX + 1);
    }

    #[test]
    fn compute_diffs_against_baseline_only() {
        let dir = init_temp_repo();
        fs::write(dir.join("keep.rs"), "a\n").unwrap();
        fs::write(dir.join("gone.rs"), "x\ny\n").unwrap();
        run(&dir, &["add", "."]);
        run(&dir, &["commit", "-m", "init"]);
        // Dirty before the session: must not show up.
        fs::write(dir.join("keep.rs"), "a\nb\n").unwrap();
        let base = checkpoint::capture(&dir).unwrap();

        let none = compute(&dir, &base, None).unwrap();
        assert!(none.files.is_empty());
        assert_eq!(none.recap, "No file changes.");

        fs::write(dir.join("keep.rs"), "a\nb\nc\nd\n").unwrap();
        fs::write(dir.join("new.rs"), "1\n2\n3\n").unwrap();
        fs::remove_file(dir.join("gone.rs")).unwrap();
        let s = compute(&dir, &base, Some("Done.")).unwrap();
        assert_eq!(
            s.files,
            vec![
                change("gone.rs", ChangeKind::Deleted, Some(0), Some(2)),
                change("keep.rs", ChangeKind::Modified, Some(2), Some(0)),
                change("new.rs", ChangeKind::Added, Some(3), Some(0)),
            ]
        );
        assert_eq!(s.recap, "Done.");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compute_is_none_outside_git() {
        let dir = std::env::temp_dir().join(format!("agentdeck-summary-nogit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let base = Checkpoint { tree: "deadbeef".into(), head: String::new() };
        assert!(compute(&dir, &base, None).is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
