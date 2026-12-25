use bingle_core::api::bingle_api::{
    BingleApi, Handle, NetworkEndpoint, ProgressCallback, StartOptions, UserId,
};
use bingle_core::ddb::AdvertRecord;
use bingle_core::engine::Engine;
use std::sync::Arc;

struct DummyApi {
    pub app_id: Option<u64>,
    pub config: Option<algo_ops::AlgoChainConfig>,
}

impl BingleApi for DummyApi {
    fn sent_session_security(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
    ) -> Option<bingle_core::api::bingle_api::SessionSecurity> {
        None
    }
    fn list_all_relays(
        &self,
        _include_self: bool,
    ) -> Vec<bingle_core::relay::relay_finder::RelayInfo> {
        Vec::new()
    }
    fn set_on_listening(
        &self,
        _handler: Option<std::sync::Arc<bingle_core::api::bingle_api::OnListeningHandler>>,
    ) {
    }
    fn get_handle(&self) -> Option<String> {
        None
    }
    fn get_user_id(&self) -> Option<String> {
        None
    }
    fn debug_print_options(&self) {}
    fn get_my_id(&self) -> Option<String> {
        None
    }
    fn get_app_id(&self) -> Option<u64> {
        self.app_id
    }
    fn get_algo_provider_config(&self) -> Option<algo_ops::AlgoChainConfig> {
        self.config.clone()
    }
    fn get_accounts_cache(
        &self,
    ) -> Option<Arc<std::sync::Mutex<bingle_core::blockchain::algo_bingle::AccountsCache>>> {
        None
    }
    fn clear_accounts_cache(&self) {}
    fn start(
        &self,
        _options: &StartOptions,
    ) -> Result<(), bingle_core::api::bingle_api::BingleError> {
        Ok(())
    }
    fn stop(&self) {}
    fn network_change(&self) {}
    fn handle_lookup(
        &self,
        _handle: &Handle,
    ) -> Result<Option<UserId>, bingle_core::api::bingle_api::BingleError> {
        Ok(None)
    }
    fn handle_lookup_partial(
        &self,
        _handle: &Handle,
    ) -> Result<Option<(UserId, Handle)>, bingle_core::api::bingle_api::BingleError> {
        Ok(None)
    }
    fn handle_lookup_by_id(&self, _user_id: &UserId) -> Option<Handle> {
        None
    }
    fn send_message_to_id(
        &self,
        _user_id: &UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, bingle_core::api::bingle_api::BingleError> {
        Ok(false)
    }
    fn send_message_to_handle(
        &self,
        _handle: &Handle,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, bingle_core::api::bingle_api::BingleError> {
        Ok(false)
    }
    fn send_message_to_network(
        &self,
        _nsk: &NetworkEndpoint,
        _user_id: &UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, bingle_core::api::bingle_api::BingleError> {
        Ok(false)
    }
    fn send_message_to_id_with_response(
        &self,
        _user_id: &UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, bingle_core::api::bingle_api::BingleError> {
        Err(bingle_core::api::bingle_api::BingleError::Other(
            "not implemented".into(),
        ))
    }
    fn send_message_to_handle_with_response(
        &self,
        _handle: &Handle,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, bingle_core::api::bingle_api::BingleError> {
        Err(bingle_core::api::bingle_api::BingleError::Other(
            "not implemented".into(),
        ))
    }
    fn send_message_to_network_with_response(
        &self,
        _nsk: &NetworkEndpoint,
        _user_id: &UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, bingle_core::api::bingle_api::BingleError> {
        Err(bingle_core::api::bingle_api::BingleError::Other(
            "not implemented".into(),
        ))
    }
    fn set_on_message(
        &self,
        _handler: Option<Arc<bingle_core::api::bingle_api::OnMessageHandler>>,
    ) {
    }
    fn set_on_connect(
        &self,
        _handler: Option<Arc<bingle_core::api::bingle_api::OnConnectHandler>>,
    ) {
    }
}

impl bingle_core::api::bingle_api::BingleApiInternal for DummyApi {
    fn get_relay_state(&self) -> String {
        "off".to_string()
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn test_ddb_upsert_relay_requires_blockchain_info() {
    let api = DummyApi {
        app_id: None,
        config: None,
    };
    let engine = Engine::new(
        &StartOptions::new("".into()),
        crate::util::mock_bingle_api::to_weak(api),
    );

    // Create a valid signed record with am_relay = true
    let id = crate::util::test_util::ADDRESS_SPEND.to_string();
    let passphrase = crate::util::test_util::PASSPHRASE_SPEND;

    let seed = algonaut::crypto::mnemonic::to_key(passphrase).expect("valid mnemonic");
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&seed);

    let record = AdvertRecord::new(
        id.clone(),
        None,
        Some(true),
        None,
        None,
        bingle_core::ddb::advert_date_now(),
        &signing_key,
    );

    engine.ddb_upsert_record(record);

    let found = engine.ddb_backend_lookup_for_tests(&id);
    assert!(
        found.is_none(),
        "Relay record should be rejected when blockchain info is missing"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn test_ddb_upsert_relay_fails_on_blockchain_error() {
    // Provide a config that points to a non-existent port
    let config = algo_ops::AlgoChainConfig {
        client_api_url: "http://localhost".to_string(),
        client_api_port: 1234, // Hopefully unused
        indexer_api_url: "http://localhost".to_string(),
        indexer_api_port: 1235,
        token: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()),
        token_key: Some("X-Algo-API-Token".to_string()),
        app_id: None,
        asset_id: None,
        ..Default::default()
    };

    let api = DummyApi {
        app_id: Some(123),
        config: Some(config),
    };
    let engine = Engine::new(
        &StartOptions::new("".into()),
        crate::util::mock_bingle_api::to_weak(api),
    );

    let id = crate::util::test_util::ADDRESS_SPEND.to_string();
    let passphrase = crate::util::test_util::PASSPHRASE_SPEND;

    let seed = algonaut::crypto::mnemonic::to_key(passphrase).expect("valid mnemonic");
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&seed);

    let record = AdvertRecord::new(
        id.clone(),
        None,
        Some(true),
        None,
        None,
        bingle_core::ddb::advert_date_now(),
        &signing_key,
    );

    engine.ddb_upsert_record(record);

    let found = engine.ddb_backend_lookup_for_tests(&id);
    assert!(
        found.is_none(),
        "Relay record should be rejected when blockchain is unreachable (fail-safe)"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn test_ddb_upsert_non_relay_always_accepted() {
    let api = DummyApi {
        app_id: None,
        config: None,
    };
    let engine = Engine::new(
        &StartOptions::new("".into()),
        crate::util::mock_bingle_api::to_weak(api),
    );

    let id = crate::util::test_util::ADDRESS_SPEND.to_string();
    let passphrase = crate::util::test_util::PASSPHRASE_SPEND;

    let seed = algonaut::crypto::mnemonic::to_key(passphrase).expect("valid mnemonic");
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&seed);

    // am_relay = false
    let record = AdvertRecord::new(
        id.clone(),
        None,
        Some(false),
        None,
        None,
        bingle_core::ddb::advert_date_now(),
        &signing_key,
    );

    engine.ddb_upsert_record(record);

    let found = engine.ddb_backend_lookup_for_tests(&id);
    assert!(
        found.is_some(),
        "Non-relay record should be accepted even without blockchain info"
    );
}

/// Issue #120: the periodic eviction must not drop a relay when the chain cannot be read, so a
/// chain outage cannot empty the relay set (ingest stays fail-closed, eviction fails open).
#[test]
#[cfg(not(target_os = "ios"))]
pub fn test_evict_keeps_relay_when_blockchain_unreachable() {
    let config = algo_ops::AlgoChainConfig {
        client_api_url: "http://localhost".to_string(),
        client_api_port: 1234,
        indexer_api_url: "http://localhost".to_string(),
        indexer_api_port: 1235,
        token: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()),
        token_key: Some("X-Algo-API-Token".to_string()),
        app_id: None,
        asset_id: None,
        ..Default::default()
    };
    let api = DummyApi {
        app_id: Some(123),
        config: Some(config),
    };
    let engine = Engine::new(
        &StartOptions::new("".into()),
        crate::util::mock_bingle_api::to_weak(api),
    );
    engine.set_issuer(format!(
        "{}{}",
        crate::util::test_util::ADDRESS_RECEIVE,
        bingle_core::protocol::ISSUER_SUFFIX
    ));

    let id = crate::util::test_util::ADDRESS_SPEND.to_string();
    let record = AdvertRecord::new_unsigned(
        id.clone(),
        None,
        Some(true),
        None,
        None,
        bingle_core::ddb::advert_date_now(),
    );
    engine.ddb_backend_upsert_for_tests(record);

    let evicted = engine.evict_disallowed_relays();
    assert!(evicted.is_empty(), "nothing is evicted on a chain error");
    assert!(
        engine.ddb_backend_lookup_for_tests(&id).is_some(),
        "the relay stays in the set while its permission cannot be read"
    );
}

fn engine_and_spend_key() -> (Engine, String, ed25519_dalek::SigningKey) {
    let api = DummyApi {
        app_id: None,
        config: None,
    };
    let engine = Engine::new(
        &StartOptions::new("".into()),
        crate::util::mock_bingle_api::to_weak(api),
    );
    let id = crate::util::test_util::ADDRESS_SPEND.to_string();
    let seed = algonaut::crypto::mnemonic::to_key(crate::util::test_util::PASSPHRASE_SPEND)
        .expect("valid mnemonic");
    (engine, id, ed25519_dalek::SigningKey::from_bytes(&seed))
}

fn record_with_endpoint6(
    id: &str,
    host: &str,
    signing_key: &ed25519_dalek::SigningKey,
) -> AdvertRecord {
    AdvertRecord::new_unsigned(
        id.to_string(),
        None,
        Some(false),
        None,
        None,
        bingle_core::ddb::advert_date_now(),
    )
    .with_endpoint6(Some(bingle_core::ddb::InetSocketAddress {
        host: host.to_string(),
        port: 3478,
    }))
    .signed(signing_key)
}

/// Issue #493: a relay stores a record with a global unicast endpoint6 and re-serves it verbatim.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn test_ddb_upsert_keeps_global_endpoint6() {
    let (engine, id, signing_key) = engine_and_spend_key();
    let record = record_with_endpoint6(&id, "2606:4700::1111", &signing_key);
    engine.ddb_upsert_record(record.clone());
    let found = engine.ddb_backend_lookup_for_tests(&id);
    assert_eq!(found, Some(record));
}

/// Issue #493: a relay stores and re-serves a record whose endpoint6 is not global unicast, so the
/// peer stays reachable on its IPv4 endpoint. The signature covers endpoint6, so the relay can't
/// strip it; it is left unusable instead (`usable_endpoint6` returns `None`).
#[test]
#[cfg(not(target_os = "ios"))]
pub fn test_ddb_upsert_keeps_record_with_unusable_endpoint6() {
    for host in ["fe80::1", "fd00::1", "ff02::1", "::ffff:192.0.2.7"] {
        let (engine, id, signing_key) = engine_and_spend_key();
        let record = record_with_endpoint6(&id, host, &signing_key);
        engine.ddb_upsert_record(record.clone());
        let found = engine.ddb_backend_lookup_for_tests(&id);
        assert_eq!(
            found.as_ref(),
            Some(&record),
            "record with endpoint6 {:?} is stored",
            host
        );
        let found = found.expect("stored");
        assert!(
            found.verify(),
            "re-served record still verifies for {:?}",
            host
        );
        assert_eq!(
            found.usable_endpoint6(),
            None,
            "endpoint6 {:?} is not usable",
            host
        );
    }
}
