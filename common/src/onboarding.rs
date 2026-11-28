use serde::{Deserialize, Serialize};

use crate::{Machine, PortForward};

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingDisposition {
    #[default]
    Welcome,
    Skipped,
    Completed,
}

/// Instance-wide setup progress. It is independent of the current machine count.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct OnboardingState {
    pub disposition: OnboardingDisposition,
    pub pending_machine: Option<Machine>,
    #[serde(default)]
    pub pending_registered: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum OnboardingAction {
    Skip,
    Resume { mac: String },
    Complete { mac: String },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RegisteredMachine {
    pub onboarding: OnboardingState,
    pub machine: Machine,
}

/// Compare the original service before changing it, to reject stale editors.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EditService {
    pub expected: PortForward,
    pub service: PortForward,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DeleteService {
    pub expected: PortForward,
}
