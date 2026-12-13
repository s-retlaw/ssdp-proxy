//! Hand-built IPv4 + UDP datagrams for the raw (IP_HDRINCL) socket.

use std::net::SocketAddrV4;

pub const IPV4_HEADER_LEN: usize = 20;
pub const UDP_HEADER_LEN: usize = 8;
pub const MAX_PAYLOAD: usize = u16::MAX as usize - IPV4_HEADER_LEN - UDP_HEADER_LEN;

/// RFC 1071 one's-complement sum over `data`, folded to 16 bits (not inverted).
fn sum16(mut acc: u32, data: &[u8]) -> u32 {
    let (pairs, rest) = data.as_chunks::<2>();
    for c in pairs {
        acc += u32::from(u16::from_be_bytes(*c));
    }
    if let [last] = rest {
        acc += u32::from(*last) << 8;
    }
    acc
}

fn fold(mut acc: u32) -> u16 {
    while acc > 0xffff {
        acc = (acc & 0xffff) + (acc >> 16);
    }
    acc as u16
}

/// Internet checksum of `data`.
pub fn checksum(data: &[u8]) -> u16 {
    !fold(sum16(0, data))
}

/// UDP checksum including the IPv4 pseudo-header. `udp` is header + payload
/// with the checksum field zeroed. Returns 0xffff instead of 0 (RFC 768).
pub fn udp_checksum(src: SocketAddrV4, dst: SocketAddrV4, udp: &[u8]) -> u16 {
    let mut acc = sum16(0, &src.ip().octets());
    acc = sum16(acc, &dst.ip().octets());
    acc += 17; // zero byte + protocol
    acc += udp.len() as u32;
    acc = sum16(acc, udp);
    match !fold(acc) {
        0 => 0xffff,
        c => c,
    }
}

