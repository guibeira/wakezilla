use serde::{Deserialize, Serialize};

pub mod discovery;
pub use discovery::*;
pub mod onboarding;
pub use onboarding::*;
pub mod keep_awake;
pub use keep_awake::*;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MachineType {
    #[default]
    Server,
    Nas,
    Computer,
    MiniPc,
    RaspberryPi,
    Notebook,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownSetupStatus {
    Disabled,
    Legacy,
    Pending,
    Verified,
    Unreachable,
    KeyMismatch,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ShutdownSetup {
    pub status: ShutdownSetupStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unix_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_command: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct PortForward {
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default)]
    pub description_source: ServiceDescriptionSource,
    pub local_port: u16,
    pub target_port: u16,
    #[serde(default)]
    pub protocol: ServiceProtocol,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_kind: Option<String>,
    #[serde(default)]
    pub name_source: ServiceNameSource,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Machine {
    pub name: String,
    #[serde(default)]
    pub machine_type: MachineType,
    pub mac: String,
    pub ip: String,
    pub description: Option<String>,
    pub turn_off_port: Option<u16>,
    pub can_be_turned_off: bool,
    pub inactivity_period: u32,
    pub port_forwards: Vec<PortForward>,
}

impl Default for Machine {
    fn default() -> Self {
        Self {
            name: "".to_string(),
            machine_type: MachineType::default(),
            mac: "".to_string(),
            ip: "".to_string(),
            description: None,
            turn_off_port: None,
            can_be_turned_off: false,
            inactivity_period: 60,
            port_forwards: vec![],
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct AddMachinePayload {
    #[serde(default)]
    pub machine_type: Option<MachineType>,
    pub mac: String,
    pub ip: String,
    pub name: String,
    pub description: Option<String>,
    pub turn_off_port: Option<u16>,
    pub can_be_turned_off: bool,
    pub inactivity_period: Option<u32>,
    pub port_forwards: Option<Vec<PortForward>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct UpdateMachinePayload {
    #[serde(default)]
    pub machine_type: Option<MachineType>,
    pub mac: String,
    pub ip: String,
    pub name: String,
    pub description: Option<String>,
    pub turn_off_port: Option<u16>,
    pub can_be_turned_off: bool,
    pub inactivity_period: Option<u32>,
    pub port_forwards: Option<Vec<PortForward>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct DeleteMachinePayload {
    pub mac: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct NetworkInterface {
    pub name: String,
    pub ip: String,
    pub mac: String,
    pub is_up: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct DiscoveredDevice {
    pub ip: String,
    pub mac: String,
    pub hostname: Option<String>,
    /// Organization registered for the MAC prefix in the IEEE database.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ServiceVisit {
    pub timestamp_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_ip: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ServiceAccessHistory {
    pub name: Option<String>,
    pub local_port: u16,
    pub target_port: u16,
    pub timestamps: Vec<i64>,
    #[serde(default)]
    pub visits: Vec<ServiceVisit>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct AccessHistory {
    pub services: Vec<ServiceAccessHistory>,
}
