use simple_dns::{rdata::RData, Name, Packet, PacketFlag, Question, CLASS, TYPE};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;
use tokio::{sync::Semaphore, time::timeout};

mod netbios;

// A timed-out libc lookup keeps its permit until the resolver thread returns.
static RESOLVER_SLOTS: Semaphore = Semaphore::const_new(32);

pub(super) async fn lookup(ip: Ipv4Addr, source: Ipv4Addr) -> Option<String> {
    let system = async {
        let permit = RESOLVER_SLOTS.acquire().await.ok()?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            clean_name(&dns_lookup::lookup_addr(&ip.into()).ok()?)
        })
        .await
        .ok()
        .flatten()
    };
    let (dns, local) = tokio::join!(
        timeout(Duration::from_secs(3), system),
        timeout(Duration::from_secs(1), mdns_name(ip, source))
    );
    if let Some(name) = dns.ok().flatten().or_else(|| local.ok().flatten()) {
        return Some(name);
    }
    timeout(Duration::from_secs(1), netbios::name(ip, source))
        .await
        .ok()
        .flatten()
}

fn clean_name(value: &str) -> Option<String> {
    let name = value.trim().trim_end_matches('.');
    (!name.is_empty() && name.parse::<IpAddr>().is_err() && !name.chars().any(char::is_control))
        .then(|| name.to_owned())
}

async fn mdns_name(ip: Ipv4Addr, source: Ipv4Addr) -> Option<String> {
    let [a, b, c, d] = ip.octets();
    let reverse = format!("{d}.{c}.{b}.{a}.in-addr.arpa");
    let owner = Name::new(&reverse).ok()?;
    let mut query = Packet::new_query(0);
    query.questions.push(Question::new(
        owner.clone(),
        TYPE::PTR.into(),
        CLASS::IN.into(),
        true,
    ));
    let socket = UdpSocket::bind((source, 0)).ok()?;
    socket2::SockRef::from(&socket)
        .set_multicast_if_v4(&source)
        .ok()?;
    socket.set_multicast_ttl_v4(255).ok()?;
    socket.set_nonblocking(true).ok()?;
    let socket = tokio::net::UdpSocket::from_std(socket).ok()?;
    socket
        .send_to(
            &query.build_bytes_vec().ok()?,
            (Ipv4Addr::new(224, 0, 0, 251), 5353),
        )
        .await
        .ok()?;
    let mut buf = [0; 4096];
    loop {
        let (len, sender) = socket.recv_from(&mut buf).await.ok()?;
        if sender == SocketAddr::from((ip, 5353)) {
            if let Some(name) = mdns_answer(&buf[..len], &owner, ip) {
                return Some(name);
            }
        }
    }
}

fn mdns_answer(bytes: &[u8], owner: &Name<'_>, ip: Ipv4Addr) -> Option<String> {
    let reply = Packet::parse(bytes).ok()?;
    if !reply.has_flags(PacketFlag::RESPONSE) {
        return None;
    }
    reply
        .answers
        .iter()
        .chain(&reply.additional_records)
        .filter(|rr| rr.class == CLASS::IN && rr.ttl > 0)
        .find_map(|rr| match &rr.rdata {
            RData::PTR(ptr) if rr.name.to_string().eq_ignore_ascii_case(&owner.to_string()) => {
                clean_name(&ptr.0.to_string())
            }
            RData::A(a) if a.address == u32::from(ip) => clean_name(&rr.name.to_string()),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use simple_dns::{rdata::PTR, ResourceRecord};

    #[test]
    fn accepts_a_reverse_answer_only_for_the_requested_address() {
        let owner = Name::new("7.1.168.192.in-addr.arpa").unwrap();
        let mut reply = Packet::new_reply(0);
        reply.answers.push(ResourceRecord::new(
            owner.clone(),
            CLASS::IN,
            120,
            RData::PTR(PTR(Name::new("printer.local").unwrap())),
        ));
        let bytes = reply.build_bytes_vec_compressed().unwrap();
        let ip = Ipv4Addr::new(192, 168, 1, 7);
        assert_eq!(
            mdns_answer(&bytes, &owner, ip).as_deref(),
            Some("printer.local")
        );
        let other = Name::new("8.1.168.192.in-addr.arpa").unwrap();
        assert_eq!(mdns_answer(&bytes, &other, ip), None);
        assert_eq!(mdns_answer(&bytes[..8], &owner, ip), None);
    }

    #[test]
    fn keeps_hostnames_and_rejects_numeric_resolver_fallbacks() {
        assert_eq!(clean_name("nas.lan."), Some("nas.lan".into()));
        assert_eq!(clean_name("192.168.1.7"), None);
        assert_eq!(clean_name("  "), None);
    }
}
