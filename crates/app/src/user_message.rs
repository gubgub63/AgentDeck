//! Copy and edit of sent user messages.
//!
//! Pure data: extract the exact stored prompt, hold an edit draft, trim the
//! local transcript from that turn, and build the CLI command. Nothing here
//! writes `~/.claude` or `~/.codex`, and the outbound prompt is the draft
//! verbatim.

use std::collections::HashMap;

use agentdeck_core::Command;

use crate::session::Item;

/// Exact text of the user message at `ix`, including multi-line prompts.
pub fn copy_text(items: &[Item], ix: usize) -> Option<String> {
    match items.get(ix) {
        Some(Item::User(text)) => Some(text.clone()),
        _ => None,
    }
}

/// In-progress inline edit of one sent user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserEdit {
    pub ix: usize,
    pub original: String,
    pub draft: String,
}

impl UserEdit {
    /// Start editing `items[ix]`. The draft is prefilled with the exact sent text.
    pub fn begin(items: &[Item], ix: usize) -> Option<Self> {
        let original = copy_text(items, ix)?;
        Some(Self { ix, original: original.clone(), draft: original })
    }

    pub fn set_draft(&mut self, draft: impl Into<String>) {
        self.draft = draft.into();
    }

    /// Whitespace-only drafts cannot be submitted.
    pub fn can_submit(&self) -> bool {
        can_submit_draft(&self.draft)
    }

    /// Drop the draft. The original text is returned so callers can assert it.
    pub fn cancel(self) -> String {
        self.original
    }
}

pub fn can_submit_draft(draft: &str) -> bool {
    !draft.trim().is_empty()
}

/// CLI command for an edited prompt: the draft as typed, with nothing added.
pub fn send_command(draft: &str) -> Option<Command> {
    can_submit_draft(draft).then(|| Command::SendMessage(draft.to_string()))
}

/// Result of a successful edit submit, before the pane talks to the CLI.
#[derive(Debug, Clone)]
pub struct PreparedSubmit {
    pub ix: usize,
    pub prompt: String,
    pub command: Command,
}

/// Validate the draft and the target turn. Does not mutate `items`.
pub fn prepare_submit(items: &[Item], edit: &UserEdit) -> Option<PreparedSubmit> {
    if copy_text(items, edit.ix).is_none() {
        return None;
    }
    let command = send_command(&edit.draft)?;
    Some(PreparedSubmit { ix: edit.ix, prompt: edit.draft.clone(), command })
}

/// Drop the edited user turn and every item after it. Earlier turns stay.
#[cfg(test)]
pub fn trim_from_turn(items: &mut Vec<Item>, ix: usize) -> bool {
    if copy_text(items, ix).is_none() {
        return false;
    }
    items.truncate(ix);
    true
}

/// Forget checkpoints taken at or after the edited turn.
pub fn drop_checkpoints_from<T>(checkpoints: &mut HashMap<usize, T>, ix: usize) {
    checkpoints.retain(|k, _| *k < ix);
}

