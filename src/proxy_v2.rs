//! The PROXY protocol, version 2 (HAProxy's binary header): how a local relay
//! tells macrdp which client a connection it forwards really came from.
//!
//! Only what [`crate::relay_socket`] needs: a `PROXY` command for a TCP
//! connection over IPv4 or IPv6, whose source address becomes the session's
//! peer. Anything else is refused, so a connection with no real client
//! address (the `LOCAL` command, UDP, a Unix source) never reaches the server.
//! The header is trusted only on the relay socket; the TCP listener never
//! reads one.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

/// The 12-byte signature every version 2 header starts with.
pub const SIGNATURE: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";

/// The fixed part: signature, version and command, family, length.
pub const FIXED_LEN: usize = 16;

/// The longest variable part accepted: an IPv6 address block is 36 bytes, and
/// the rest is optional TLVs, which are skipped. The spec allows up to 65 535.
pub const MAX_VARIABLE_LEN: usize = 512;

/// Version 2, command PROXY.
const VERSION_2_PROXY: u8 = 0x21;
/// Version 2, command LOCAL (a health check with no client behind it).
#[cfg(test)]
const VERSION_2_LOCAL: u8 = 0x20;
/// TCP over IPv4: source and destination addresses (4 bytes each), then ports.
const TCP_IPV4: u8 = 0x11;
/// TCP over IPv6: source and destination addresses (16 bytes each), then ports.
const TCP_IPV6: u8 = 0x21;
const IPV4_BLOCK: usize = 12;
const IPV6_BLOCK: usize = 36;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyError {
    /// Not a version 2 header.
    Signature,
    /// A version or command other than v2 PROXY (LOCAL included).
    Command,
    /// A family other than TCP over IPv4 or IPv6.
    Family,
    /// A variable part longer than [`MAX_VARIABLE_LEN`] or shorter than its
    /// family's address block.
    Length,
}

impl core::fmt::Display for ProxyError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            ProxyError::Signature => "not a PROXY protocol v2 header",
            ProxyError::Command => "not a v2 PROXY command (LOCAL or another version)",
            ProxyError::Family => "not TCP over IPv4 or IPv6",
            ProxyError::Length => "address block length out of range",
        })
    }
}

impl std::error::Error for ProxyError {}

/// Checks the fixed 16 bytes and returns how many bytes follow them.
pub fn variable_len(fixed: &[u8; FIXED_LEN]) -> Result<usize, ProxyError> {
    if fixed[..12] != SIGNATURE {
        return Err(ProxyError::Signature);
    }
    if fixed[12] != VERSION_2_PROXY {
        // LOCAL is well formed, but carries no client to attribute the
        // session to; refuse it like any other command.
        return Err(ProxyError::Command);
    }
    let block = match fixed[13] {
        TCP_IPV4 => IPV4_BLOCK,
        TCP_IPV6 => IPV6_BLOCK,
        _ => return Err(ProxyError::Family),
    };
    let len = usize::from(u16::from_be_bytes([fixed[14], fixed[15]]));
    if !(block..=MAX_VARIABLE_LEN).contains(&len) {
        return Err(ProxyError::Length);
    }
    Ok(len)
}

/// The client's address, from the fixed part and the `variable` bytes that
/// [`variable_len`] said follow it.
pub fn source_addr(fixed: &[u8; FIXED_LEN], variable: &[u8]) -> Result<SocketAddr, ProxyError> {
    let len = variable_len(fixed)?;
    if variable.len() != len {
        return Err(ProxyError::Length);
    }
    match fixed[13] {
        TCP_IPV4 => {
            let ip = Ipv4Addr::new(variable[0], variable[1], variable[2], variable[3]);
            let port = u16::from_be_bytes([variable[8], variable[9]]);
            Ok(SocketAddr::from((ip, port)))
        }
        TCP_IPV6 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&variable[..16]);
            let port = u16::from_be_bytes([variable[32], variable[33]]);
            Ok(SocketAddr::from((Ipv6Addr::from(octets), port)))
        }
        _ => Err(ProxyError::Family),
    }
}

