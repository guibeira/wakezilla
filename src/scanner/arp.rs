use super::lan::is_peer;
use anyhow::{bail, ensure, Context, Result};
use ipnetwork::Ipv4Network;
use pnet::datalink::{self, Channel, Config, NetworkInterface};
use pnet::packet::arp::{ArpHardwareTypes, ArpOperations, ArpPacket, MutableArpPacket};
use pnet::packet::ethernet::{EtherTypes, EthernetPacket, MutableEthernetPacket};
use pnet::packet::{MutablePacket, Packet};
use pnet::util::MacAddr;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

type Neighbors = BTreeSet<(Ipv4Addr, MacAddr)>;

fn check_request(request: &oneshot::Sender<()>) -> Result<()> {
    ensure!(!request.is_closed(), "Network scan cancelled");
    Ok(())
}

pub(super) fn discover(
    iface: &NetworkInterface,
    net: Ipv4Network,
    mac: MacAddr,
    request: &oneshot::Sender<()>,
) -> Result<Neighbors> {
    check_request(request)?;
    let config = Config {
        read_timeout: Some(Duration::from_millis(100)),
        write_timeout: Some(Duration::from_secs(1)),
        ..Default::default()
    };
    let (mut tx, mut rx) = match datalink::channel(iface, config) {
        Ok(Channel::Ethernet(tx, rx)) => (tx, rx),
        Ok(_) => bail!("Interface does not support Ethernet discovery"),
        #[cfg(target_os = "linux")]
        Err(err) if err.kind() == ErrorKind::PermissionDenied => {
            return kernel_neighbors(iface, net, request)
        }
        #[cfg(target_os = "macos")]
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::PermissionDenied | ErrorKind::NotFound
            ) =>
        {
            return kernel_neighbors(iface, net, request)
        }
        Err(err) => return Err(err).context("Cannot open the interface for ARP discovery"),
    };

    std::thread::scope(|scope| {
        let sender = scope.spawn(move || -> Result<()> {
            for pass in 0..2 {
                if pass > 0 {
                    std::thread::sleep(Duration::from_millis(250));
                }
                for ip in net.iter().filter(|&ip| is_peer(net, &iface.ips, ip)) {
                    check_request(request)?;
                    let frame = arp_request(mac, net.ip(), ip)?;
                    tx.send_to(&frame, None)
                        .context("ARP send buffer unavailable")?
                        .context("Failed to send ARP request")?;
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            Ok(())
        });
        let mut neighbors = Neighbors::new();
        let mut sent_at = None;
        loop {
            check_request(request)?;
            if sender.is_finished()
                && sent_at.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(2)
            {
                break;
            }
            match rx.next() {
                Ok(bytes) => {
                    if let Some((ip, peer_mac)) = arp_reply(bytes, net.ip(), mac) {
                        if is_peer(net, &iface.ips, ip) {
                            neighbors.insert((ip, peer_mac));
                        }
                    }
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                    ) => {}
                Err(err) => return Err(err).context("Failed to receive ARP replies"),
            }
        }
        sender
            .join()
            .map_err(|_| anyhow::anyhow!("ARP sender stopped unexpectedly"))??;
        Ok(neighbors)
    })
}

fn arp_request(mac: MacAddr, source: Ipv4Addr, target: Ipv4Addr) -> Result<[u8; 42]> {
    let mut bytes = [0; 42];
    let mut frame = MutableEthernetPacket::new(&mut bytes).context("Invalid Ethernet buffer")?;
    frame.set_destination(MacAddr::broadcast());
    frame.set_source(mac);
    frame.set_ethertype(EtherTypes::Arp);
    let mut arp = MutableArpPacket::new(frame.payload_mut()).context("Invalid ARP buffer")?;
    arp.set_hardware_type(ArpHardwareTypes::Ethernet);
    arp.set_protocol_type(EtherTypes::Ipv4);
    arp.set_hw_addr_len(6);
    arp.set_proto_addr_len(4);
    arp.set_operation(ArpOperations::Request);
    arp.set_sender_hw_addr(mac);
    arp.set_sender_proto_addr(source);
    arp.set_target_proto_addr(target);
    Ok(bytes)
}

fn arp_reply(bytes: &[u8], source: Ipv4Addr, mac: MacAddr) -> Option<(Ipv4Addr, MacAddr)> {
    let frame = EthernetPacket::new(bytes)?;
    let arp = ArpPacket::new(frame.payload())?;
    let peer = arp.get_sender_hw_addr();
    (frame.get_ethertype() == EtherTypes::Arp
        && arp.get_operation() == ArpOperations::Reply
        && arp.get_hardware_type() == ArpHardwareTypes::Ethernet
        && arp.get_protocol_type() == EtherTypes::Ipv4
        && arp.get_hw_addr_len() == 6
        && arp.get_proto_addr_len() == 4
        && arp.get_target_proto_addr() == source
        && arp.get_target_hw_addr() == mac
        && !peer.is_zero()
        && peer.is_unicast())
    .then(|| (arp.get_sender_proto_addr(), peer))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn kernel_neighbors(
    iface: &NetworkInterface,
    net: Ipv4Network,
    request: &oneshot::Sender<()>,
) -> Result<Neighbors> {
    use std::net::UdpSocket;
    let socket = UdpSocket::bind((net.ip(), 0))?;
    let socket_ref = socket2::SockRef::from(&socket);
    #[cfg(target_os = "linux")]
    let binding = socket_ref.bind_device(Some(iface.name.as_bytes()));
    #[cfg(target_os = "macos")]
    let binding = socket_ref.bind_device_by_index_v4(Some(
        std::num::NonZeroU32::new(iface.index).context("Invalid interface index")?,
    ));
    binding.context("Cannot select the interface for neighbor discovery")?;
    socket.set_ttl(1)?;
    socket.set_write_timeout(Some(Duration::from_secs(1)))?;
    let mut targets = net
        .iter()
        .filter(|&ip| is_peer(net, &iface.ips, ip))
        .peekable();
    let mut neighbors = Neighbors::new();
    while targets.peek().is_some() {
        // Keep pending ARP resolutions within the kernel neighbor table capacity.
        let batch: Vec<_> = targets.by_ref().take(256).collect();
        for &ip in &batch {
            check_request(request)?;
            // An empty datagram to the discard port asks the kernel to resolve the MAC.
            match socket.send_to(&[], (ip, 9)) {
                Ok(_) => {}
                #[cfg(target_os = "macos")]
                Err(err)
                    if matches!(
                        err.raw_os_error(),
                        Some(libc::EHOSTDOWN | libc::EHOSTUNREACH)
                    ) => {}
                Err(err) => return Err(err).context("Failed to request LAN neighbor resolution"),
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        // Give the kernel time to resolve or retry outstanding neighbors.
        for _ in 0..30 {
            check_request(request)?;
            std::thread::sleep(Duration::from_millis(100));
        }
        #[cfg(target_os = "linux")]
        let table =
            std::fs::read_to_string("/proc/net/arp").context("Cannot read the Linux ARP table")?;
        #[cfg(target_os = "macos")]
        let table = macos_arp_table(&iface.name)?;
        neighbors.extend(
            table
                .lines()
                .filter_map(|line| kernel_neighbor(line, &iface.name))
                .filter(|(ip, _)| batch.binary_search(ip).is_ok()),
        );
    }
    Ok(neighbors)
}

#[cfg(target_os = "linux")]
fn kernel_neighbor(line: &str, interface: &str) -> Option<(Ipv4Addr, MacAddr)> {
    let mut fields = line.split_whitespace();
    let ip = fields.next()?.parse().ok()?;
    let _hardware = fields.next()?;
    let flags = u32::from_str_radix(fields.next()?.strip_prefix("0x")?, 16).ok()?;
    let mac: MacAddr = fields.next()?.parse().ok()?;
    let device = fields.nth(1)?;
    (device == interface && flags & 0x2 != 0 && !mac.is_zero() && mac.is_unicast())
        .then_some((ip, mac))
}

#[cfg(target_os = "macos")]
fn macos_arp_table(interface: &str) -> Result<String> {
    let output = std::process::Command::new("/usr/sbin/arp")
        .args(["-an", "-i", interface])
        .output()
        .context("Cannot read the macOS ARP table")?;
    ensure!(
        output.status.success(),
        "Cannot read the macOS ARP table: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8(output.stdout).context("Invalid macOS ARP table output")
}

#[cfg(target_os = "macos")]
fn kernel_neighbor(line: &str, interface: &str) -> Option<(Ipv4Addr, MacAddr)> {
    let mut fields = line.split_whitespace();
    let ip = fields
        .nth(1)?
        .strip_prefix('(')?
        .strip_suffix(')')?
        .parse()
        .ok()?;
    let at = fields.next()?;
    let mac: MacAddr = fields.next()?.parse().ok()?;
    let on = fields.next()?;
    let device = fields.next()?;
    (at == "at" && on == "on" && device == interface && !mac.is_zero() && mac.is_unicast())
        .then_some((ip, mac))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_scan_stops_before_opening_the_interface() {
        let mac = MacAddr::new(2, 0, 0, 0, 0, 1);
        let net: Ipv4Network = "192.0.2.1/24".parse().unwrap();
        let iface = NetworkInterface {
            name: "fixture".into(),
            description: String::new(),
            index: 0,
            mac: Some(mac),
            ips: vec![net.into()],
            flags: 0,
        };
        let (request, lifetime) = oneshot::channel();
        drop(lifetime);
        let error = discover(&iface, net, mac, &request).unwrap_err();
        assert_eq!(error.to_string(), "Network scan cancelled");
    }

    #[test]
    fn accepts_arp_replies_addressed_to_the_scanner() {
        let source = Ipv4Addr::new(10, 0, 0, 2);
        let peer = Ipv4Addr::new(10, 0, 0, 3);
        let mac = MacAddr::new(2, 0, 0, 0, 0, 2);
        let peer_mac = MacAddr::new(2, 0, 0, 0, 0, 3);
        let mut bytes = arp_request(peer_mac, peer, source).unwrap();
        assert_eq!(arp_reply(&bytes, source, mac), None);
        let mut frame = MutableEthernetPacket::new(&mut bytes).unwrap();
        frame.set_destination(mac);
        let mut arp = MutableArpPacket::new(frame.payload_mut()).unwrap();
        arp.set_operation(ArpOperations::Reply);
        arp.set_target_hw_addr(mac);
        assert_eq!(arp_reply(&bytes, source, mac), Some((peer, peer_mac)));
        assert_eq!(arp_reply(&bytes, peer, mac), None);
        assert_eq!(arp_reply(&bytes[..20], source, mac), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn neighbor_table_keeps_distinct_ip_mac_pairs_and_rejects_incomplete_entries() {
        let lines = [
            "10.0.0.3 0x1 0x2 02:00:00:00:00:01 * lan",
            "10.0.0.2 0x1 0x6 02:00:00:00:00:01 * lan",
            "10.0.0.2 0x1 0x2 02:00:00:00:00:02 * lan",
            "10.0.0.2 0x1 0x2 02:00:00:00:00:02 * lan",
            "10.0.0.4 0x1 0x0 00:00:00:00:00:00 * lan",
            "10.0.0.5 0x1 0x2 02:00:00:00:00:01 * other",
        ];
        let neighbors: Neighbors = lines
            .iter()
            .filter_map(|l| kernel_neighbor(l, "lan"))
            .collect();
        assert_eq!(
            neighbors
                .iter()
                .map(|(ip, _)| ip.to_string())
                .collect::<Vec<_>>(),
            ["10.0.0.2", "10.0.0.2", "10.0.0.3"]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn neighbor_table_reads_only_resolved_unicast_macs_on_the_requested_interface() {
        let lines = [
            "? (192.0.2.1) at 2:a:0:ab:1:f on en0 ifscope [ethernet]",
            "? (192.0.2.2) at (incomplete) on en0 ifscope [ethernet]",
            "? (192.0.2.3) at 2:a:0:ab:1:f on en1 ifscope [ethernet]",
            "? (192.0.2.4) at ff:ff:ff:ff:ff:ff on en0 ifscope [ethernet]",
        ];
        let neighbors: Neighbors = lines
            .iter()
            .filter_map(|line| kernel_neighbor(line, "en0"))
            .collect();
        assert_eq!(
            neighbors,
            Neighbors::from([(
                "192.0.2.1".parse().unwrap(),
                MacAddr::new(2, 10, 0, 171, 1, 15)
            )])
        );
    }
}
