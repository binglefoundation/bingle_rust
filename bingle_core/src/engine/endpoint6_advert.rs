//! Publishing and withdrawing `endpoint6` in the client's signed advert (issue #499, slice C;
//! the emission half of issue #493).
//!
//! A successful IPv6 triangle test is the only thing that lets a node publish `endpoint6`: the
//! address is [`Engine::ipv6_open_endpoint`], the IPv6 STUN mapping that was tested. When it
//! becomes available the client re-signs and re-registers its advert with `endpoint6`; when it
//! goes (the test failed, the mapping changed, IPv6 was lost) the client re-registers without it.
//! Nothing is re-registered when the address hasn't changed, and nothing changes at all unless
//! `StartOptions::ipv6_triangle_test` is on.
//!
//! Every client advert (the first registration, a re-registration after a relay switch, the
//! refresh, and the `endpoint6` re-publish) is signed through [`Endpoint6Advert::register`](crate::engine::endpoint6_advert::Endpoint6Advert::register), so
//! they all carry the current `endpoint6` and run one at a time. Running one at a time keeps the
//! signed dates in order (issue #434): see [`Endpoint6Advert::register`](crate::engine::endpoint6_advert::Endpoint6Advert::register).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use super::Engine;
use crate::api::bingle_api::BingleError;
use crate::ddb::{AdvertRegistration, DdbClient};

/// What `endpoint6` the advert should carry, and what the last registered advert carried.
#[derive(Debug, Default)]
struct Endpoint6State {
    /// The `endpoint6` every advert this node makes should carry.
    desired: Option<SocketAddr>,
    /// The `endpoint6` the last advert a relay accepted carried.
    published: Option<SocketAddr>,
    /// The advert date read just after the last registration returned; the next advert is dated
    /// after it.
    last_signed: Option<String>,
}

/// The `endpoint6` state of this node's advert, shared by the threads that register it.
#[derive(Debug, Default)]
pub struct Endpoint6Advert {
    // Held briefly, so the IPv6 classification never waits on a relay.
    state: Mutex<Endpoint6State>,
    // Held across one advert's signing and registration, so adverts are made one at a time.
    signing: Mutex<()>,
}

impl Endpoint6Advert {
    pub fn new() -> Self {
        Self::default()
    }

    /// The `endpoint6` the next advert will carry.
    pub fn desired(&self) -> Option<SocketAddr> {
        match self.state.lock() {
            Ok(g) => g.desired,
            Err(_) => {
                tracing::error!("[Endpoint6Advert] state lock poisoned");
                None
            }
        }
    }

    /// The `endpoint6` the last accepted advert carried.
    pub fn published(&self) -> Option<SocketAddr> {
        match self.state.lock() {
            Ok(g) => g.published,
            Err(_) => {
                tracing::error!("[Endpoint6Advert] state lock poisoned");
                None
            }
        }
    }

    /// Set the `endpoint6` adverts should carry. Returns true when it changed.
    pub fn set_desired(&self, desired: Option<SocketAddr>) -> bool {
        match self.state.lock() {
            Ok(mut g) => {
                let changed = g.desired != desired;
                g.desired = desired;
                changed
            }
            Err(_) => {
                tracing::error!("[Endpoint6Advert] state lock poisoned; endpoint6 not updated");
                false
            }
        }
    }

    /// Forget everything (on stop): the advert is signed off, and a restarted node tests again.
    pub fn reset(&self) {
        if let Ok(mut g) = self.state.lock() {
            *g = Endpoint6State::default();
        }
    }

    /// Sign and register `registration` through `client`, carrying the current `endpoint6`
    /// (none on a relay's own advert). Adverts are made one at a time, and each is dated after the
    /// previous one returned: the client dates an advert with `advert_date_now()` (to the
    /// millisecond), and a relay orders a node's adverts by that date (issue #434), so a withdraw
    /// made in the same millisecond as the publish it replaces would not order after it. Issue
    /// #583 will make the date source itself strictly increasing.
    pub fn register(
        &self,
        registration: &AdvertRegistration,
        client: &dyn DdbClient,
    ) -> Result<(), BingleError> {
        let Ok(_signing) = self.signing.lock() else {
            tracing::error!("[Endpoint6Advert] signing lock poisoned; advert not registered");
            return Err(BingleError::Other(
                "advert signing lock poisoned".to_string(),
            ));
        };
        self.register_locked(registration, client)
    }

    /// Register `registration` again if the `endpoint6` it should carry differs from the one the
    /// last accepted advert carried. Returns true when it registered.
    pub fn republish_if_changed(
        &self,
        registration: &AdvertRegistration,
        client: &dyn DdbClient,
    ) -> Result<bool, BingleError> {
        let Ok(_signing) = self.signing.lock() else {
            tracing::error!("[Endpoint6Advert] signing lock poisoned; endpoint6 not re-published");
            return Err(BingleError::Other(
                "advert signing lock poisoned".to_string(),
            ));
        };
        let (desired, published) = match self.state.lock() {
            Ok(g) => (g.desired, g.published),
            Err(_) => {
                tracing::error!(
                    "[Endpoint6Advert] state lock poisoned; endpoint6 not re-published"
                );
                return Err(BingleError::Other("advert state lock poisoned".to_string()));
            }
        };
        if registration.is_relay() || desired == published {
            return Ok(false);
        }
        tracing::info!(
            "[Endpoint6Advert] re-publishing the advert: endpoint6 {:?} -> {:?}",
            published,
            desired
        );
        self.register_locked(registration, client)?;
        Ok(true)
    }

