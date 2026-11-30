use algo_ops::AlgoChainConfig;
use bingle_core::relay::discovery::indexer_discover_closure;

/// Regression: the discovery closure used to `panic!` when the indexer query failed,
/// which unwound and killed the pending-message drain thread (no sends ever again after
/// an indexer outage). It must instead return an empty list so the caller retries.
#[test]
#[cfg(not(target_os = "ios"))]
fn discover_closure_returns_empty_not_panic_on_indexer_error() {
    // Point the indexer at a dead local port so the query fails fast (connection refused).
    let cfg = AlgoChainConfig {
        client_api_url: "http://127.0.0.1".to_string(),
        client_api_port: 1,
        indexer_api_url: "http://127.0.0.1".to_string(),
        indexer_api_port: 1,
        token: None,
        token_key: None,
        app_id: Some(1),
        asset_id: None,
        ..Default::default()
    };

    let discover = indexer_discover_closure(1, Some(cfg), None);
    // Must not panic; an unreachable indexer yields an empty relay list.
    let relays = discover();
    assert!(
        relays.is_empty(),
        "unreachable indexer should yield an empty relay list, got {:?}",
        relays
    );
}

mod static_entries {
    //! How discovery turns the static endpoint scan into root relays (issue #500): the IPv4 CSV
    //! record becomes the relay's advert, and a verified IPv6 record becomes `RelayInfo::endpoint6`
    //! without touching the signed advert.

    use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};

    use bingle_core::blockchain::algo_bingle::StaticEndpointEntry;
    use bingle_core::blockchain::relay_endpoint6::SignedRelayEndpoint6;
    use bingle_core::ddb::{AdvertRecord, InetSocketAddress};
    use bingle_core::relay::discovery::relay_infos_from_static_entries;
    use ed25519_dalek::SigningKey;

    const APP_ID: u64 = 771_828_003;
    /// A six-field record as relays publish it today; older clients read exactly this.
    const IPV4_CSV: &str = "203.0.113.7:12121,T,,,2026-11-30T00:00:00Z,c2ln";

    fn record6() -> SignedRelayEndpoint6 {
        let endpoint =
            SocketAddrV6::new(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1), 12121, 0, 0);
        SignedRelayEndpoint6::new_signed(
            endpoint,
            1_764_460_800,
            APP_ID,
            &SigningKey::from_bytes(&[7; 32]),
        )
        .expect("sign")
    }

    fn entry(
        address: &str,
        endpoint: &str,
        endpoint6: Option<SignedRelayEndpoint6>,
    ) -> StaticEndpointEntry {
        StaticEndpointEntry {
            address: address.to_string(),
            endpoint: endpoint.to_string(),
            endpoint6,
        }
    }

    #[test]
    #[cfg(not(target_os = "ios"))]
    pub fn a_relay_with_an_ipv6_record_carries_it_beside_its_advert() {
        let relays = relay_infos_from_static_entries(vec![entry("R1", IPV4_CSV, Some(record6()))]);
        assert_eq!(relays.len(), 1);
        let relay = &relays[0];
        assert_eq!(
            relay.address(),
            "203.0.113.7:12121".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(relay.endpoint6, Some(SocketAddr::V6(record6().endpoint)));
        assert_eq!(
            relay.usable_endpoint6(),
            Some(SocketAddr::V6(record6().endpoint))
        );
        assert_eq!(
            relay.advert_record.endpoint6, None,
            "the chain's IPv6 address isn't grafted into the signed advert"
        );
        assert!(relay.is_root);
    }

    #[test]
    #[cfg(not(target_os = "ios"))]
    pub fn a_relay_without_an_ipv6_record_is_still_discovered_over_ipv4() {
        let relays = relay_infos_from_static_entries(vec![entry("R1", IPV4_CSV, None)]);
        assert_eq!(relays.len(), 1);
        assert_eq!(relays[0].endpoint6, None);
        assert_eq!(relays[0].usable_endpoint6(), None);
        assert_eq!(
            relays[0].address(),
            "203.0.113.7:12121".parse::<SocketAddr>().unwrap()
        );
    }

    #[test]
    #[cfg(not(target_os = "ios"))]
    pub fn an_unparseable_ipv4_record_is_skipped_with_its_ipv6_record() {
        let relays = relay_infos_from_static_entries(vec![
            entry("bad", "not,a,record", Some(record6())),
            entry("R2", IPV4_CSV, None),
        ]);
        assert_eq!(
            relays
                .iter()
                .map(|r| r.id().to_string())
                .collect::<Vec<_>>(),
            vec!["R2"]
        );
    }

    /// Golden: the six-field IPv4 record parses field for field as it did before #500, so the on-chain
    /// IPv4 record (unchanged by #500) means the same to old and new readers.
    #[test]
    #[cfg(not(target_os = "ios"))]
    pub fn the_six_field_ipv4_record_still_parses_unchanged() {
        let record = AdvertRecord::deserialize_csv("R1".to_string(), IPV4_CSV).expect("parse");
        assert_eq!(
            record.endpoint,
            Some(InetSocketAddress::from(
                "203.0.113.7:12121".parse::<SocketAddr>().unwrap()
            ))
        );
        assert_eq!(record.am_relay, Some(true));
        assert_eq!(record.relay_id, None);
        assert_eq!(record.relay_sig, None);
        assert_eq!(record.date, "2026-11-30T00:00:00Z");
        assert_eq!(record.sig.as_deref(), Some("c2ln"));
        assert_eq!(record.endpoint6, None);
        assert_eq!(record.serialize_csv(), IPV4_CSV);
    }
}
