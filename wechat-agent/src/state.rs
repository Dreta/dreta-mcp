//! `state.json`: how far the agent has sent, so a restart picks up where it stopped.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize, Default)]
pub struct State {
    /// The database this state belongs to. Another one, after signing in to a different
    /// account, starts over.
    #[serde(default)]
    pub db: String,
    /// WeChat's local `msgId` of the last message the server accepted.
    #[serde(default)]
    pub cursor: i64,
    /// Hashes of the contacts and groups last sent, to send them again only when they change.
    #[serde(default)]
    pub contacts_hash: u64,
    #[serde(default)]
    pub groups_hash: u64,
    /// When contacts and groups were last sent in full, in milliseconds.
    #[serde(default)]
    pub people_sent_at: i64,
}

impl State {
    pub fn load(home: &Path) -> Self {
        std::fs::read(home.join("state.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, home: &Path) -> anyhow::Result<()> {
        crate::write_private(&home.join("state.json"), &serde_json::to_vec_pretty(self)?)
    }
}