/// Build a complete IPv4/UDP datagram. The kernel also fills the IP checksum
/// and ID on IP_HDRINCL sockets, but we produce a fully valid packet anyway.
pub fn build_ipv4_udp(
    src: SocketAddrV4,
    dst: SocketAddrV4,
    ttl: u8,
    payload: &[u8],
) -> Option<Vec<u8>> {
    if payload.len() > MAX_PAYLOAD {
        return None;
    }
    let udp_len = UDP_HEADER_LEN + payload.len();
    let total = IPV4_HEADER_LEN + udp_len;
    let mut p = Vec::with_capacity(total);

    // IPv4 header
    p.push(0x45); // version 4, IHL 5
    p.push(0x00); // DSCP/ECN
    p.extend_from_slice(&(total as u16).to_be_bytes());
    p.extend_from_slice(&0u16.to_be_bytes()); // identification (kernel fills)
    p.extend_from_slice(&0x4000u16.to_be_bytes()); // DF, offset 0
    p.push(ttl);
    p.push(17); // UDP
    p.extend_from_slice(&[0, 0]); // header checksum placeholder
    p.extend_from_slice(&src.ip().octets());
    p.extend_from_slice(&dst.ip().octets());
    let hc = checksum(&p[..IPV4_HEADER_LEN]);
    p[10..12].copy_from_slice(&hc.to_be_bytes());

    // UDP header
    p.extend_from_slice(&src.port().to_be_bytes());
    p.extend_from_slice(&dst.port().to_be_bytes());
    p.extend_from_slice(&(udp_len as u16).to_be_bytes());
    p.extend_from_slice(&[0, 0]);
    p.extend_from_slice(payload);
    let uc = udp_checksum(src, dst, &p[IPV4_HEADER_LEN..]);
    p[IPV4_HEADER_LEN + 6..IPV4_HEADER_LEN + 8].copy_from_slice(&uc.to_be_bytes());
    Some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn sa(a: [u8; 4], port: u16) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::from(a), port)
    }

    #[test]
    fn rfc1071_example() {
        // RFC 1071 section 3: sum of these bytes is 0xddf2, checksum 0x220d.
        let d = [0x00, 0x01, 0xf2, 0x03, 0xf4, 0xf5, 0xf6, 0xf7];
        assert_eq!(fold(sum16(0, &d)), 0xddf2);
        assert_eq!(checksum(&d), 0x220d);
    }

    #[test]
    fn known_ipv4_header_checksum() {
        // Classic example header (192.168.0.1 -> 192.168.0.199), checksum 0xb861.
        let mut h = [
            0x45, 0x00, 0x00, 0x73, 0x00, 0x00, 0x40, 0x00, 0x40, 0x11, 0x00, 0x00, 0xc0, 0xa8,
            0x00, 0x01, 0xc0, 0xa8, 0x00, 0xc7,
        ];
        assert_eq!(checksum(&h), 0xb861);
        h[10] = 0xb8;
        h[11] = 0x61;
        assert_eq!(checksum(&h), 0);
    }

    #[test]
    fn known_udp_checksum() {
        // Independently computed (python, RFC 768) for:
        // 192.168.5.20:1900 -> 192.168.1.50:50000, payload "HTTP/1.1 200 OK\r\n\r\n"
        let payload = b"HTTP/1.1 200 OK\r\n\r\n";
        let p = build_ipv4_udp(
            sa([192, 168, 5, 20], 1900),
            sa([192, 168, 1, 50], 50000),
            64,
            payload,
        )
        .unwrap();
        let c = u16::from_be_bytes([p[26], p[27]]);
        assert_eq!(c, KNOWN_UDP_CSUM);
    }
    // From an independent Python implementation of RFC 768.
    const KNOWN_UDP_CSUM: u16 = 0xe391;

    #[test]
    fn header_layout() {
        let src = sa([192, 168, 5, 20], 1900);
        let dst = sa([192, 168, 1, 50], 54321);
        let payload = b"HTTP/1.1 200 OK\r\nST: roku:ecp\r\n\r\n";
        let p = build_ipv4_udp(src, dst, 64, payload).unwrap();
        assert_eq!(p.len(), 28 + payload.len());
        assert_eq!(p[0], 0x45);
        assert_eq!(u16::from_be_bytes([p[2], p[3]]) as usize, p.len());
        assert_eq!(&p[6..8], &[0x40, 0x00]);
        assert_eq!(p[8], 64);
        assert_eq!(p[9], 17);
        assert_eq!(&p[12..16], &[192, 168, 5, 20]);
        assert_eq!(&p[16..20], &[192, 168, 1, 50]);
        assert_eq!(u16::from_be_bytes([p[20], p[21]]), 1900);
        assert_eq!(u16::from_be_bytes([p[22], p[23]]), 54321);
        assert_eq!(
            u16::from_be_bytes([p[24], p[25]]) as usize,
            8 + payload.len()
        );
        assert_eq!(&p[28..], payload);
    }

    fn verify(p: &[u8], src: SocketAddrV4, dst: SocketAddrV4) {
        // IP header sums to zero.
        assert_eq!(checksum(&p[..20]), 0);
        // UDP pseudo-header + segment (with checksum present) sums to 0xffff.
        let udp = &p[20..];
        let mut acc = sum16(0, &src.ip().octets());
        acc = sum16(acc, &dst.ip().octets());
        acc += 17 + udp.len() as u32;
        acc = sum16(acc, udp);
        assert_eq!(fold(acc), 0xffff);
    }

    #[test]
    fn checksums_verify_even_and_odd_payloads() {
        let src = sa([192, 168, 5, 21], 1900);
        let dst = sa([239, 255, 255, 250], 1900);
        for payload in [
            &b""[..],
            b"a",
            b"ab",
            b"NOTIFY * HTTP/1.1\r\nNT: roku:ecp\r\n\r\n",
            b"odd!!",
        ] {
            let p = build_ipv4_udp(src, dst, 2, payload).unwrap();
            verify(&p, src, dst);
        }
    }

    #[test]
    fn oversized_payload_rejected() {
        let big = vec![0u8; MAX_PAYLOAD + 1];
        assert!(build_ipv4_udp(sa([1, 1, 1, 1], 1), sa([2, 2, 2, 2], 2), 64, &big).is_none());
        let ok = vec![0u8; MAX_PAYLOAD];
        assert!(build_ipv4_udp(sa([1, 1, 1, 1], 1), sa([2, 2, 2, 2], 2), 64, &ok).is_some());
    }
}
