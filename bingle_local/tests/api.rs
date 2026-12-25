#[path = "api/trait_usage.rs"]
mod trait_usage;

#[path = "api/local_impl.rs"]
mod local_impl;

#[path = "api/local_impl_contacts.rs"]
mod local_impl_contacts;

#[path = "api/local_impl_messages.rs"]
mod local_impl_messages;

#[path = "api/message_carry_fields.rs"]
mod message_carry_fields;

#[path = "api/delivery_route.rs"]
mod delivery_route;

#[path = "api/cipher_suite.rs"]
mod cipher_suite;

#[path = "api/message_order.rs"]
mod message_order;

#[path = "api/message_id.rs"]
mod message_id;

#[path = "api/local_impl_keypair_status.rs"]
mod local_impl_keypair_status;

#[path = "api/inspect_passphrase.rs"]
mod inspect_passphrase;
#[path = "api/local_impl_persistence.rs"]
mod local_impl_persistence;

#[path = "api/local_impl_key_store.rs"]
mod local_impl_key_store;

#[path = "api/keychain/key_store.rs"]
mod keychain_key_store;

#[path = "api/keychain/local_api_migration.rs"]
mod keychain_local_api_migration;

#[path = "api/keychain/synced_key_guard.rs"]
mod keychain_synced_key_guard;

#[path = "api/local_impl_queue.rs"]
mod local_impl_queue;

#[path = "api/registration_seam.rs"]
mod registration_seam;

#[path = "api/offline_send_resilience.rs"]
mod offline_send_resilience;

#[path = "api/notify_giveup.rs"]
mod notify_giveup;

#[path = "api/send_retry_classify.rs"]
mod send_retry_classify;

#[path = "api/pending_sender.rs"]
mod pending_sender;

#[path = "api/pending_saves.rs"]
mod pending_saves;

#[path = "api/send_retry_offline_window.rs"]
mod send_retry_offline_window;

#[path = "api/register.rs"]
mod register;

#[path = "api/sidewinder_mailbox.rs"]
mod sidewinder_mailbox;

#[path = "api/support/sidewinder_tls_node.rs"]
mod sidewinder_tls_node;

#[path = "api/store_and_forward_toggles.rs"]
mod store_and_forward_toggles;

#[path = "api/post_on_delivery_fail.rs"]
mod post_on_delivery_fail;
#[path = "api/store_and_forward_feedback.rs"]
mod store_and_forward_feedback;

#[path = "api/forward_pending_to_mailbox.rs"]
mod forward_pending_to_mailbox;

#[path = "api/read_on_reconnect.rs"]
mod read_on_reconnect;

#[path = "api/receive_dedup.rs"]
mod receive_dedup;

#[path = "module_version.rs"]
mod module_version;

#[path = "api/local_impl_recovery_keypair.rs"]
mod local_impl_recovery_keypair;

#[path = "api/notify_after_forward.rs"]
mod notify_after_forward;

#[path = "api/account_deletion.rs"]
mod account_deletion;

#[path = "api/sealed_state.rs"]
mod sealed_state;

#[path = "api/app_records.rs"]
mod app_records;

#[path = "api/format_pins.rs"]
mod format_pins;

#[path = "api/held_envelopes.rs"]
mod held_envelopes;

#[path = "api/global_blocklist.rs"]
mod global_blocklist;
