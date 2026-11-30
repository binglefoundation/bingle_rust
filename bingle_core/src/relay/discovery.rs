use std::sync::Arc;

use crate::relay::relay_finder::RelayInfo;

use crate::blockchain::algo_bingle::{AccountsCache, AlgoBingle, StaticEndpointEntry};
use algo_ops::{AlgoChainConfig, AlgoOps};
use std::sync::Mutex;

/// Build a reusable discovery closure that queries the Algorand Indexer for
/// accounts with a static endpoint set in local state for the given app_id and
/// the on-chain `allow_relay` permission (issue #324).
///
/// The returned closure maps entries to RelayInfo items and preserves the
/// previous behavior of panicking on failures or empty results, ensuring that
/// callers depending on discovery success maintain the same semantics.
pub fn indexer_discover_closure(
    app_id: u64,
    cfg: Option<AlgoChainConfig>,
    cache: Option<Arc<Mutex<AccountsCache>>>,
) -> Arc<dyn Fn() -> Vec<RelayInfo> + Send + Sync> {
    let indexer = AlgoOps::new_for_algorand(None, None, cfg);
    let algo_bingle_indexer = if let Some(c) = cache {
        AlgoBingle::new_with_cache(indexer, app_id, 0, c)
    } else {
        AlgoBingle::new(indexer, app_id, 0)
    };

    Arc::new(move || {
        tracing::info!(
            "[discovery] indexer_discover_closure - in closure app_id={}",
            app_id
        );

        // Use the synchronous indexer call to ensure we block until results are ready
        let closure_result = match algo_bingle_indexer
            .list_relay_endpoint_entries_via_indexer_sync(app_id)
        {
            Ok(list) => {
                // The IPv6 record is logged as its endpoint only; its signature would swamp the line.
                tracing::info!(
                    "[discovery] indexer_discover_closure - indexer discovery returned list: {:?}",
                    list.iter()
                        .map(|entry| (
                            &entry.address,
                            &entry.endpoint,
                            entry.endpoint6.map(|record6| record6.endpoint)
                        ))
                        .collect::<Vec<_>>()
                );
                // A record whose signature doesn't verify is dropped (#434).
                let now = chrono::Utc::now();
                let out: Vec<RelayInfo> = relay_infos_from_static_entries(list)
                    .into_iter()
                    .filter(|r| {
                        crate::ddb::static_record_usable(
                            &r.advert_record,
                            now,
                            crate::ddb::ADVERT_CLOCK_SKEW,
                        )
                    })
                    .collect();
                if out.is_empty() {
                    tracing::warn!(
                        "[discovery] indexer discovery returned empty static endpoints list"
                    );
                }
                out
            }
            Err(e) => {
                // Do NOT panic here: this closure runs synchronously on whatever thread drives
                // discovery — including the single-threaded pending-message drain loop
                // (send_message_to_id → list_root_relays → discover_roots). A panic there
                // unwinds and silently kills the drain thread, so no message is ever sent again
                // (even after connectivity returns). When the indexer is unreachable, return an
                // empty list: the relay finder then falls back to cached relays / DDB lookup, the
                // send fails transiently, and the message stays pending to retry once the indexer
                // recovers (bingle_rust #31/#43).
                tracing::warn!(
                    "[discovery] indexer discovery failed: {}; returning empty relay list",
                    e
                );
                Vec::new()
            }
        };

        tracing::info!(
            "[discovery] indexer_discover_closure - returning closure result: {:?}",
            closure_result
        );

        closure_result
    })
}

/// Root relays from the static endpoint scan: each account's IPv4 CSV record becomes a root
/// [`RelayInfo`], carrying its verified IPv6 static endpoint record (issue #500) as
/// [`RelayInfo::endpoint6`]. An account whose CSV doesn't parse is skipped, as before; an IPv6
/// record isn't grafted into the signed advert.
pub fn relay_infos_from_static_entries(entries: Vec<StaticEndpointEntry>) -> Vec<RelayInfo> {
    entries
        .into_iter()
        .filter_map(|entry| {
            let record = crate::ddb::AdvertRecord::deserialize_csv(entry.address, &entry.endpoint)?;
            let endpoint6 = entry
                .endpoint6
                .map(|record6| std::net::SocketAddr::V6(record6.endpoint));
            Some(RelayInfo::root(record).with_endpoint6(endpoint6))
        })
        .collect()
}
