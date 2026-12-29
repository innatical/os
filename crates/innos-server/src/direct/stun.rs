use std::net::{IpAddr, Ipv6Addr, SocketAddr};

const COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
const BINDING: [u8; 2] = [0x00, 0x01];
const SUCCESS: [u8; 2] = [0x01, 0x01];
const XOR_MAPPED_ADDRESS: [u8; 2] = [0x00, 0x20];

pub fn request(id: [u8; 12]) -> [u8; 20] {
    let mut message = [0; 20];
    message[..2].copy_from_slice(&BINDING);
    message[4..8].copy_from_slice(&COOKIE);
    message[8..].copy_from_slice(&id);
    message
}

/// The address a STUN server saw a request with this id come from.
pub fn mapped(message: &[u8], id: [u8; 12]) -> Option<SocketAddr> {
    let (head, mut rest) = message.split_at_checked(20)?;
    if head[..2] != SUCCESS || head[4..8] != COOKIE || head[8..] != id {
        return None;
    }
    while rest.len() >= 4 {
        let length = usize::from(u16::from_be_bytes([rest[2], rest[3]]));
        let value = rest.get(4..4 + length)?;
        if rest[..2] == XOR_MAPPED_ADDRESS {
            return address(value, id);
        }
        rest = rest.get(4 + length.next_multiple_of(4)..)?;
    }
    None
}

fn address(value: &[u8], id: [u8; 12]) -> Option<SocketAddr> {
    let port = u16::from_be_bytes([value.get(2)? ^ COOKIE[0], value.get(3)? ^ COOKIE[1]]);
    let mut key = [0; 16];
    key[..4].copy_from_slice(&COOKIE);
    key[4..].copy_from_slice(&id);
    let ip: Vec<u8> = value[4..].iter().zip(key).map(|(b, k)| b ^ k).collect();
    let ip: IpAddr = match value[1] {
        1 => <[u8; 4]>::try_from(ip).ok()?.into(),
        2 => Ipv6Addr::from(<[u8; 16]>::try_from(ip).ok()?).into(),
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: [u8; 12] = [
        0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
    ];

    fn reply(value: &[u8]) -> Vec<u8> {
        let mut message = request(ID).to_vec();
        message[..2].copy_from_slice(&SUCCESS);
        message.extend([0x80, 0x22, 0x00, 0x03, b'a', b'b', b'c', 0]);
        message.extend(XOR_MAPPED_ADDRESS);
        message.extend(u16::try_from(value.len()).unwrap().to_be_bytes());
        message.extend(value);
        message
    }

    #[test]
    fn reads_the_rfc_5769_addresses() {
        let v4 = reply(&[0, 1, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43]);
        assert_eq!(mapped(&v4, ID), Some("192.0.2.1:32853".parse().unwrap()));
        let v6 = reply(&[
            0, 2, 0xa1, 0x47, 0x01, 0x13, 0xa9, 0xfa, 0xa5, 0xd3, 0xf1, 0x79, 0xbc, 0x25, 0xf4,
            0xb5, 0xbe, 0xd2, 0xb9, 0xd9,
        ]);
        let expected = "[2001:db8:1234:5678:11:2233:4455:6677]:32853";
        assert_eq!(mapped(&v6, ID), Some(expected.parse().unwrap()));
        assert_eq!(mapped(&v4, [0; 12]), None);
        for end in 0..v4.len() {
            assert_eq!(mapped(&v4[..end], ID), None);
        }
    }
}
