// Issue #658: behind a NAT that forgets idle UDP mappings, the relay keep-alive is what keeps the
// relay's route to the client open. A client registers with a relay through a simulated
// Symmetric NAT; after three NAT timeouts with no traffic but the keep-alive, the relay's
// `RelayCalled` must still reach it. Without the short keep-alive, the same call is lost.
//
// Times are scaled down: the NAT forgets a mapping after 600 ms idle, standing for the common
// 30 s, and the short keep-alive runs every 200 ms, standing for 20 s.

use bingle_core::api::bingle_api::{
    BingleError, NetworkEndpoint, ProgressCallback, StartOptions, UserId,
};
use bingle_core::engine::{Engine, NatType};
use bingle_core::messages::handlers::DefaultPrintingHandler;
use bingle_core::messages::router::Router;
use bingle_core::messages::types::Message;
use bingle_core::relay::relay_keep_alive::RELAY_KEEP_ALIVE_STATEFUL_INTERVAL;
use bingle_core::turn::turn_handler::{TurnHandler, TurnHandlerImpl};
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::util::reusable_mock_api::{InnerBingleApi, InnerBingleApiInternal, MockApiBoth};

/// How long the simulated NAT keeps a mapping with no packet out.
const NAT_IDLE_TIMEOUT: Duration = Duration::from_millis(600);
/// The short keep-alive, scaled as the NAT timeout is.
const SHORT_KEEP_ALIVE: Duration = Duration::from_millis(200);
/// The long keep-alive: never fires within a test.
const LONG_KEEP_ALIVE: Duration = Duration::from_secs(3600);
/// The client's id at the relay.
const CLIENT_ID: &str = "nat-client";
/// What the relay sends the client when someone calls it.
const RELAY_CALLED: &[u8] = br#"{"type":"RelayCalled"}"#;
/// How often the test's socket loops wake to check for stop.
const POLL: Duration = Duration::from_millis(5);

fn loopback() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}

fn bind() -> UdpSocket {
    let sock = UdpSocket::bind(loopback()).expect("bind");
    sock.set_read_timeout(Some(POLL)).expect("read timeout");
    sock
}

// ── The simulated NAT ───────────────────────────────────────────────────────

/// One mapping: the outside socket the NAT sends from, and the last packet out through it.
struct Mapping {
    outside: UdpSocket,
    client: SocketAddr,
    last_out: Instant,
}

