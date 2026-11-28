use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::collections::VecDeque;
use std::env;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::debug;

use crate::config::{Config, DEFAULT_ACCESS_HISTORY_PATH};

pub fn service_key(mac: &str, local_port: u16) -> String {
    format!("{}-{}", mac, local_port)
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn access_log_path() -> PathBuf {
    let path = if let Ok(p) = env::var("WAKEZILLA__STORAGE__ACCESS_HISTORY_PATH") {
        PathBuf::from(p)
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(DEFAULT_ACCESS_HISTORY_PATH)
    };
    if path.is_absolute() {
        path
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum StoredVisit {
    Legacy(i64),
    Detailed(wakezilla_common::ServiceVisit),
}

impl StoredVisit {
    fn timestamp(&self) -> i64 {
        match self {
            Self::Legacy(time) => *time,
            Self::Detailed(visit) => visit.timestamp_ms,
        }
    }
    fn visit(&self) -> wakezilla_common::ServiceVisit {
        match self {
            Self::Legacy(time) => wakezilla_common::ServiceVisit {
                timestamp_ms: *time,
                client_ip: None,
            },
            Self::Detailed(visit) => visit.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessLog {
    #[serde(flatten)]
    inner: HashMap<String, VecDeque<StoredVisit>>,
    #[serde(skip)]
    max_records: usize,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl AccessLog {
    #[allow(dead_code)]
    pub fn new(max_records: usize) -> Self {
        Self::new_with_path(max_records, None)
    }

    fn new_with_path(max_records: usize, path: Option<PathBuf>) -> Self {
        Self {
            inner: HashMap::new(),
            max_records,
            path,
        }
    }

    #[allow(dead_code)] // Compatibility for timestamp-only producers and legacy callers.
    pub fn record(&mut self, key: &str, ts: i64) {
        self.append(key, StoredVisit::Legacy(ts));
    }

    pub fn record_from(&mut self, key: &str, ts: i64, client_ip: IpAddr) {
        self.append(
            key,
            StoredVisit::Detailed(wakezilla_common::ServiceVisit {
                timestamp_ms: ts,
                client_ip: Some(client_ip.to_string()),
            }),
        );
    }

    fn append(&mut self, key: &str, visit: StoredVisit) {
        if self.max_records == 0 {
            return;
        }
        let buf = self.inner.entry(key.to_string()).or_default();
        buf.push_back(visit);
        while buf.len() > self.max_records {
            buf.pop_front();
        }
    }

    pub fn get(&self, key: &str) -> Vec<i64> {
        self.inner
            .get(key)
            .map(|b| b.iter().map(StoredVisit::timestamp).collect())
            .unwrap_or_default()
    }

    pub fn visits(&self, key: &str) -> Vec<wakezilla_common::ServiceVisit> {
        self.inner
            .get(key)
            .map(|visits| visits.iter().map(StoredVisit::visit).collect())
            .unwrap_or_default()
    }

    #[allow(dead_code)]
    pub fn load(max_records: usize) -> Self {
        let path = access_log_path();
        Self::load_from_path(max_records, path)
    }

    pub fn load_with_config(max_records: usize, config: &Config) -> Self {
        let path = absolute_path(&config.storage.access_history_path);
        Self::load_from_path(max_records, path)
    }

    pub fn load_from_path(max_records: usize, path: PathBuf) -> Self {
        let mut log = match fs::read_to_string(&path) {
            Ok(data) => serde_json::from_str(&data).unwrap_or_else(|e| {
                tracing::warn!("Failed to parse access history at {}: {e}", path.display());
                Self::new_with_path(max_records, Some(path.clone()))
            }),
            Err(_) => Self::new_with_path(max_records, Some(path.clone())),
        };
        log.max_records = max_records;
        log.path = Some(path);
        log
    }

    pub fn save(&self) -> Result<()> {
        let path = self.path.clone().unwrap_or_else(access_log_path);
        let data = serde_json::to_string(self).context("Failed to serialize access history")?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!(
                    "Failed to create access history directory {}",
                    parent.display()
                )
            })?;
        }
        fs::write(&path, data)
            .with_context(|| format!("Failed to write access history to {}", path.display()))?;
        debug!("Saved access history to {}", path.display());
        Ok(())
    }
}

fn absolute_path(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_ips_and_legacy_events_survive_persistence_and_caps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        std::fs::write(&path, r#"{"service":[1000,2000]}"#).unwrap();
        let mut log = AccessLog::load_from_path(3, path.clone());
        log.record_from("service", 3000, "192.0.2.10".parse().unwrap());
        log.record_from("service", 3000, "2001:db8::1".parse().unwrap());
        log.save().unwrap();
        let log = AccessLog::load_from_path(3, path);
        assert_eq!(log.get("service"), vec![2000, 3000, 3000]);
        let visits = log.visits("service");
        assert_eq!(visits[0].client_ip, None);
        assert_eq!(visits[1].client_ip.as_deref(), Some("192.0.2.10"));
        assert_eq!(visits[2].client_ip.as_deref(), Some("2001:db8::1"));
    }

    #[test]
    fn record_appends_timestamps() {
        let mut log = AccessLog::new(2000);
        log.record("aa-80", 1);
        log.record("aa-80", 2);
        assert_eq!(log.get("aa-80"), vec![1, 2]);
    }

    #[test]
    fn record_caps_at_1000_dropping_oldest() {
        let mut log = AccessLog::new(1000);
        for i in 0..1100 {
            log.record("aa-80", i);
        }
        let got = log.get("aa-80");
        assert_eq!(got.len(), 1000);
        assert_eq!(got.first(), Some(&100));
        assert_eq!(got.last(), Some(&1099));
    }

    #[test]
    fn record_respects_configured_cap() {
        let mut log = AccessLog::new(3);
        for i in 0..10 {
            log.record("k", i);
        }
        let got = log.get("k");
        assert_eq!(got.len(), 3);
        assert_eq!(got, vec![7, 8, 9]);
    }

    #[test]
    fn get_missing_key_is_empty() {
        let log = AccessLog::new(2000);
        assert!(log.get("nope").is_empty());
    }

    #[test]
    fn record_disabled_when_cap_zero() {
        let mut log = AccessLog::new(0);
        log.record("k", 1);
        log.record("k", 2);
        assert!(log.get("k").is_empty());
    }

    #[test]
    fn service_key_format() {
        assert_eq!(service_key("AA:BB", 1234), "AA:BB-1234");
    }
}
