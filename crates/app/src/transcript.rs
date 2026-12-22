//! Pure transcript layout: group consecutive tools, pick a visible window, and
//! estimate per-frame prep cost. Nothing here touches GPUI, so the 250-message
//! benchmark stays deterministic.

use crate::session::{Item, Status};
#[cfg(test)]
use crate::session::ToolState;

/// One virtualized row of the chat transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// A single non-tool item at `items[ix]`.
    Item { ix: usize },
    /// Consecutive tool calls `[start, end)`.
    Tools { start: usize, end: usize },
    /// In-progress assistant stream (not yet an item).
    Streaming,
}

/// Snapshot of the transcript fields the virtualized list needs. Built by the
/// pane and passed into `TranscriptView` so sync never re-leases `ChatPane`.
#[derive(Debug, Clone)]
pub struct TranscriptSnapshot<'a> {
    pub items: &'a [Item],
    pub streaming: &'a str,
    pub conv_gen: u64,
}

impl<'a> TranscriptSnapshot<'a> {
    pub fn from_transcript(transcript: &'a crate::session::Transcript, conv_gen: u64) -> Self {
        Self { items: &transcript.items, streaming: &transcript.streaming, conv_gen }
    }

    pub fn streaming_active(&self) -> bool {
        !self.streaming.is_empty()
    }

    pub fn rows(&self) -> Vec<Row> {
        layout_rows(self.items, self.streaming_active())
    }
}

/// The rows of `old` that `new` replaces, and by how many. The last row always counts: its
/// content grows without the row itself changing. `None` when there is nothing to show.
pub fn changed_rows(old: &[Row], new: &[Row]) -> Option<(std::ops::Range<usize>, usize)> {
    let same = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let from = if same == old.len() && same == new.len() { same.checked_sub(1)? } else { same };
    Some((from..old.len(), new.len() - from))
}

/// Group the transcript into display rows. Consecutive tools share one row so a
/// 20-step turn does not explode the list.
pub fn layout_rows(items: &[Item], streaming: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut ix = 0;
    while ix < items.len() {
        if matches!(items[ix], Item::Tool { .. }) {
            let start = ix;
            while ix < items.len() && matches!(items[ix], Item::Tool { .. }) {
                ix += 1;
            }
            rows.push(Row::Tools { start, end: ix });
        } else {
            rows.push(Row::Item { ix });
            ix += 1;
        }
    }
    if streaming {
        rows.push(Row::Streaming);
    }
    rows
}

/// True when `items[ix]` is the last assistant reply of its turn.
pub fn is_final_reply(items: &[Item], ix: usize, streaming: bool, status: Status) -> bool {
    if !matches!(items.get(ix), Some(Item::Assistant(_))) {
        return false;
    }
    match items.get(ix + 1) {
        None => !streaming && !matches!(status, Status::Working | Status::WaitingApproval),
        Some(next) => matches!(next, Item::User(_) | Item::Bash(_)),
    }
}

/// Indices of rows that a viewport of `visible` rows would paint, plus `overdraw`
/// extra rows on each side. Clamped to `rows.len()`.
#[cfg(test)]
pub fn visible_window(row_count: usize, first: usize, visible: usize, overdraw: usize) -> std::ops::Range<usize> {
    if row_count == 0 {
        return 0..0;
    }
    let start = first.saturating_sub(overdraw);
    let end = (first + visible + overdraw).min(row_count);
    start..end
}

/// Cheap stand-in for markdown parse work: walk the source and count tokens.
/// Used by the perf test so we can measure prep cost without a GPUI window.
#[cfg(test)]
pub fn markdown_prep_cost(text: &str) -> usize {
    let mut cost = 0usize;
    let mut in_fence = false;
    for line in text.lines() {
        cost += 1;
        if line.starts_with("```") {
            in_fence = !in_fence;
            cost += 4;
            continue;
        }
        if in_fence {
            cost += line.len() / 8;
            continue;
        }
        cost += line.bytes().filter(|b| matches!(b, b'*' | b'`' | b'[' | b'#' | b'>')).count();
        cost += line.len() / 16;
    }
    cost
}

