// A send to a peer whose outbound handshake another send has started waits for that handshake,
// instead of checking the half-open session's (still empty) verified id and closing it (issue #567).
//
// The client reaches the server through a relay that can hold the server's replies, so the first
// send's handshake stays open, deterministically, while the second send runs.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::dtls_forged_ca_rejection::{genuine, start_client, start_server};
use crate::util::test_util::{
    ADDRESS_10MIL, ADDRESS_RECEIVE, ADDRESS_SPEND, PASSPHRASE_10MIL, PASSPHRASE_SPEND,
    init_test_logging,
};
use bingle_core::api::bingle_api::NetworkEndpoint;
use bingle_core::dtls::{Dtls, DtlsOpenSsl, Result as DtlsResult};
use bingle_core::protocol::cert_verify::peer_certificate_handler;

/// Forwards one client's datagrams to `server` and the server's replies back. While held, the
/// replies queue; `release` delivers them and forwards the rest as they come.
struct HoldingRelay {
    inside: Arc<UdpSocket>,
    held: Arc<AtomicBool>,
    from_client: Arc<AtomicUsize>,
    running: Arc<AtomicBool>,
}

impl HoldingRelay {
    fn new(server: SocketAddr) -> HoldingRelay {
        let inside = Arc::new(UdpSocket::bind("127.0.0.1:0").expect("bind relay inside"));
        let outside = Arc::new(UdpSocket::bind("127.0.0.1:0").expect("bind relay outside"));
        for s in [&inside, &outside] {
            s.set_read_timeout(Some(Duration::from_millis(20)))
                .expect("relay timeout");
        }
        let relay = HoldingRelay {
            inside: inside.clone(),
            held: Arc::new(AtomicBool::new(true)),
            from_client: Arc::new(AtomicUsize::new(0)),
            running: Arc::new(AtomicBool::new(true)),
        };
        let client: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));

        let (client_out, outside_out, count, running) = (
            client.clone(),
            outside.clone(),
            relay.from_client.clone(),
            relay.running.clone(),
        );
        thread::spawn(move || {
            let mut buf = [0u8; 65536];
            while running.load(Ordering::SeqCst) {
                if let Ok((n, from)) = inside.recv_from(&mut buf) {
                    *client_out.lock().unwrap() = Some(from);
                    count.fetch_add(1, Ordering::SeqCst);
                    let _ = outside_out.send_to(&buf[..n], server);
                }
            }
        });

        let (inside_in, held, running) = (
            relay.inside.clone(),
            relay.held.clone(),
            relay.running.clone(),
        );
        thread::spawn(move || {
            let mut buf = [0u8; 65536];
            let mut queue: Vec<Vec<u8>> = Vec::new();
            while running.load(Ordering::SeqCst) {
                if let Ok((n, _)) = outside.recv_from(&mut buf) {
                    queue.push(buf[..n].to_vec());
                }
                if !held.load(Ordering::SeqCst)
                    && let Some(to) = *client.lock().unwrap()
                {
                    for datagram in queue.drain(..) {
                        let _ = inside_in.send_to(&datagram, to);
                    }
                }
            }
        });
        relay
    }

    fn addr(&self) -> SocketAddr {
        self.inside.local_addr().expect("relay addr")
    }

    fn release(&self) {
        self.held.store(false, Ordering::SeqCst);
    }

    /// Wait until the client has sent something (its ClientHello), so its handshake is under way.
    fn wait_for_client(&self, wait: Duration) {
        let start = Instant::now();
        while self.from_client.load(Ordering::SeqCst) == 0 {
            assert!(
                start.elapsed() < wait,
                "the client never sent a ClientHello"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for HoldingRelay {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
    }
}

fn wait_for_count(seen: &Arc<Mutex<Vec<String>>>, count: usize, wait: Duration) -> usize {
    let start = Instant::now();
    while start.elapsed() < wait && seen.lock().unwrap().len() < count {
        thread::sleep(Duration::from_millis(20));
    }
    seen.lock().unwrap().len()
}

type SendResult = (DtlsResult<()>, Instant);

/// Start `first` on its own thread, wait until its handshake is under way, then start `second` the
/// same way. Returns both threads; each yields the send's result and when it returned.
fn two_sends_into_one_handshake(
    client: &Arc<DtlsOpenSsl>,
    relay: &HoldingRelay,
    to: &NetworkEndpoint,
) -> (
    thread::JoinHandle<SendResult>,
    thread::JoinHandle<SendResult>,
) {
    let spawn_send = |payload: &'static [u8]| {
        let (client, to) = (client.clone(), to.clone());
        thread::spawn(move || (client.send(&to, payload), Instant::now()))
    };
    let first = spawn_send(b"first");
    relay.wait_for_client(Duration::from_secs(5));
    let second = spawn_send(b"second");
    (first, second)
}

/// The second send waits for the first send's handshake, and both messages arrive.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_send_during_an_outbound_handshake_waits_for_it() {
    init_test_logging();
    let (_server, _smux, server_addr, seen) = start_server(
        &genuine(PASSPHRASE_10MIL, ADDRESS_10MIL),
        peer_certificate_handler(),
    );
    let relay = HoldingRelay::new(server_addr);
    let (client, _cmux) = start_client(
        &genuine(PASSPHRASE_SPEND, ADDRESS_SPEND),
        peer_certificate_handler(),
    );
    let client = Arc::new(client);
    let to = NetworkEndpoint::new_direct(relay.addr());
    client.expect_peer_id(&to, ADDRESS_10MIL);

    let (first, second) = two_sends_into_one_handshake(&client, &relay, &to);
    thread::sleep(Duration::from_millis(300));
    assert!(
        !second.is_finished(),
        "the second send returned while the handshake it needs was still running: {:?}",
        second.join().unwrap().0
    );
    relay.release();

    assert_eq!(first.join().unwrap().0, Ok(()), "first send");
    assert_eq!(second.join().unwrap().0, Ok(()), "second send");
    assert_eq!(
        wait_for_count(&seen, 2, Duration::from_secs(5)),
        2,
        "both messages arrive"
    );
}

