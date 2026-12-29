//! Phones the user let in.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::identity::{hash, secret, write_private};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Hash of its key: the key itself is only on the phone.
    key: String,
    pub paired_at_ms: i64,
    pub seen_at_ms: i64,
}

pub struct Devices {
    path: PathBuf,
    all: Vec<Device>,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// A name for the list: one line, short.
fn tidy(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(40).collect();
    let name = name.trim();
    if name.is_empty() { "iPhone".into() } else { name.into() }
}

impl Devices {
    pub fn open(dir: &Path) -> Self {
        let path = dir.join("devices.json");
        let all = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { path, all }
    }

    pub fn all(&self) -> &[Device] {
        &self.all
    }

    /// The new phone's id and its key.
    pub fn add(&mut self, name: &str) -> anyhow::Result<(String, String)> {
        let key = secret()?;
        let (id, now) = (secret()?[..16].to_string(), now_ms());
        self.all.push(Device { id: id.clone(), name: tidy(name), key: hash(key.as_bytes()), paired_at_ms: now, seen_at_ms: now });
        if let Err(e) = self.save() {
            self.all.pop();
            return Err(e);
        }
        Ok((id, key))
    }

    /// The phone this key was given to. Hashes are compared: how long that takes says nothing of the key.
    pub fn with_key(&self, key: &str) -> Option<&Device> {
        let hash = hash(key.as_bytes());
        self.all.iter().find(|d| d.key == hash)
    }

    pub fn has(&self, id: &str) -> bool {
        self.all.iter().any(|d| d.id == id)
    }

    pub fn seen(&mut self, id: &str) {
        if let Some(device) = self.all.iter_mut().find(|d| d.id == id) {
            device.seen_at_ms = now_ms();
            let _ = self.save();
        }
    }

    /// Gone from memory whatever the disk says.
    pub fn remove(&mut self, id: &str) -> anyhow::Result<()> {
        self.all.retain(|d| d.id != id);
        self.save()
    }

    fn save(&self) -> anyhow::Result<()> {
        write_private(&self.path, &serde_json::to_vec_pretty(&self.all)?)
    }
}
