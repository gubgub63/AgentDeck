//! What the Master remembers, also once the app was closed: the last exchanges and the last
//! finished work. Kept short on purpose: all of it goes with every model request.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::master_jobs::JobId;

/// `(user request, your reply, you were interrupted)`.
pub type Exchange = (String, String, bool);
/// Exchanges the Master remembers, one line each.
pub const EXCHANGES: usize = 4;
/// Finished work it remembers, one line each.
const DONE: usize = 8;

/// A piece of work that ended, well or not.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Done {
    /// "2026-12-21".
    pub day: String,
    pub text: String,
    /// Its job, as long as the app is open.
    #[serde(skip)]
    job: Option<JobId>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    /// Oldest first.
    pub exchanges: Vec<Exchange>,
    /// Oldest first.
    pub done: Vec<Done>,
    /// Where it is saved; nowhere by default.
    #[serde(skip)]
    path: Option<PathBuf>,
}

fn keep_last<T>(list: &mut Vec<T>, max: usize) {
    list.drain(..list.len().saturating_sub(max));
}

impl Memory {
    /// The memory saved in `path`, empty when there is none or it cannot be read.
    pub fn open(path: Option<PathBuf>) -> Self {
        let saved = path.as_ref().and_then(|p| std::fs::read(p).ok());
        let memory: Self = saved.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        Self { path, ..memory }
    }

    pub fn remember(&mut self, exchange: Exchange) {
        self.exchanges.push(exchange);
        keep_last(&mut self.exchanges, EXCHANGES);
        self.save();
    }

    /// Go back to earlier exchanges: the last request was taken back.
    pub fn rewind(&mut self, exchanges: Vec<Exchange>) {
        self.exchanges = exchanges;
        self.save();
    }

    /// `job` ended; a job that was sent back to work only keeps its last end.
    pub fn finished(&mut self, job: Option<JobId>, day: String, text: &str) {
        self.done.retain(|d| d.job.is_none() || d.job != job);
        self.done.push(Done { day, text: crate::session::one_line(text, 400), job });
        keep_last(&mut self.done, DONE);
        self.save();
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let _ = path.parent().map(std::fs::create_dir_all);
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_survives_a_restart_and_stays_short() {
        let dir = std::env::temp_dir().join(format!("agentdeck-memory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("sub/master-memory.json");
        let mut m = Memory::open(Some(path.clone()));
        for i in 0..20 {
            m.remember((format!("demande {i}"), "ok".into(), false));
            m.finished(None, "2026-12-24".into(), &format!("travail {i}"));
        }
        let again = Memory::open(Some(path.clone()));
        assert_eq!((again.exchanges.len(), again.done.len()), (EXCHANGES, DONE));
        assert_eq!((&again.exchanges, &again.done), (&m.exchanges, &m.done));
        assert_eq!(again.done.last().unwrap().text, "travail 19");
        std::fs::write(&path, "{broken").unwrap();
        assert!(Memory::open(Some(path)).exchanges.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_job_sent_back_to_work_counts_once() {
        let mut m = Memory::default();
        m.finished(Some(1), "d".into(), "raté");
        m.finished(None, "d".into(), "autre");
        m.finished(Some(1), "d".into(), "réussi");
        assert_eq!(m.done.iter().map(|d| d.text.as_str()).collect::<Vec<_>>(), ["autre", "réussi"]);
    }
}
