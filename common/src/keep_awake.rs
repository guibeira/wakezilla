//! Wire types shared by the client service, the proxy and the dashboard.

use serde::{Deserialize, Serialize};

pub const DEFAULT_GRACE_MINUTES: u32 = 10;
pub const MAX_GRACE_MINUTES: u32 = 24 * 60;
pub const MAX_HOLD_SECS: u64 = 30 * 24 * 60 * 60;

/// Contents of `keep-awake.toml`, also used as JSON on the API.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct KeepAwakeRules {
    pub grace_minutes: u32,
    pub respect_system_locks: bool,
    pub process: Vec<ProcessRule>,
}

impl Default for KeepAwakeRules {
    fn default() -> Self {
        Self {
            grace_minutes: DEFAULT_GRACE_MINUTES,
            respect_system_locks: true,
            process: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProcessRule {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_contains: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_io_kbps: Option<u64>,
}

impl KeepAwakeRules {
    pub fn validate(&self) -> Result<(), String> {
        if self.grace_minutes > MAX_GRACE_MINUTES {
            return Err(format!(
                "grace_minutes must be between 0 and {MAX_GRACE_MINUTES}"
            ));
        }
        for rule in &self.process {
            if rule.name.trim().is_empty() {
                return Err("Each process needs a name".into());
            }
            if rule.args_contains.as_deref().is_some_and(str::is_empty) {
                return Err(format!("args_contains is empty for {}", rule.name));
            }
            if rule.min_io_kbps == Some(0) {
                return Err(format!("min_io_kbps must be 1 or more for {}", rule.name));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AwakeState {
    /// Nothing prevents an automatic shutdown.
    #[default]
    Idle,
    /// Work is active.
    Busy,
    /// Work ended and the final wait is running.
    Grace,
}

/// Current state of one rule, in the same order as `KeepAwakeRules::process`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct RuleStatus {
    pub running: bool,
    /// The rule keeps the machine on now.
    pub active: bool,
    /// Absent until two samples exist or when nothing matches.
    pub io_kbps: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HoldSource {
    /// `wakezilla hold`.
    #[default]
    Cli,
    /// "Keep on for..." in a screen or in the tray.
    KeepOn,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Hold {
    pub id: u64,
    pub reason: String,
    pub source: HoldSource,
    pub pid: Option<u32>,
    pub remaining_secs: Option<u64>,
}

/// Response of `GET /keep-awake` and of a successful `PUT /keep-awake`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct KeepAwakeView {
    pub hostname: String,
    pub rules: KeepAwakeRules,
    /// SHA-256 of the loaded file, or `absent`.
    pub revision: String,
    /// Set when the file is invalid. Screens must not save over it.
    pub file_error: Option<String>,
    pub state: AwakeState,
    pub reasons: Vec<String>,
    pub grace_remaining_secs: Option<u64>,
    pub rule_status: Vec<RuleStatus>,
    pub holds: Vec<Hold>,
    /// Linux with systemd.
    pub system_locks_supported: bool,
    pub system_locks: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct UpdateKeepAwake {
    pub revision: String,
    pub rules: KeepAwakeRules,
}

/// One line per program name in `GET /processes`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RunningProgram {
    pub name: String,
    pub io_kbps: u64,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct NewHold {
    pub reason: String,
    #[serde(default)]
    pub source: HoldSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct HoldCreated {
    pub id: u64,
}

/// `409` body of the client's `POST /machines/turn-off`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct TurnOffRefusal {
    pub state: AwakeState,
    pub reasons: Vec<String>,
    pub retry_after_secs: u64,
}

/// Optional JSON body of the proxy's `POST /api/machines/:mac/remote-turn-off`.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct RemoteTurnOff {
    #[serde(default)]
    pub force: bool,
}

/// `409` body of the proxy's `POST /api/machines/:mac/remote-turn-off`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RemoteTurnOffRefusal {
    pub message: String,
    pub state: AwakeState,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KeepAwakeErrorCode {
    /// The machine did not answer.
    Unreachable,
    /// The client is older than this feature.
    OutdatedClient,
    /// The client refused the signature: wrong key or clocks that differ.
    KeyRejected,
    /// The proxy or the client has no key.
    KeyMissing,
    /// The rules changed since they were read.
    StaleRevision,
    /// `keep-awake.toml` is invalid or was edited by hand after it was loaded.
    FileNeedsAttention,
    /// The machine is already shutting down.
    ShuttingDown,
}

/// Body of every error on the keep-awake routes, on the client and on the proxy.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct KeepAwakeError {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<KeepAwakeErrorCode>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(name: &str) -> ProcessRule {
        ProcessRule {
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn an_empty_document_uses_the_defaults() {
        let rules: KeepAwakeRules = serde_json::from_str("{}").unwrap();
        assert_eq!(rules.grace_minutes, 10);
        assert!(rules.respect_system_locks);
        assert!(rules.process.is_empty());
    }

    #[test]
    fn unknown_keys_are_errors() {
        assert!(serde_json::from_str::<KeepAwakeRules>(r#"{"grace":1}"#).is_err());
        assert!(serde_json::from_str::<KeepAwakeRules>(
            r#"{"process":[{"name":"a","min_io_kpbs":5}]}"#
        )
        .is_err());
    }

    #[test]
    fn validation_refuses_rules_that_never_match_or_never_release() {
        let with = |process| KeepAwakeRules {
            process: vec![process],
            ..Default::default()
        };
        assert!(with(rule("qbittorrent")).validate().is_ok());
        assert!(with(rule("  ")).validate().is_err());
        assert!(with(ProcessRule {
            min_io_kbps: Some(0),
            ..rule("a")
        })
        .validate()
        .is_err());
        assert!(with(ProcessRule {
            args_contains: Some(String::new()),
            ..rule("a")
        })
        .validate()
        .is_err());
        assert!(KeepAwakeRules {
            grace_minutes: MAX_GRACE_MINUTES + 1,
            ..Default::default()
        }
        .validate()
        .is_err());
    }
}
