//! Conversation-list mutations for Arena keep-winner and sidebar delete.
//!
//! These helpers own the persisted AgentDeck store updates and the focused
//! conversation id so the workspace and unit tests share one path.

use agentdeck_store::{ConversationSummary, Store};

/// In-memory conversation board used by keep-winner / delete and their tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationBoard {
    pub conversations: Vec<ConversationSummary>,
    /// Session id shown in each live pane (`None` = empty pane).
    pub pane_ids: Vec<Option<String>>,
    pub focused_pane: usize,
    pub arena_setup_open: bool,
    pub arena_compare: bool,
}

impl ConversationBoard {
    pub fn focused_id(&self) -> Option<String> {
        self.pane_ids.get(self.focused_pane).cloned().flatten()
    }

    /// Keep `winner_id`, drop every other Arena candidate, collapse to one focused pane.
    pub fn keep_arena_winner(
        &mut self,
        candidate_ids: &[String],
        winner_id: &str,
        store: Option<&mut Store>,
    ) -> KeepWinnerResult {
        let removed_ids: Vec<String> =
            candidate_ids.iter().filter(|id| id.as_str() != winner_id && !id.is_empty()).cloned().collect();
        self.conversations.retain(|c| !removed_ids.iter().any(|id| id == &c.id));
        persist_removals(store, &removed_ids);
        self.pane_ids = vec![Some(winner_id.to_string())];
        self.focused_pane = 0;
        self.arena_setup_open = false;
        self.arena_compare = false;
        KeepWinnerResult {
            remaining_ids: self.conversations.iter().map(|c| c.id.clone()).collect(),
            focused_id: self.focused_id(),
            removed_ids,
        }
    }

