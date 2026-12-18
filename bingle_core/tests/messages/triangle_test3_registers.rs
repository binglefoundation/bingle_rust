use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use crate::util::message_mocks::{engine_with_ipv4_triangle_run, tagged_test3, unknown_endpoint};
use crate::util::reusable_mock_api::{InnerBingleApiInternal, MockApiBoth};
use bingle_core::engine::{Engine, EngineState};
use bingle_core::messages::{Message, RelayMessage};

// Mock internal that simulates registering our discovered IP and records state transitions. It
// hands the handler a real engine with an IPv4 triangle run, which the test 3 must match (#705).
struct MockInternal {
    last_public_addr4: SocketAddr,
    register_called: AtomicBool,
    set_registered: AtomicBool,
    engine: Arc<Engine>,
}
impl MockInternal {
    fn new(addr: SocketAddr, engine: Arc<Engine>) -> Self {
        Self {
            last_public_addr4: addr,
            register_called: AtomicBool::new(false),
            set_registered: AtomicBool::new(false),
            engine,
        }
    }
}
impl InnerBingleApiInternal for MockInternal {
    fn with_engine(&self, f: &mut dyn FnMut(&Engine)) {
        f(&self.engine)
    }
    fn set_state(&self, state: EngineState) {
        if state == EngineState::Registered {
            self.set_registered.store(true, Ordering::SeqCst);
        }
        // Accept EndpointAvailable too but do not record; test only checks final Registered
    }
    fn get_last_public_addr4(&self) -> Option<std::net::SocketAddrV4> {
        Some(crate::util::test_util::ipv4(self.last_public_addr4))
    }
    fn ddb_register_ip(
        &self,
        endpoint: SocketAddr,
        am_relay: bool,
    ) -> Result<(), bingle_core::api::bingle_api::BingleError> {
        assert_eq!(
            endpoint, self.last_public_addr4,
            "handler should register the discovered public address"
        );
        assert!(!am_relay, "this test simulates a non-relay");
        self.register_called.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn triangle_test3_triggers_ddb_register_and_sets_registered() {
    // Arrange: router with MockApi and MockInternal
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 45000);
    let (engine, tag) = engine_with_ipv4_triangle_run();
    let internal = Arc::new(MockInternal::new(addr, engine));
    let router = std::sync::Arc::new(bingle_core::messages::router::Router::new(
        crate::util::reusable_mock_api::to_weak_api_both(MockApiBoth::new_with_internal_override(
            internal.clone(),
        )),
    ));

    // Act: route the run's TriangleTest3 through DefaultPrintingHandler
    let handler = bingle_core::messages::handlers::DefaultPrintingHandler;
    let msg = Message::Relay(RelayMessage::TriangleTest3(tagged_test3(&tag)));
    bingle_core::messages::router::Router::with_current_router(router.clone(), || {
        router.route(&handler, &msg, "FROMID", &unknown_endpoint());
    });

    // Assert: registration was initiated and state eventually set to Registered
    let start = Instant::now();
    let timeout = Duration::from_millis(500);
    while !internal.set_registered.load(Ordering::SeqCst) && start.elapsed() < timeout {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        internal.register_called.load(Ordering::SeqCst),
        "ddb_register_ip should be called"
    );
    assert!(
        internal.set_registered.load(Ordering::SeqCst),
        "engine state should be set to Registered"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn triangle_test3_triggers_relay_registration_sequence() {
    // Mock that records call order
    struct RelayMockInternal {
        calls: Mutex<Vec<(String, bool)>>,
        set_registered: AtomicBool,
        engine: Arc<Engine>,
    }
    impl InnerBingleApiInternal for RelayMockInternal {
        fn with_engine(&self, f: &mut dyn FnMut(&Engine)) {
            f(&self.engine)
        }
        fn is_relay(&self) -> bool {
            true
        }
        fn get_last_public_addr4(&self) -> Option<std::net::SocketAddrV4> {
            Some(std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, 45002))
        }
        fn initialize_relay(&self) {
            self.calls.lock().unwrap().push(("init".to_string(), false));
        }
        fn ddb_register_ip(
            &self,
            _ep: SocketAddr,
            am_relay: bool,
        ) -> Result<(), bingle_core::api::bingle_api::BingleError> {
            self.calls
                .lock()
                .unwrap()
                .push(("register".to_string(), am_relay));
            Ok(())
        }
        fn set_state(&self, state: EngineState) {
            if state == EngineState::Registered {
                self.set_registered.store(true, Ordering::SeqCst);
            }
        }
    }

    let (engine, tag) = engine_with_ipv4_triangle_run();
    let internal = Arc::new(RelayMockInternal {
        calls: Mutex::new(Vec::new()),
        set_registered: AtomicBool::new(false),
        engine,
    });
    let router = std::sync::Arc::new(bingle_core::messages::router::Router::new(
        crate::util::reusable_mock_api::to_weak_api_both(MockApiBoth::new_with_internal_override(
            internal.clone(),
        )),
    ));

    let handler = bingle_core::messages::handlers::DefaultPrintingHandler;
    let msg = Message::Relay(RelayMessage::TriangleTest3(tagged_test3(&tag)));
    bingle_core::messages::router::Router::with_current_router(router.clone(), || {
        router.route(&handler, &msg, "FROMID", &unknown_endpoint());
    });

    let start = Instant::now();
    let timeout = Duration::from_secs(2);
    while !internal.set_registered.load(Ordering::SeqCst) && start.elapsed() < timeout {
        std::thread::sleep(Duration::from_millis(10));
    }

    let calls = internal.calls.lock().unwrap().clone();
    // Expected sequence:
    // 1. register(am_relay=false)
    // 2. initialize_relay()
    // 3. register(am_relay=true)
    assert_eq!(calls.len(), 3, "expected 3 calls in sequence");
    assert_eq!(calls[0], ("register".to_string(), false));
    assert_eq!(calls[1], ("init".to_string(), false));
    assert_eq!(calls[2], ("register".to_string(), true));
    assert!(internal.set_registered.load(Ordering::SeqCst));
}
