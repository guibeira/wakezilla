use std::collections::HashMap;
use std::collections::hash_map::Entry;

pub use wakezilla_common::discovery::*;

pub use wakezilla_common::{
    AccessHistory, DiscoveredDevice, Machine, MachineType, NetworkInterface, PortForward,
    ServiceAccessHistory, ServiceVisit, ShutdownSetup, ShutdownSetupStatus, UpdateMachinePayload,
};

#[derive(Clone)]
pub struct DiscoveredMachine {
    pub primary: DiscoveredDevice,
    pub other_ips: Vec<String>,
}

impl DiscoveredMachine {
    pub fn ips(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.primary.ip).chain(&self.other_ips)
    }
}

pub fn group_discovered_machines(devices: Vec<DiscoveredDevice>) -> Vec<DiscoveredMachine> {
    let mut machines: Vec<DiscoveredMachine> = Vec::new();
    let mut by_mac = HashMap::new();
    // The scanner returns rows in numeric IP order. Keep that order for cards and addresses.
    for device in devices {
        match by_mac.entry(device.mac.replace('-', ":").to_ascii_uppercase()) {
            Entry::Vacant(entry) => {
                entry.insert(machines.len());
                machines.push(DiscoveredMachine {
                    primary: device,
                    other_ips: Vec::new(),
                });
            }
            Entry::Occupied(entry) => {
                let machine = &mut machines[*entry.get()];
                if !machine.ips().any(|ip| ip == &device.ip) {
                    machine.other_ips.push(device.ip);
                }
                if machine.primary.hostname.is_none() {
                    machine.primary.hostname = device.hostname;
                }
                if machine.primary.vendor.is_none() {
                    machine.primary.vendor = device.vendor;
                }
            }
        }
    }
    machines
}

pub fn validate_machine_form(machine: &Machine) -> HashMap<String, Vec<String>> {
    let mut errors = HashMap::new();

    if machine.name.trim().is_empty() {
        errors.insert("name".to_string(), vec!["Name is required".to_string()]);
    }

    if machine.ip.parse::<std::net::Ipv4Addr>().is_err() {
        errors.insert("ip".to_string(), vec!["Invalid IP address".to_string()]);
    }

    if let Some(port) = machine.turn_off_port
        && port == 0
    {
        errors.insert(
            "turn_off_port".to_string(),
            vec!["Port must be between 1 and 65535".to_string()],
        );
    }

    if machine.mac.trim().is_empty() {
        errors.insert(
            "mac".to_string(),
            vec!["MAC address is required".to_string()],
        );
    }

    if !machine.mac.trim().is_empty() {
        let is_valid_mac = machine
            .mac
            .chars()
            .filter(|c| c.is_ascii_hexdigit() || *c == ':' || *c == '-')
            .count()
            == machine.mac.len()
            && (machine.mac.len() == 17 || machine.mac.len() == 12);

        if !is_valid_mac {
            errors.insert("mac".to_string(), vec!["Invalid MAC address".to_string()]);
        }
    }

    errors
}

#[cfg(test)]
mod tests {
    #[test]
    fn validate_machine_form_rejects_invalid_ip() {
        let machine = wakezilla_common::Machine {
            name: "x".into(),
            mac: "AA:BB:CC:DD:EE:FF".into(),
            ip: "bad-ip".into(),
            description: None,
            machine_type: Default::default(),
            turn_off_port: None,
            can_be_turned_off: false,
            inactivity_period: 30,
            port_forwards: vec![],
        };

        let errors = super::validate_machine_form(&machine);
        assert!(errors.contains_key("ip"));
    }
}
