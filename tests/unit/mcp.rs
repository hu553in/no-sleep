use super::*;

#[test]
fn disabling_mcp_releases_the_port_for_restart() {
    let (port, server) = start(0).unwrap();
    assert_eq!(start(port).unwrap_err().kind(), io::ErrorKind::AddrInUse);
    drop(server);
    let (_port, _restarted) = start(port).unwrap();
}
