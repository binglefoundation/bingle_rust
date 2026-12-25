use std::sync::{Arc, Mutex};

use crate::util::message_mocks::unknown_endpoint;
use bingle_core::api::bingle_api::{
    BingleApi, Handle, NetworkEndpoint, OnConnectHandler, OnMessageHandler, ProgressCallback,
    StartOptions, UserId,
};
use bingle_core::ddb::DdbBackend;
use bingle_core::messages::handlers::DefaultPrintingHandler;
use bingle_core::messages::router::Router;
use bingle_core::messages::types::*;

// Minimal API impl so router can pass an API into the handler
struct MockApi;
impl BingleApi for MockApi {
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
    fn get_algo_provider_config(&self) -> Option<algo_ops::AlgoChainConfig> {
        None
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
        None
    }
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
            "ni".into(),
        ))
    }
    fn send_message_to_handle_with_response(
        &self,
        _handle: &Handle,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, bingle_core::api::bingle_api::BingleError> {
        Err(bingle_core::api::bingle_api::BingleError::Other(
            "ni".into(),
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
            "ni".into(),
        ))
    }
    fn set_on_message(&self, _handler: Option<Arc<OnMessageHandler>>) {}
    fn set_on_connect(&self, _handler: Option<Arc<OnConnectHandler>>) {}
}

impl bingle_core::api::bingle_api::BingleApiInternal for MockApi {
    fn get_relay_state(&self) -> String {
        "off".to_string()
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ddb_init_resolve_triggers_snapshot_and_dump() {
    // Prepare router and context
    let router = Arc::new(Router::new(crate::util::mock_bingle_api::to_weak(MockApi)));
    // Capture sent messages
    let captured: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_clone = captured.clone();
    router.set_sender(Some(Arc::new(move |_nsk, user_id, json| {
        // Record the destination user_id and the JSON payload
        captured_clone
            .lock()
            .unwrap()
            .push((user_id.to_string(), json));
        true
    })));

    // Mark as relay and provide DDB backend with 2 records
    router.set_am_relay(true);
    let backend = Arc::new(Mutex::new(bingle_core::ddb::InMemoryDdbBackend::new()));
    {
        let mut b = backend.lock().unwrap();
        b.upsert(AdvertRecord::new_unsigned(
            "A".into(),
            None,
            Some(false),
            None,
            None,
            "2025-01-01T00:00:00Z".into(),
        ));
        b.upsert(AdvertRecord::new_unsigned(
            "B".into(),
            None,
            None,
            None,
            None,
            "2025-01-02T00:00:00Z".into(),
        ));
    }
    router.set_ddb_backend(Some(backend.clone()));

    // Route an InitResolve message from issuer "NEWPEER." (note trailing dot)
    let init = DdbInitResolve {
        app: "ddb".into(),
        tag: Some("init_resolve_tag".to_string()),
        response_tag: None,
        text: None,
        data: None,
    };
    let msg = Message::Ddb(DdbMessage::InitResolve(init));

    let handler = DefaultPrintingHandler;
    Router::with_current_router(router.clone(), || {
        router.route(&handler, &msg, "NEWPEER.", &unknown_endpoint());
    });

    // Verify captured messages
    let sent = captured.lock().unwrap().clone();
    assert!(!sent.is_empty(), "no messages were sent by handler");

    // First should be initResponse
    let (uid0, j0) = &sent[0];
    assert_eq!(uid0, "NEWPEER");
    assert_eq!(
        j0.get("app").and_then(|v: &serde_json::Value| v.as_str()),
        Some("ddb")
    );
    assert_eq!(
        j0.get("type").and_then(|v: &serde_json::Value| v.as_str()),
        Some("initResponse")
    );
    assert_eq!(j0.get("dbCount").and_then(|v| v.as_i64()), Some(2));
    assert_eq!(
        j0.get("responseTag")
            .and_then(|v: &serde_json::Value| v.as_str()),
        Some("init_resolve_tag")
    );

    // The remaining messages should be dumpResolve, count equals number of records (2)
    let dumps: Vec<&serde_json::Value> = sent.iter().skip(1).map(|(_, j)| j).collect();
    assert_eq!(dumps.len(), 2);
    for d in &dumps {
        assert_eq!(
            d.get("type").and_then(|v: &serde_json::Value| v.as_str()),
            Some("dumpResolve")
        );
        assert_eq!(
            d.get("app").and_then(|v: &serde_json::Value| v.as_str()),
            Some("ddb")
        );
        // Validate record.id exists
        let rec_id = d
            .get("record")
            .and_then(|r| r.get("id"))
            .and_then(|v: &serde_json::Value| v.as_str());
        assert!(rec_id == Some("A") || rec_id == Some("B"));
    }
}
