//! Whether the transport can send: the one test shared by the pending-message sender, the legacy
//! processing loop and `network_available()` (issue #656), so the app and the senders agree.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Whether a node in this listening state can send.
///
/// It must be listening, which the engine reports only once a relay has accepted its
/// registration, and one of its families must have a route:
/// - IPv4, unless its NAT type is `NoConnection`;
/// - IPv6, when its reachability is `OpenFirewalled` or `Open`. A node registered over IPv6 (#551,
///   #624) has its IPv4 type set to `NoConnection` on purpose, so the IPv4 type alone would keep
///   its sends pending for ever.
///
/// The arguments are the names the JSI mirrors from the engine's listening reports
/// (`NatType::as_str` and `NatTypeV6::as_str`).
pub fn transport_ready(listening: bool, nat_type: &str, nat_type_v6: &str) -> bool {
    listening && (nat_type != "NoConnection" || matches!(nat_type_v6, "OpenFirewalled" | "Open"))
}

/// The JSI's mirrors of the engine's listening state, read together through [`transport_ready`].
#[derive(Clone)]
pub struct TransportGate {
    listening: Arc<AtomicBool>,
    nat_type: Arc<Mutex<String>>,
    nat_type_v6: Arc<Mutex<String>>,
}

impl TransportGate {
    pub fn new(
        listening: Arc<AtomicBool>,
        nat_type: Arc<Mutex<String>>,
        nat_type_v6: Arc<Mutex<String>>,
    ) -> TransportGate {
        TransportGate {
            listening,
            nat_type,
            nat_type_v6,
        }
    }

    /// Whether the transport can send now. A poisoned mirror reads as `Unknown`, which leaves the
    /// IPv4 family open, as before this gate was shared.
    pub fn is_open(&self) -> bool {
        let read = |m: &Mutex<String>| {
            m.lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "Unknown".to_string())
        };
        transport_ready(
            self.listening.load(Ordering::SeqCst),
            &read(&self.nat_type),
            &read(&self.nat_type_v6),
        )
    }
}
