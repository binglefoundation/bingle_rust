//! A leading-edge debounce for host events that arrive in bursts (issue #526).

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long `network_change` ignores further calls after one it acts on (issue #526). React
/// Native's NetInfo fires several events for one Wi-Fi to cellular switch, and each rediscovery
/// restarts the STUN finder, so the burst should cause one.
pub const NETWORK_CHANGE_DEBOUNCE: Duration = Duration::from_secs(2);

/// Lets the first call through and ignores calls within `window` of the last one let through.
///
/// The window runs from the last call acted on, not the last call seen, so a steady stream of
/// events still gets one through every `window` instead of being held off for good.
pub struct Debounce {
    window: Duration,
    last_fired: Mutex<Option<Instant>>,
}

impl Debounce {
    /// A debounce that ignores calls within `window` of the last one let through. A zero window
    /// lets every call through.
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            last_fired: Mutex::new(None),
        }
    }

    /// Whether a call made at `now` should act, recording it as the last one let through if so.
    pub fn should_fire(&self, now: Instant) -> bool {
        let Ok(mut last) = self.last_fired.lock() else {
            // A poisoned lock only means another caller panicked mid-update: act rather than
            // lose a network change.
            return true;
        };
        if let Some(previous) = *last
            && now.saturating_duration_since(previous) < self.window
        {
            return false;
        }
        *last = Some(now);
        true
    }
}
