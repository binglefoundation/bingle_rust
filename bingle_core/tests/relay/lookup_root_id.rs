use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use crate::util::reusable_mock_api::{InnerBingleApi, MockApiBoth, to_weak_api_both};
use bingle_core::api::bingle_api::{NetworkEndpoint, ProgressCallback, UserId};
use bingle_core::relay::relay_finder::{RelayFinder, RelayFinderTrait};

use crate::util::test_util;

#[derive(Clone)]
struct MockApi;
impl InnerBingleApi for MockApi {
    fn send_message_to_network_with_response(
        &self,
        _nsk: &NetworkEndpoint,
        _user_id: &UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, bingle_core::api::bingle_api::BingleError> {
        Err(bingle_core::api::bingle_api::BingleError::Other(
            "ni".into(),
        ))
    }
}

fn addr(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn lookup_known_root_returns_endpoint() {
    let a1 = addr(45001);
    let a2 = addr(45002);

    let id1 = test_util::ADDRESS_SPEND.to_string();
    let id2 = test_util::ADDRESS_RECEIVE.to_string();

    let api: Arc<dyn InnerBingleApi + Send + Sync> = Arc::new(MockApi);

    let discover = {
        let roots = vec![
            test_util::signed_root_relay(&id1, a1),
            test_util::signed_root_relay(&id2, a2),
        ];
        Arc::new(move || roots.clone())
    };

    let finder = RelayFinder::new(
        to_weak_api_both(MockApiBoth::new_with_api_override(api)),
        discover,
    );

    // Known id should resolve to Some(NetworkEndpoint::Direct(addr))
    let nsk_opt = finder.lookup_root_id(&id1);
    assert!(
        nsk_opt.is_some(),
        "expected Some endpoint for known root id"
    );
    let nsk = nsk_opt.unwrap();
    let direct = nsk.inet_socket_address();
    assert!(direct.is_some(), "expected direct inet socket address");
    assert_eq!(direct.unwrap(), a1);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn lookup_unknown_root_returns_none() {
    let a1 = addr(45011);
    let id1 = test_util::ADDRESS_SPEND.to_string();
    let unknown = test_util::ADDRESS_10MIL.to_string();

    let api: Arc<dyn InnerBingleApi + Send + Sync> = Arc::new(MockApi);
    let discover = {
        let roots = vec![test_util::signed_root_relay(&id1, a1)];
        Arc::new(move || roots.clone())
    };

    let finder = RelayFinder::new(
        to_weak_api_both(MockApiBoth::new_with_api_override(api)),
        discover,
    );

    let nsk_opt = finder.lookup_root_id(&unknown);
    assert!(nsk_opt.is_none(), "expected None for unknown root id");
}

/// Issue #723: over IPv6, a relay first cached from another relay's status row had no IPv6
/// endpoint, and status refreshes kept it that way, so a send through it failed with "has no IPv6
/// endpoint" although its on-chain record has one. The lookup now asks discovery for it.
mod endpoint6_from_discovery {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use crate::engine::relay_family::{RELAY_A, RELAY_B, build, relay, v4, v6};
    use bingle_core::engine::RelayState;
    use bingle_core::relay::relay_finder::{AddrFamily, RelayFinder, RelayFinderTrait, RelayInfo};

    const CLIENT: &str = "CLIENTCLIENTCLIENT";

    /// A finder over an IPv6 engine whose home relay A lists relay B in its status, at B's IPv4
    /// endpoint only. Discovery finds A, and B (with `b_endpoint6`) once `b_on_chain` is set;
    /// `discoveries` counts its runs. The finder has selected A, so B is cached from A's status.
    fn finder_with_b_from_status(
        b_on_chain: Arc<AtomicBool>,
        b_endpoint6: Option<std::net::SocketAddr>,
        discoveries: Arc<AtomicUsize>,
    ) -> (RelayFinder, Arc<crate::engine::relay_family::Network>) {
        let (network, api) = build(AddrFamily::V6);
        network.report_relay_v4(RELAY_A, v4(7000));
        network
            .other_status_rows
            .lock()
            .unwrap()
            .push((RELAY_B.to_string(), v4(7001)));
        let discover = Arc::new(move || -> Vec<RelayInfo> {
            discoveries.fetch_add(1, Ordering::SeqCst);
            let mut relays = vec![relay(RELAY_A, v4(7000), Some(v6(7000)))];
            if b_on_chain.load(Ordering::SeqCst) {
                relays.push(relay(RELAY_B, v4(7001), b_endpoint6));
            }
            relays
        });
        let finder = RelayFinder::new(api, discover);

        let relays = finder.list_all_relays(CLIENT, true);
        let b = relays
            .iter()
            .find(|r| r.id() == RELAY_B)
            .expect("B cached from A's status");
        assert_eq!(b.endpoint6, None, "a status row carries no IPv6 endpoint");
        (finder, network)
    }

    #[test]
    #[cfg(not(target_os = "ios"))]
    pub fn a_relay_cached_from_a_status_row_gets_its_ipv6_endpoint_from_discovery() {
        let b_on_chain = Arc::new(AtomicBool::new(false));
        let (finder, _network) = finder_with_b_from_status(
            b_on_chain.clone(),
            Some(v6(7001)),
            Arc::new(AtomicUsize::new(0)),
        );
        // A later refresh keeps it without one: the status rows still lack it.
        let relays = finder.list_all_relays(CLIENT, true);
        let b = relays.iter().find(|r| r.id() == RELAY_B).expect("B");
        assert_eq!(b.endpoint6, None);

        b_on_chain.store(true, Ordering::SeqCst);
        let endpoint = finder
            .lookup_root_id(RELAY_B)
            .and_then(|nsk| nsk.inet_socket_address());

        assert_eq!(endpoint, Some(v6(7001)));
        let b = finder
            .list_root_relays(CLIENT, true)
            .into_iter()
            .find(|r| r.id() == RELAY_B)
            .expect("B");
        assert_eq!(b.endpoint6, Some(v6(7001)), "kept in the cache");
        assert_eq!(b.state, Some(RelayState::Available), "its state is kept");
        // A status refresh now carries it over (issue #500).
        let relays = finder.list_all_relays(CLIENT, true);
        let b = relays.iter().find(|r| r.id() == RELAY_B).expect("B");
        assert_eq!(b.endpoint6, Some(v6(7001)));
    }

    #[test]
    #[cfg(not(target_os = "ios"))]
    pub fn a_relay_with_no_ipv6_endpoint_on_chain_costs_one_discovery_an_interval() {
        let discoveries = Arc::new(AtomicUsize::new(0));
        let (finder, _network) =
            finder_with_b_from_status(Arc::new(AtomicBool::new(true)), None, discoveries.clone());
        let before = discoveries.load(Ordering::SeqCst);

        assert!(finder.lookup_root_id(RELAY_B).is_none());
        assert!(finder.lookup_root_id(RELAY_B).is_none());

        assert_eq!(discoveries.load(Ordering::SeqCst), before + 1);
    }
}