    /// Remove `delete_id`. If it was focused, move to the next remaining conversation.
    pub fn delete_conversation(&mut self, delete_id: &str, store: Option<&mut Store>) -> DeleteResult {
        let was_focused = self.focused_id().as_deref() == Some(delete_id);
        self.conversations.retain(|c| c.id != delete_id);
        persist_removals(store, &[delete_id.to_string()]);
        for pane in &mut self.pane_ids {
            if pane.as_deref() == Some(delete_id) {
                *pane = None;
            }
        }
        if was_focused {
            let next = self.conversations.first().map(|c| c.id.clone());
            if self.pane_ids.is_empty() {
                self.pane_ids.push(next);
            } else {
                let ix = self.focused_pane.min(self.pane_ids.len() - 1);
                self.pane_ids[ix] = next;
            }
            self.focused_pane = self.focused_pane.min(self.pane_ids.len().saturating_sub(1));
        }
        DeleteResult {
            remaining_ids: self.conversations.iter().map(|c| c.id.clone()).collect(),
            focused_id: self.focused_id(),
            deleted_active: was_focused,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeepWinnerResult {
    pub remaining_ids: Vec<String>,
    pub focused_id: Option<String>,
    pub removed_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteResult {
    pub remaining_ids: Vec<String>,
    pub focused_id: Option<String>,
    pub deleted_active: bool,
}

fn persist_removals(store: Option<&mut Store>, ids: &[String]) {
    let Some(store) = store else { return };
    for id in ids {
        let _ = store.remove_conversation(id);
    }
}

/// Candidate conversation ids in pane order, skipping panes that never received an id.
pub fn candidate_ids(pane_ids: &[Option<String>]) -> Vec<String> {
    pane_ids.iter().filter_map(|id| id.clone().filter(|s| !s.is_empty())).collect()
}

/// Winner conversation id for Arena slot `winner_ix`, if that pane has an id.
pub fn winner_id(pane_ids: &[Option<String>], winner_ix: usize) -> Option<String> {
    pane_ids.get(winner_ix).cloned().flatten().filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentdeck_core::AgentKind;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(label: &str) -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("agentdeck-history-{label}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn conv(id: &str, cwd: &Path, title: &str, ts: i64) -> ConversationSummary {
        ConversationSummary {
            agent: AgentKind::Claude,
            id: id.into(),
            cwd: cwd.to_path_buf(),
            title: title.into(),
            updated_at_ms: ts,
            source: PathBuf::new(),
            summary: None,
            parent: None,
            branch: None,
        }
    }

    fn seed_store(root: &TempRoot, project: &Path, convs: &[ConversationSummary]) -> (Store, PathBuf) {
        let state = root.0.join("state.json");
        let mut store = Store::open_at(&state).unwrap();
        store.add_project(project).unwrap();
        for c in convs {
            store.upsert_conversation(c.clone()).unwrap();
        }
        (store, state)
    }

    fn board_for(convs: Vec<ConversationSummary>, panes: &[&str], focused: usize) -> ConversationBoard {
        ConversationBoard {
            conversations: convs,
            pane_ids: panes.iter().map(|id| Some((*id).to_string())).collect(),
            focused_pane: focused,
            arena_setup_open: true,
            arena_compare: true,
        }
    }

    fn assert_kept(root: &TempRoot, project: &Path, state: &Path, winner: &str, losers: &[&str], board: &ConversationBoard) {
        assert_eq!(board.focused_id().as_deref(), Some(winner));
        assert!(!board.arena_setup_open);
        assert!(!board.arena_compare);
        assert!(board.conversations.iter().any(|c| c.id == winner));
        for loser in losers {
            assert!(
                board.conversations.iter().all(|c| c.id != *loser),
                "loser {loser} still in the project list"
            );
        }
        let reopened = Store::open_at(state).unwrap();
        let listed = reopened.conversations_for(project);
        assert!(listed.iter().any(|c| c.id == winner), "winner missing after restart");
        for loser in losers {
            assert!(listed.iter().all(|c| c.id != *loser), "loser {loser} came back after restart");
        }
        let _ = root;
    }

    #[test]
    fn keep_a_in_two_candidate_arena_drops_b_and_focuses_a() {
        let root = TempRoot::new("keep-a-2");
        let project = root.0.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let a = conv("arena-a", &project, "Candidate A", 30);
        let b = conv("arena-b", &project, "Candidate B", 20);
        let extra = conv("older", &project, "Older chat", 10);
        let (mut store, state) = seed_store(&root, &project, &[a.clone(), b.clone(), extra.clone()]);
        let mut board = board_for(vec![a, b, extra], &["arena-a", "arena-b"], 1);
        let result = board.keep_arena_winner(&["arena-a".into(), "arena-b".into()], "arena-a", Some(&mut store));
        assert_eq!(result.focused_id.as_deref(), Some("arena-a"));
        assert_eq!(result.removed_ids, vec!["arena-b".to_string()]);
        assert_kept(&root, &project, &state, "arena-a", &["arena-b"], &board);
        assert!(board.conversations.iter().any(|c| c.id == "older"), "unrelated chats stay");
    }

    #[test]
    fn keep_b_in_two_candidate_arena_drops_a_and_focuses_b() {
        let root = TempRoot::new("keep-b-2");
        let project = root.0.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let a = conv("arena-a", &project, "Candidate A", 30);
        let b = conv("arena-b", &project, "Candidate B", 20);
        let (mut store, state) = seed_store(&root, &project, &[a.clone(), b.clone()]);
        let mut board = board_for(vec![a, b], &["arena-a", "arena-b"], 0);
        board.keep_arena_winner(&["arena-a".into(), "arena-b".into()], "arena-b", Some(&mut store));
        assert_kept(&root, &project, &state, "arena-b", &["arena-a"], &board);
    }

    #[test]
    fn keep_a_b_or_c_in_three_candidate_arena() {
        for (winner, losers, focused_pane) in [
            ("arena-a", ["arena-b", "arena-c"], 2usize),
            ("arena-b", ["arena-a", "arena-c"], 0usize),
            ("arena-c", ["arena-a", "arena-b"], 1usize),
        ] {
            let root = TempRoot::new(&format!("keep-{winner}-3"));
            let project = root.0.join("proj");
            std::fs::create_dir_all(&project).unwrap();
            let a = conv("arena-a", &project, "Candidate A", 30);
            let b = conv("arena-b", &project, "Candidate B", 20);
            let c = conv("arena-c", &project, "Candidate C", 10);
            let (mut store, state) = seed_store(&root, &project, &[a.clone(), b.clone(), c.clone()]);
            let mut board = board_for(vec![a, b, c], &["arena-a", "arena-b", "arena-c"], focused_pane);
            let ids = ["arena-a".into(), "arena-b".into(), "arena-c".into()];
            board.keep_arena_winner(&ids, winner, Some(&mut store));
            assert_kept(&root, &project, &state, winner, &losers, &board);
        }
    }

    #[test]
    fn delete_inactive_conversation_keeps_active_focus() {
        let root = TempRoot::new("del-inactive");
        let project = root.0.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let active = conv("chat-a", &project, "Active", 30);
        let other = conv("chat-b", &project, "Other", 20);
        let (mut store, state) = seed_store(&root, &project, &[active.clone(), other.clone()]);
        let mut board = ConversationBoard {
            conversations: vec![active, other],
            pane_ids: vec![Some("chat-a".into())],
            focused_pane: 0,
            arena_setup_open: false,
            arena_compare: false,
        };
        let result = board.delete_conversation("chat-b", Some(&mut store));
        assert!(!result.deleted_active);
        assert_eq!(result.focused_id.as_deref(), Some("chat-a"));
        assert_eq!(board.focused_id().as_deref(), Some("chat-a"));
        assert!(board.conversations.iter().all(|c| c.id != "chat-b"));
        let listed = Store::open_at(&state).unwrap().conversations_for(&project);
        assert_eq!(listed.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["chat-a"]);
    }

    #[test]
    fn delete_active_conversation_moves_focus_to_remaining_chat() {
        let root = TempRoot::new("del-active");
        let project = root.0.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let active = conv("chat-a", &project, "Active", 30);
        let other = conv("chat-b", &project, "Other", 20);
        let (mut store, state) = seed_store(&root, &project, &[active.clone(), other.clone()]);
        let mut board = ConversationBoard {
            conversations: vec![active, other],
            pane_ids: vec![Some("chat-a".into())],
            focused_pane: 0,
            arena_setup_open: false,
            arena_compare: false,
        };
        let result = board.delete_conversation("chat-a", Some(&mut store));
        assert!(result.deleted_active);
        assert_eq!(result.focused_id.as_deref(), Some("chat-b"));
        assert_eq!(board.focused_id().as_deref(), Some("chat-b"));
        let listed = Store::open_at(&state).unwrap().conversations_for(&project);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "chat-b");
    }

    #[test]
    fn delete_last_active_conversation_clears_focus() {
        let root = TempRoot::new("del-last");
        let project = root.0.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let only = conv("chat-a", &project, "Only", 30);
        let (mut store, state) = seed_store(&root, &project, std::slice::from_ref(&only));
        let mut board = ConversationBoard {
            conversations: vec![only],
            pane_ids: vec![Some("chat-a".into())],
            focused_pane: 0,
            arena_setup_open: false,
            arena_compare: false,
        };
        let result = board.delete_conversation("chat-a", Some(&mut store));
        assert!(result.deleted_active);
        assert_eq!(result.focused_id, None);
        assert_eq!(board.focused_id(), None);
        assert!(board.conversations.is_empty());
        assert!(Store::open_at(&state).unwrap().conversations_for(&project).is_empty());
    }

    #[test]
    fn remove_conversation_never_writes_cli_history() {
        let root = TempRoot::new("cli-safe");
        let project = root.0.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let claude = root.0.join(".claude");
        let codex = root.0.join(".codex");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::create_dir_all(&codex).unwrap();
        let claude_file = claude.join("keep.jsonl");
        let codex_file = codex.join("keep.jsonl");
        std::fs::write(&claude_file, "cli-claude\n").unwrap();
        std::fs::write(&codex_file, "cli-codex\n").unwrap();
        let chat = conv("chat-a", &project, "App chat", 1);
        let (mut store, _) = seed_store(&root, &project, &[chat]);
        store.remove_conversation("chat-a").unwrap();
        assert_eq!(std::fs::read_to_string(&claude_file).unwrap(), "cli-claude\n");
        assert_eq!(std::fs::read_to_string(&codex_file).unwrap(), "cli-codex\n");
        assert!(store.conversations_for(&project).is_empty());
    }
}
