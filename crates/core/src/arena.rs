//! Dual-worktree Arena lifecycle: two isolated checkouts from the same `HEAD`,
//! winner adoption via regular merge/rebase, loser (and winner) cleanup.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::cli::ArenaSlot;
use crate::worktree::{self, ApplyMode, ApplyResult, DiffStat, Worktree};

/// Which column the user kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Winner {
    A,
    B,
}

impl Winner {
    pub fn index(self) -> usize {
        match self {
            Winner::A => 0,
            Winner::B => 1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Winner::A => "A",
            Winner::B => "B",
        }
    }
}

/// Live Arena: one verbatim prompt, two slots, two worktrees from the same HEAD.
#[derive(Debug, Clone)]
pub struct ArenaRun {
    pub repo: PathBuf,
    pub store: PathBuf,
    /// Exact prompt both sessions receive. Never rewritten.
    pub prompt: String,
    pub slots: [ArenaSlot; 2],
    pub worktrees: [Worktree; 2],
    pub apply_mode: ApplyMode,
}

impl ArenaRun {
    /// Create two isolated worktrees from current `HEAD`. Does not start CLIs.
    pub fn start(repo: &Path, store: &Path, prompt: impl Into<String>, slots: [ArenaSlot; 2]) -> Result<Self> {
        let a = worktree::create(repo, store, "arena-a").context("arena worktree A")?;
        let b = match worktree::create(repo, store, "arena-b") {
            Ok(b) => b,
            Err(e) => {
                let _ = worktree::remove(&a);
                return Err(e).context("arena worktree B");
            }
        };
        Ok(Self {
            repo: a.repo.clone(),
            store: store.to_path_buf(),
            prompt: prompt.into(),
            slots,
            worktrees: [a, b],
            apply_mode: ApplyMode::Merge,
        })
    }

    pub fn worktree(&self, winner: Winner) -> &Worktree {
        &self.worktrees[winner.index()]
    }

    pub fn diff_stats(&self) -> Result<[DiffStat; 2]> {
        Ok([worktree::diff_stat(&self.worktrees[0])?, worktree::diff_stat(&self.worktrees[1])?])
    }

    /// Apply the winner onto the working branch, then remove both worktrees.
    ///
    /// On conflict or apply failure both worktrees are kept so the user can retry.
    pub fn keep_winner(&self, winner: Winner) -> Result<ApplyResult> {
        let result = worktree::apply(self.worktree(winner), self.apply_mode)?;
        if matches!(result, ApplyResult::Applied { .. }) {
            self.cleanup_both()?;
        }
        Ok(result)
    }

    /// Drop both worktrees without applying either.
    pub fn cleanup_both(&self) -> Result<()> {
        let mut err = None;
        for wt in &self.worktrees {
            if let Err(e) = worktree::remove(wt) {
                err = Some(e);
            }
        }
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::default_arena_slots;
    use crate::worktree::{self, test_init_repo, test_temp_root};
    use crate::AgentKind;

    #[test]
    fn dual_worktree_lifecycle_and_winner_adoption() {
        let root = test_temp_root("arena");
        let repo = test_init_repo(&root);
        let store = root.join("store");
        let slots = default_arena_slots(Some(AgentKind::Claude), &[AgentKind::Claude]);
        let prompt = "compare two approaches to parsing".to_string();

        let run = ArenaRun::start(&repo, &store, prompt.clone(), slots).expect("start arena");
        assert_eq!(run.prompt, prompt, "prompt stays verbatim");
        assert_eq!(run.worktrees[0].base, run.worktrees[1].base);
        assert_ne!(run.worktrees[0].path, run.worktrees[1].path);
        assert!(run.worktrees[0].path.is_dir() && run.worktrees[1].path.is_dir());

        let listed = worktree::list(&repo).unwrap();
        assert!(listed.iter().any(|w| w.branch.as_deref() == Some(run.worktrees[0].branch.as_str())));
        assert!(listed.iter().any(|w| w.branch.as_deref() == Some(run.worktrees[1].branch.as_str())));

        let status = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(status.stdout.is_empty(), "main status stays clean during arena");

        std::fs::write(run.worktrees[0].path.join("from-a.txt"), "winner\n").unwrap();
        std::fs::write(run.worktrees[1].path.join("from-b.txt"), "loser\n").unwrap();
        let stats = run.diff_stats().unwrap();
        assert!(stats[0].adds >= 1 && stats[1].adds >= 1);

        let result = run.keep_winner(Winner::A).expect("keep A");
        match result {
            ApplyResult::Applied { .. } => {}
            other => panic!("expected applied, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(repo.join("from-a.txt")).unwrap(), "winner\n");
        assert!(!repo.join("from-b.txt").exists(), "loser files are not applied");
        assert!(!run.worktrees[0].path.exists());
        assert!(!run.worktrees[1].path.exists());

        let listed = worktree::list(&repo).unwrap();
        assert!(!listed.iter().any(|w| w.branch.as_deref() == Some(run.worktrees[0].branch.as_str())));
        assert!(!listed.iter().any(|w| w.branch.as_deref() == Some(run.worktrees[1].branch.as_str())));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn keep_winner_b_cleans_up_a() {
        let root = test_temp_root("arena-b");
        let repo = test_init_repo(&root);
        let store = root.join("store");
        let slots = default_arena_slots(Some(AgentKind::Codex), &[AgentKind::Codex]);
        let run = ArenaRun::start(&repo, &store, "only codex", slots).unwrap();
        std::fs::write(run.worktrees[1].path.join("b.txt"), "b\n").unwrap();
        let result = run.keep_winner(Winner::B).unwrap();
        assert!(matches!(result, ApplyResult::Applied { .. }));
        assert!(repo.join("b.txt").exists());
        assert!(!run.worktrees[0].path.exists() && !run.worktrees[1].path.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn conflict_keeps_both_worktrees() {
        let root = test_temp_root("arena-conflict");
        let repo = test_init_repo(&root);
        let store = root.join("store");
        let slots = default_arena_slots(None, &[AgentKind::Claude]);
        let run = ArenaRun::start(&repo, &store, "conflict", slots).unwrap();

        std::fs::write(repo.join("README.md"), "main\n").unwrap();
        for args in [&["add", "README.md"][..], &["commit", "-m", "main"][..]] {
            let out = std::process::Command::new("git").args(args).current_dir(&repo).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
        std::fs::write(run.worktrees[0].path.join("README.md"), "arena-a\n").unwrap();

        let result = run.keep_winner(Winner::A).unwrap();
        assert!(matches!(result, ApplyResult::Conflict { .. }), "{result:?}");
        assert!(run.worktrees[0].path.exists() && run.worktrees[1].path.exists());

        run.cleanup_both().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }
}