/// Apply a validated submit to the local transcript. Returns the prompt that
/// must be sent to the CLI, unchanged.
#[cfg(test)]
pub fn apply_submit(items: &mut Vec<Item>, edit: &UserEdit) -> Option<PreparedSubmit> {
    let prepared = prepare_submit(items, edit)?;
    if !trim_from_turn(items, prepared.ix) {
        return None;
    }
    Some(prepared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{Item, ToolState};

    fn turn_fixture() -> Vec<Item> {
        vec![
            Item::User("first prompt".into()),
            Item::Assistant("first reply".into()),
            Item::User("edit me\nsecond line\n\nkeep  spaces".into()),
            Item::Tool {
                id: "t1".into(),
                name: "Read".into(),
                summary: "a.rs".into(),
                state: ToolState::Ok,
                output: Some("ok".into()),
                delta: None,
            },
            Item::Assistant("later reply".into()),
            Item::User("follow-up".into()),
            Item::Assistant("follow-up reply".into()),
        ]
    }

    fn user_texts(items: &[Item]) -> Vec<&str> {
        items
            .iter()
            .filter_map(|i| match i {
                Item::User(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn copy_returns_exact_sent_text_including_multiline() {
        let items = turn_fixture();
        assert_eq!(copy_text(&items, 0).as_deref(), Some("first prompt"));
        assert_eq!(
            copy_text(&items, 2).as_deref(),
            Some("edit me\nsecond line\n\nkeep  spaces")
        );
        assert_eq!(copy_text(&items, 1), None);
        assert_eq!(copy_text(&items, 99), None);
    }

    #[test]
    fn begin_edit_prefills_exact_text_and_cancel_leaves_transcript() {
        let items = turn_fixture();
        let snapshot = items.clone();
        let mut edit = UserEdit::begin(&items, 2).expect("user turn");
        assert_eq!(edit.original, "edit me\nsecond line\n\nkeep  spaces");
        assert_eq!(edit.draft, edit.original);
        edit.set_draft("changed draft\nwith a newline");
        assert_eq!(edit.draft, "changed draft\nwith a newline");
        let restored = edit.cancel();
        assert_eq!(restored, "edit me\nsecond line\n\nkeep  spaces");
        assert_eq!(items.len(), snapshot.len());
        assert_eq!(user_texts(&items), user_texts(&snapshot));
        match (&items[2], &snapshot[2]) {
            (Item::User(a), Item::User(b)) => assert_eq!(a, b),
            _ => panic!("user turn moved"),
        }
        match (&items[4], &snapshot[4]) {
            (Item::Assistant(a), Item::Assistant(b)) => assert_eq!(a, b),
            _ => panic!("later reply moved"),
        }
    }

    #[test]
    fn submit_trims_later_turns_and_sends_exact_edited_text() {
        let mut items = turn_fixture();
        let mut edit = UserEdit::begin(&items, 2).expect("user turn");
        let edited = "rewritten prompt\nline two".to_string();
        edit.set_draft(edited.clone());
        let prepared = apply_submit(&mut items, &edit).expect("submit");
        assert_eq!(prepared.ix, 2);
        assert_eq!(prepared.prompt, edited);
        match prepared.command {
            Command::SendMessage(text) => {
                assert_eq!(text, edited);
                assert!(!text.contains("system"));
                assert_eq!(text.as_bytes(), edited.as_bytes());
            }
            other => panic!("expected SendMessage, got {other:?}"),
        }
        assert_eq!(items.len(), 2);
        assert_eq!(user_texts(&items), vec!["first prompt"]);
        match &items[1] {
            Item::Assistant(t) => assert_eq!(t, "first reply"),
            other => panic!("expected first reply, got {other:?}"),
        }
    }

    #[test]
    fn empty_or_whitespace_draft_cannot_be_submitted() {
        let items = turn_fixture();
        let mut edit = UserEdit::begin(&items, 2).expect("user turn");
        for draft in ["", "   ", "\n\t", " \n  \n"] {
            edit.set_draft(draft);
            assert!(!edit.can_submit(), "{draft:?} should be rejected");
            assert!(prepare_submit(&items, &edit).is_none());
            assert!(send_command(draft).is_none());
        }
        let mut items = items;
        edit.set_draft("   ");
        assert!(apply_submit(&mut items, &edit).is_none());
        assert_eq!(items.len(), 7);
    }

    #[test]
    fn send_command_is_the_draft_verbatim() {
        let draft = "  keep leading spaces\nand trailing  ";
        match send_command(draft) {
            Some(Command::SendMessage(text)) => assert_eq!(text, draft),
            other => panic!("expected verbatim SendMessage, got {other:?}"),
        }
    }

    #[test]
    fn drop_checkpoints_from_edited_turn() {
        let mut checkpoints = HashMap::new();
        checkpoints.insert(0, "a");
        checkpoints.insert(2, "b");
        checkpoints.insert(5, "c");
        drop_checkpoints_from(&mut checkpoints, 2);
        assert_eq!(checkpoints.get(&0), Some(&"a"));
        assert!(!checkpoints.contains_key(&2));
        assert!(!checkpoints.contains_key(&5));
    }
}
