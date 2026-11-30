use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use bingle_core::api::bingle_api::{NetworkEndpoint, ProgressCallback, UserId};
use bingle_core::ddb::InetSocketAddress;
use bingle_core::engine::RelayState;
use bingle_core::messages::marshal::to_json_value;
use bingle_core::messages::types::{DdbMessage, DdbRelaysStatusResponse, Message};

// Minimal mock API that responds to GetRelaysStatus with both test relays
struct MockApi;
impl InnerBingleApi for MockApi {
    fn send_message_to_network_with_response(
        &self,
        _nsk: &NetworkEndpoint,
        _user_id: &UserId,
        message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, bingle_core::api::bingle_api::BingleError> {
        let ty = message
            .get("type")
            .and_then(|v: &serde_json::Value| v.as_str())
            .unwrap_or("");
        let app = message.get("app");
        if ty == "getRelaysStatus"
            && app.and_then(|v: &serde_json::Value| v.as_str()) == Some("ddb")
        {
            // Respond to DdbGetRelaysStatus with both test relays; ADDRESS_RECEIVE is Available
            let response = DdbRelaysStatusResponse {
                app: "ddb".to_string(),
                responder_state: RelayState::Available,
                epoch_id: 1,
                tree_order: 2,
                relay_ids: vec![
                    test_util::ADDRESS_SPEND.to_string(),
                    test_util::ADDRESS_RECEIVE.to_string(),
                ],
                relay_endpoints: Some(vec![
                    InetSocketAddress::from(SocketAddr::new(
                        IpAddr::V4(Ipv4Addr::LOCALHOST),
                        12345,
                    )),
                    InetSocketAddress::from(SocketAddr::new(
                        IpAddr::V4(Ipv4Addr::LOCALHOST),
                        12346,
                    )),
                ]),
                relay_states: vec![RelayState::Own, RelayState::Available],
                response_tag: None,
                text: None,
                data: None,
            };
            Ok(to_json_value(&Message::Ddb(
                DdbMessage::RelaysStatusResponse(response),
            )))
        } else {
            Err(bingle_core::api::bingle_api::BingleError::Other(
                "unexpected message".into(),
            ))
        }
    }
}

use crate::util::reusable_mock_api::{InnerBingleApi, MockApiBoth, to_weak_api_both};
use bingle_core::relay::relay_finder::{RelayFinder, RelayFinderTestTrait, RelayInfo};

use crate::util::test_util;

#[test]
#[cfg(not(target_os = "ios"))]
pub fn find_root_relay_rejects_self() {
    let discover = Arc::new(|| -> Vec<RelayInfo> {
        vec![
            test_util::signed_root_relay(
                test_util::ADDRESS_SPEND,
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345),
            ),
            test_util::signed_root_relay(
                test_util::ADDRESS_RECEIVE,
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12346),
            ),
        ]
    });
    let api: Arc<dyn InnerBingleApi + Send + Sync> = Arc::new(MockApi);
    let finder = RelayFinder::new(
        to_weak_api_both(MockApiBoth::new_with_api_override(api)),
        discover,
    );
    // my_id is ADDRESS_SPEND, ensure we do not select ourselves and get ADDRESS_RECEIVE instead
    let res = finder.find_root_relay(test_util::ADDRESS_SPEND);
    assert!(res.is_ok(), "should find other relay");
    let info = res.unwrap();
    assert_eq!(info.id(), test_util::ADDRESS_RECEIVE);
    assert_eq!(
        info.address(),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12346)
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn select_indices_partitions_for_multiple_ids() {
    let api: Arc<dyn InnerBingleApi + Send + Sync> = Arc::new(MockApi);
    let discover = Arc::new(|| -> Vec<RelayInfo> { Vec::new() });
    let finder = RelayFinder::new(
        to_weak_api_both(MockApiBoth::new_with_api_override(api)),
        discover,
    );

    let relays = vec![
        test_util::signed_root_relay(
            "R1",
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 10001),
        ),
        test_util::signed_root_relay(
            "R2",
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 10002),
        ),
        test_util::signed_root_relay(
            "R3",
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 10003),
        ),
        test_util::signed_root_relay(
            "R4",
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 10004),
        ),
    ];

    let ids = [
        "AALHSDXNRPARCE7OYMOIQDEEGKZA3QMVN3J2ONBTVHS66EBNACAQ4EKXRM",
        "IAOSUGCPN6WTPI3LCXLHXMJU3UT3VIGP3CKZ6H3P6XYZND4JYKZJSFYZ3I",
        "QASXBML72DKIJEJ5GLMEBBX33KCKW3TSJW7ETFOTLEREQCDMW5BXCLXSQU",
        "YA2UAJPUJZBY4KR2B4FBM57NSA7252PJQTVKJEGB2MOISRUECW4JGE4USM",
    ];

    for (i, id) in ids.iter().enumerate() {
        let (idx, alt) = finder.select_indices(&relays, id);
        tracing::info!(
            "[RelayFinder] select_indices: id={} idx={} alt={}",
            id,
            idx,
            alt
        );
        assert_eq!(idx, i, "idx mismatch for id {}", id);
        assert_eq!(alt, (idx + 1) % 4, "alt mismatch for id {}", id);
    }
}

