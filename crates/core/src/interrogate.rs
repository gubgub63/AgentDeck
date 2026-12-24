//! Fresh-session diff audit prompt (`Interrogate`).
//!
//! The review prompt is 100% visible and editable. Nothing is injected into the
//! CLI beyond what the user sees in the composer and chooses to send.

use std::path::Path;

use anyhow::Result;

use crate::worktree;

/// Soft cap on the unified-diff excerpt placed in the composer.
pub const MAX_DIFF_EXCERPT_BYTES: usize = 12_000;
/// Soft cap on the `--stat` block.
pub const MAX_STAT_BYTES: usize = 4_000;

/// Build the review prompt from `git diff --stat` and a unified diff.
///
/// Empty diffs produce a short visible note. Large diffs are truncated with a
/// remaining-byte count so the composer stays usable.
pub fn build_audit_prompt(stat: &str, unified: &str) -> String {
    let stat = stat.trim();
    let unified = unified.trim();
    if stat.is_empty() && unified.is_empty() {
        return "Audit the current working tree.\n\n\
There is no diff to review: `git diff --stat` and the unified diff are both empty. \
If you expected changes, say so and stop.\n"
            .to_string();
    }

    let stat_block = truncate_block(stat, MAX_STAT_BYTES);
    let diff_block = truncate_block(unified, MAX_DIFF_EXCERPT_BYTES);

    let mut out = String::new();
    out.push_str("Audit this diff in a fresh session. Review for bugs, regressions, missing tests, and unintended changes. Do not modify files unless I ask.\n\n");
    out.push_str("git diff --stat\n");
    out.push_str("```\n");
    if stat_block.is_empty() {
        out.push_str("(empty)\n");
    } else {
        out.push_str(&stat_block);
        if !stat_block.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("```\n\n");
    out.push_str("Unified diff\n");
    out.push_str("```diff\n");
    if diff_block.is_empty() {
        out.push_str("(empty)\n");
    } else {
        out.push_str(&diff_block);
        if !diff_block.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("```\n");
    out
}

/// Collect `--stat` and unified diff for `cwd` against `HEAD` (or `base`) and build the prompt.
pub fn audit_prompt_for(cwd: &Path, base: &str) -> Result<String> {
    let stat = worktree::diff_stat_at(cwd, base)?;
    let unified = worktree::unified_diff(cwd, base)?;
    let stat_text = if stat.summary.trim().is_empty() {
        if stat.files == 0 {
            String::new()
        } else {
            format!("{} files, {}", stat.files, stat.pill())
        }
    } else {
        stat.summary
    };
    Ok(build_audit_prompt(&stat_text, &unified))
}

pub(crate) fn truncate_block(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let remaining = text.len() - end;
    format!("{}\n… truncated, {remaining} more bytes not shown. Ask if you need the rest.", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::{self, test_init_repo, test_temp_root};

    #[test]
    fn empty_diff_is_handled_cleanly() {
        let prompt = build_audit_prompt("", "");
        assert!(prompt.contains("no diff"));
        assert!(!prompt.contains("```diff"));
        let prompt = build_audit_prompt("   ", "\n");
        assert!(prompt.to_lowercase().contains("no diff") || prompt.contains("empty"));
    }

    #[test]
    fn prompt_includes_stat_and_unified_excerpt() {
        let prompt = build_audit_prompt(" README.md | 2 +-\n 1 file changed", "diff --git a/README.md b/README.md\n+hi\n");
        assert!(prompt.contains("git diff --stat"));
        assert!(prompt.contains("README.md | 2 +-"));
        assert!(prompt.contains("```diff"));
        assert!(prompt.contains("+hi"));
        assert!(prompt.contains("Do not modify files unless I ask"));
    }

    #[test]
    fn large_diff_is_truncated_with_remainder() {
        let huge = "x".repeat(MAX_DIFF_EXCERPT_BYTES + 250);
        let prompt = build_audit_prompt("file | 1 +", &huge);
        assert!(prompt.contains("truncated"));
        assert!(prompt.contains("more bytes not shown"));
        assert!(prompt.len() < huge.len() + 800);
        assert!(!prompt.contains(&huge), "full large diff must not be inlined");
    }

    #[test]
    fn real_repo_empty_and_changed_prompts() {
        let root = test_temp_root("audit");
        let repo = test_init_repo(&root);
        let empty = audit_prompt_for(&repo, "HEAD").unwrap();
        assert!(empty.to_lowercase().contains("no diff"));

        std::fs::write(repo.join("README.md"), "hello\nchanged\n").unwrap();
        let prompt = audit_prompt_for(&repo, "HEAD").unwrap();
        assert!(prompt.contains("git diff --stat"));
        assert!(prompt.contains("README.md"));
        let _ = worktree::current_branch(&repo);
        let _ = std::fs::remove_dir_all(&root);
    }
}