/// Per-frame prep of the naive renderer: clone + "parse" every assistant message.
#[cfg(test)]
pub fn naive_frame_prep(items: &[Item], streaming: &str) -> usize {
    let mut cost = 0;
    for item in items {
        match item {
            Item::Assistant(t) | Item::User(t) | Item::Error(t) | Item::SystemNotice(t) => {
                cost += markdown_prep_cost(t);
                cost += t.len();
            }
            Item::Tool { output, summary, .. } => {
                cost += summary.len();
                if let Some(o) = output {
                    cost += o.len().min(4000);
                }
            }
            Item::Approval { description, .. } => cost += description.len(),
            Item::Bash(run) => {
                cost += run.command.len() + run.stdout.len() + run.stderr.len();
            }
        }
    }
    if !streaming.is_empty() {
        cost += markdown_prep_cost(streaming);
        cost += streaming.len();
    }
    cost
}

/// Per-frame prep of the virtualized renderer: only rows inside `window` are touched,
/// and cached markdown (cost 1 per cached hit) replaces a full parse.
#[cfg(test)]
pub fn virtualized_frame_prep(
    items: &[Item],
    rows: &[Row],
    window: std::ops::Range<usize>,
    streaming: &str,
    cache_hits: bool,
) -> usize {
    let mut cost = 0;
    for row in rows.get(window).unwrap_or(&[]) {
        match row {
            Row::Item { ix } => match items.get(*ix) {
                Some(Item::Assistant(t)) => {
                    cost += if cache_hits { 1 } else { markdown_prep_cost(t) + t.len() };
                }
                Some(Item::User(t) | Item::Error(t) | Item::SystemNotice(t)) => cost += t.len(),
                Some(Item::Approval { description, .. }) => cost += description.len(),
                Some(Item::Tool { summary, output, .. }) => {
                    cost += summary.len();
                    if let Some(o) = output {
                        cost += o.len().min(4000);
                    }
                }
                Some(Item::Bash(run)) => {
                    cost += run.command.len() + run.stdout.len() + run.stderr.len();
                }
                None => {}
            },
            Row::Tools { start, end } => {
                for item in items.get(*start..*end).unwrap_or(&[]) {
                    if let Item::Tool { summary, output, state, .. } = item {
                        cost += summary.len();
                        if *state != ToolState::Running
                            && let Some(o) = output
                        {
                            cost += o.len().min(64);
                        }
                    }
                }
            }
            Row::Streaming => {
                cost += if cache_hits { streaming.len() / 32 + 1 } else { markdown_prep_cost(streaming) + streaming.len() };
            }
        }
    }
    cost
}

