// Aggregator for crypto tests.

#[path = "crypto/alg.rs"]
pub mod alg;

#[path = "crypto/alg_dummy_scheme.rs"]
pub mod alg_dummy_scheme;

#[path = "crypto/format_choice.rs"]
pub mod format_choice;

#[path = "crypto/hpke_seal.rs"]
pub mod hpke_seal;

#[path = "crypto/key_convert.rs"]
pub mod key_convert;

#[path = "crypto/live_signature.rs"]
pub mod live_signature;

#[path = "crypto/sealed_envelope.rs"]
pub mod sealed_envelope;

#[path = "crypto/sealed_envelope_v2.rs"]
pub mod sealed_envelope_v2;