/// A Symmetric NAT in front of one client, for one destination (the relay). The client sends to
/// `inside`, which stands for the relay's address. Each new mapping gets a fresh outside port,
/// and a mapping with no packet out for `NAT_IDLE_TIMEOUT` is forgotten: its port closes, so
/// anything the relay sends to it is lost.
struct SimNat {
    inside: SocketAddr,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SimNat {
    fn start(relay: SocketAddr) -> Self {
        let inside = bind();
        let inside_addr = inside.local_addr().expect("NAT inside address");
        let running = Arc::new(AtomicBool::new(true));
        let thread = {
            let running = running.clone();
            std::thread::spawn(move || {
                let mut mapping: Option<Mapping> = None;
                let mut buf = [0u8; 2048];
                while running.load(Ordering::SeqCst) {
                    if mapping
                        .as_ref()
                        .is_some_and(|m| m.last_out.elapsed() >= NAT_IDLE_TIMEOUT)
                    {
                        mapping = None;
                    }
                    if let Ok((n, client)) = inside.recv_from(&mut buf) {
                        let m = mapping.get_or_insert_with(|| Mapping {
                            outside: bind(),
                            client,
                            last_out: Instant::now(),
                        });
                        let _ = m.outside.send_to(&buf[..n], relay);
                        m.last_out = Instant::now();
                    }
                    if let Some(m) = mapping.as_ref()
                        && let Ok((n, from)) = m.outside.recv_from(&mut buf)
                        && from == relay
                    {
                        let _ = inside.send_to(&buf[..n], m.client);
                    }
                }
            })
        };
        Self {
            inside: inside_addr,
            running,
            thread: Some(thread),
        }
    }
}

impl Drop for SimNat {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ── The relay ───────────────────────────────────────────────────────────────

/// The relay's side of registration: its real `Listen` and `KeepAlive` handlers, writing to a
/// real TURN registration table.
struct RelayInternal {
    turn: Arc<TurnHandlerImpl>,
}

impl InnerBingleApiInternal for RelayInternal {
    fn turn_handle_listen(&self, id: String, source: SocketAddr) -> bool {
        self.turn.handle_listen(&id, &source)
    }
    fn turn_lookup_addr_by_id(&self, id: String) -> Option<SocketAddr> {
        self.turn.lookup_addr_by_id(&id)
    }
}

/// A relay on a loopback socket. Each message from the client goes through the relay's router,
/// which records the address it came from as the client's registration.
struct SimRelay {
    sock: Arc<UdpSocket>,
    turn: Arc<TurnHandlerImpl>,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SimRelay {
    fn start() -> Self {
        let sock = Arc::new(bind());
        let turn = Arc::new(TurnHandlerImpl::new());
        let api = crate::util::reusable_mock_api::to_weak_api_both(
            MockApiBoth::new_with_internal_override(Arc::new(RelayInternal { turn: turn.clone() })),
        );
        let router = Arc::new(Router::new(api));
        router.set_am_relay(true);
        let running = Arc::new(AtomicBool::new(true));
        let thread = {
            let sock = sock.clone();
            let running = running.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 2048];
                while running.load(Ordering::SeqCst) {
                    let Ok((n, from)) = sock.recv_from(&mut buf) else {
                        continue;
                    };
                    let Ok(msg) = serde_json::from_slice::<Message>(&buf[..n]) else {
                        continue;
                    };
                    Router::with_current_router(router.clone(), || {
                        router.route(
                            &DefaultPrintingHandler,
                            &msg,
                            CLIENT_ID,
                            &NetworkEndpoint::new_direct(from),
                        )
                    });
                }
            })
        };
        Self {
            sock,
            turn,
            running,
            thread: Some(thread),
        }
    }

    fn addr(&self) -> SocketAddr {
        self.sock.local_addr().expect("relay address")
    }

    /// The address the relay has for the client: where it sends `RelayCalled`.
    fn registered_client(&self) -> Option<SocketAddr> {
        self.turn.lookup_addr_by_id(CLIENT_ID)
    }

    /// Send `RelayCalled` to the client, as the relay does when someone calls it.
    fn call_client(&self) {
        let to = self.registered_client().expect("the client is registered");
        self.sock
            .send_to(RELAY_CALLED, to)
            .expect("send RelayCalled");
    }
}

impl Drop for SimRelay {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ── The client ──────────────────────────────────────────────────────────────

/// The client's network: everything the engine sends to the relay leaves on one socket, through
/// the NAT. Registration answers at once, as a relay that took the `Listen` would.
struct ClientNetwork {
    sock: Arc<UdpSocket>,
}

impl ClientNetwork {
    fn send(&self, to: &NetworkEndpoint, message: &serde_json::Value) -> Result<(), BingleError> {
        let to = to
            .inet_socket_address()
            .ok_or_else(|| BingleError::Other("not a direct endpoint".into()))?;
        let bytes = serde_json::to_vec(message).map_err(|e| BingleError::Other(e.to_string()))?;
        self.sock
            .send_to(&bytes, to)
            .map_err(|e| BingleError::Other(e.to_string()))?;
        Ok(())
    }
}

impl InnerBingleApi for ClientNetwork {
    fn get_my_id(&self) -> Option<String> {
        Some(CLIENT_ID.to_string())
    }

    fn send_message_to_network(
        &self,
        to: &NetworkEndpoint,
        _user_id: &UserId,
        message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        self.send(to, &message)?;
        Ok(true)
    }

