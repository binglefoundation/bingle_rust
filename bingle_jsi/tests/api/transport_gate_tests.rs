// Issue #656: the send gate opens when the node is listening and some family carries its traffic
// (issue #601). A node registered over IPv6 has its IPv4 NAT type set to NoConnection on purpose,
// and must still send.

use bingle_jsi::api::transport_gate::{TransportGate, transport_ready};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

#[test]
fn open_when_registered_over_ipv4() {
    assert!(transport_ready(true, "V4"));
}

#[test]
fn open_when_registered_over_ipv6_only() {
    assert!(transport_ready(true, "V6"));
}

#[test]
fn open_when_both_families_are_in_use() {
    assert!(transport_ready(true, "Both"));
}

#[test]
fn closed_when_not_listening() {
    assert!(!transport_ready(false, "V4"));
    assert!(!transport_ready(false, "V6"));
}

#[test]
fn closed_when_no_family_is_in_use() {
    assert!(!transport_ready(true, "None"));
}

#[test]
fn the_gate_reads_the_mirrors_as_they_change() {
    let listening = Arc::new(AtomicBool::new(false));
    let family = Arc::new(Mutex::new("None".to_string()));
    let gate = TransportGate::new(listening.clone(), family.clone());
    assert!(!gate.is_open(), "not listening yet");

    listening.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(!gate.is_open(), "no family in use");

    *family.lock().unwrap() = "V6".to_string();
    assert!(gate.is_open(), "registered over IPv6");

    *family.lock().unwrap() = "None".to_string();
    assert!(!gate.is_open(), "the home relay stopped answering");
}
