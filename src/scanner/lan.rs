use super::{arp, hostname, DiscoveredDevice, NetworkInterface};
use anyhow::{bail, Context, Result};
use futures_util::{stream, StreamExt};
use ipnetwork::{IpNetwork, Ipv4Network};
use pnet::datalink::{self, NetworkInterface as Interface};
use pnet::util::MacAddr;
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use tokio::sync::{oneshot, Semaphore};

const MIN_SCAN_PREFIX: u8 = 22;
static ARP_SCAN_SLOTS: Semaphore = Semaphore::const_new(2);

fn subnets(ips: &[IpNetwork]) -> Vec<Ipv4Network> {
    let mut networks: Vec<_> = ips
        .iter()
        .filter_map(|ip| match ip {
            IpNetwork::V4(net) if (1..32).contains(&net.prefix()) => Some(*net),
            _ => None,
        })
        .collect();
    // A host-only alias has no peers. Scan overlapping LAN prefixes just once.
    networks.sort_by_key(|net| net.prefix());
    let mut unique: Vec<Ipv4Network> = Vec::new();
    for net in networks {
        if !unique.iter().any(|other| other.contains(net.ip())) {
            unique.push(net);
        }
    }
    unique
        .into_iter()
        .filter_map(|net| Ipv4Network::new(net.ip(), net.prefix().max(MIN_SCAN_PREFIX)).ok())
        .collect()
}

fn scan_interfaces() -> Vec<Interface> {
    // UDP connect selects a source via the OS routing table without sending a packet.
    let route_ip = (|| -> std::io::Result<IpAddr> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
        Ok(socket.local_addr()?.ip())
    })()
    .ok();
    let mut interfaces: Vec<_> = datalink::interfaces()
        .into_iter()
        .filter(|iface| {
            iface.is_up()
                && iface.is_running()
                && !iface.is_loopback()
                && iface
                    .mac
                    .is_some_and(|mac| !mac.is_zero() && mac.is_unicast())
                && !subnets(&iface.ips).is_empty()
        })
        .collect();
    interfaces.sort_by_key(|iface| !iface.ips.iter().any(|net| Some(net.ip()) == route_ip));
    interfaces
}

pub(super) fn interfaces() -> Vec<NetworkInterface> {
    scan_interfaces()
        .into_iter()
        .filter_map(|iface| {
            Some(NetworkInterface {
                ip: subnets(&iface.ips).first()?.ip().to_string(),
                mac: iface.mac?.to_string().to_ascii_uppercase(),
                is_up: iface.is_up(),
                name: iface.name,
            })
        })
        .collect()
}

pub(super) fn is_peer(net: Ipv4Network, local: &[IpNetwork], ip: Ipv4Addr) -> bool {
    net.contains(ip)
        && !local.iter().any(|addr| addr.ip() == IpAddr::V4(ip))
        && (net.prefix() == 31 || (ip != net.network() && ip != net.broadcast()))
        && !ip.is_multicast()
        && !ip.is_unspecified()
        && !ip.is_broadcast()
}

pub(super) async fn scan(name: Option<&str>) -> Result<Vec<DiscoveredDevice>> {
    let mut interfaces = scan_interfaces().into_iter();
    let iface = match name {
        Some(name) => interfaces
            .find(|iface| iface.name == name)
            .with_context(|| {
                format!("Interface '{name}' is unavailable or has no IPv4 LAN subnet")
            })?,
        None => interfaces
            .next()
            .context("No active interface with an IPv4 LAN subnet")?,
    };
    let permit = ARP_SCAN_SLOTS
        .acquire()
        .await
        .context("LAN discovery is unavailable")?;
    // Dropping the scan future closes the receiver even if the blocking worker is still running.
    let (request, request_lifetime) = oneshot::channel();
    let peers = tokio::task::spawn_blocking(move || -> Result<_> {
        let _permit = permit;
        let mut peers = BTreeMap::new();
        let Some(mac) = iface.mac else {
            bail!("Interface has no MAC address")
        };
        for net in subnets(&iface.ips) {
            tracing::info!("Scanning {} on {}", net, iface.name);
            for (ip, peer_mac) in arp::discover(&iface, net, mac, &request)? {
                let (_, addresses) = peers
                    .entry(ip)
                    .or_insert_with(|| (net.ip(), BTreeSet::new()));
                addresses.insert(peer_mac);
            }
        }
        Ok(peers)
    })
    .await
    .context("Network scan task failed")??;
    drop(request_lifetime);

    // Ordered buffering keeps numeric IP order even when DNS replies arrive out of order.
    Ok(stream::iter(peers)
        .map(|(ip, (source, addresses))| devices_at_ip(ip, source, addresses))
        .buffered(32)
        .flat_map(stream::iter)
        .collect()
        .await)
}

