// Issue #778: on Apple platforms a dual-stack `[::]:P` socket could be bound while an IPv4-only
// socket held `0.0.0.0:P`, and the IPv4 socket then got the port's IPv4 traffic. In the `unit`
// target, a test whose node ran IPv4-only held a port another test's dual-stack node was then given,
// so a peer sending to 127.0.0.1 reached the wrong node ("dtls peer ... is not the destination
// id"). The mux now claims the IPv4 side of its port before binding dual-stack.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bingle_core::api::bingle_api::IpFamily;
use bingle_core::dtls::{NetworkMux, UdpNetworkMux};

/// IPv4 wildcard sockets holding `count` ports, as other programs (or other tests) might.
fn hold_ipv4_ports(count: usize) -> (Vec<UdpSocket>, HashSet<u16>) {
    let sockets: Vec<UdpSocket> = (0..count)
        .map(|_| {
            UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
                .expect("bind an IPv4 wildcard socket")
        })
        .collect();
    let ports = sockets
        .iter()
        .map(|s| s.local_addr().expect("held addr").port())
        .collect();
    (sockets, ports)
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_dual_stack_mux_never_takes_a_port_an_ipv4_socket_holds() {
    // With an eighth of the ephemeral range held over IPv4, a dual-stack bind that ignores it lands
    // on a held port within a few tries.
    let (_held, held_ports) = hold_ipv4_ports(2000);
    for _ in 0..60 {
        let mux = UdpNetworkMux::bind_all(0, IpFamily::Auto).expect("bind mux");
        let port = mux.local_addr().expect("mux addr").port();
        assert!(
            !held_ports.contains(&port),
            "the mux was given port {port}, which an IPv4 socket holds, so its IPv4 traffic goes there"
        );
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_traffic_reaches_a_dual_stack_mux_among_held_ipv4_ports() {
    let (_held, _) = hold_ipv4_ports(2000);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let mux = Arc::new(
        UdpNetworkMux::bind_all(0, IpFamily::Auto)
            .expect("bind mux")
            .with_handle_stun(Arc::new(move |_src, from, _data| {
                s.lock().unwrap().push(*from);
            })),
    );
    mux.start().expect("start mux");
    let port = mux.local_addr().expect("mux addr").port();
    let sender = UdpSocket::bind("127.0.0.1:0").expect("bind sender");
    // A STUN-class datagram (first byte 0..=3) reaches the handler without any DTLS state.
    sender
        .send_to(&[0, 1, 0, 0], ("127.0.0.1", port))
        .expect("send");
    let start = Instant::now();
    while seen.lock().unwrap().is_empty() && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !seen.lock().unwrap().is_empty(),
        "an IPv4 datagram to the mux's port didn't reach it"
    );
    mux.stop();
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn binding_a_port_held_over_ipv4_fails() {
    let (held, _) = hold_ipv4_ports(1);
    let port = held[0].local_addr().expect("held addr").port();
    assert!(
        UdpNetworkMux::bind_all(port, IpFamily::Auto).is_err(),
        "a dual-stack mux bound port {port}, which an IPv4 socket holds"
    );
}
