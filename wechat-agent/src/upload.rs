//! Sending batches to the server's `/wechat/ingest`.

use crate::config::Config;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

/// Batches stay under this many bytes. Uploads from mainland networks to servers abroad can be
/// throttled to a few KB a second, so each batch has to finish well within the timeout; progress
/// is saved after every batch.
pub const MAX_BATCH_BYTES: usize = 100 * 1024;

#[derive(Serialize, Default)]
pub struct Batch<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub me: Option<&'a str>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub contacts: &'a [crate::reader::Contact],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub groups: &'a [crate::reader::Group],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub messages: &'a [crate::reader::Message],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'a serde_json::Value>,
}

/// What the server says it did with a batch.
#[derive(Deserialize, Default, Debug)]
pub struct Report {
    #[serde(default)]
    pub stored: usize,
}

pub enum SendError {
    /// The server refused the token. Retrying won't help until the settings change.
    Refused(String),
    /// The network, the proxy or the server failed. Worth retrying later.
    Failed(anyhow::Error),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SendError::Refused(s) => write!(f, "{s}"),
            SendError::Failed(e) => write!(f, "{e:#}"),
        }
    }
}

impl From<SendError> for anyhow::Error {
    fn from(e: SendError) -> Self {
        anyhow!("{e}")
    }
}

pub struct Uploader {
    agent: ureq::Agent,
    endpoint: String,
    auth: String,
}

impl Uploader {
    pub fn new(cfg: &Config) -> Result<Self> {
        // ring cross-compiles for Android with the NDK alone; rustls deprecated it only because
        // it lacks post-quantum key exchange, which aws-lc-rs has but needs cmake to build.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(provider)
            .root_certs(ureq::tls::RootCerts::WebPki)
            .build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(Duration::from_secs(120)))
            .http_status_as_error(false)
            .user_agent(format!("wechat-agent/{}", crate::VERSION))
            .build()
            .into();
        Ok(Self {
            agent,
            endpoint: cfg.endpoint(),
            auth: format!("Bearer {}", cfg.token.trim()),
        })
    }

    pub fn send(&self, batch: &Batch) -> Result<Report, SendError> {
        let body = serde_json::to_vec(batch).map_err(|e| SendError::Failed(e.into()))?;
        let mut resp = self
            .agent
            .post(&self.endpoint)
            .header("Authorization", &self.auth)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(|e| SendError::Failed(anyhow!("Couldn't reach {}: {e}", self.endpoint)))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        match status {
            200..=299 => Ok(serde_json::from_str(&text).unwrap_or_default()),
            401 | 403 => Err(SendError::Refused(format!(
                "The server refused the token, status {status}. Run wechat-agent setup with a valid token."
            ))),
            404 => Err(SendError::Failed(anyhow!(
                "{} answered 404. Check the URL, and that the reverse proxy passes /wechat/ingest through.",
                self.endpoint
            ))),
            413 => Err(SendError::Failed(anyhow!(
                "The server or its proxy refused a {} KB batch as too large.",
                body.len() / 1024
            ))),
            _ => Err(SendError::Failed(anyhow!(
                "The server answered {status}: {}",
                text.trim().chars().take(200).collect::<String>()
            ))),
        }
    }
}

/// Splits items into runs whose JSON stays under the batch limit. An item larger than the limit
/// on its own goes alone.
pub fn chunks<T: Serialize>(items: &[T], limit: usize) -> Vec<&[T]> {
    let mut out = Vec::new();
    let (mut start, mut size) = (0, 0);
    for (i, item) in items.iter().enumerate() {
        let n = serde_json::to_vec(item).map_or(0, |v| v.len()) + 1;
        if i > start && size + n > limit {
            out.push(&items[start..i]);
            start = i;
            size = 0;
        }
        size += n;
    }
    if start < items.len() {
        out.push(&items[start..]);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn chunks_respect_the_limit() {
        let items: Vec<String> = (0..10).map(|i| "x".repeat(i * 10)).collect();
        let parts = super::chunks(&items, 120);
        assert_eq!(parts.iter().map(|p| p.len()).sum::<usize>(), 10);
        for p in &parts {
            let size: usize = p.iter().map(|s| s.len() + 3).sum();
            assert!(size <= 120 || p.len() == 1, "{size}");
        }
        assert!(super::chunks::<String>(&[], 10).is_empty());
    }
}
