use serde_json::json;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bingle_core::api::bingle_api::{BingleApi, Handle, StartOptions};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::dtls::network_mux_trait::NetworkMux;
use bingle_core::engine::BingleAccessUnsafeForTests;

use crate::util::test_util;

fn addr(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

fn setup_node(name: &str, port: u16, passphrase: &str) -> Arc<BingleApiImpl> {
    let node_addr = addr(port);
    let opts = StartOptions {
        handle: Handle::from(name),
        algo_passphrase: Some(passphrase.to_string()),
        static_ip: Some(node_addr),
        dangerous_debug: false,
        ..StartOptions::new("".into())
    };
    let api = BingleApiImpl::new(&opts);

    api.access_unsafe_for_tests(|a| a.start(&opts))
        .unwrap_or_else(|_| panic!("start api for {}", name));
    api
}

#[ntest::timeout(60_000)]
#[test]
fn dtls_session_randomness_test() {
    test_util::init_test_logging();
    println!("Starting cross-session randomness test");

    let mut session_ciphertexts = Vec::new();
    let mut session_client_randoms = Vec::new();
    let mut session_server_randoms = Vec::new();

    let session_count = 5;
    let plaintext_payload = "Constant payload for session randomness test".repeat(10);

    for s in 0..session_count {
        println!("--- Session {} ---", s);

        // Bind the receiver to an OS-assigned port (0) and read back the actual bound port
        // below. Previously this used find_unused_loopback_port(), which binds a probe socket,
        // records its port, and drops it before the node re-binds — a TOCTOU window in which a
        // parallel test can grab the same port (observed as "Address already in use"). Binding
        // to 0 and reading local_addr() closes that window. The sender's own port is irrelevant
        // for addressing, so it also binds to 0.
        let receiver_api = setup_node(
            &format!("session_test_receiver_{}", s),
            0,
            test_util::PASSPHRASE_RECEIVE,
        );

        let captured_packets: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_packets_clone = captured_packets.clone();

        let mux = receiver_api
            .engine_mux_for_tests()
            .expect("receiver mux should be available");
        let receiver_port = mux
            .local_addr()
            .expect("receiver mux should have a bound address")
            .port();
        let original_handler = mux
            .get_handle_dtls()
            .expect("original DTLS handler should be set");

        mux.clone()
            .set_handle_dtls_arc(Some(Arc::new(move |source, from, data| {
                captured_packets_clone
                    .lock()
                    .expect("lock failed")
                    .push(data.to_vec());
                original_handler(source, from, data);
            })));

        let sender_api = setup_node(
            &format!("session_test_sender_{}", s),
            0,
            test_util::PASSPHRASE_SPEND,
        );

        // Send one message
        let receiver_id = test_util::ADDRESS_RECEIVE.to_string();
        let receiver_addr = addr(receiver_port);

        let msg = json!({
            "data": plaintext_payload
        });

        test_util::first_send_to(&sender_api, receiver_addr, &receiver_id, &msg);

        // Wait until the receiver has seen the handshake and the application data (issue #635).
        test_util::wait_until(
            &format!("an Application Data packet in session {s}"),
            Duration::from_secs(10),
            || {
                captured_packets
                    .lock()
                    .expect("lock failed")
                    .iter()
                    .any(|p| !p.is_empty() && p[0] == 23)
            },
        );

        // Shutdown nodes to clean up for next session
        sender_api.access_unsafe_for_tests(|a| a.stop());
        receiver_api.access_unsafe_for_tests(|a| a.stop());

        let packets = captured_packets.lock().expect("lock failed").clone();

        // 1. Extract Application Data ciphertext
        let app_data = packets
            .iter()
            .find(|p| !p.is_empty() && p[0] == 23)
            .unwrap_or_else(|| {
                panic!(
                    "Should have captured Application Data packet in session {}",
                    s
                )
            });

        // Skip DTLS header (13 bytes)
        session_ciphertexts.push(app_data[13..].to_vec());

        // 2. Extract ClientHello.random and ServerHello.random
        let mut client_random = None;
        let mut server_random = None;

        for p in &packets {
            if p.len() > 25 + 32 && p[0] == 22 {
                // Handshake record
                let handshake_type = p[13];
                if handshake_type == 1 {
                    // ClientHello
                    // Random is at 13 (record) + 12 (handshake) + 2 (version) = 27
                    client_random = Some(p[27..27 + 32].to_vec());
                } else if handshake_type == 2 {
                    // ServerHello
                    // Random is at 13 (record) + 12 (handshake) + 2 (version) = 27
                    server_random = Some(p[27..27 + 32].to_vec());
                }
            }
        }

        if let Some(cr) = client_random {
            session_client_randoms.push(cr);
        } else {
            println!("Warning: ClientHello random not found in session {}", s);
        }

        if let Some(sr) = server_random {
            session_server_randoms.push(sr);
        } else {
            println!("Warning: ServerHello random not found in session {}", s);
        }
    }

    // Validation
    assert_eq!(
        session_ciphertexts.len(),
        session_count,
        "Did not capture enough session ciphertexts"
    );

    for i in 0..session_count {
        for j in i + 1..session_count {
            assert!(
                session_ciphertexts[i] != session_ciphertexts[j],
                "Identical ciphertexts in session {} and {}!",
                i,
                j
            );

            if i < session_client_randoms.len() && j < session_client_randoms.len() {
                assert!(
                    session_client_randoms[i] != session_client_randoms[j],
                    "Identical ClientHello randoms in session {} and {}!",
                    i,
                    j
                );
            }

            if i < session_server_randoms.len() && j < session_server_randoms.len() {
                assert!(
                    session_server_randoms[i] != session_server_randoms[j],
                    "Identical ServerHello randoms in session {} and {}!",
                    i,
                    j
                );
            }
        }
    }

    println!(
        "Cross-session randomness test passed! All {} sessions had unique ciphertexts.",
        session_count
    );
    if !session_client_randoms.is_empty() {
        println!(
            "Verified {} unique ClientHello randoms.",
            session_client_randoms.len()
        );
    }
    if !session_server_randoms.is_empty() {
        println!(
            "Verified {} unique ServerHello randoms.",
            session_server_randoms.len()
        );
    }
}
