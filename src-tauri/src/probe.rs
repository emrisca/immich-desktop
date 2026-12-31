//! Readiness probes. Plain TCP and one HTTP GET are enough for
//! `pg_isready`/`/api/server/ping`, and a hand-rolled request avoids pulling an
//! HTTP client into the shell for two calls per second.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream, ToSocketAddrs};
use std::time::Duration;

pub fn tcp_open(port: u16) -> bool {
    let address = match ("127.0.0.1", port).to_socket_addrs() {
        Ok(mut addresses) => match addresses.next() {
            Some(address) => address,
            None => return false,
        },
        Err(_) => return false,
    };

    TcpStream::connect_timeout(&address, Duration::from_millis(400)).is_ok()
}

/// True when the endpoint answers with a 2xx status line.
pub fn http_ok(port: u16, path: &str) -> bool {
    let address = match ("127.0.0.1", port).to_socket_addrs() {
        Ok(mut addresses) => match addresses.next() {
            Some(address) => address,
            None => return false,
        },
        Err(_) => return false,
    };

    let mut stream = match TcpStream::connect_timeout(&address, Duration::from_millis(600)) {
        Ok(stream) => stream,
        Err(_) => return false,
    };

    let _ = stream.set_read_timeout(Some(Duration::from_millis(1200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(600)));

    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nUser-Agent: immich-desktop\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }

    let mut buffer = [0u8; 64];
    let read = stream.read(&mut buffer).unwrap_or(0);
    let head = String::from_utf8_lossy(&buffer[..read]);
    head.starts_with("HTTP/1.1 2") || head.starts_with("HTTP/1.0 2")
}

/// The address a phone on the same network should use.
///
/// The route to the internet is not enough on its own: with a VPN connected it
/// is the VPN's address, which the phone cannot reach.
pub fn lan_address() -> Option<String> {
    let all: Vec<Ipv4Addr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interface| match interface.ip() {
            IpAddr::V4(address) => Some(address),
            IpAddr::V6(_) => None,
        })
        .collect();
    pick(route_address(), &all).map(|address| address.to_string())
}

/// Without sending anything: connecting a UDP socket only asks the routing table.
fn route_address() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(address) => Some(address),
        IpAddr::V6(_) => None,
    }
}

/// Home-network ranges first; among equals, the one the route uses.
fn pick(route: Option<Ipv4Addr>, all: &[Ipv4Addr]) -> Option<Ipv4Addr> {
    let rank = |address: &Ipv4Addr| match address.octets() {
        // VirtualBox's host-only network.
        [192, 168, 56, _] => 4,
        [192, 168, ..] => 0,
        [10, ..] => 1,
        [172, 16..=31, ..] => 2,
        _ => 5,
    };
    all.iter()
        .copied()
        .chain(route)
        .filter(|a| !a.is_loopback() && !a.is_unspecified() && !a.is_link_local())
        .min_by_key(|a| (rank(a), Some(*a) != route))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_home_network_beats_a_vpn_route() {
        let vpn = Ipv4Addr::new(10, 8, 0, 2);
        let home = Ipv4Addr::new(192, 168, 1, 20);
        let tailnet = Ipv4Addr::new(100, 90, 1, 1);
        assert_eq!(pick(Some(vpn), &[vpn, home]), Some(home));
        assert_eq!(pick(Some(tailnet), &[tailnet, vpn]), Some(vpn));
        assert_eq!(pick(None, &[Ipv4Addr::LOCALHOST]), None);
    }
}