    /// Register with the signing lock held.
    fn register_locked(
        &self,
        registration: &AdvertRegistration,
        client: &dyn DdbClient,
    ) -> Result<(), BingleError> {
        let (desired, last_signed) = match self.state.lock() {
            Ok(g) => (g.desired, g.last_signed.clone()),
            Err(_) => {
                tracing::error!("[Endpoint6Advert] state lock poisoned; advert not registered");
                return Err(BingleError::Other("advert state lock poisoned".to_string()));
            }
        };
        let endpoint6 = if registration.is_relay() {
            None
        } else {
            desired
        };
        if let Some(last) = last_signed {
            wait_for_later_date(&last);
        }
        let result = registration.register(client, endpoint6);
        if let Ok(mut g) = self.state.lock() {
            g.last_signed = Some(crate::ddb::advert_date_now());
            if result.is_ok() {
                g.published = endpoint6;
            }
        }
        result
    }
}

/// Wait until `advert_date_now()` is later than `last`, at most a few milliseconds when the clock
/// runs forward. A clock that stepped back is not waited for (issue #583 covers that).
fn wait_for_later_date(last: &str) {
    for _ in 0..5 {
        if crate::ddb::advert_date_now().as_str() > last {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

impl Engine {
    /// The `endpoint6` this node's advert should carry: the address the IPv6 triangle test reached
    /// unsolicited, when the option is on, this node is a client, and the address may be
    /// advertised (never link-local, unique local, multicast, IPv4-mapped, unspecified or
    /// loopback).
    pub fn endpoint6_to_publish(&self) -> Option<SocketAddr> {
        if !self.opts().ipv6_triangle_test || self.opts().am_relay {
            return None;
        }
        let addr = self.ipv6_open_endpoint()?;
        if crate::ddb::is_emittable_endpoint6(&addr) {
            Some(addr)
        } else {
            tracing::warn!(
                "[Engine] IPv6 is Open at {} but it is not a global unicast address; endpoint6 not published",
                addr
            );
            None
        }
    }

    /// The `endpoint6` state of this node's advert.
    pub fn endpoint6_advert(&self) -> Arc<Endpoint6Advert> {
        self.endpoint6_advert.clone()
    }

    /// Sign and register a client advert carrying the current `endpoint6`, one at a time with the
    /// node's other adverts.
    pub(crate) fn register_advert(
        &self,
        registration: &AdvertRegistration,
    ) -> Result<(), BingleError> {
        let client = self.ddb_client();
        self.endpoint6_advert
            .register(registration, client.as_ref())
    }

    /// Bring the advert's `endpoint6` in line with the IPv6 state: when the address to publish
    /// changed and the node has an advert, re-register it in the background (it waits on a
    /// relay). A node with no advert yet publishes it with its first registration.
    pub(crate) fn sync_endpoint6_advert(&self) {
        let desired = self.endpoint6_to_publish();
        if !self.endpoint6_advert.set_desired(desired) {
            return;
        }
        tracing::info!("[Engine] endpoint6 to publish: {:?}", desired);
        let registration = self.advert_registration.lock().ok().and_then(|g| g.clone());
        let Some(registration) = registration else {
            tracing::debug!("[Engine] no advert registered yet; the first one carries endpoint6");
            return;
        };
        let advert = self.endpoint6_advert.clone();
        let client = self.ddb_client();
        let span = self.span();
        let handle = std::thread::spawn(move || {
            let _guard = span.enter();
            match advert.republish_if_changed(&registration, client.as_ref()) {
                Ok(true) => tracing::info!(
                    "[Engine] advert re-published with endpoint6 {:?}",
                    advert.published()
                ),
                Ok(false) => {}
                // The advert refresh carries the current endpoint6, so it retries.
                Err(e) => tracing::info!(
                    "[Engine] endpoint6 re-publish failed, the advert refresh retries: {}",
                    e
                ),
            }
        });
        if let Ok(mut g) = self.endpoint6_publishers.lock() {
            g.retain(|h| !h.is_finished());
            g.push(handle);
        }
    }

    /// Test helper: wait for every background `endpoint6` re-publish to finish.
    pub fn wait_endpoint6_publish_for_tests(&self) {
        let handles: Vec<_> = match self.endpoint6_publishers.lock() {
            Ok(mut g) => g.drain(..).collect(),
            Err(_) => return,
        };
        for h in handles {
            let _ = h.join();
        }
    }
}
