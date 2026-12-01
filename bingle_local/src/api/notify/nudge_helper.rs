//! Orchestration for the give-up nudge: find each recipient's address, sign one content-free
//! `/alert` for it and hand that to the poster. Pulled out of the API impl so the give-up call site
//! stays thin and this policy (one alert per recipient, best-effort, off the delivery path) is
//! testable on its own.

use std::sync::Arc;

use bingle_core::blockchain::algo_bingle::AlgoBingle;

use super::envelope::{alert_exp, build_alert_request, fresh_nonce, now_secs};
use super::{AlertPoster, AlertRunner, RecipientLookup};

/// Fire the best-effort give-up nudge for each recipient we gave up on (bingle_notify #11).
///
/// The gate (`notify_on_giveup` and a configured `gateway_url`) is assumed already checked by the
/// caller. The whole job is handed to `runner`, because finding an address can read the chain
/// (issue #590). For each recipient it looks up the address, then signs a fresh alert with the
/// account of `bgl` and hands it to `poster`. The expiry counts from after the lookup, so a slow
/// one can't use it up. Best-effort: a recipient that can't be looked up, or an alert that can't be
/// signed, is logged and skipped.
#[doc(hidden)]
pub fn post_giveup_alerts(
    runner: &dyn AlertRunner,
    lookup: Arc<dyn RecipientLookup>,
    poster: Arc<dyn AlertPoster>,
    gateway_url: String,
    bgl: AlgoBingle,
    recipient_handles: Vec<String>,
) {
    runner.run(Box::new(move || {
        for handle in &recipient_handles {
            let audience = match lookup.address_of(&bgl, handle) {
                Ok(Some(address)) => address,
                Ok(None) => {
                    tracing::warn!("[notify_giveup] no account for '{}'; skipping", handle);
                    continue;
                }
                Err(e) => {
                    tracing::warn!(
                        "[notify_giveup] could not look up '{}' ({}); skipping",
                        handle,
                        e
                    );
                    continue;
                }
            };
            let exp = alert_exp(now_secs());
            match build_alert_request(&bgl.ops, &audience, &fresh_nonce(), exp) {
                Ok(req) => {
                    tracing::info!(
                        "[notify_giveup] posting give-up alert for recipient '{}'",
                        handle
                    );
                    poster.post_alert(&gateway_url, req);
                }
                Err(e) => tracing::warn!(
                    "[notify_giveup] could not sign alert for '{}' ({}); skipping",
                    handle,
                    e
                ),
            }
        }
    }));
}

/// The default [`RecipientLookup`]: the chain, as for a store-and-forward post.
pub struct ChainLookup;

impl RecipientLookup for ChainLookup {
    fn address_of(
        &self,
        bgl: &AlgoBingle,
        handle: &str,
    ) -> Result<Option<String>, bingle_core::api::bingle_api::BingleError> {
        bgl.handle_lookup(handle)
            .map_err(bingle_core::api::bingle_api::BingleError::from_anyhow)
    }
}

/// The default [`AlertRunner`]: a detached thread.
pub struct ThreadRunner;

impl AlertRunner for ThreadRunner {
    fn run(&self, job: Box<dyn FnOnce() + Send>) {
        let spawned = std::thread::Builder::new()
            .name("bingle-notify-lookup".to_string())
            .spawn(job);
        if let Err(e) = spawned {
            tracing::warn!(
                "[notify_giveup] could not spawn alert thread: {}; dropping",
                e
            );
        }
    }
}