    fn send_message_to_network_with_response(
        &self,
        to: &NetworkEndpoint,
        _user_id: &UserId,
        message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, BingleError> {
        self.send(to, &message)?;
        Ok(serde_json::json!({ "type": "ListenResponse" }))
    }
}

struct ClientInternal;

impl InnerBingleApiInternal for ClientInternal {
    fn ddb_register_relay(
        &self,
        _relay_id: String,
        _relay_sig: Option<String>,
    ) -> Result<(), BingleError> {
        Ok(())
    }
}

/// A client behind a Symmetric NAT, registered with `relay` through `nat`, with the given
/// keep-alive intervals. Returns the engine and the socket the client receives on.
fn registered_client(
    relay: &SimRelay,
    nat: &SimNat,
    open: Duration,
    stateful: Duration,
) -> (Engine, Arc<UdpSocket>) {
    let sock = Arc::new(bind());
    let network = Arc::new(ClientNetwork { sock: sock.clone() });
    let api = crate::util::reusable_mock_api::to_weak_api_both(
        MockApiBoth::new_with_both_overrides(network, Arc::new(ClientInternal)),
    );
    let eng = Engine::new_with_dtls(
        &StartOptions::new("nat-idle".into()),
        api.clone(),
        Box::new(super::relay_keep_alive_engine::NullDtls),
    );
    eng.set_router(Arc::new(Router::new(api)));
    eng.set_nat_type(NatType::Symmetric);
    eng.test_set_relay_keep_alive_intervals(open, stateful);

    // The engine knows the relay by the address the NAT stands in front of it.
    eng.test_register_with_relay_direct(crate::util::test_util::signed_non_root_relay(
        "relay", nat.inside,
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    while relay.registered_client().is_none() {
        assert!(Instant::now() < deadline, "the relay never saw the Listen");
        std::thread::sleep(POLL);
    }
    (eng, sock)
}

/// Whether `RelayCalled` reaches the client's socket within `within`.
fn client_receives_call(sock: &UdpSocket, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    let mut buf = [0u8; 2048];
    while Instant::now() < deadline {
        if let Ok((n, _)) = sock.recv_from(&mut buf)
            && &buf[..n] == RELAY_CALLED
        {
            return true;
        }
    }
    false
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[test]
pub fn the_short_keep_alive_is_inside_a_common_nat_timeout() {
    // Carrier and home NATs commonly forget an idle UDP mapping after 30 s.
    assert!(RELAY_KEEP_ALIVE_STATEFUL_INTERVAL < Duration::from_secs(30));
    assert!(SHORT_KEEP_ALIVE < NAT_IDLE_TIMEOUT);
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_call_after_a_long_idle_reaches_a_client_behind_a_symmetric_nat() {
    let relay = SimRelay::start();
    let nat = SimNat::start(relay.addr());
    let (eng, sock) = registered_client(&relay, &nat, LONG_KEEP_ALIVE, SHORT_KEEP_ALIVE);
    assert_eq!(
        eng.relay_keep_alive_interval_for_tests(),
        Some(SHORT_KEEP_ALIVE),
        "a Symmetric NAT gets the short keep-alive"
    );
    let registered = relay.registered_client();

    // Idle for three NAT timeouts: nothing but the keep-alive goes out.
    std::thread::sleep(NAT_IDLE_TIMEOUT * 3);
    assert_eq!(
        relay.registered_client(),
        registered,
        "the keep-alive held the same mapping open"
    );

    relay.call_client();
    assert!(
        client_receives_call(&sock, Duration::from_secs(2)),
        "RelayCalled must reach the client through the NAT"
    );
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn without_the_short_keep_alive_the_nat_loses_the_call() {
    // The keep-alive as it was before #664: far longer than the NAT keeps an idle mapping.
    let relay = SimRelay::start();
    let nat = SimNat::start(relay.addr());
    let (eng, sock) = registered_client(&relay, &nat, LONG_KEEP_ALIVE, LONG_KEEP_ALIVE);

    std::thread::sleep(NAT_IDLE_TIMEOUT * 3);
    relay.call_client();
    assert!(
        !client_receives_call(&sock, Duration::from_secs(1)),
        "the NAT forgot the idle mapping, so the call is lost"
    );
    eng.stop();
}
