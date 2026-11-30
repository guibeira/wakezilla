use super::{arp, hostname, DiscoveredDevice, NetworkInterface};
use anyhow::{bail, Context, Result};
use futures_util::{stream, StreamExt};
use ipnetwork::{IpNetwork, Ipv4Network};
use pnet::datalink::{self, NetworkInterface as Interface};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};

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
    let peers = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut peers = BTreeMap::new();
        let Some(mac) = iface.mac else {
            bail!("Interface has no MAC address")
        };
        for net in subnets(&iface.ips) {
            tracing::info!("Scanning {} on {}", net, iface.name);
            for (ip, peer_mac) in arp::discover(&iface, net, mac)? {
                peers.insert(ip, (peer_mac, net.ip()));
            }
        }
        Ok(peers)
    })
    .await
    .context("Network scan task failed")??;

    // Ordered buffering keeps numeric IP order even when DNS replies arrive out of order.
    Ok(stream::iter(peers)
        .map(|(ip, (mac, source))| async move {
            DiscoveredDevice {
                hostname: hostname::lookup(ip, source).await,
                ip: ip.to_string(),
                mac: mac.to_string().to_ascii_uppercase(),
            }
        })
        .buffered(32)
        .collect()
        .await)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn both_addresses_are_usable_on_a_point_to_point_subnet() {
        let net = "10.0.0.1/31".parse().unwrap();
        assert!(is_peer(
            net,
            &[IpNetwork::V4(net)],
            Ipv4Addr::new(10, 0, 0, 0)
        ));
    }
}
