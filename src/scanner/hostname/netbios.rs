use std::net::Ipv4Addr;
use tokio::net::UdpSocket;

pub(super) async fn name(ip: Ipv4Addr, source: Ipv4Addr) -> Option<String> {
    let id: [u8; 2] = rand::random();
    // RFC 1002 node status query. CK + 30 As encodes the wildcard NetBIOS name.
    let mut query = Vec::from(id);
    query.extend_from_slice(b"\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00");
    query.extend_from_slice(b"\x20CKAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\x00\x00\x21\x00\x01");
    let socket = UdpSocket::bind((source, 0)).await.ok()?;
    socket.connect((ip, 137)).await.ok()?;
    socket.send(&query).await.ok()?;
    let mut buf = [0; 2048];
    let len = socket.recv(&mut buf).await.ok()?;
    node_name(&buf[..len], id)
}

fn node_name(packet: &[u8], id: [u8; 2]) -> Option<String> {
    let header = packet.get(..12)?;
    if header[..2] != id
        || u16::from_be_bytes([header[2], header[3]]) & 0xfa0f != 0x8000
        || header[4..8] != [0, 0, 0, 1]
    {
        return None;
    }
    // Skip the resource record owner (DNS labels or a compression pointer).
    let mut record = &packet[12..];
    loop {
        let (&label, rest) = record.split_first()?;
        match label {
            0 => {
                record = rest;
                break;
            }
            1..=63 => record = rest.get(usize::from(label)..)?,
            192..=255 => {
                record = rest.get(1..)?;
                break;
            }
            _ => return None,
        }
    }
    if record.get(..4)? != [0, 0x21, 0, 1] {
        return None;
    }
    let length = u16::from_be_bytes(record.get(8..10)?.try_into().ok()?);
    let (&count, data) = record.get(10..10 + usize::from(length))?.split_first()?;
    let (names, _) = data.get(..usize::from(count) * 18)?.as_chunks::<18>();
    // Suffix 00 identifies the workstation. Suffix 20 identifies the file server.
    // Exclude group names, including the workgroup and domain.
    for suffix in [0x00, 0x20] {
        for entry in names {
            if entry[15] == suffix && entry[16] & 0x9c == 0x04 {
                if let Some(name) = std::str::from_utf8(&entry[..15])
                    .ok()
                    .and_then(super::clean_name)
                {
                    return Some(name);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workstation_name_wins_over_a_group_or_server_alias() {
        let id = [0x12, 0x34];
        let mut reply = Vec::from(id);
        reply.extend_from_slice(b"\x84\x00\x00\x00\x00\x01\x00\x00\x00\x00");
        reply.extend_from_slice(b"\x20CKAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\x00\x00\x21\x00\x01");
        reply.extend_from_slice(b"\x00\x00\x00\x00\x00\x37\x03");
        reply.extend_from_slice(b"WORKGROUP      \x00\x84\x00");
        reply.extend_from_slice(b"FILESERVER     \x20\x04\x00");
        reply.extend_from_slice(b"DESKTOP        \x00\x04\x00");
        assert_eq!(node_name(&reply, id).as_deref(), Some("DESKTOP"));
        assert_eq!(node_name(&reply, [0, 0]), None);
        assert_eq!(node_name(&reply[..reply.len() - 1], id), None);
    }
}
