//! Whether the transport can send: the one test shared by the pending-message sender, the legacy
//! processing loop and `network_available()` (issue #656), so the app and the senders agree.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Whether a node in this listening state can send: it is listening, and some family carries its
/// traffic (`ip_family_in_use` isn't "None", issue #601).
///
/// The family in use comes from the last successful exchange with the home relay, or a family
/// published as open, so a node registered over IPv6 (#551, #624) can send although its IPv4 NAT
/// type is `NoConnection`, and a node whose home relay has stopped answering waits.
///
/// `ip_family_in_use` is the name the JSI mirrors from the engine's listening reports
/// (`IpFamilyInUse::as_str`).
pub fn transport_ready(listening: bool, ip_family_in_use: &str) -> bool {
    listening && matches!(ip_family_in_use, "V4" | "V6" | "Both")
}

/// The JSI's mirrors of the engine's listening state, read together through [`transport_ready`].
#[derive(Clone)]
pub struct TransportGate {
    listening: Arc<AtomicBool>,
    ip_family_in_use: Arc<Mutex<String>>,
}

impl TransportGate {
    pub fn new(listening: Arc<AtomicBool>, ip_family_in_use: Arc<Mutex<String>>) -> TransportGate {
        TransportGate {
            listening,
            ip_family_in_use,
        }
    }

    /// Whether the transport can send now. A poisoned mirror reads as "None", which keeps the
    /// gate shut until the next listening report.
    pub fn is_open(&self) -> bool {
        let family = self
            .ip_family_in_use
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "None".to_string());
        transport_ready(self.listening.load(Ordering::SeqCst), &family)
    }
}