mod usable_endpoint6 {
    //! `RelayInfo::usable_endpoint6` (issue #500): the on-chain IPv6 record first, else the advert's
    //! own `endpoint6`, and never an address a peer couldn't use.

    use std::net::SocketAddr;

    use crate::util::test_util::signed_root_relay;
    use bingle_core::ddb::InetSocketAddress;

    fn sa(text: &str) -> SocketAddr {
        text.parse().expect("socket address")
    }

    #[test]
    #[cfg(not(target_os = "ios"))]
    pub fn the_on_chain_record_is_preferred_to_the_advert() {
        let mut relay = signed_root_relay("R1", sa("198.51.100.1:9000"))
            .with_endpoint6(Some(sa("[2001:db8:1::1]:9000")));
        relay.advert_record = relay
            .advert_record
            .with_endpoint6(Some(InetSocketAddress::from(sa("[2001:db8:2::1]:9000"))));
        assert_eq!(relay.usable_endpoint6(), Some(sa("[2001:db8:1::1]:9000")));
    }

    #[test]
    #[cfg(not(target_os = "ios"))]
    pub fn the_advert_is_used_without_an_on_chain_record() {
        let mut relay = signed_root_relay("R1", sa("198.51.100.1:9000"));
        relay.advert_record = relay
            .advert_record
            .with_endpoint6(Some(InetSocketAddress::from(sa("[2001:db8:2::1]:9000"))));
        assert_eq!(relay.usable_endpoint6(), Some(sa("[2001:db8:2::1]:9000")));
        assert_eq!(
            signed_root_relay("R2", sa("198.51.100.2:9000")).usable_endpoint6(),
            None
        );
    }

    #[test]
    #[cfg(not(target_os = "ios"))]
    pub fn an_unusable_on_chain_address_is_ignored() {
        for bad in ["[fd00::1]:9000", "[fe80::1]:9000", "198.51.100.9:9000"] {
            let relay =
                signed_root_relay("R1", sa("198.51.100.1:9000")).with_endpoint6(Some(sa(bad)));
            assert_eq!(relay.usable_endpoint6(), None, "{bad}");
        }
    }
}

/// A relay-status refresh replaces the cache from the responding relay's rows, which carry only IPv4
/// endpoints; each relay's IPv6 endpoint from its on-chain record must survive it (issue #500).
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_status_refresh_keeps_the_on_chain_endpoint6() {
    let endpoint6: SocketAddr = "[2001:db8:7::1]:12346".parse().unwrap();
    let discover = Arc::new(move || -> Vec<RelayInfo> {
        vec![
            test_util::signed_root_relay(
                test_util::ADDRESS_SPEND,
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345),
            ),
            test_util::signed_root_relay(
                test_util::ADDRESS_RECEIVE,
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12346),
            )
            .with_endpoint6(Some(endpoint6)),
        ]
    });
    let api: Arc<dyn InnerBingleApi + Send + Sync> = Arc::new(MockApi);
    let finder = RelayFinder::new(
        to_weak_api_both(MockApiBoth::new_with_api_override(api)),
        discover,
    );
    // Selecting a relay queries its status, which rebuilds the cache from the status rows.
    let selected = finder
        .find_root_relay(test_util::ADDRESS_SPEND)
        .expect("other relay");
    assert_eq!(selected.id(), test_util::ADDRESS_RECEIVE);
    let relays = bingle_core::relay::relay_finder::RelayFinderTrait::list_all_relays(
        &finder,
        test_util::ADDRESS_SPEND,
        true,
    );
    let receive = relays
        .iter()
        .find(|relay| relay.id() == test_util::ADDRESS_RECEIVE)
        .expect("relay still cached");
    assert_eq!(
        receive.state,
        Some(RelayState::Available),
        "the status rows were applied"
    );
    assert_eq!(receive.endpoint6, Some(endpoint6));
}
