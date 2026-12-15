// The client's RelayCalled handler registers the relay's channel with the TURN client, with or
// without a public address of its own (issue #600: a symmetric NAT leaves it with none).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use crate::util::reusable_mock_api::{InnerBingleApiInternal, MockApiBoth};
use bingle_core::api::bingle_api::NetworkEndpoint;
use bingle_core::messages::handlers::DefaultPrintingHandler;
use bingle_core::messages::router::Router;
use bingle_core::messages::types::RelayCalled;
use bingle_core::messages::{Message, RelayMessage};

type Called = Arc<Mutex<Vec<(SocketAddr, SocketAddr, u16)>>>;

struct CapturingInternal {
    public_addr: Option<SocketAddr>,
    called: Called,
}

impl InnerBingleApiInternal for CapturingInternal {
    fn get_last_public_addr4(&self) -> Option<std::net::SocketAddrV4> {
        self.public_addr.map(crate::util::test_util::ipv4)
    }
    fn turn_handle_called(&self, source: SocketAddr, dest: SocketAddr, channel: u16) {
        self.called.lock().unwrap().push((source, dest, channel));
    }
}

fn addr(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

// Routes a RelayCalled from a relay and returns what reached turn_handle_called.
fn route_relay_called(
    public_addr: Option<SocketAddr>,
    relay_addr: SocketAddr,
    channel: u16,
) -> Vec<(SocketAddr, SocketAddr, u16)> {
    let called: Called = Arc::new(Mutex::new(Vec::new()));
    let api = MockApiBoth::new_with_internal_override(Arc::new(CapturingInternal {
        public_addr,
        called: called.clone(),
    }));
    let router = Arc::new(Router::new(
        crate::util::reusable_mock_api::to_weak_api_both(api.clone()),
    ));
    let msg = Message::Relay(RelayMessage::RelayCalled(RelayCalled {
        app: None,
        channel,
    }));
    Router::with_current_router(router.clone(), || {
        router.route(
            &DefaultPrintingHandler,
            &msg,
            "CALLERID",
            &NetworkEndpoint::new_direct(relay_addr),
        );
    });
    called.lock().unwrap().clone()
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn relay_called_registers_the_channel_with_a_public_address() {
    let my_pub = addr(50000);
    let relay_addr = addr(50001);
    assert_eq!(
        route_relay_called(Some(my_pub), relay_addr, 0x4001),
        vec![(relay_addr, my_pub, 0x4001)]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn relay_called_registers_the_channel_without_a_public_address() {
    let relay_addr = addr(50001);
    assert_eq!(
        route_relay_called(None, relay_addr, 0x4002),
        vec![(relay_addr, "0.0.0.0:0".parse().unwrap(), 0x4002)]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn relay_called_over_ipv6_without_a_public_address_uses_an_ipv6_placeholder() {
    let relay_addr: SocketAddr = "[2001:db8::9]:12121".parse().unwrap();
    assert_eq!(
        route_relay_called(None, relay_addr, 0x4003),
        vec![(relay_addr, "[::]:0".parse().unwrap(), 0x4003)]
    );
}
