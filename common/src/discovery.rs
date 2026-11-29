//! Shared contracts for discovery, review, and import of a client's web services.

use serde::{Deserialize, Serialize};

/// Protocol used to open a saved service through its TCP forwarder.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceProtocol {
    #[default]
    Http,
    Https,
    Tcp,
}

impl ServiceProtocol {
    pub fn scheme(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Tcp => "tcp",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceNameSource {
    #[default]
    Manual,
    Detected,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceDescriptionSource {
    #[default]
    Detected,
    Manual,
}

pub const MAX_SERVICE_DESCRIPTION_CHARS: usize = 1024;
pub const MAX_SERVICE_ICON_FILE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_SERVICE_ICON_BYTES: usize = 512 * 1024;
pub const SERVICE_ICON_SIZE: u32 = 256;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UploadedServiceIcon {
    pub icon_url: String,
}

pub fn is_custom_service_icon_url(url: &str) -> bool {
    url.strip_prefix("/api/service-icons/custom-")
        .is_some_and(|hash| {
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServicePortMode {
    #[default]
    All,
    Custom,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StartServiceScan {
    #[serde(default)]
    pub mode: ServicePortMode,
    #[serde(default)]
    pub ports: String,
    /// An explicit exception for this discovery job only, never for other clients.
    #[serde(default)]
    pub allow_invalid_certificates: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceScanState {
    Running,
    Cancelling,
    Cancelled,
    Completed,
    Failed,
}

impl ServiceScanState {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Cancelling)
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ServiceScanErrors {
    pub connection: u32,
    pub timeout: u32,
    pub tls: u32,
    pub invalid_response: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ServiceScanIssue {
    pub target_port: u16,
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct DiscoveredService {
    pub id: String,
    pub target_port: u16,
    pub protocol: ServiceProtocol,
    pub http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_probe_error: Option<String>,
    pub suggested_name: Option<String>,
    pub service_kind: Option<String>,
    pub page_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon_url: Option<String>,
    pub server: Option<String>,
    pub evidence: Vec<String>,
    pub body_truncated: bool,
    pub certificate_unverified: bool,
    pub already_configured: bool,
    pub local_port: Option<u16>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ServiceScan {
    pub id: String,
    pub machine_mac: String,
    pub machine_ip: String,
    pub state: ServiceScanState,
    pub total_ports: u32,
    pub checked_ports: u32,
    pub results: Vec<DiscoveredService>,
    pub errors: ServiceScanErrors,
    /// Bounded examples of failures, rather than an entry for every closed port.
    pub issues: Vec<ServiceScanIssue>,
    pub created_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ImportServiceSelection {
    pub result_id: String,
    pub name: String,
    pub local_port: u16,
    /// Omit to use the detected description. An empty string clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ImportServices {
    pub services: Vec<ImportServiceSelection>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ImportedServices {
    pub machine: crate::Machine,
    pub added: usize,
    pub already_configured: usize,
}

pub struct KnownService {
    pub name: &'static str,
    pub icon: Option<&'static str>,
}

/// Port-based suggestions, not proof of the application listening on that port.
pub fn known_service(port: u16) -> Option<KnownService> {
    match port {
        22 => Some(KnownService {
            name: "SSH",
            icon: Some("/images/services/ssh.svg"),
        }),
        11434 => Some(KnownService {
            name: "Ollama",
            icon: None,
        }),
        _ => None,
    }
}

/// A recognized product takes priority over a port suggestion when choosing a local icon.
pub fn known_service_icon(kind: Option<&str>, port: u16) -> Option<&'static str> {
    match kind {
        Some("ssh") => Some("/images/services/ssh.svg"),
        Some(_) => None,
        None => known_service(port).and_then(|service| service.icon),
    }
}

/// Stable local URL for a downloaded favicon, shared by scan results and saved cards.
pub fn service_favicon_url(ip: &str, protocol: ServiceProtocol, port: u16) -> Option<String> {
    if protocol == ServiceProtocol::Tcp {
        return None;
    }
    let ip = ip.parse::<std::net::Ipv4Addr>().ok()?;
    (port != 0).then(|| {
        format!(
            "/api/service-icons/{}-{:08x}-{port:04x}",
            protocol.scheme(),
            u32::from(ip)
        )
    })
}

/// Parse explicit ports and inclusive ranges, rejecting empty or invalid entries.
pub fn parse_service_ports(input: &str) -> Result<Vec<u16>, String> {
    if input.len() > 4096 {
        return Err("The port list is too long.".into());
    }
    let input = input.replace('–', "-");
    let mut ranges = Vec::new();
    for entry in input.split(',').map(str::trim) {
        let parse = |s: &str| {
            s.trim()
                .parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| "Enter ports from 1 to 65535.".to_owned())
        };
        if let Some((first, last)) = entry.split_once('-') {
            let first = parse(first)?;
            let last = parse(last)?;
            if first > last {
                return Err("The start of a range must not exceed its end.".into());
            }
            ranges.push((first, last));
        } else {
            let port = parse(entry)?;
            ranges.push((port, port));
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(u16, u16)> = Vec::new();
    for (first, last) in ranges {
        if let Some(previous) = merged
            .last_mut()
            .filter(|previous| first <= previous.1.saturating_add(1))
        {
            previous.1 = previous.1.max(last);
        } else {
            merged.push((first, last));
        }
    }
    Ok(merged
        .into_iter()
        .flat_map(|(first, last)| first..=last)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_ports_merge_ranges_and_remove_duplicates() {
        assert_eq!(
            parse_service_ports("80, 443, 8000–8002, 8001").unwrap(),
            vec![80, 443, 8000, 8001, 8002]
        );
    }

    #[test]
    fn repeated_overlapping_ranges_expand_only_unique_ports() {
        let input = std::iter::repeat_n("1-65535", 400)
            .collect::<Vec<_>>()
            .join(",");
        let ports = parse_service_ports(&input).unwrap();
        assert_eq!(ports.len(), 65535);
        assert_eq!((ports[0], ports[65534]), (1, 65535));
    }

    #[test]
    fn custom_ports_reject_invalid_or_empty_entries() {
        for input in ["", "0", "65536", "80,", "81-80", "1-2-3", "-1"] {
            assert!(parse_service_ports(input).is_err(), "{input}");
        }
    }

    #[test]
    fn complete_range_includes_last_port_without_overflow() {
        let ports = parse_service_ports("1-65535").unwrap();
        assert_eq!(ports.len(), 65535);
        assert_eq!(ports.last(), Some(&65535));
    }

    #[test]
    fn legacy_services_default_to_http_and_manual_names() {
        let service: crate::PortForward =
            serde_json::from_str(r#"{"name":"SSH","local_port":2222,"target_port":22}"#).unwrap();
        assert_eq!(service.protocol, ServiceProtocol::Http);
        assert_eq!(service.name_source, ServiceNameSource::Manual);
    }
}
