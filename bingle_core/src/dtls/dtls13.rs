//! DTLS 1.3 with the `X25519MLKEM768` hybrid post-quantum group (spike, bingle_rust #737).
//!
//! rust-openssl has no `SslVersion::DTLS1_3` (and `SslVersion`'s field is private), so
//! `allow_dtls13` raises the maximum version through `openssl-sys` directly, as the #647 timer
//! wrapper does for `DTLSv1_get_timeout`. The minimum stays DTLS 1.2, so a 1.2-only peer still
//! connects.

use openssl::ssl::{SslContextBuilder, SslRef};
use std::ffi::CStr;

/// `DTLS1_3_VERSION` from OpenSSL's `prov_ssl.h`.
const DTLS1_3_VERSION: std::ffi::c_int = 0xFEFC;

/// The key exchange groups offered when DTLS 1.3 is allowed, most preferred first: the hybrid
/// post-quantum group, then the classical groups a DTLS 1.2 peer (or a 1.3 peer without ML-KEM)
/// uses.
pub const DTLS13_GROUPS: &str = "X25519MLKEM768:X25519:P-256";

/// Allow DTLS 1.3 beside 1.2 on `builder`, and offer [`DTLS13_GROUPS`].
pub fn allow_dtls13(builder: &mut SslContextBuilder) -> Result<(), String> {
    // SAFETY: `builder` owns a live SSL_CTX for the whole call; the control only sets its
    // maximum protocol version.
    let ok =
        unsafe { openssl_sys::SSL_CTX_set_max_proto_version(builder.as_ptr(), DTLS1_3_VERSION) };
    if ok != 1 {
        return Err(format!(
            "set_max_proto_version(DTLS 1.3) failed: {}",
            openssl::error::ErrorStack::get()
        ));
    }
    builder
        .set_groups_list(DTLS13_GROUPS)
        .map_err(|e| format!("set_groups_list({}) failed: {}", DTLS13_GROUPS, e))
}

/// What a completed handshake negotiated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NegotiatedProtocol {
    /// "DTLSv1.2" or "DTLSv1.3".
    pub version: String,
    /// The key exchange group, such as "X25519MLKEM768", or "none" when OpenSSL reports none.
    pub group: String,
}

/// The protocol version and key exchange group `ssl`'s handshake negotiated.
pub fn negotiated_protocol(ssl: &SslRef) -> NegotiatedProtocol {
    use foreign_types::ForeignTypeRef;
    // SAFETY: `ssl` is live for the call; OpenSSL returns a static string or NULL, which is
    // checked before it is read.
    let group = unsafe {
        let name = openssl_sys::SSL_get0_group_name(ssl.as_ptr());
        if name.is_null() {
            "none".to_string()
        } else {
            CStr::from_ptr(name).to_string_lossy().into_owned()
        }
    };
    NegotiatedProtocol {
        version: ssl.version_str().to_string(),
        group,
    }
}