/// A v2 PROXY header for a TCP connection from `src` to `dst` (same family),
/// as a relay sends it. Used by tests here and in [`crate::relay_socket`].
#[cfg(test)]
pub fn encode(src: SocketAddr, dst: SocketAddr) -> Vec<u8> {
    let mut out = SIGNATURE.to_vec();
    out.push(VERSION_2_PROXY);
    match (src, dst) {
        (SocketAddr::V4(s), SocketAddr::V4(d)) => {
            out.push(TCP_IPV4);
            out.extend_from_slice(&(IPV4_BLOCK as u16).to_be_bytes());
            out.extend_from_slice(&s.ip().octets());
            out.extend_from_slice(&d.ip().octets());
            out.extend_from_slice(&s.port().to_be_bytes());
            out.extend_from_slice(&d.port().to_be_bytes());
        }
        (SocketAddr::V6(s), SocketAddr::V6(d)) => {
            out.push(TCP_IPV6);
            out.extend_from_slice(&(IPV6_BLOCK as u16).to_be_bytes());
            out.extend_from_slice(&s.ip().octets());
            out.extend_from_slice(&d.ip().octets());
            out.extend_from_slice(&s.port().to_be_bytes());
            out.extend_from_slice(&d.port().to_be_bytes());
        }
        _ => panic!("encode: src and dst must be the same family"),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(header: &[u8]) -> Result<SocketAddr, ProxyError> {
        let fixed: [u8; FIXED_LEN] = header[..FIXED_LEN].try_into().unwrap();
        let len = variable_len(&fixed)?;
        source_addr(&fixed, &header[FIXED_LEN..FIXED_LEN + len])
    }

    fn v4(a: [u8; 4], port: u16) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::from(a), port))
    }

    #[test]
    fn an_ipv4_header_gives_the_source_address() {
        let src = v4([203, 0, 113, 9], 51_234);
        let header = encode(src, v4([127, 0, 0, 1], 3390));
        assert_eq!(header.len(), FIXED_LEN + IPV4_BLOCK);
        assert_eq!(parse(&header), Ok(src));
    }

    #[test]
    fn an_ipv6_header_gives_the_source_address() {
        let src: SocketAddr = "[2001:db8::7]:60000".parse().unwrap();
        let header = encode(src, "[::1]:3390".parse().unwrap());
        assert_eq!(header.len(), FIXED_LEN + IPV6_BLOCK);
        assert_eq!(parse(&header), Ok(src));
    }

    #[test]
    fn tlvs_after_the_addresses_are_skipped() {
        let src = v4([198, 51, 100, 4], 1000);
        let mut header = encode(src, v4([127, 0, 0, 1], 3390));
        // A PP2_TYPE_NOOP TLV of 3 bytes: type, length 0x0001, value.
        header.extend_from_slice(&[0x04, 0x00, 0x01, 0x00]);
        let len = (IPV4_BLOCK + 4) as u16;
        header[14..16].copy_from_slice(&len.to_be_bytes());
        assert_eq!(parse(&header), Ok(src));
    }

    #[test]
    fn a_wrong_signature_is_refused() {
        let mut header = encode(v4([1, 2, 3, 4], 5), v4([127, 0, 0, 1], 3390));
        header[0] = b'P'; // a v1 text header starts "PROXY ".
        assert_eq!(parse(&header), Err(ProxyError::Signature));
    }

    #[test]
    fn local_and_other_commands_are_refused() {
        let mut header = encode(v4([1, 2, 3, 4], 5), v4([127, 0, 0, 1], 3390));
        header[12] = VERSION_2_LOCAL;
        assert_eq!(parse(&header), Err(ProxyError::Command));
        header[12] = 0x11; // version 1
        assert_eq!(parse(&header), Err(ProxyError::Command));
    }

    #[test]
    fn non_tcp_families_are_refused() {
        let mut header = encode(v4([1, 2, 3, 4], 5), v4([127, 0, 0, 1], 3390));
        for family in [0x00, 0x12, 0x22, 0x31, 0x32] {
            header[13] = family; // UNSPEC, UDP4, UDP6, UNIX stream, UNIX dgram
            assert_eq!(
                parse(&header),
                Err(ProxyError::Family),
                "family {family:#x}"
            );
        }
    }

    #[test]
    fn lengths_outside_the_range_are_refused() {
        let mut fixed: [u8; FIXED_LEN] = encode(v4([1, 2, 3, 4], 5), v4([127, 0, 0, 1], 3390))
            [..FIXED_LEN]
            .try_into()
            .unwrap();
        for len in [0u16, 11, (MAX_VARIABLE_LEN + 1) as u16, u16::MAX] {
            fixed[14..16].copy_from_slice(&len.to_be_bytes());
            assert_eq!(variable_len(&fixed), Err(ProxyError::Length), "len {len}");
        }
        // An IPv6 header must carry at least the 36-byte block.
        fixed[13] = TCP_IPV6;
        fixed[14..16].copy_from_slice(&(IPV4_BLOCK as u16).to_be_bytes());
        assert_eq!(variable_len(&fixed), Err(ProxyError::Length));
    }

    #[test]
    fn a_variable_part_of_the_wrong_size_is_refused() {
        let header = encode(v4([1, 2, 3, 4], 5), v4([127, 0, 0, 1], 3390));
        let fixed: [u8; FIXED_LEN] = header[..FIXED_LEN].try_into().unwrap();
        assert_eq!(
            source_addr(&fixed, &header[FIXED_LEN..FIXED_LEN + 5]),
            Err(ProxyError::Length)
        );
    }

    /// Every byte string of the fixed part either parses or is refused,
    /// without panicking: the length check bounds what is read next.
    #[test]
    fn arbitrary_fixed_parts_never_panic() {
        let mut fixed = [0u8; FIXED_LEN];
        fixed[..12].copy_from_slice(&SIGNATURE);
        for cmd in 0..=255u8 {
            for family in [0x00, TCP_IPV4, TCP_IPV6, 0x31, 0xff] {
                for len in [0u16, 12, 36, 512, 513, 65535] {
                    fixed[12] = cmd;
                    fixed[13] = family;
                    fixed[14..16].copy_from_slice(&len.to_be_bytes());
                    if let Ok(n) = variable_len(&fixed) {
                        assert!(n <= MAX_VARIABLE_LEN);
                        let _ = source_addr(&fixed, &vec![0u8; n]);
                    }
                }
            }
        }
    }
}