async fn devices_at_ip(
    ip: Ipv4Addr,
    source: Ipv4Addr,
    addresses: BTreeSet<MacAddr>,
) -> Vec<DiscoveredDevice> {
    // A reverse lookup cannot identify which device owns a shared IP.
    let mut hostname = if addresses.len() == 1 {
        hostname::lookup(ip, source).await
    } else {
        None
    };
    addresses
        .into_iter()
        .map(|address| {
            let mac = address.to_string().to_ascii_uppercase();
            let vendor = if address.is_local() || !address.is_unicast() || address.is_zero() {
                None
            } else {
                oui_data::lookup(&mac)
                    .map(|entry| entry.organization())
                    .filter(|org| {
                        !org.is_empty()
                            && !org.eq_ignore_ascii_case("Private")
                            && !org.eq_ignore_ascii_case("IEEE Registration Authority")
                    })
                    .map(str::to_owned)
            };
            DiscoveredDevice {
                ip: ip.to_string(),
                mac,
                hostname: hostname.take(),
                vendor,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shared_ip_preserves_each_mac_and_its_registered_vendor() {
        let addresses = [
            "48:51:cf:00:00:01",
            "50:8b:b9:00:00:02",
            "bc:35:1e:00:00:03",
            "e2:00:00:00:00:04",
        ]
        .map(|mac| mac.parse().unwrap());
        let devices = devices_at_ip(
            Ipv4Addr::new(192, 0, 2, 4),
            Ipv4Addr::LOCALHOST,
            addresses.into(),
        )
        .await;
        let vendors: Vec<_> = devices
            .iter()
            .map(|device| device.vendor.as_deref())
            .collect();
        assert_eq!(
            vendors,
            [
                Some("Intelbras"),
                Some("Tuya Smart Inc."),
                Some("Tuya Smart Inc."),
                None
            ]
        );
        assert!(devices.iter().all(|device| device.hostname.is_none()));
    }

    #[test]
    fn scans_each_lan_once_even_with_a_host_only_alias_first() {
        let ips = [
            "192.168.1.150/32",
            "192.168.1.199/24",
            "192.168.1.8/25",
            "172.16.7.2/24",
        ]
        .map(|net| net.parse().unwrap());
        let nets = subnets(&ips);
        assert_eq!(
            nets,
            [
                "192.168.1.199/24".parse().unwrap(),
                "172.16.7.2/24".parse().unwrap()
            ]
        );
        let peers: Vec<_> = nets[0]
            .iter()
            .filter(|&ip| is_peer(nets[0], &ips, ip))
            .collect();
        assert_eq!(peers.len(), 251);
        assert!(peers.contains(&Ipv4Addr::new(192, 168, 1, 1)));
    }

    #[test]
    fn large_subnet_is_bounded_around_the_interface_ip_after_deduplication() {
        let ips =
            ["10.48.1.10/16", "10.79.149.199/8", "192.0.2.7/24"].map(|net| net.parse().unwrap());
        let nets = subnets(&ips);
        assert_eq!(
            nets,
            [
                "10.79.149.199/22".parse().unwrap(),
                "192.0.2.7/24".parse().unwrap()
            ]
        );
        assert_eq!(nets[0].network(), Ipv4Addr::new(10, 79, 148, 0));
        assert_eq!(nets[0].iter().count(), 1024);
    }

    #[test]
    fn both_addresses_are_usable_on_a_point_to_point_subnet() {
        let net = "10.0.0.1/31".parse().unwrap();
        assert!(is_peer(
            net,
            &[IpNetwork::V4(net)],
            Ipv4Addr::new(10, 0, 0, 0)
        ));
    }
}
