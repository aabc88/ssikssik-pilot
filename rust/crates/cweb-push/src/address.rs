use crate::helpers;
use std::net::UdpSocket;

/// The first IPv4 address of one interface, as SIOCGIFADDR reports it.
fn interface_address(name: &str) -> std::io::Result<String> {
    nix::ifaddrs::getifaddrs()?
        .filter(|entry| entry.interface_name == name)
        .find_map(|entry| Some(entry.address?.as_sockaddr_in()?.ip().to_string()))
        .ok_or_else(|| std::io::ErrorKind::AddrNotAvailable.into())
}
pub fn interface_ipv4(name: &str) -> String {
    let name: String = name.chars().take(15).collect();
    interface_address(&name)
        .map(|value| helpers::usable_ip(&value))
        .unwrap_or_default()
}
pub fn route_ipv4() -> String {
    let address = (|| -> std::io::Result<_> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        socket.set_read_timeout(Some(std::time::Duration::from_millis(500)))?;
        socket.connect("8.8.8.8:80")?;
        Ok(socket.local_addr()?.ip().to_string())
    })();
    address
        .map(|value| helpers::usable_ip(&value))
        .unwrap_or_default()
}
pub fn local_ip(iface: &str) -> String {
    let address = interface_ipv4(iface);
    if address.is_empty() {
        route_ipv4()
    } else {
        address
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_an_interface_address_and_rejects_a_missing_one() {
        assert_eq!(super::interface_address("lo").unwrap(), "127.0.0.1");
        assert!(super::interface_address("no-such-if0").is_err());
    }
}