/// When the handshake shows the peer isn't the expected id, the dialling send fails with the
/// identity error and drops the session, the waiting send fails with it, and the peer receives
/// nothing.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_send_waiting_on_a_handshake_to_the_wrong_id_fails() {
    init_test_logging();
    let (_server, _smux, server_addr, seen) = start_server(
        &genuine(PASSPHRASE_10MIL, ADDRESS_10MIL),
        peer_certificate_handler(),
    );
    let relay = HoldingRelay::new(server_addr);
    let (client, _cmux) = start_client(
        &genuine(PASSPHRASE_SPEND, ADDRESS_SPEND),
        peer_certificate_handler(),
    );
    let client = Arc::new(client);
    let to = NetworkEndpoint::new_direct(relay.addr());
    client.expect_peer_id(&to, ADDRESS_RECEIVE);

    let (first, second) = two_sends_into_one_handshake(&client, &relay, &to);
    thread::sleep(Duration::from_millis(300));
    relay.release();

    let first = first.join().unwrap().0;
    let second = second.join().unwrap().0;
    let err = first.expect_err("first send to the wrong id succeeded");
    assert!(
        err.contains("not the destination id"),
        "the dialling send reports the identity error: {err}"
    );
    assert!(second.is_err(), "second send to the wrong id succeeded");
    assert_eq!(
        wait_for_count(&seen, 1, Duration::from_secs(1)),
        0,
        "the wrong id received a message"
    );
}

fn reject_every_client(_cert_pem: &[u8], _ca_pem: &[u8]) -> DtlsResult<String> {
    Err("rejected by the test".to_string())
}

/// When the handshake fails, the waiting send fails promptly instead of waiting out the connect
/// deadline.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_send_waiting_on_a_failed_handshake_fails_promptly() {
    init_test_logging();
    let (_server, _smux, server_addr, _seen) = start_server(
        &genuine(PASSPHRASE_10MIL, ADDRESS_10MIL),
        reject_every_client,
    );
    let relay = HoldingRelay::new(server_addr);
    let (client, _cmux) = start_client(
        &genuine(PASSPHRASE_SPEND, ADDRESS_SPEND),
        peer_certificate_handler(),
    );
    let client = Arc::new(client);
    let to = NetworkEndpoint::new_direct(relay.addr());
    client.expect_peer_id(&to, ADDRESS_10MIL);

    let (first, second) = two_sends_into_one_handshake(&client, &relay, &to);
    thread::sleep(Duration::from_millis(300));
    relay.release();
    let released = Instant::now();

    let (first, first_done) = first.join().unwrap();
    let (second, second_done) = second.join().unwrap();
    assert!(
        first.is_err(),
        "first send over a rejected handshake succeeded"
    );
    assert!(
        second.is_err(),
        "second send over a rejected handshake succeeded"
    );
    // The rejection ends the handshake well inside the 10 s connect deadline; the waiting send
    // must follow it, not wait out its own deadline.
    let first_after = first_done.saturating_duration_since(released);
    assert!(
        first_after < Duration::from_secs(3),
        "the handshake took {first_after:?} to fail, so this test can't tell a prompt failure from a deadline"
    );
    let second_after = second_done.saturating_duration_since(released);
    assert!(
        second_after < Duration::from_secs(5),
        "the waiting send returned {second_after:?} after the release"
    );
}