/// Build a deterministic 250-message transcript: user / assistant pairs with a
/// short markdown body, plus a tool group every 10 turns.
#[cfg(test)]
pub fn fixture_250() -> (Vec<Item>, String) {
    let mut items = Vec::with_capacity(250);
    for i in 0..250 {
        match i % 5 {
            0 => items.push(Item::User(format!("Please inspect module {i} and summarise the change."))),
            1 | 2 => items.push(Item::Assistant(format!(
                "## Step {i}\n\nThe change touches `crates/app` and keeps the **pure CLI wrapper** invariant.\n\n```rust\nfn turn_{i}() {{}}\n```\n\n- item a\n- item b\n"
            ))),
            3 => items.push(Item::Tool {
                id: format!("t{i}"),
                name: "Read".into(),
                summary: format!("crates/app/src/file_{i}.rs"),
                state: ToolState::Ok,
                output: Some("ok".into()),
                delta: None,
            }),
            _ => items.push(Item::Assistant(format!("Done with turn {i}."))),
        }
    }
    (items, String::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn prepend_history_then_sync_rows() {
        let mut transcript = crate::session::Transcript::default();
        transcript.push_user("and then?".into());
        transcript.prepend_history(vec![
            agentdeck_store::TranscriptEntry::User("open the file".into()),
            agentdeck_store::TranscriptEntry::Tool { name: "Read".into(), summary: "a.rs".into() },
            agentdeck_store::TranscriptEntry::Assistant("done".into()),
        ]);
        let rows = TranscriptSnapshot::from_transcript(&transcript, 1).rows();
        assert_eq!(
            rows,
            vec![
                Row::Item { ix: 0 },
                Row::Tools { start: 1, end: 2 },
                Row::Item { ix: 2 },
                Row::Item { ix: 3 },
            ]
        );
        // Nothing new: only the last row, which may have grown.
        assert_eq!(changed_rows(&rows, &rows), Some((3..4, 1)));
        transcript.streaming = "partial".into();
        let streaming = TranscriptSnapshot::from_transcript(&transcript, 1).rows();
        assert_eq!(changed_rows(&rows, &streaming), Some((4..4, 1)));
        assert_eq!(changed_rows(&streaming, &rows), Some((4..5, 0)));
        // One more step in a group in the middle of the list: what comes before is kept.
        let grown = [Row::Item { ix: 0 }, Row::Tools { start: 1, end: 3 }];
        assert_eq!(changed_rows(&rows[..2], &grown), Some((1..2, 1)));
        assert_eq!(changed_rows(&[], &[]), None);
    }

    #[test]
    fn groups_consecutive_tools() {
        let items = vec![
            Item::User("hi".into()),
            Item::Tool {
                id: "1".into(),
                name: "Read".into(),
                summary: "a.rs".into(),
                state: ToolState::Ok,
                output: None,
                delta: None,
            },
            Item::Tool {
                id: "2".into(),
                name: "Read".into(),
                summary: "b.rs".into(),
                state: ToolState::Ok,
                output: None,
                delta: None,
            },
            Item::Assistant("done".into()),
        ];
        let rows = layout_rows(&items, false);
        assert_eq!(
            rows,
            vec![Row::Item { ix: 0 }, Row::Tools { start: 1, end: 3 }, Row::Item { ix: 3 }]
        );
    }

    #[test]
    fn visible_window_clamps() {
        assert_eq!(visible_window(0, 0, 10, 2), 0..0);
        assert_eq!(visible_window(100, 0, 12, 4), 0..16);
        assert_eq!(visible_window(100, 90, 12, 4), 86..100);
    }

    #[test]
    fn perf_250_messages_virtualized_cheaper_than_naive() {
        let (items, streaming) = fixture_250();
        assert_eq!(items.len(), 250);
        let rows = layout_rows(&items, !streaming.is_empty());
        let window = visible_window(rows.len(), rows.len().saturating_sub(14), 12, 4);

        const FRAMES: usize = 240;
        let t0 = Instant::now();
        let mut naive_cost = 0usize;
        for _ in 0..FRAMES {
            naive_cost = naive_cost.wrapping_add(naive_frame_prep(&items, &streaming));
        }
        let naive_ns = t0.elapsed().as_nanos();

        let t1 = Instant::now();
        let mut virt_cost = 0usize;
        for _ in 0..FRAMES {
            virt_cost = virt_cost.wrapping_add(virtualized_frame_prep(
                &items,
                &rows,
                window.clone(),
                &streaming,
                true,
            ));
        }
        let virt_ns = t1.elapsed().as_nanos();

        let naive_per = naive_frame_prep(&items, &streaming);
        let virt_per = virtualized_frame_prep(&items, &rows, window, &streaming, true);

        eprintln!(
            "perf_250: naive_cost/frame={naive_per} virt_cost/frame={virt_per} naive_{FRAMES}f={naive_ns}ns virt_{FRAMES}f={virt_ns}ns ratio={:.1}x",
            naive_ns as f64 / virt_ns.max(1) as f64
        );

        assert!(
            virt_per * 8 < naive_per,
            "virtualized prep {virt_per} should be << naive {naive_per}"
        );
        assert!(
            virt_ns * 4 < naive_ns,
            "virtualized {virt_ns}ns should beat naive {naive_ns}ns by >=4x over {FRAMES} frames"
        );
        // 120 FPS budget is 8.33ms; virtualized CPU prep of 250 msgs must sit well under 1ms.
        let virt_per_frame_ns = virt_ns / FRAMES as u128;
        assert!(
            virt_per_frame_ns < 1_000_000,
            "virtualized prep {virt_per_frame_ns}ns exceeds 1ms/frame"
        );
    }
}
