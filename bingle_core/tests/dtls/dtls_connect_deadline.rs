// Issue #501: a speculative direct IPv6 attempt carries a short connect deadline on its endpoint,
// and the DTLS client gives up after that deadline instead of the usual 10 s.

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::util::pki;
use bingle_core::api::bingle_api::{IpFamily, NetworkEndpoint};
use bingle_core::dtls::{Dtls, DtlsOpenSsl, UdpNetworkMux};

fn ignore_peer_cert(_cert: &[u8], _ca: &[u8]) -> bingle_core::dtls::Result<String> {
    Ok("MOCK-ISSUER".to_string())
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_connect_to_a_silent_peer_gives_up_at_the_endpoint_deadline() {
    // A socket that receives the ClientHello and never answers, like a peer behind a firewall
    // that drops it.
    let silent = UdpSocket::bind("[::1]:0").expect("bind silent peer");
    let to_addr: SocketAddr = silent.local_addr().unwrap();

    let certs = pki::generate_ed25519_test_certs();
    let client = DtlsOpenSsl::new("client".to_string())
        .with_null_encryption()
        .with_client_cert(certs.client_crt.clone())
        .with_client_private_key(certs.client_key.clone())
        .with_server_signing_cert(certs.server_crt.clone())
        .with_server_signing_private_key(certs.server_key.clone())
        .with_ca_cert(certs.ca_crt.clone())
        .with_handle_peer_certificate(ignore_peer_cert);
    let mux = Arc::new(UdpNetworkMux::bind_all(0, IpFamily::Auto).expect("bind client mux"));
    mux.start().expect("client mux start");
    client.start(mux.clone()).expect("client start");

    let to = NetworkEndpoint::new_direct(to_addr).with_connect_deadline(Duration::from_millis(500));
    let start = Instant::now();
    let result = client.send(&to, b"hello");
    let took = start.elapsed();

    let _ = client.stop();
    mux.stop();
    assert!(
        result.is_err(),
        "a silent peer can't complete the handshake"
    );
    assert!(
        took < Duration::from_secs(3),
        "gave up after {:?}, not at the 500 ms endpoint deadline",
        took
    );
}
