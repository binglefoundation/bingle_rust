// Issue #656: the send gate opens when the node is listening with a route over either family. A
// node registered over IPv6 has its IPv4 NAT type set to NoConnection on purpose, and must still
// send.

use bingle_jsi::api::transport_gate::{TransportGate, transport_ready};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

#[test]
fn open_when_registered_over_ipv4() {
    assert!(transport_ready(true, "Restricted", "Unknown"));
    assert!(transport_ready(true, "FullCone", "None"));
    assert!(transport_ready(true, "Symmetric", "OpenFirewalled"));
}

#[test]
fn open_when_registered_over_ipv6_only() {
    assert!(transport_ready(true, "NoConnection", "OpenFirewalled"));
    assert!(transport_ready(true, "NoConnection", "Open"));
}

#[test]
fn closed_when_not_listening() {
    assert!(!transport_ready(false, "Restricted", "Open"));
    assert!(!transport_ready(false, "NoConnection", "OpenFirewalled"));
}

#[test]
fn closed_when_neither_family_has_a_route() {
    for v6 in ["Unknown", "None", "NoConnection"] {
        assert!(
            !transport_ready(true, "NoConnection", v6),
            "IPv4 NoConnection with IPv6 {v6}"
        );
    }
}

#[test]
fn the_gate_reads_the_mirrors_as_they_change() {
    let listening = Arc::new(AtomicBool::new(false));
    let nat = Arc::new(Mutex::new("Unknown".to_string()));
    let nat6 = Arc::new(Mutex::new("Unknown".to_string()));
    let gate = TransportGate::new(listening.clone(), nat.clone(), nat6.clone());
    assert!(!gate.is_open(), "not listening yet");

    listening.store(true, std::sync::atomic::Ordering::SeqCst);
    *nat.lock().unwrap() = "NoConnection".to_string();
    assert!(!gate.is_open(), "no route on either family");

    *nat6.lock().unwrap() = "OpenFirewalled".to_string();
    assert!(gate.is_open(), "registered over IPv6");
}
