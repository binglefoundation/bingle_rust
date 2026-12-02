//! A debounce for host events that arrive in bursts (issue #526): it acts on the first call of a
//! burst, and once more at the end of the window if more calls came in during it.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long `network_change` waits after a call it acts on before acting again (issue #526). React
/// Native's NetInfo fires several events for one Wi-Fi to cellular switch, and each rediscovery
/// restarts the STUN finder, so a burst should cause at most two: one at once, and one at the end
/// of the window for the state the network settled in.
pub const NETWORK_CHANGE_DEBOUNCE: Duration = Duration::from_secs(2);

/// What a caller does with a call, from [`Debounce::call`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebounceCall {
    /// Act now.
    Fire,
    /// Within the window: act after this delay, at the window's end, by calling
    /// [`Debounce::fire_trailing`] then.
    ScheduleTrailing(Duration),
    /// Within the window, and the action at its end is already scheduled: nothing to do.
    Pending,
}

#[derive(Default)]
struct DebounceState {
    last_fired: Option<Instant>,
    trailing_pending: bool,
}

/// Acts on the first call, then at most once per `window`: a call within the window of the last
/// action is held to the window's end, so the last event of a burst is never lost.
///
/// The window runs from the last action, not the last call seen, so a steady stream of events still
/// gets one action every `window` instead of being held off for good.
pub struct Debounce {
    window: Duration,
    state: Mutex<DebounceState>,
}

impl Debounce {
    /// A debounce acting at most once per `window`. A zero window acts on every call.
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            state: Mutex::new(DebounceState::default()),
        }
    }

    /// What to do with a call made at `now`. A `Fire` is recorded as the last action.
    pub fn call(&self, now: Instant) -> DebounceCall {
        let Ok(mut state) = self.state.lock() else {
            // A poisoned lock only means another caller panicked mid-update: act rather than
            // lose a network change.
            return DebounceCall::Fire;
        };
        if let Some(previous) = state.last_fired {
            let elapsed = now.saturating_duration_since(previous);
            if elapsed < self.window {
                if state.trailing_pending {
                    return DebounceCall::Pending;
                }
                state.trailing_pending = true;
                return DebounceCall::ScheduleTrailing(self.window - elapsed);
            }
        }
        state.last_fired = Some(now);
        state.trailing_pending = false;
        DebounceCall::Fire
    }

    /// At the end of a window: whether the held call should act now. True once per
    /// [`DebounceCall::ScheduleTrailing`], recorded at `now` as the last action; false when a
    /// later `Fire` already covered it.
    pub fn fire_trailing(&self, now: Instant) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return true;
        };
        if !state.trailing_pending {
            return false;
        }
        state.trailing_pending = false;
        state.last_fired = Some(now);
        true
    }
}
