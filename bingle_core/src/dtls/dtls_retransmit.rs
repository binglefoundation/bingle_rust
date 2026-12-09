//! Waking a pending DTLS handshake when OpenSSL's retransmission timer is due (issue #647).
//!
//! DTLS runs over UDP, so a lost handshake flight must be sent again. A handshake poll over the
//! UDP mux is only woken by an incoming datagram, so after a loss it used to wait out the whole
//! connect deadline. `DtlsRetransmitTimer` arms a sleep for the time left on the DTLS timer while
//! a handshake is pending; when it fires, the handshake is polled again, and OpenSSL's read path
//! resends the expired flight.
//!
//! **Temporary:** rust-openssl has no API for the DTLS timer yet, so `dtls_get_timeout` calls
//! `DTLSv1_get_timeout` through `SSL_ctrl` itself, with the constant from OpenSSL's `ssl.h`. Our
//! patch adding `SslRef::dtls_timeout` (and `dtls_handle_timeout` on the stream types) is
//! <https://github.com/rust-openssl/rust-openssl/pull/2731>. Once a release includes it, this file
//! is rewritten: `dtls_retransmit_timeout` returns `ssl.dtls_timeout()`, and the `unsafe` wrapper
//! and its constant go (bingle_rust #652).

use std::future::Future;
use std::pin::Pin;
use std::task::Context;

/// The shortest wait before a DTLS handshake is polled again for a retransmission, so a timer
/// OpenSSL reports as already expired can't make the poll loop spin.
const DTLS_RETRANSMIT_MIN_WAIT: std::time::Duration = std::time::Duration::from_millis(10);

/// Wakes a pending DTLS handshake when OpenSSL's retransmission timer is due (issue #647).
///
/// DTLS runs over UDP, so a lost handshake flight must be sent again. A handshake poll over
/// `CommonNetworkMuxConn` is only woken by an incoming datagram, so after a loss it used to
/// wait out the whole connect deadline. Now, whenever a handshake poll is pending, this arms a
/// sleep for the time left on the DTLS timer and wakes the task when it fires. The next poll
/// reads, and OpenSSL's read path retransmits any flight whose timer has expired.
pub(crate) struct DtlsRetransmitTimer {
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl DtlsRetransmitTimer {
    pub(crate) fn new() -> Self {
        Self { sleep: None }
    }

    /// After a handshake poll on `ssl` returned `Pending`: wake `cx` when its DTLS
    /// retransmission timer is due. Does nothing when no timer is running.
    pub(crate) fn arm(&mut self, ssl: &openssl::ssl::SslRef, cx: &mut Context<'_>) {
        let Some(left) = dtls_retransmit_timeout(ssl) else {
            self.sleep = None;
            return;
        };
        let sleep = self.sleep.insert(Box::pin(tokio::time::sleep(
            left.max(DTLS_RETRANSMIT_MIN_WAIT),
        )));
        if sleep.as_mut().poll(cx).is_ready() {
            cx.waker().wake_by_ref();
        }
    }
}

/// The time left before `ssl`'s current DTLS flight is due to be retransmitted, or `None` when
/// no retransmission timer is running.
///
/// With the rust-openssl fork patched in (see the workspace Cargo.toml), this is
/// `ssl.dtls_timeout()`. Until a release includes it, it calls OpenSSL the same way.
fn dtls_retransmit_timeout(ssl: &openssl::ssl::SslRef) -> Option<std::time::Duration> {
    // ssl.dtls_timeout()
    dtls_get_timeout(ssl)
}

/// `DTLS_CTRL_GET_TIMEOUT` from OpenSSL's `ssl.h`: `DTLSv1_get_timeout` is a macro over
/// `SSL_ctrl` with it, so `openssl-sys` doesn't export a function for it.
const DTLS_CTRL_GET_TIMEOUT: std::ffi::c_int = 73;

/// `DTLSv1_get_timeout(ssl, &tv)`: the time left on `ssl`'s DTLS retransmission timer, or
/// `None` when no timer is running.
fn dtls_get_timeout(ssl: &openssl::ssl::SslRef) -> Option<std::time::Duration> {
    use foreign_types::ForeignTypeRef;
    let mut tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    // SAFETY: `ssl` is a live SSL for the whole call. DTLS_CTRL_GET_TIMEOUT only reads the
    // connection's timer and writes a `struct timeval` through the pointer, which points at
    // `tv` and outlives the call. It does no I/O, so it is safe outside tokio-openssl's
    // stream context.
    let running = unsafe {
        openssl_sys::SSL_ctrl(
            ssl.as_ptr(),
            DTLS_CTRL_GET_TIMEOUT,
            0,
            (&mut tv as *mut libc::timeval).cast(),
        )
    };
    (running > 0).then(|| {
        std::time::Duration::new(
            u64::try_from(tv.tv_sec).unwrap_or(0),
            u32::try_from(tv.tv_usec).unwrap_or(0).saturating_mul(1000),
        )
    })
}
