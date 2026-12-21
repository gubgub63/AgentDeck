//! Shared helpers: title cleanup, timestamps, head/tail file reading, head cache.

#[cfg(test)]
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
#[cfg(test)]
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::{Mutex, OnceLock};
#[cfg(test)]
use std::time::UNIX_EPOCH;

use serde_json::Value;

/// Max bytes read from the start of a history file to find cwd / id / title.
#[cfg(test)]
pub(crate) const HEAD_BUDGET: usize = 1_000_000;
/// Bytes read from the end of a history file to find the last timestamp.
#[cfg(test)]
const TAIL_BYTES: u64 = 64 * 1024;
#[cfg(test)]
const TITLE_MAX: usize = 80;

/// What a quick head-scan of a history file yields.
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct Head {
    pub id: String,
    pub cwd: PathBuf,
    pub title: String,
    pub updated_at_ms: i64,
}

/// One line, whitespace collapsed, at most ~80 chars with an ellipsis.
#[cfg(test)]
pub(crate) fn make_title(text: &str) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.is_empty() {
        return "(untitled)".to_string();
    }
    if one.chars().count() > TITLE_MAX {
        let mut s: String = one.chars().take(TITLE_MAX - 1).collect();
        s.push('…');
        s
    } else {
        one
    }
}

/// Truncate to `max` chars (one line) for tool summaries.
pub(crate) fn one_line(text: &str, max: usize) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > max {
        let mut s: String = one.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    } else {
        one
    }
}

/// Parse `2026-12-18T09:26:48.557Z` into Unix ms. Only UTC (`Z`) is supported.
#[cfg(test)]
pub(crate) fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    let s = s.trim().strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let m: i64 = d.next()?.parse().ok()?;
    let day: i64 = d.next()?.parse().ok()?;
    let (hms, frac) = match time.split_once('.') {
        Some((a, b)) => (a, b),
        None => (time, ""),
    };
    let mut t = hms.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next()?.parse().ok()?;
    let sec: i64 = t.next()?.parse().ok()?;
    let mut ms = 0i64;
    if !frac.is_empty() {
        let digits: String = frac.chars().take(3).collect();
        let n: i64 = digits.parse().ok()?;
        ms = n * 10i64.pow(3 - digits.len() as u32);
    }
    // days from civil (Howard Hinnant)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + h) * 60 + mi) * 60_000 + sec * 1000 + ms)
}

#[cfg(test)]
pub(crate) fn mtime_ms(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Timestamp (ms) of the last record carrying a top-level `timestamp`, read from
/// the last 64 KB of the file. Falls back to the file mtime.
#[cfg(test)]
pub(crate) fn last_timestamp_ms(path: &Path) -> i64 {
    tail_timestamp(path).unwrap_or_else(|| mtime_ms(path))
}

#[cfg(test)]
fn tail_timestamp(path: &Path) -> Option<i64> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    f.read_to_end(&mut buf).ok()?;
    let mut lines: Vec<&[u8]> = buf.split(|&b| b == b'\n').collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // probably a partial line
    }
    for line in lines.iter().rev() {
        if !contains(line, b"\"timestamp\"") {
            continue;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(line)
            && let Some(ms) = v.get("timestamp").and_then(Value::as_str).and_then(parse_rfc3339_ms) {
                return Some(ms);
            }
    }
    None
}

#[cfg(test)]
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Iterate JSON lines of the head of a file, up to [`HEAD_BUDGET`] bytes (a line
/// that crosses the budget is still read whole). `f` returns `true` to stop.
#[cfg(test)]
pub(crate) fn scan_head<F: FnMut(&Value) -> bool>(path: &Path, mut f: F) -> std::io::Result<()> {
    let mut r = BufReader::new(File::open(path)?);
    let mut buf = Vec::new();
    let mut total = 0usize;
    loop {
        buf.clear();
        let n = r.read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        total += n;
        if let Ok(v) = serde_json::from_slice::<Value>(&buf)
            && f(&v) {
                break;
            }
        if total >= HEAD_BUDGET {
            break;
        }
    }
    Ok(())
}

/// Iterate every JSON line of a file.
pub(crate) fn scan_all<F: FnMut(&Value)>(path: &Path, mut f: F) -> std::io::Result<()> {
    let mut r = BufReader::new(File::open(path)?);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if r.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(&buf) {
            f(&v);
        }
    }
    Ok(())
}

#[cfg(test)]
type CacheMap = HashMap<PathBuf, (i64, u64, Option<Head>)>;

/// Head-scan results cached per (path, mtime, size) for the process lifetime, so
/// repeated `list_conversations` calls (one per project) stay near-instant.
#[cfg(test)]
pub(crate) fn cached_head(path: &Path, scan: impl FnOnce(&Path) -> Option<Head>) -> Option<Head> {
    static CACHE: OnceLock<Mutex<CacheMap>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let meta = std::fs::metadata(path).ok()?;
    let mtime = mtime_ms(path);
    let size = meta.len();
    if let Some((m, s, h)) = cache.lock().ok()?.get(path)
        && *m == mtime && *s == size {
            return h.clone();
        }
    let h = scan(path);
    if let Ok(mut c) = cache.lock() {
        c.insert(path.to_path_buf(), (mtime, size, h.clone()));
    }
    h
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
pub(crate) mod testutil {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub struct TempDir(pub PathBuf);
    impl TempDir {
        pub fn new(tag: &str) -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let p = std::env::temp_dir().join(format!(
                "agentdeck-store-{tag}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
        pub fn write(&self, rel: &str, content: &str) -> PathBuf {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, content).unwrap();
            p
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_ms("2026-12-18T09:26:48.557Z"), Some(1_797_586_008_557));
        assert_eq!(parse_rfc3339_ms("nope"), None);
    }

    #[test]
    fn title_rules() {
        assert_eq!(make_title("  a \n\n b\tc "), "a b c");
        assert_eq!(make_title(""), "(untitled)");
        let t = make_title(&"x".repeat(200));
        assert_eq!(t.chars().count(), 80);
        assert!(t.ends_with('…'));
    }
}
