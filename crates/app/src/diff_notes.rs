//! Inline diff comments queued against `file:line` and formatted for the composer.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffNote {
    pub path: String,
    pub line: u32,
    pub comment: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub text: String,
    pub new_line: Option<u32>,
    pub old_line: Option<u32>,
    pub kind: DiffLineKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Meta,
    Hunk,
    Context,
    Add,
    Del,
}

impl DiffLine {
    /// Line number attached to a comment: new-file line when present, else old.
    pub fn comment_line(&self) -> Option<u32> {
        self.new_line.or(self.old_line)
    }
}

/// Parse a unified diff into clickable lines with file line numbers.
pub fn parse_unified(diff: &str) -> Vec<DiffLine> {
    let mut out = Vec::new();
    let mut old_ln = 0u32;
    let mut new_ln = 0u32;
    let mut in_hunk = false;
    for raw in diff.lines() {
        if raw.starts_with("@@") {
            if let Some((old_start, new_start)) = parse_hunk_header(raw) {
                old_ln = old_start;
                new_ln = new_start;
                in_hunk = true;
            }
            out.push(DiffLine { text: raw.to_string(), new_line: None, old_line: None, kind: DiffLineKind::Hunk });
            continue;
        }
        if !in_hunk || raw.starts_with("diff ") || raw.starts_with("index ") || raw.starts_with("---") || raw.starts_with("+++")
        {
            out.push(DiffLine { text: raw.to_string(), new_line: None, old_line: None, kind: DiffLineKind::Meta });
            continue;
        }
        if let Some(rest) = raw.strip_prefix('+') {
            let _ = rest;
            out.push(DiffLine {
                text: raw.to_string(),
                new_line: Some(new_ln),
                old_line: None,
                kind: DiffLineKind::Add,
            });
            new_ln = new_ln.saturating_add(1);
        } else if raw.starts_with('-') {
            out.push(DiffLine {
                text: raw.to_string(),
                new_line: None,
                old_line: Some(old_ln),
                kind: DiffLineKind::Del,
            });
            old_ln = old_ln.saturating_add(1);
        } else if raw.starts_with('\\') {
            out.push(DiffLine { text: raw.to_string(), new_line: None, old_line: None, kind: DiffLineKind::Meta });
        } else {
            // Context lines may omit the leading space in some diffs; treat as context.
            out.push(DiffLine {
                text: raw.to_string(),
                new_line: Some(new_ln),
                old_line: Some(old_ln),
                kind: DiffLineKind::Context,
            });
            old_ln = old_ln.saturating_add(1);
            new_ln = new_ln.saturating_add(1);
        }
    }
    out
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32)> {
    // @@ -l,s +l,s @@
    let rest = line.strip_prefix("@@")?.trim();
    let mut parts = rest.split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let old_start = old.split(',').next()?.parse().ok()?;
    let new_start = new.split(',').next()?.parse().ok()?;
    Some((old_start, new_start))
}

pub fn format_comment(path: &str, line: u32, comment: &str) -> String {
    format!("{path}:{line} — {}", comment.trim())
}

/// Queue → composer body. Empty comments are dropped.
pub fn format_queue(notes: &[DiffNote]) -> String {
    notes
        .iter()
        .filter(|n| !n.comment.trim().is_empty())
        .map(|n| format_comment(&n.path, n.line, &n.comment))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn send_label(count: usize) -> String {
    format!("Send {count} comment{} to composer", if count == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 111..222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,3 +10,4 @@ fn demo() {
 keep
-old
+new
+extra
 tail
";

    #[test]
    fn parse_assigns_new_and_old_line_numbers() {
        let lines = parse_unified(SAMPLE);
        let add: Vec<_> = lines.iter().filter(|l| l.kind == DiffLineKind::Add).collect();
        assert_eq!(add[0].new_line, Some(11));
        assert_eq!(add[1].new_line, Some(12));
        let del = lines.iter().find(|l| l.kind == DiffLineKind::Del).unwrap();
        assert_eq!(del.old_line, Some(11));
        assert_eq!(del.comment_line(), Some(11));
    }

    #[test]
    fn queue_formats_path_line_and_comment() {
        let notes = vec![
            DiffNote { path: "src/lib.rs".into(), line: 11, comment: "handle None".into() },
            DiffNote { path: "src/main.rs".into(), line: 4, comment: "  rename this  ".into() },
        ];
        let text = format_queue(&notes);
        assert_eq!(text, "src/lib.rs:11 — handle None\nsrc/main.rs:4 — rename this");
        assert_eq!(send_label(2), "Send 2 comments to composer");
        assert_eq!(send_label(1), "Send 1 comment to composer");
    }
}
