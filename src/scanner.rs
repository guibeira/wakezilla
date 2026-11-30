use anyhow::Result;
use serde::Serialize;

#[cfg(not(windows))]
mod arp;
#[cfg(not(windows))]
mod hostname;
#[cfg(not(windows))]
mod lan;

#[derive(Serialize, Debug, Clone)]
pub struct DiscoveredDevice {
    pub ip: String,
    pub mac: String,
    pub hostname: Option<String>,
}

#[derive(Serialize, Debug, Clone)]
pub struct NetworkInterface {
    pub name: String,
    pub ip: String,
    pub mac: String,
    pub is_up: bool,
}

impl NetworkInterface {
    pub async fn list_interfaces() -> Result<Vec<NetworkInterface>> {
        #[cfg(windows)]
        return Ok(Vec::new());
        #[cfg(not(windows))]
        Ok(lan::interfaces())
    }

    pub async fn scan_network_with_interface(
        interface_name: Option<&str>,
    ) -> Result<Vec<DiscoveredDevice>> {
        #[cfg(windows)]
        {
            let _ = interface_name;
            anyhow::bail!(
                "Network scanning is not available in Windows builds because \
                 ARP scanning through pnet requires the external Npcap/WinPcap \
                 Packet.lib SDK at link time. Wake-on-LAN, proxy, client, TUI, \
                 setup, service, and update commands remain supported."
            );
        }

        #[cfg(not(windows))]
        lan::scan(interface_name).await
    }
}
