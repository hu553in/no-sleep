use super::*;
use std::net::TcpListener;

#[test]
fn disabling_mcp_releases_the_port_for_restart() {
    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = occupied.local_addr().unwrap();
    let port = NonZeroU16::new(address.port()).unwrap();
    assert_eq!(start(port).unwrap_err().kind(), io::ErrorKind::AddrInUse);
    drop(occupied);

    let server = start(port).unwrap();
    assert_eq!(
        TcpListener::bind(address).unwrap_err().kind(),
        io::ErrorKind::AddrInUse
    );
    drop(server);
    let _restarted = start(port).unwrap();
}
