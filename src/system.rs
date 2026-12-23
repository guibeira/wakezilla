#[cfg(not(windows))]
use pnet::datalink;
use std::process::Command;

use crate::keep_awake::locks;

/// Ask the local IPv4 routing table for the preferred source without sending traffic.
#[cfg(any(not(windows), feature = "client-window"))]
pub fn route_ip() -> Option<std::net::IpAddr> {
    use std::net::{Ipv4Addr, UdpSocket};
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

#[allow(dead_code)]
pub fn get_local_mac_addresses() -> Vec<String> {
    #[cfg(windows)]
    {
        Vec::new()
    }
    #[cfg(not(windows))]
    {
        datalink::interfaces()
            .into_iter()
            .filter_map(|iface| iface.mac.map(|mac| mac.to_string()))
            .collect()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AfterFailedSuspend {
    DoNothing,
    PowerOff,
}

/// Since systemd 257 a lock makes the suspend fail even for root. A power-off
/// would then cut the work that the lock protects.
fn after_failed_suspend(
    ignore_locks: bool,
    systemd: bool,
    locks: Result<bool, ()>,
) -> AfterFailedSuspend {
    match locks {
        _ if ignore_locks => AfterFailedSuspend::PowerOff,
        Ok(true) => AfterFailedSuspend::DoNothing,
        Err(()) if systemd => AfterFailedSuspend::DoNothing,
        _ => AfterFailedSuspend::PowerOff,
    }
}

#[allow(dead_code)]
pub fn shutdown_machine(ignore_locks: bool) {
    // Lets development and end-to-end runs use the real binary without risk.
    if cfg!(debug_assertions) && std::env::var_os("WAKEZILLA_DISABLE_POWER").is_some() {
        tracing::warn!("Power action skipped because WAKEZILLA_DISABLE_POWER is set");
        return;
    }
    tracing::warn!("SHUTTING DOWN THE MACHINE IN 5 SECONDS!");
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(5));
        // Try to execute suspend instead of shutdown for linux systems with systemd
        // and fall back to shutdown if suspend is not supported.
        let status = if cfg!(target_os = "linux") {
            let mut suspend = Command::new("systemctl");
            suspend.arg("suspend");
            if ignore_locks {
                suspend.arg("-i");
            }
            if suspend.status().is_ok_and(|s| s.success()) {
                return;
            }
            let active = locks::active().map(|locks| !locks.is_empty());
            let next = after_failed_suspend(
                ignore_locks,
                locks::supported(),
                active.map_err(|error| tracing::warn!("Could not read system locks: {error:#}")),
            );
            if next == AfterFailedSuspend::DoNothing {
                tracing::warn!("The suspend failed and a system lock can be active; staying on");
                return;
            }
            Command::new("shutdown").args(["-h", "now"]).status()
        } else if cfg!(target_os = "macos") {
            Command::new("osascript")
                .args(["-e", "tell app \"System Events\" to shut down"])
                .status()
        } else if cfg!(target_os = "windows") {
            Command::new("shutdown").args(["/h"]).status()
        } else {
            let os_name = std::env::consts::OS;
            tracing::warn!("Unsupported OS for hibernate: {}", os_name);
            Command::new("shutdown").args(["-h", "now"]).status()
        };

        match status {
            Ok(s) if s.success() => (),
            Ok(s) => tracing::warn!("Shutdown command exited with status: {}", s),
            Err(e) => tracing::warn!("Failed to execute shutdown command: {}", e),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_suspend_that_a_lock_refused_never_powers_off() {
        use AfterFailedSuspend::{DoNothing, PowerOff};
        // ignore_locks, systemd, locks, result
        let table = [
            (false, true, Ok(true), DoNothing),
            (false, true, Err(()), DoNothing),
            // Suspend is not supported or not allowed here.
            (false, true, Ok(false), PowerOff),
            (false, false, Err(()), PowerOff),
            (false, false, Ok(false), PowerOff),
            (false, false, Ok(true), DoNothing),
            (true, true, Ok(true), PowerOff),
            (true, true, Ok(false), PowerOff),
            (true, true, Err(()), PowerOff),
            (true, false, Ok(true), PowerOff),
            (true, false, Ok(false), PowerOff),
            (true, false, Err(()), PowerOff),
        ];
        for (ignore_locks, systemd, locks, result) in table {
            assert_eq!(
                after_failed_suspend(ignore_locks, systemd, locks),
                result,
                "ignore_locks={ignore_locks} systemd={systemd} locks={locks:?}"
            );
        }
    }

    #[test]
    fn get_local_mac_addresses_returns_vector() {
        let addrs = get_local_mac_addresses();
        // Ensure any discovered MAC addresses are non-empty strings.
        assert!(addrs.iter().all(|addr| !addr.is_empty()));
    }
}
