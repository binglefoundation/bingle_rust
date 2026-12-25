// Issue #773: the receiving side reports the DTLS (Datagram Transport Layer Security) version and
// key exchange group of the session a message arrived on, through the `Dtls` its message handler
// is given, which is what the engine reads to set them on the message.

use crate::dtls::dtls13_switches::{delivered_within, peers_seeing_hello};
use bingle_core::api::bingle_api::NetworkEndpoint;
use bingle_core::dtls::Dtls;
use bingle_core::dtls::dtls13::NegotiatedProtocol;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Send "hello" with the given switches, and return the cipher suite and protocol the server's
/// receive path reported for it.
fn reported_on_receive(
    originate: bool,
    accept: bool,
) -> (Option<String>, Option<NegotiatedProtocol>) {
    let reported = Arc::new(Mutex::new(None));
    let record = reported.clone();
    let p = peers_seeing_hello(originate, accept, move |server, from| {
        let session = (
            server.get_cipher_suite(from),
            server.get_negotiated_protocol(from),
        );
        if let Ok(mut r) = record.lock() {
            *r = Some(session);
        }
    });
    let endpoint = NetworkEndpoint::new_direct(p.server_addr);
    let result = p.client.send(&endpoint, b"hello");
    assert!(result.is_ok(), "send failed: {result:?}");
    assert!(
        delivered_within(&p.delivered, Duration::from_secs(5)),
        "the message was not delivered"
    );
    let session = reported.lock().expect("reported lock").take();
    session.expect("the receive path saw the message")
}

#[test]
#[cfg(not(target_os = "ios"))]
#[ntest::timeout(30_000)]
pub fn a_message_over_dtls13_reports_dtls13_and_ml_kem() {
    let (suite, protocol) = reported_on_receive(true, true);
    let protocol = protocol.expect("a completed handshake reports its protocol");
    assert_eq!(protocol.version, "DTLSv1.3");
    assert_eq!(protocol.group, "X25519MLKEM768");
    assert!(suite.is_some(), "the cipher suite is reported too");
}

#[test]
#[cfg(not(target_os = "ios"))]
#[ntest::timeout(30_000)]
pub fn a_message_over_dtls12_reports_dtls12_and_its_group() {
    let (suite, protocol) = reported_on_receive(false, false);
    let protocol = protocol.expect("a completed handshake reports its protocol");
    assert_eq!(protocol.version, "DTLSv1.2");
    assert_ne!(protocol.group, "X25519MLKEM768", "{protocol:?}");
    assert_ne!(protocol.group, "none", "{protocol:?}");
    assert!(suite.is_some(), "the cipher suite is reported too");
}
