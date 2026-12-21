//! Arena lifecycle: two or three isolated checkouts from the same `HEAD`,
//! winner adoption via regular merge/rebase, then cleanup of every candidate.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::cli::ArenaSlot;
use crate::worktree::{self, ApplyMode, ApplyResult, DiffStat, Worktree};

/// Which candidate the user kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Winner {
    A,
    B,
    C,
}

impl Winner {
    pub fn index(self) -> usize {
        match self {
            Winner::A => 0,
            Winner::B => 1,
            Winner::C => 2,
        }
    }

    pub fn from_index(ix: usize) -> Option<Self> {
        match ix {
            0 => Some(Winner::A),
            1 => Some(Winner::B),
            2 => Some(Winner::C),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Winner::A => "A",
            Winner::B => "B",
            Winner::C => "C",
        }
    }
}

/// Live Arena: one verbatim prompt, 2 or 3 slots, matching worktrees from the same HEAD.
#[derive(Debug, Clone)]
pub struct ArenaRun {
    pub repo: PathBuf,
    pub store: PathBuf,
    /// Exact prompt every session receives. Never rewritten.
    pub prompt: String,
    pub slots: Vec<ArenaSlot>,
    pub worktrees: Vec<Worktree>,
    pub apply_mode: ApplyMode,
}

impl ArenaRun {
    /// Create isolated worktrees from current `HEAD`. Does not start CLIs.
    pub fn start(repo: &Path, store: &Path, prompt: impl Into<String>, slots: impl Into<Vec<ArenaSlot>>) -> Result<Self> {
        let slots = slots.into();
        if !(2..=3).contains(&slots.len()) {
            bail!("arena needs 2 or 3 candidates, got {}", slots.len());
        }
        let labels = ["arena-a", "arena-b", "arena-c"];
        let mut worktrees = Vec::with_capacity(slots.len());
        for (ix, _) in slots.iter().enumerate() {
            match worktree::create(repo, store, labels[ix]) {
                Ok(wt) => worktrees.push(wt),
                Err(e) => {
                    for wt in &worktrees {
                        let _ = worktree::remove(wt);
                    }
                    return Err(e).with_context(|| format!("arena worktree {}", Winner::from_index(ix).map(Winner::label).unwrap_or("?")));
                }
            }
        }
        Ok(Self {
            repo: worktrees[0].repo.clone(),
            store: store.to_path_buf(),
            prompt: prompt.into(),
            slots,
            worktrees,
            apply_mode: ApplyMode::Merge,
        })
    }

    pub fn candidate_count(&self) -> usize {
        self.worktrees.len()
    }

    pub fn worktree(&self, winner: Winner) -> Result<&Worktree> {
        self.worktrees
            .get(winner.index())
            .with_context(|| format!("arena has no candidate {}", winner.label()))
    }

    pub fn diff_stats(&self) -> Result<Vec<DiffStat>> {
        self.worktrees.iter().map(worktree::diff_stat).collect()
    }

    /// Apply the winner onto the working branch, then remove every worktree.
    ///
    /// On conflict or apply failure every worktree is kept so the user can retry.
    pub fn keep_winner(&self, winner: Winner) -> Result<ApplyResult> {
        let result = worktree::apply(self.worktree(winner)?, self.apply_mode)?;
        if matches!(result, ApplyResult::Applied { .. }) {
            self.cleanup_both()?;
        }
        Ok(result)
    }

    /// Drop every worktree without applying any of them.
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
    use crate::cli::{default_arena_slots, default_arena_slots_n};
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

    #[test]
    fn three_candidates_keep_c_cleans_every_worktree() {
        let root = test_temp_root("arena-c");
        let repo = test_init_repo(&root);
        let store = root.join("store");
        let slots = default_arena_slots_n(3, Some(AgentKind::Claude), &[AgentKind::Claude]);
        let run = ArenaRun::start(&repo, &store, "three way", slots).unwrap();
        assert_eq!(run.candidate_count(), 3);
        assert_eq!(run.worktrees[0].base, run.worktrees[2].base);
        std::fs::write(run.worktrees[2].path.join("from-c.txt"), "c\n").unwrap();
        let result = run.keep_winner(Winner::C).unwrap();
        assert!(matches!(result, ApplyResult::Applied { .. }));
        assert_eq!(std::fs::read_to_string(repo.join("from-c.txt")).unwrap(), "c\n");
        assert!(run.worktrees.iter().all(|w| !w.path.exists()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn start_rejects_one_or_four_candidates() {
        let root = test_temp_root("arena-count");
        let repo = test_init_repo(&root);
        let store = root.join("store");
        let one = default_arena_slots_n(1, Some(AgentKind::Claude), &[AgentKind::Claude]);
        assert!(ArenaRun::start(&repo, &store, "nope", one).is_err());
        let four = default_arena_slots_n(4, Some(AgentKind::Claude), &[AgentKind::Claude]);
        assert!(ArenaRun::start(&repo, &store, "nope", four).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
