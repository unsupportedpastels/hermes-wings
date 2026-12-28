//! Which way a connection to a gateway takes.
use std::net::{IpAddr, UdpSocket};

/// The address this computer would use to reach `url`, or `None` without a way there. Nothing
/// is sent, but the name is looked up: not for the main thread.
pub fn address_towards(url: &str) -> Option<IpAddr> {
    let there = url::Url::parse(url).ok()?.socket_addrs(|| Some(443)).ok()?;
    there.iter().find_map(|to| {
        let any = if to.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
        let socket = UdpSocket::bind(any).ok()?;
        socket.connect(to).ok()?;
        Some(socket.local_addr().ok()?.ip())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_way_to_a_gateway_has_an_address() {
        let here = address_towards("http://127.0.0.1:9/x");
        assert_eq!(here, Some(IpAddr::from([127, 0, 0, 1])));
        assert_eq!(address_towards("no address"), None);
    }
}
