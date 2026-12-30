use crate::dtls::dtls_trait::{
    Dtls, HandleMessage, HandleNewSession, HandlePeerCertificate, Result,
};

pub mod openssl_impl {
    use super::*;
    use crate::dtls::dtls_retransmit::DtlsRetransmitTimer;
    use crate::dtls::peer_identity::{ExpectedPeerIds, verify_server_peer_certificate};
    use crate::themes;

    use crate::dtls::network_mux_trait::NetworkMux;
    // OpenSSL DTLS imports used by handshake, context setup, and UDP stream adapters
    #[allow(unused_imports)]
    use openssl::ssl::{
        HandshakeError, SslAcceptor, SslAcceptorBuilder, SslConnector, SslConnectorBuilder,
        SslContext, SslContextBuilder, SslFiletype, SslMethod, SslOptions, SslVerifyMode,
    };
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::pin::Pin;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};
    use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
    use tokio_openssl::SslStream as TokioSslStream;

    /// Attempts to take sole ownership of the stream `Arc` before splitting it, retrying to let a
    /// peer worker's brief in-flight-write reference drop (issue #85). ~50 ms worst case
    /// (25 × 2 ms), far longer than a single write, so a genuinely busy stream falls back to the
    /// (still-correct) direct writer instead of hanging.
    const STREAM_SPLIT_MAX_ATTEMPTS: u32 = 25;
    const STREAM_SPLIT_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(2);

    #[derive(Clone)]
    enum PeerWriterKind {
        /// Writes directly to the SSL stream from the calling thread using a blocking
        /// `block_on` call on the provided Tokio runtime.  Used during the initial
        /// handshake phase before a dedicated writer thread has been spawned.
        Direct {
            runtime: Arc<tokio::runtime::Runtime>,
            stream_arc: Arc<Mutex<TokioSslStream<CommonNetworkMuxConn>>>,
        },
        /// Sends payloads over an mpsc channel to a dedicated writer thread that owns
        /// the SSL stream write half.  Used after the handshake is complete so that
        /// the calling thread is never blocked waiting for I/O.
        Channel { tx: mpsc::Sender<Vec<u8>> },
    }

    #[derive(Clone)]
    struct PeerWriter {
        inner: Arc<Mutex<PeerWriterKind>>,
    }

    impl PeerWriter {
        fn from_direct(
            runtime: Arc<tokio::runtime::Runtime>,
            stream_arc: Arc<Mutex<TokioSslStream<CommonNetworkMuxConn>>>,
        ) -> Self {
            Self {
                inner: Arc::new(Mutex::new(PeerWriterKind::Direct {
                    runtime,
                    stream_arc,
                })),
            }
        }

        fn from_channel(tx: mpsc::Sender<Vec<u8>>) -> Self {
            Self {
                inner: Arc::new(Mutex::new(PeerWriterKind::Channel { tx })),
            }
        }

        fn switch_to_channel(&self, tx: mpsc::Sender<Vec<u8>>) -> Result<()> {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "peer writer lock poisoned".to_string())?;
            *guard = PeerWriterKind::Channel { tx };
            Ok(())
        }

        /// Restore a working `Direct` writer over `stream_arc`. Used to recover if the stream-split
        /// cannot take sole ownership of the stream (issue #85): rather than leaving the writer on a
        /// dead channel, we switch it back to writing directly through the shared stream so later
        /// sends keep working (the split is only an optimisation).
        fn switch_to_direct(
            &self,
            runtime: Arc<tokio::runtime::Runtime>,
            stream_arc: Arc<Mutex<TokioSslStream<CommonNetworkMuxConn>>>,
        ) -> Result<()> {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "peer writer lock poisoned".to_string())?;
            *guard = PeerWriterKind::Direct {
                runtime,
                stream_arc,
            };
            Ok(())
        }

        fn send(&self, payload: &[u8]) -> Result<()> {
            enum SendPath {
                Direct {
                    runtime: Arc<tokio::runtime::Runtime>,
                    stream_arc: Arc<Mutex<TokioSslStream<CommonNetworkMuxConn>>>,
                },
                Channel {
                    tx: mpsc::Sender<Vec<u8>>,
                },
            }

            let send_path = {
                let guard = self
                    .inner
                    .lock()
                    .map_err(|_| "peer writer lock poisoned".to_string())?;
                match &*guard {
                    PeerWriterKind::Direct {
                        runtime,
                        stream_arc,
                    } => SendPath::Direct {
                        runtime: runtime.clone(),
                        stream_arc: stream_arc.clone(),
                    },
                    PeerWriterKind::Channel { tx } => SendPath::Channel { tx: tx.clone() },
                }
            };

            let res = match send_path {
                SendPath::Direct {
                    runtime,
                    stream_arc,
                } => {
                    tracing::debug!(
                        "[DtlsOpenSsl:::PeerWriter][send] Direct {} bytes to peer",
                        payload.len()
                    );

                    let mut guard = stream_arc
                        .lock()
                        .map_err(|_| "writer stream poisoned".to_string())?;
                    runtime
                        .block_on(async { guard.write_all(payload).await })
                        .map_err(|e| format!("send writer stream dtls write failed: {}", e))
                }
                SendPath::Channel { tx } => {
                    tracing::debug!(
                        "[DtlsOpenSsl:::PeerWriter][send] Channel {} bytes to peer",
                        payload.len()
                    );
                    tx.send(payload.to_vec())
                        .map_err(|e| format!("peer writer channel send failed: {}", e))
                }
            };

            tracing::debug!(
                "[DtlsOpenSsl:::PeerWriter][send] {} bytes done",
                payload.len()
            );
            res
        }
    }

    /// Spawns a dedicated writer thread that owns an exclusive `WriteHalf` so it never
    /// contends with the reader thread on a shared mutex.
    fn spawn_stream_writer_task_split(
        runtime: Arc<tokio::runtime::Runtime>,
        mut write_half: tokio::io::WriteHalf<TokioSslStream<CommonNetworkMuxConn>>,
        peer_label: String,
    ) -> Result<mpsc::Sender<Vec<u8>>> {
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        std::thread::Builder::new()
            .name(format!("dtls-writer-{}", peer_label))
            .spawn(move || {
                while let Ok(payload) = rx.recv() {
                    if let Err(e) = runtime.block_on(async { write_half.write_all(&payload).await })
                    {
                        tracing::warn!(
                            "[DtlsOpenSsl:::writer] {} write failed: {}; stopping writer thread",
                            peer_label,
                            e
                        );
                        break;
                    }
                }
            })
            .map_err(|e| format!("failed to spawn split writer task: {}", e))?;
        Ok(tx)
    }
    #[allow(unused_imports)]
    use openssl::pkey::PKey;
    #[allow(unused_imports)]
    use openssl::x509::X509;
    #[allow(unused_imports)]
    use openssl::x509::store::X509StoreBuilder;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum PeerCmd {
        Send(Vec<u8>),
        Stop,
    }

    impl std::fmt::Display for PeerCmd {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                PeerCmd::Send(payload) => {
                    if let Ok(text) = std::str::from_utf8(payload)
                        && text
                            .chars()
                            .all(|c| !c.is_control() || c == '\n' || c == '\r' || c == '\t')
                    {
                        return write!(f, "Send(\"{}\")", text);
                    }
                    let preview: String = payload
                        .iter()
                        .take(8)
                        .map(|b| format!("{:02x}", b))
                        .collect::<Vec<_>>()
                        .join(" ");
                    write!(f, "Send({} bytes, [{} ...])", payload.len(), preview)
                }
                PeerCmd::Stop => write!(f, "Stop"),
            }
        }
    }

    #[derive(Clone)]
    pub struct PeerHandle {
        tx: mpsc::Sender<PeerCmd>,
        /// Set to `false` by the peer worker when it exits due to a write failure.
        /// Checked in `send()` to detect a dead connection before enqueuing.
        healthy: Arc<AtomicBool>,
    }

    impl PeerHandle {
        pub fn is_healthy(&self) -> bool {
            self.healthy.load(std::sync::atomic::Ordering::SeqCst)
        }

        pub fn send(&self, cmd: PeerCmd) -> Result<()> {
            self.tx
                .send(cmd)
                .map_err(|e| format!("peer command send failed: {}", e))
        }
    }

    pub fn spawn_peer_worker<F>(
        peer_label: &str,
        handle: &str,
        mut on_command: F,
    ) -> Result<PeerHandle>
    where
        F: FnMut(PeerCmd) -> bool + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<PeerCmd>();
        let healthy = Arc::new(AtomicBool::new(true));
        let healthy_worker = Arc::clone(&healthy);
        let worker_name = format!("dtls-peer-{}", peer_label);
        let handle_tag = handle.to_string();
        std::thread::Builder::new()
            .name(worker_name)
            .spawn(move || {
                let mut failed = false;
                while let Ok(cmd) = rx.recv() {
                    let cmd2 = cmd.clone();
                    tracing::debug!("[DtlsOpenSsl:{}] received peer command: {}", handle_tag, cmd2);
                    if !on_command(cmd) {
                        tracing::debug!("[DtlsOpenSsl:{}] peer command handler returned false; terminating worker", handle_tag);
                        failed = true;
                        break;
                    }
                    tracing::debug!("[DtlsOpenSsl:{}] peer command handler {} returned true; continuing", handle_tag, cmd2);
                }
                if failed {
                    healthy_worker.store(false, std::sync::atomic::Ordering::SeqCst);
                }
            })
            .map_err(|e| format!("failed to spawn peer worker: {}", e))?;
        Ok(PeerHandle { tx, healthy })
    }

    // Combined per-endpoint state: writer + verified issuer string + per-peer async queue
    const ASYNC_PEER_QUEUE_CAPACITY: usize = 8192;

    /// How long an outbound send may take to establish its DTLS session: the connect handshake, or
    /// (issue #288) waiting for a session the peer's inbound connect is still setting up.
    const CONNECT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

    /// How often a send waiting for a session being set up checks whether it is ready (issue #288).
    const SESSION_READY_POLL: std::time::Duration = std::time::Duration::from_millis(20);

    /// How long a direct session may go without hearing from its peer before a send starts a new
    /// one instead of reusing it (issue #483). A NAT drops an idle mapping, typically after one to
    /// a few minutes, and the peer behind it then sends from a new port. The other side has no session for that
    /// port and silently drops the old session's records, so writing into it loses the message. A
    /// new handshake reaches the peer from wherever the NAT now maps it.
    pub const DIRECT_SESSION_IDLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

    /// How long an inbound handshake may take before it is abandoned. A separate handshake started
    /// beside an established session (see `handle_dtls_accept_packet`) that never completes is
    /// cleaned up at this point, while the established session carries on.
    pub const ACCEPT_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

    #[derive(Clone)]
    struct PeerState {
        writer: Option<PeerWriter>,
        issuer: String,
        async_queue: Arc<AsyncPeerQueue>,
        peer_handle: Option<PeerHandle>,
        is_connecting_peer: bool,
        handshake_logged: bool,
        /// The session's real writer is installed, so it can carry application data. Set once an
        /// outbound connect or an inbound accept completes (issue #288).
        writer_ready: bool,
        cipher_suite: Option<String>,
        /// The protocol version and key exchange group the handshake negotiated (issue #737).
        protocol: Option<crate::dtls::dtls13::NegotiatedProtocol>,
        generation: u64,
        /// When this session last heard from its peer: set when it is created and when its
        /// handshake completes, and refreshed by each datagram its read loop receives (issue #483).
        last_received: std::time::Instant,
        /// A new inbound handshake from this peer's address, running beside the established
        /// session until the client proves it receives our replies (a valid cookie).
        pending_accept: Option<PendingAccept>,
    }

    /// A second inbound handshake for an endpoint that already has an established session. It
    /// reads its own queue, so the established session keeps working while it runs.
    #[derive(Clone)]
    struct PendingAccept {
        async_queue: Arc<AsyncPeerQueue>,
        generation: u64,
        /// Set by the cookie verify callback once this handshake's client returns a valid cookie
        /// (issue #761). Under DTLS 1.3 the cookie travels in the second ClientHello's `cookie`
        /// extension, which the accept path can't read itself, so this is how it learns the
        /// client proved it receives our replies at this address.
        cookie_verified: Arc<std::sync::atomic::AtomicBool>,
    }
    type PeerStates = Arc<Mutex<HashMap<crate::api::bingle_api::NetworkEndpointKey, PeerState>>>;

    /// Whether a read failed because the session's queue was closed under it. OpenSSL 4 reports
    /// the end of the queue as "unexpected eof while reading" (issue #775).
    fn is_closed_queue(e: &str) -> bool {
        e.contains("unexpected eof while reading")
    }

    /// Issues the generation that marks which thread owns a peer's state. One counter serves every
    /// peer of a `DtlsOpenSsl`, so a generation is never issued twice, even after a peer's state is
    /// removed (`forget_peer`) and made again: a stale thread's generation can't match the state
    /// that replaced it (issue #775). Generation 0 means "not owned" and is never issued.
    #[derive(Debug, Default)]
    pub(crate) struct Generations(std::sync::atomic::AtomicU64);

    impl Generations {
        fn next(&self) -> u64 {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
        }
    }

    fn new_peer_state(generation: u64) -> PeerState {
        PeerState {
            writer: None,
            issuer: String::new(),
            async_queue: Arc::new(AsyncPeerQueue::new(ASYNC_PEER_QUEUE_CAPACITY)),
            peer_handle: None,
            is_connecting_peer: false,
            handshake_logged: false,
            writer_ready: false,
            cipher_suite: None,
            protocol: None,
            generation,
            last_received: std::time::Instant::now(),
            pending_accept: None,
        }
    }

    /// Simultaneous-connect tie-break (issue #288): when two peers dial each other at once, the one
    /// with the lower public endpoint — compared by port, then IP — is the designated DTLS client
    /// and keeps its outbound connect; the higher one yields and accepts. `own` must be this node's
    /// public endpoint (not its bound socket), so both peers compare the same pair behind NAT.
    pub fn is_designated_client(own: SocketAddr, remote: SocketAddr) -> bool {
        (own.port(), own.ip()) < (remote.port(), remote.ip())
    }

    /// This node's public endpoint in each address family, for the tie-break (issues #288, #501):
    /// a peer compares its endpoint with ours in its own family.
    pub type PublicEndpoints = crate::util::ip_addr::PerFamily<Option<SocketAddr>>;

    /// Whether `data` is a datagram whose first record is a DTLS `ClientHello`: a handshake record
    /// (content type 22) at epoch 0 carrying handshake message type 1. Only a `ClientHello` can open
    /// a session; any other record from a peer with no session belongs to a session this side
    /// doesn't have (issue #483).
    pub fn is_client_hello(data: &[u8]) -> bool {
        data.len() >= 14 && data[0] == 0x16 && data[3] == 0 && data[4] == 0 && data[13] == 0x01
    }

    fn get_or_create_peer_state<'a>(
        map: &'a mut HashMap<crate::api::bingle_api::NetworkEndpointKey, PeerState>,
        key: &crate::api::bingle_api::NetworkEndpointKey,
    ) -> &'a mut PeerState {
        map.entry(key.clone()).or_insert_with(|| new_peer_state(0))
    }

    fn take_peer_state_if_owner(
        map: &mut HashMap<crate::api::bingle_api::NetworkEndpointKey, PeerState>,
        key: &crate::api::bingle_api::NetworkEndpointKey,
        owner_generation: u64,
    ) -> Option<PeerState> {
        let current_generation = map.get(key).map(|ps| ps.generation);
        if current_generation == Some(owner_generation) {
            map.remove(key)
        } else {
            None
        }
    }

    fn close_peer_state(peer_state: PeerState) {
        if let Some(peer_handle) = peer_state.peer_handle {
            tracing::debug!("[DtlsOpenSsl][close_peer_state] send stop to peer_handle");
            let _ = peer_handle.send(PeerCmd::Stop);
        } else {
            tracing::debug!(
                "[DtlsOpenSsl][close_peer_state] peer_handle is None, skipping stop command"
            );
        }
        peer_state.async_queue.close();
        if let Some(pending) = peer_state.pending_accept {
            pending.async_queue.close();
        }
    }

    /// Accept-path background thread entry point.
    ///
    /// Drives the DTLS server-side handshake to completion on the raw (unsplit) stream,
    /// extracts cipher/certificate information from `ssl()` while the full stream is still
    /// owned, records the peer issuer in `peers`, installs a real `PeerWriter` (replacing
    /// the placeholder installed before this thread was spawned), splits the stream via
    /// `tokio::io::split`, and then runs `run_read_loop_split` + `spawn_stream_writer_task_split`
    /// for the post-handshake data phase — no shared mutex needed.
    ///
    /// Returns early (logging a warning) if the handshake fails or any critical step errors.
    #[allow(clippy::too_many_arguments)]
    fn run_accept_stream(
        mut stream: TokioSslStream<CommonNetworkMuxConn>,
        dtls_async_runtime: Arc<tokio::runtime::Runtime>,
        from: NetworkEndpoint,
        peers: PeerStates,
        handle_message: Option<HandleMessage>,
        peer_cert_handler: Option<HandlePeerCertificate>,
        owner_generation: u64,
        handshake_timeout: std::time::Duration,
        handle: String,
    ) {
        let _span = tracing::info_span!("BingleApi", handle = %handle);
        let _guard = _span.enter();
        tracing::info!(
            "[DTLS][DtlsOpenSsl:::accept] run_accept_stream starting for {} (generation={})",
            from,
            owner_generation
        );

        // Step 1: drive the DTLS accept-side handshake to completion.
        let hs_result = dtls_async_runtime.block_on(async {
            let mut retransmit = DtlsRetransmitTimer::new();
            match tokio::time::timeout(
                handshake_timeout,
                std::future::poll_fn(|cx| {
                    let polled = Pin::new(&mut stream).poll_do_handshake(cx);
                    // A lost flight is sent again when its timer is due (issue #647).
                    if polled.is_pending() {
                        retransmit.arm(stream.ssl(), cx);
                        repoll_if_queued(&stream.get_ref().async_queue, cx);
                    }
                    polled
                }),
            )
            .await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(format!("DTLS accept handshake error: {}", e)),
                Err(_) => Err("DTLS accept handshake timeout".to_string()),
            }
        });

        if let Err(e) = hs_result {
            tracing::warn!(
                "[DtlsOpenSsl:::accept] handshake failed for {}: {}",
                from,
                e
            );
            if let Ok(mut m) = peers.lock() {
                let key = from.get_key().expect("direct endpoint key");
                if let Some(peer_state) = take_peer_state_if_owner(&mut m, &key, owner_generation) {
                    close_peer_state(peer_state);
                } else if let Some(ps) = m.get_mut(&key)
                    && ps
                        .pending_accept
                        .as_ref()
                        .is_some_and(|p| p.generation == owner_generation)
                    && let Some(pending) = ps.pending_accept.take()
                {
                    // A handshake started beside an established session never completed (for
                    // example a forged ClientHello): drop it and leave the session alone.
                    tracing::info!(
                        "[DtlsOpenSsl:::accept] separate handshake for {} abandoned; the established session is kept",
                        from
                    );
                    pending.async_queue.close();
                }
            }
            return;
        }

        tracing::info!("[DtlsOpenSsl:::accept] handshake complete for {}", from);

        // Step 2: log selected cipher suite.
        {
            let ssl = stream.ssl();
            let selected = ssl
                .current_cipher()
                .map(|c| c.name().to_string())
                .unwrap_or_else(|| "none".to_string());
            let our_ciphers =
                "DEFAULT:!aNULL:!eNULL:!LOW:!EXPORT:!MD5:!SDK:!ADH:!DSS:!PSK:!SRP:!RC4";
            let protocol = crate::dtls::dtls13::negotiated_protocol(ssl);
            tracing::info!(
                "[DTLS][handshake {}] completed (accept). version={} group={} Selected: {}. Our available: {}",
                from,
                protocol.version,
                protocol.group,
                selected,
                our_ciphers
            );
            if let Ok(mut m) = peers.lock() {
                let key = from.get_key().expect("direct endpoint key");
                if let Some(ps) = m.get_mut(&key) {
                    ps.handshake_logged = true;
                    ps.cipher_suite = Some(selected);
                    ps.protocol = Some(protocol);
                }
            }
        }

        // Step 3: extract peer certificate from ssl() and record issuer while we still own the stream.
        {
            if let Some(cert) = stream.ssl().peer_certificate() {
                match cert.to_pem() {
                    Ok(cert_pem) => {
                        let ca_bytes_opt: Option<Vec<u8>> = {
                            if let Some(chain) = stream.ssl().peer_cert_chain() {
                                let len = chain.len();
                                if len >= 1 {
                                    chain.get(len - 1).and_then(|last| last.to_pem().ok())
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        };
                        if let Some(h) = peer_cert_handler {
                            if let Some(ca_vec) = ca_bytes_opt.as_ref() {
                                tracing::debug!(
                                    "[DtlsOpenSsl:::accept][peer_cert_handler][post-handshake][{}] cert_len={} ca_len={}",
                                    from,
                                    cert_pem.len(),
                                    ca_vec.len()
                                );
                                match h(&cert_pem, ca_vec) {
                                    Ok(mut s) if !s.is_empty() => {
                                        s = s
                                            .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
                                            .to_string();
                                        let key = from.get_key().expect("direct endpoint key");
                                        let _ = peers.lock().map(|mut m| {
                                            let ps = get_or_create_peer_state(&mut m, &key);
                                            ps.issuer = s.clone();
                                        });
                                    }
                                    _ => {
                                        tracing::warn!(
                                            "[DtlsOpenSsl:::accept][peer_cert_handler][post-handshake][{}] validation failed; closing",
                                            from
                                        );
                                        if let Ok(mut m) = peers.lock() {
                                            let key = from.get_key().expect("direct endpoint key");
                                            if let Some(peer_state) = take_peer_state_if_owner(
                                                &mut m,
                                                &key,
                                                owner_generation,
                                            ) {
                                                close_peer_state(peer_state);
                                            }
                                        }
                                        return;
                                    }
                                }
                            } else {
                                tracing::warn!(
                                    "[DtlsOpenSsl:::accept][peer_cert_handler][post-handshake][{}] no peer CA chain; closing",
                                    from
                                );
                                if let Ok(mut m) = peers.lock() {
                                    let key = from.get_key().expect("direct endpoint key");
                                    if let Some(peer_state) =
                                        take_peer_state_if_owner(&mut m, &key, owner_generation)
                                    {
                                        close_peer_state(peer_state);
                                    }
                                }
                                return;
                            }
                        } else {
                            // No handler: record raw PEM as issuer
                            let s: String = String::from_utf8_lossy(&cert_pem).into();
                            let key = from.get_key().expect("direct endpoint key");
                            let _ = peers.lock().map(|mut m| {
                                let ps = get_or_create_peer_state(&mut m, &key);
                                ps.issuer = s;
                            });
                        }
                    }
                    Err(e) => {
                        tracing::warn!(
                            "[DtlsOpenSsl:::accept][post-handshake][{}] cert.to_pem failed: {}",
                            from,
                            e
                        );
                    }
                }
            }
            // If no peer certificate: issuer stays empty; the read loop will gate app data delivery.
        }

        // Step 4: split the stream so reader and writer never contend on a shared mutex.
        let (read_half, write_half) = tokio::io::split(stream);

        // Step 5: spawn dedicated writer thread (exclusive WriteHalf ownership, no mutex).
        let peer_label = format!("accept-{}", from.get_key().expect("direct endpoint key"));
        let writer_tx = match spawn_stream_writer_task_split(
            dtls_async_runtime.clone(),
            write_half,
            peer_label,
        ) {
            Ok(tx) => tx,
            Err(e) => {
                tracing::warn!(
                    "[DtlsOpenSsl:::accept] failed to spawn split writer for {}: {}",
                    from,
                    e
                );
                if let Ok(mut m) = peers.lock() {
                    let key = from.get_key().expect("direct endpoint key");
                    if let Some(peer_state) =
                        take_peer_state_if_owner(&mut m, &key, owner_generation)
                    {
                        close_peer_state(peer_state);
                    }
                }
                return;
            }
        };

        // Step 6: install the real writer into peer state (replacing the placeholder).
        if let Ok(mut m) = peers.lock() {
            let key = from.get_key().expect("direct endpoint key");
            if let Some(ps) = m.get_mut(&key) {
                if ps.generation == owner_generation {
                    ps.writer = Some(PeerWriter::from_channel(writer_tx));
                    ps.writer_ready = true;
                    ps.last_received = std::time::Instant::now();
                    tracing::debug!(
                        "[DtlsOpenSsl:::accept] installed real split writer for {}",
                        from
                    );
                } else {
                    tracing::warn!(
                        "[DtlsOpenSsl:::accept] generation mismatch after handshake for {} (expected {} got {}); closing",
                        from,
                        owner_generation,
                        ps.generation
                    );
                    return;
                }
            }
        }

        // Step 7: run the post-handshake read loop (exclusive ReadHalf ownership, no mutex).
        run_read_loop_split(
            read_half,
            dtls_async_runtime,
            &from,
            peers,
            ReadLoopHandlers {
                handle_message,
                peer_cert_handler,
            },
            owner_generation,
            "::accept",
        );
    }

    /// The callbacks a post-handshake read loop delivers to.
    struct ReadLoopHandlers {
        handle_message: Option<HandleMessage>,
        peer_cert_handler: Option<HandlePeerCertificate>,
    }

    /// Post-handshake reader loop for the client (outbound) path.
    ///
    /// Takes exclusive ownership of a `ReadHalf` so it never contends with the
    /// writer thread on a shared mutex. The handshake is already complete and the
    /// peer issuer is already recorded in `peers` before this is called, so no
    /// mid-loop SSL inspection is required.
    fn run_read_loop_split(
        mut read_half: tokio::io::ReadHalf<TokioSslStream<CommonNetworkMuxConn>>,
        dtls_async_runtime: Arc<tokio::runtime::Runtime>,
        from: &NetworkEndpoint,
        peers: PeerStates,
        handlers: ReadLoopHandlers,
        owner_generation: u64,
        log_tag: &str,
    ) {
        let ReadLoopHandlers {
            handle_message,
            peer_cert_handler,
        } = handlers;
        tracing::info!(
            "[DTLS][DtlsOpenSsl:{}] run_read_loop_split starting for {} (generation={})",
            log_tag,
            from,
            owner_generation
        );
        let key_from = from.get_key().expect("direct endpoint key");
        // Notes that the peer was heard from (issue #483) and returns its verified issuer.
        let received_from_peer = || -> Option<String> {
            match peers.lock() {
                Ok(mut m) => m.get_mut(&key_from).map(|ps| {
                    if ps.generation == owner_generation {
                        ps.last_received = std::time::Instant::now();
                    }
                    ps.issuer.clone()
                }),
                Err(_) => None,
            }
        };
        let mut buf = [0u8; 2048];
        let mut logged_wouldblock = false;

        // Reader ownership check: exit when our peer entry has been drained (Dtls::stop) or
        // superseded by a newer session. Returns true while we should keep reading.
        let still_owner = || -> bool {
            match peers.lock() {
                Ok(m) => m.get(&key_from).map(|ps| ps.generation) == Some(owner_generation),
                Err(e) => {
                    // Poisoned peer map (a holder panicked): unusable, so exit the reader rather
                    // than spin. Logged so it isn't silently swallowed.
                    tracing::error!(
                        "[DtlsOpenSsl:{}][read-loop {}] peer_states lock poisoned ({}); exiting reader",
                        log_tag,
                        from,
                        e
                    );
                    false
                }
            }
        };

        loop {
            let read_res = dtls_async_runtime.block_on(async {
                match tokio::time::timeout(
                    std::time::Duration::from_millis(20),
                    tokio::io::AsyncReadExt::read(&mut read_half, &mut buf),
                )
                .await
                {
                    Ok(res) => res.map_err(|e| e.to_string()),
                    Err(_) => Err("read timeout".to_string()),
                }
            });
            let n = match read_res {
                Ok(0) => {
                    info_theme!(
                        themes::DTLS,
                        "[DtlsOpenSsl:{}][read-loop {}] EOF/peer closed",
                        log_tag,
                        from
                    );
                    break;
                }
                Ok(n) => {
                    logged_wouldblock = false;
                    n
                }
                Err(ref e)
                    if e == "read timeout"
                        || e.contains("would block")
                        || e.contains("WouldBlock") =>
                {
                    if !logged_wouldblock {
                        info_theme!(
                            themes::DTLS,
                            "[DtlsOpenSsl:{}][read-loop {}] WouldBlock/timeout (no datagram yet)",
                            log_tag,
                            from
                        );
                        logged_wouldblock = true;
                    }
                    // Only checked on the idle path (no datagram this cycle), so it adds no
                    // per-datagram overhead. stop() drains the peer map and data ceases, so the
                    // reader reaches here within ~20ms and exits promptly (then stop() joins it).
                    if !still_owner() {
                        info_theme!(
                            themes::DTLS,
                            "[DtlsOpenSsl:{}][read-loop {}] peer entry gone/superseded (generation={}); exiting",
                            log_tag,
                            from,
                            owner_generation
                        );
                        break;
                    }
                    continue;
                }
                Err(e) if is_closed_queue(&e) => {
                    // The session's queue was closed (`forget_peer`, `stop`, or a replacement):
                    // OpenSSL 4 reports that as an unexpected end of file where OpenSSL 3 ended
                    // quietly (issue #775). It's the normal way a session ends here.
                    info_theme!(
                        themes::DTLS,
                        "[DtlsOpenSsl:{}][read-loop {}] queue closed",
                        log_tag,
                        from
                    );
                    break;
                }
                Err(e) => {
                    info_theme!(
                        themes::DTLS,
                        "[DtlsOpenSsl:{}][read-loop {}] read error: {}",
                        log_tag,
                        from,
                        e
                    );
                    break;
                }
            };
            if n == 0 {
                break;
            }

            // Gate application delivery on issuer being set (only when peer_cert_handler is configured)
            let issuer_opt = received_from_peer();
            if peer_cert_handler.is_some() && issuer_opt.as_deref().unwrap_or("").is_empty() {
                tracing::warn!(
                    "[DtlsOpenSsl:{}][read-loop from {}] dropping application data until peer certificate validated",
                    log_tag,
                    from
                );
                continue;
            }
            tracing::debug!(
                "[DtlsOpenSsl:{}][read-loop {}] application data {} bytes",
                log_tag,
                from,
                n
            );
            if let Some(h) = &handle_message {
                let issuer = issuer_opt.unwrap_or_default();
                let adapter = PeerAdapter(peers.clone());
                (h)(&adapter as &dyn Dtls, from, &issuer, &buf[..n]);
            }
        }
        // Cleanup
        if let Ok(mut m) = peers.lock() {
            let current_generation = m.get(&key_from).map(|ps| ps.generation);
            if let Some(peer_state) = take_peer_state_if_owner(&mut m, &key_from, owner_generation)
            {
                tracing::info!(
                    "[DtlsOpenSsl:{}][read-loop {}] peer disconnected, owner generation matched ({}), call close_peer_state",
                    log_tag,
                    from,
                    owner_generation
                );
                close_peer_state(peer_state);
            } else {
                tracing::info!(
                    "[DtlsOpenSsl:{}][read-loop {}] skip cleanup due to ownership mismatch (owner generation={}, current generation={:?})",
                    log_tag,
                    from,
                    owner_generation,
                    current_generation
                );
            }
        }
        tracing::info!(
            "[DtlsOpenSsl:{}][read-loop {}] exit and cleanup",
            log_tag,
            from
        );
    }
    #[inline]
    fn build_ca_store(ca_pem: &[u8]) -> Result<openssl::x509::store::X509Store> {
        let ca_x509 = X509::from_pem(ca_pem).map_err(|e| format!("CA PEM parse failed: {}", e))?;
        let mut store_builder =
            X509StoreBuilder::new().map_err(|e| format!("build X509 store failed: {}", e))?;
        store_builder
            .add_cert(ca_x509)
            .map_err(|e| format!("add CA to store failed: {}", e))?;
        Ok(store_builder.build())
    }

    #[inline]
    fn keylog_callback(
        role: &'static str,
        handle: String,
    ) -> impl Fn(&openssl::ssl::SslRef, &str) + 'static {
        move |_ssl, line| {
            let _span = tracing::info_span!("BingleApi", handle = %handle);
            let _guard = _span.enter();
            let s = format!("[OpenSSL][keylog][{}] {}", role, line);
            tracing::info!("{}", s);
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open("target/sslkeylog.log")
            {
                use std::io::Write as _;
                let _ = writeln!(f, "{}", line);
            }
        }
    }

    /// Fix the session's MTU at `DTLS_MTU`, so OpenSSL sizes handshake datagrams to fit any IPv6
    /// path, relayed or not, instead of its 256-byte minimum (#790). OpenSSL sets the MTU per
    /// connection, not per context, and keeps it through the clear at handshake start only with
    /// `SslOptions::NO_QUERY_MTU`, which both contexts set (see `dtls_mtu`).
    fn set_dtls_mtu(ssl: &mut openssl::ssl::SslRef) {
        if let Err(e) = ssl.set_mtu(crate::dtls::dtls_mtu::DTLS_MTU) {
            tracing::warn!(
                "[DtlsOpenSsl] set_mtu({}) failed: {}",
                crate::dtls::dtls_mtu::DTLS_MTU,
                e
            );
        }
    }

    // trace at ERROR level when using these
    #[inline]
    pub fn configure_dtls12_connector(
        builder: &mut SslConnectorBuilder,
        handle: String,
        dangerous_debug: bool,
    ) -> Result<()> {
        if dangerous_debug {
            // Emit TLS secrets for external analyzers (e.g., Wireshark) using the NSS Key Log Format.
            builder.set_keylog_callback(keylog_callback("client", handle));
            // Lower security level to avoid strict policy rejections in test envs
            builder.set_security_level(0);
        }
        builder.set_options(
            SslOptions::NO_DTLSV1
                | SslOptions::NO_COMPRESSION
                | SslOptions::NO_RENEGOTIATION
                // Keeps the MTU set on each Ssl (dtls_mtu, #790) through the clear at handshake start.
                | SslOptions::NO_QUERY_MTU,
        );
        builder
            .set_min_proto_version(Some(openssl::ssl::SslVersion::DTLS1_2))
            .map_err(|e| format!("client: set_min_proto_version failed: {}", e))?;
        builder
            .set_max_proto_version(Some(openssl::ssl::SslVersion::DTLS1_2))
            .map_err(|e| format!("client: set_max_proto_version failed: {}", e))?;
        builder.set_read_ahead(true);
        Ok(())
    }

    #[inline]
    pub fn configure_dtls12_acceptor(
        builder: &mut SslAcceptorBuilder,
        handle: String,
        dangerous_debug: bool,
    ) -> Result<()> {
        if dangerous_debug {
            // Lower security level to avoid strict policy rejections in test envs
            builder.set_security_level(0);
            // Emit TLS secrets for external analyzers (e.g., Wireshark) using the NSS Key Log Format.
            builder.set_keylog_callback(keylog_callback("server", handle));
        }
        builder.set_options(
            SslOptions::NO_DTLSV1
                | SslOptions::NO_COMPRESSION
                | SslOptions::NO_RENEGOTIATION
                // Keeps the MTU set on each Ssl (dtls_mtu, #790) through the clear at handshake start.
                | SslOptions::NO_QUERY_MTU,
        );
        builder
            .set_min_proto_version(Some(openssl::ssl::SslVersion::DTLS1_2))
            .map_err(|e| format!("server: set_min_proto_version failed: {}", e))?;
        builder
            .set_max_proto_version(Some(openssl::ssl::SslVersion::DTLS1_2))
            .map_err(|e| format!("server: set_max_proto_version failed: {}", e))?;
        builder.set_read_ahead(true);
        Ok(())
    }

    #[inline]
    fn enable_null_encryption_for_connector(builder: &mut SslConnectorBuilder) -> Result<()> {
        builder.set_security_level(0);
        builder
            .set_cipher_list("eNULL")
            .map_err(|e| format!("openssl: set cipher list eNULL failed: {}", e))?;
        Ok(())
    }

    #[inline]
    fn enable_null_encryption_for_acceptor(builder: &mut SslAcceptorBuilder) -> Result<()> {
        builder.set_security_level(0);
        builder
            .set_cipher_list("eNULL")
            .map_err(|e| format!("server: set cipher list eNULL failed: {}", e))?;
        Ok(())
    }

    /// Why the client's verify callback rejected a server certificate, for the send error to name
    /// (issue #635): OpenSSL itself only reports "certificate verify failed".
    type CertRejection = Arc<Mutex<Option<String>>>;

    #[inline]
    fn set_verify_with_handler_for_connector(
        builder: &mut SslConnectorBuilder,
        handler: HandlePeerCertificate,
        _ca_bytes: Vec<u8>,
        handle: String,
        rejection: CertRejection,
    ) {
        // Use a verify callback to delegate acceptance to the provided handler.
        // We ignore built-in chain/hostname checks and only fail if the handler returns Err.
        let h = handler;
        let reject = move |reason: String| {
            if let Ok(mut g) = rejection.lock() {
                *g = Some(reason);
            }
            false
        };
        builder.set_verify_callback(SslVerifyMode::PEER, move |preverify_ok, x509_ctx| {
            let _span = tracing::info_span!("BingleApi", handle = %handle);
            let _guard = _span.enter();
            // Debug: print parameters received by the verify callback (client)
            tracing::debug!(
                "[DtlsOpenSsl::][verify][client] callback: preverify_ok={} depth={} error={:?} has_cert={} chain_len={}",
                preverify_ok,
                x509_ctx.error_depth(),
                x509_ctx.error(),
                x509_ctx.current_cert().is_some(),
                x509_ctx.chain().map(|c| c.len()).unwrap_or(0)
            );
            // Only evaluate the leaf certificate (depth 0)
            if x509_ctx.error_depth() != 0 {
                tracing::debug!("[DtlsOpenSsl::][verify][client] callback: Skipping non-leaf certificate verification at depth {}", x509_ctx.error_depth());
                return true;
            }
            // Determine peer CA certificate to pass to handler:
            // Extract the issuer from the presented chain (prefer last element when len>=2).
            // Never fall back to locally configured CA; if absent, reject the handshake per policy.
            let mut peer_ca_pem: Option<Vec<u8>> = None;
            if let Some(chain) = x509_ctx.chain() {
                let len = chain.len();
                if len >= 2 {
                    // Prefer the last certificate in the presented chain as the issuing CA
                    if let Some(last) = chain.get(len - 1)
                        && let Ok(pem) = last.to_pem() { peer_ca_pem = Some(pem); }
                }
            }
            let Some(ca_vec) = peer_ca_pem else {
                tracing::warn!("[DtlsOpenSsl::][verify][client] no peer CA certificate in presented chain; rejecting per policy");
                return reject("no CA certificate in the presented chain".to_string());
            };

            let cert_verify_status = if let Some(cert) = x509_ctx.current_cert() {
                match cert.to_pem() {
                    Ok(pem) => {
                        match h(&pem, &ca_vec) {
                            Ok(_issuer) => true,
                            Err(e) => {
                                tracing::warn!("[DtlsOpenSsl::][verify][client] handler rejected server cert: {}", e);
                                return reject(e.to_string());
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("[DtlsOpenSsl::][verify][client] to_pem failed: {}", e);
                        reject(format!("server certificate to PEM failed: {e}"))
                    }
                }
            } else {
                // No certificate presented by server; reject.
                tracing::warn!("[DtlsOpenSsl::][verify][client] no server certificate presented");
                reject("no server certificate presented".to_string())
            };

            tracing::info!("[DtlsOpenSsl::][verify][client] callback: Finished processing server certificate verification, result {}", cert_verify_status);
            cert_verify_status
        });
    }

    #[inline]
    fn set_verify_with_handler_for_acceptor(
        builder: &mut SslAcceptorBuilder,
        handler: HandlePeerCertificate,
        _ca_bytes: Vec<u8>,
        handle: String,
    ) {
        // Use a verify callback driven by the provided handler to decide whether to accept the client.
        // Request a client certificate; fail the handshake if the handler returns Err.
        let h = handler;
        builder.set_verify_callback(SslVerifyMode::PEER | SslVerifyMode::FAIL_IF_NO_PEER_CERT, move |preverify_ok, x509_ctx| {
            let _span = tracing::info_span!("BingleApi", handle = %handle);
            let _guard = _span.enter();
            // Debug: print parameters received by the verify callback (server)
            tracing::debug!(
                "[DtlsOpenSsl::][verify][server] callback: preverify_ok={} depth={} error={:?} has_cert={} chain_len={}",
                preverify_ok,
                x509_ctx.error_depth(),
                x509_ctx.error(),
                x509_ctx.current_cert().is_some(),
                x509_ctx.chain().map(|c| c.len()).unwrap_or(0)
            );
            // Only evaluate the leaf certificate (depth 0)
            if x509_ctx.error_depth() != 0 {
                return true;
            }
            // Try to extract peer CA cert from the presented chain (prefer last element if len>=2)
            let mut peer_ca_pem: Option<Vec<u8>> = None;
            if let Some(chain) = x509_ctx.chain() {
                let len = chain.len();
                if len >= 2
                    && let Some(last) = chain.get(len - 1)
                        && let Ok(pem) = last.to_pem() { peer_ca_pem = Some(pem); }
            }
            if peer_ca_pem.is_none() {
                tracing::warn!("[DtlsOpenSsl::][verify][server] no peer CA certificate in presented chain; rejecting per policy");
                return false;
            }
            if let Some(cert) = x509_ctx.current_cert() {
                match cert.to_pem() {
                    Ok(pem) => {
                        let ca_vec = peer_ca_pem.unwrap();
                        match h(&pem, &ca_vec) {
                            Ok(_issuer) => true,
                            Err(e) => {
                                tracing::warn!("[DtlsOpenSsl::][verify][server] handler rejected client cert: {}", e);
                                false
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("[DtlsOpenSsl::][verify][server] to_pem failed: {}", e);
                        false
                    }
                }
            } else {
                // No certificate from client (but we required one): reject.
                tracing::warn!("[DtlsOpenSsl::][verify][server] no client certificate presented");
                false
            }
        });
    }

    use crate::api::network_endpoint::NetworkEndpoint;
    // Per-peer datagram queue with async wakeup semantics.
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

    pub(crate) struct AsyncPeerQueue {
        sender: tokio::sync::mpsc::Sender<Vec<u8>>,
        receiver: tokio::sync::Mutex<tokio::sync::mpsc::Receiver<Vec<u8>>>,
        closed: AtomicBool,
        // The waker of a reader parked in `poll_recv`, so `close` can wake it: closing the channel
        // from another thread does not (issue #288 — an abandoned connect otherwise sat out its
        // full 10s deadline).
        parked_reader: std::sync::Mutex<Option<std::task::Waker>>,
    }

    impl AsyncPeerQueue {
        pub(crate) fn new(capacity: usize) -> Self {
            let (sender, receiver) = tokio::sync::mpsc::channel(capacity);
            Self {
                sender,
                receiver: tokio::sync::Mutex::new(receiver),
                closed: AtomicBool::new(false),
                parked_reader: std::sync::Mutex::new(None),
            }
        }

        pub(crate) fn try_push(&self, data: Vec<u8>) -> std::io::Result<()> {
            use std::io::{Error, ErrorKind};

            if self.closed.load(AtomicOrdering::SeqCst) {
                return Err(Error::new(ErrorKind::BrokenPipe, "queue closed"));
            }

            self.sender.try_send(data).map_err(|err| match err {
                tokio::sync::mpsc::error::TrySendError::Full(_) => {
                    Error::new(ErrorKind::WouldBlock, "async peer queue full")
                }
                tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                    Error::new(ErrorKind::BrokenPipe, "async peer queue closed")
                }
            })
        }

        pub(crate) fn poll_recv(&self, cx: &mut Context<'_>) -> Poll<Option<Vec<u8>>> {
            if self.closed.load(AtomicOrdering::SeqCst) {
                if let Ok(mut receiver) = self.receiver.try_lock() {
                    receiver.close();
                    return receiver.poll_recv(cx);
                }
                return Poll::Ready(None);
            }

            let polled = match self.receiver.try_lock() {
                Ok(mut receiver) => receiver.poll_recv(cx),
                Err(_) => Poll::Pending,
            };
            if polled.is_pending() {
                if let Ok(mut parked) = self.parked_reader.lock() {
                    *parked = Some(cx.waker().clone());
                }
                // A close between the check above and parking must not be missed.
                if self.closed.load(AtomicOrdering::SeqCst) {
                    return Poll::Ready(None);
                }
            }
            polled
        }

        pub(crate) fn close(&self) {
            self.closed.store(true, AtomicOrdering::SeqCst);
            if let Ok(mut receiver) = self.receiver.try_lock() {
                receiver.close();
            }
            if let Some(waker) = self.parked_reader.lock().ok().and_then(|mut p| p.take()) {
                waker.wake();
            }
        }

        pub(crate) fn is_closed(&self) -> bool {
            self.closed.load(AtomicOrdering::SeqCst)
        }

        /// Whether datagrams are waiting to be read. False while the reader holds the queue.
        pub(crate) fn has_queued(&self) -> bool {
            self.receiver
                .try_lock()
                .is_ok_and(|receiver| !receiver.is_empty())
        }
    }

    /// After a handshake poll returned `Pending`: if datagrams are already waiting on the peer's
    /// queue, wake the task so it polls again at once (issue #760).
    ///
    /// Under DTLS 1.3, OpenSSL can return WANT_READ after a record it can't use yet (an encrypted
    /// record that arrives before the ServerHello it needs) without reading the BIO again. Our
    /// `poll_read` then never returns `Pending`, so no waker is registered, and the handshake
    /// would sleep until its retransmission timer, reading about one datagram per timer while the
    /// peer's retransmitted flight waits behind them.
    fn repoll_if_queued(queue: &AsyncPeerQueue, cx: &mut Context<'_>) {
        if queue.has_queued() {
            cx.waker().wake_by_ref();
        }
    }

    // Shared NetworkMux-backed Read/Write adapter using the per-peer async queue provided by the DTLS layer.
    pub(crate) struct CommonNetworkMuxConn {
        mux: Arc<crate::dtls::UdpNetworkMux>,
        peer: NetworkEndpoint,
        async_queue: Arc<AsyncPeerQueue>,
        read_remainder: Vec<u8>,
    }

    impl std::io::Write for CommonNetworkMuxConn {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            tracing::debug!(
                "[dtls muxconn][Write:write] legacy call {} bytes",
                buf.len()
            );
            // A stream whose peer state was closed — superseded, stopped, or a connect abandoned by
            // the simultaneous-connect tie-break (issue #288) — must not put anything more on the
            // wire. A retransmitted ClientHello from an abandoned connect would reach the peer after
            // its session is up and be taken for a restart, tearing that session down.
            if self.async_queue.is_closed() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "dtls peer state closed",
                ));
            }
            // Prefer direct inet address for logging; otherwise, show relay target if available.
            let peer_str = if let Some(addr) = self.peer.inet_socket_address() {
                addr.to_string()
            } else if let Some(raddr) = self.peer.relay_address() {
                format!("relay:{} ch={:?}", raddr, self.peer.relay_channel())
            } else {
                "<no-dest>".to_string()
            };
            #[cfg(debug_assertions)]
            {
                let from_ip = self
                    .mux
                    .local_addr()
                    .map(|a| a.to_string())
                    .unwrap_or_else(|_| "?".to_string());
                if let Ok(json) = crate::dtls::dtls_debug::dtls_udp_to_json(buf) {
                    tracing::info!("[dtls muxconn][send][{} -> {}] {}", from_ip, peer_str, json);
                } else {
                    tracing::warn!(
                        "[dtls muxconn][send][{} -> {}] <parse error> ({} bytes)",
                        from_ip,
                        peer_str,
                        buf.len()
                    );
                }
            }
            // Delegate addressing decision to the UDP mux: it will send direct or wrap as TURN depending on fields set.
            match self.mux.write(&self.peer, buf) {
                Ok(()) => Ok(buf.len()),
                Err(e) => {
                    let from_ip = self
                        .mux
                        .local_addr()
                        .map(|a| a.to_string())
                        .unwrap_or_else(|_| "?".to_string());
                    tracing::warn!(
                        "[dtls muxconn][send][{} -> {}] mux write failed: {}",
                        from_ip,
                        peer_str,
                        e
                    );
                    Err(std::io::Error::other(format!("mux write failed: {}", e)))
                }
            }
        }
        fn flush(&mut self) -> std::io::Result<()> {
            tracing::debug!("[dtls muxconn][Write:flush]");
            Ok(())
        }
    }

    impl AsyncRead for CommonNetworkMuxConn {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let remaining = buf.remaining();
            if remaining == 0 {
                return Poll::Ready(Ok(()));
            }

            if !self.read_remainder.is_empty() {
                let to_copy = std::cmp::min(remaining, self.read_remainder.len());
                buf.put_slice(&self.read_remainder[..to_copy]);
                self.read_remainder.drain(..to_copy);
                return Poll::Ready(Ok(()));
            }

            let recv_result = self.async_queue.poll_recv(cx);

            match recv_result {
                Poll::Ready(Some(packet)) => {
                    let to_copy = std::cmp::min(remaining, packet.len());
                    buf.put_slice(&packet[..to_copy]);
                    if to_copy < packet.len() {
                        self.read_remainder.extend_from_slice(&packet[to_copy..]);
                    }
                    Poll::Ready(Ok(()))
                }
                Poll::Ready(None) => Poll::Ready(Ok(())),
                Poll::Pending => {
                    if self.async_queue.is_closed() {
                        Poll::Ready(Ok(()))
                    } else {
                        Poll::Pending
                    }
                }
            }
        }
    }

    impl AsyncWrite for CommonNetworkMuxConn {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            tracing::debug!("[dtls muxconn][Poll_write] poll_write");
            Poll::Ready(std::io::Write::write(&mut *self, buf))
        }

        fn poll_flush(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            tracing::debug!("[dtls muxconn][Poll_flush] poll_flush");
            Poll::Ready(std::io::Write::flush(&mut *self))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            tracing::info!("[dtls muxconn][Poll_shutdown] poll_shutdown");
            Poll::Ready(Ok(()))
        }
    }

    // Minimal adapter that implements Dtls::send by delegating to the unified peer_states map.
    // Used by the background reader to allow handlers to reply using the same DTLS stream.
    struct PeerAdapter(PeerStates);

    // Do we need this, can we get a reference to API?
    impl Dtls for PeerAdapter {
        fn start(&self, _mux: Arc<crate::dtls::UdpNetworkMux>) -> Result<()> {
            Ok(())
        }
        fn stop(&self) -> Result<()> {
            Ok(())
        }
        fn set_app_layer_only_verification(&self, _enabled: bool) {}
        fn with_app_layer_only_verification(self, _enabled: bool) -> Self {
            self
        }
        fn set_dangerous_debug(&self, _enabled: bool) {}
        fn with_dangerous_debug(self, _enabled: bool) -> Self
        where
            Self: Sized,
        {
            self
        }
        fn set_null_encryption(&self, _enabled: bool) {}
        fn with_null_encryption(self, _enabled: bool) -> Self
        where
            Self: Sized,
        {
            self
        }
        fn send(&self, to: &NetworkEndpoint, data: &[u8]) -> Result<()> {
            tracing::debug!("[Dtls for PeerAdapter][send] {}", to);
            let key = to.get_key().expect(
                "PeerAdapter::send requires a NetworkEndpointKey (inet_socket_address or relay_id)",
            );
            match self.0.lock() {
                Ok(map) => {
                    if let Some(ps) = map.get(&key) {
                        if let Some(w) = &ps.writer {
                            w.send(data)
                        } else {
                            Err("no writer for peer".to_string())
                        }
                    } else {
                        Err("no writer for peer".to_string())
                    }
                }
                Err(_) => Err("peers lock poisoned".to_string()),
            }
        }
        fn get_handle_message(&self) -> Option<HandleMessage> {
            None
        }
        fn set_handle_message(&self, _handler: Option<HandleMessage>) {}
        fn with_handle_message(self, _handler: HandleMessage) -> Self {
            self
        }
        fn set_handle_new_session(&self, _handler: Option<HandleNewSession>) {}
        fn get_handle_peer_certificate(&self) -> Option<HandlePeerCertificate> {
            None
        }
        fn set_handle_peer_certificate(&self, _handler: Option<HandlePeerCertificate>) {}
        fn set_public_endpoint(&self, _family: crate::stun::AddrFamily, _addr: Option<SocketAddr>) {
        }
        fn with_handle_peer_certificate(self, _handler: HandlePeerCertificate) -> Self {
            self
        }
        fn get_ca_cert(&self) -> Option<&[u8]> {
            None
        }
        fn set_ca_cert(&self, _pem: Option<Vec<u8>>) {}
        fn with_ca_cert(self, _pem: Vec<u8>) -> Self {
            self
        }
        fn get_client_cert(&self) -> Option<&[u8]> {
            None
        }
        fn set_client_cert(&self, _pem: Option<Vec<u8>>) {}
        fn with_client_cert(self, _pem: Vec<u8>) -> Self {
            self
        }
        fn get_client_private_key(&self) -> Option<&[u8]> {
            None
        }
        fn set_client_private_key(&self, _pem: Option<Vec<u8>>) {}
        fn with_client_private_key(self, _pem: Vec<u8>) -> Self {
            self
        }
        fn get_server_signing_cert(&self) -> Option<&[u8]> {
            None
        }
        fn set_server_signing_cert(&self, _pem: Option<Vec<u8>>) {}
        fn with_server_signing_cert(self, _pem: Vec<u8>) -> Self {
            self
        }
        fn get_server_signing_private_key(&self) -> Option<&[u8]> {
            None
        }
        fn set_server_signing_private_key(&self, _pem: Option<Vec<u8>>) {}
        fn with_server_signing_private_key(self, _pem: Vec<u8>) -> Self {
            self
        }
        // Replies go back over the session the message arrived on, whose peer is the verified
        // sender, so there is no other id to expect.
        fn expect_peer_id(&self, _endpoint: &NetworkEndpoint, _id: &str) {}
        fn get_cipher_suite(&self, endpoint: &NetworkEndpoint) -> Option<String> {
            let key = endpoint.get_key()?;
            match self.0.lock() {
                Ok(m) => m.get(&key).and_then(|ps| ps.cipher_suite.clone()),
                Err(_) => None,
            }
        }
        fn get_negotiated_protocol(
            &self,
            endpoint: &NetworkEndpoint,
        ) -> Option<crate::dtls::dtls13::NegotiatedProtocol> {
            let key = endpoint.get_key()?;
            let map = self.0.lock().ok()?;
            map.get(&key).and_then(|ps| ps.protocol.clone())
        }
        fn forget_peers(&self) {}
        fn forget_peer(&self, endpoint: &NetworkEndpoint) {
            if let Some(key) = endpoint.get_key()
                && let Ok(mut map) = self.0.lock()
                && let Some(ps) = map.remove(&key)
            {
                close_peer_state(ps);
            }
        }
    }

    /// Track a per-peer reader thread handle so Dtls::stop can join it. Prunes handles that have
    /// already finished so the tracking vec stays bounded on a long-lived connection.
    fn register_reader_thread(
        reader_threads: &Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>,
        handle: std::thread::JoinHandle<()>,
    ) {
        match reader_threads.lock() {
            Ok(mut v) => {
                v.retain(|h| !h.is_finished());
                v.push(handle);
            }
            Err(e) => {
                // Non-fatal: the reader still self-terminates when its peer entry is drained; it
                // just won't be joined by stop(). Log rather than swallow the poisoned lock.
                tracing::error!(
                    "[DtlsOpenSsl] reader_threads lock poisoned ({}); reader thread will not be tracked for join",
                    e
                );
            }
        }
    }

    /// Store a PEM credential into a set-once slot. Credentials are configured exactly once
    /// during startup, so a re-set or a clear (None) is unexpected and logged rather than applied.
    fn set_once_cert(slot: &std::sync::OnceLock<Vec<u8>>, pem: Option<Vec<u8>>, name: &str) {
        match pem {
            Some(bytes) => {
                if slot.set(bytes).is_err() {
                    tracing::warn!("[DtlsOpenSsl] {} already set; ignoring re-set", name);
                }
            }
            None => {
                tracing::warn!(
                    "[DtlsOpenSsl] {} cannot be cleared (set-once); ignoring",
                    name
                );
            }
        }
    }

    pub struct DtlsOpenSsl {
        // Optional NetworkMux used for STUN/TURN or raw UDP writes
        #[allow(dead_code)]
        pub(crate) network_mux: Option<Arc<dyn NetworkMux + Send + Sync>>,
        // If we created a UDP mux internally on start(None), keep a typed handle to manage its lifecycle.
        // Interior-mutable so the whole trait can be &self (owning API shares DtlsOpenSsl via Arc).
        pub(crate) owned_udp_mux: Mutex<Option<Arc<crate::dtls::UdpNetworkMux>>>,
        // Client/General send path requires a started mux; store it when start() is called
        pub(crate) client_mux: Mutex<Option<Arc<crate::dtls::UdpNetworkMux>>>,
        // Handlers
        pub(crate) handle_message: Mutex<Option<HandleMessage>>,
        pub(crate) handle_new_session: Mutex<Option<HandleNewSession>>,
        // Fired when a fresh outbound session is established (issue #50). Kept
        // separate from handle_new_session so it has no reliable-transport side
        // effects on the in-flight send that drives the rebuild.
        pub(crate) handle_new_outbound_session: Mutex<Option<HandleNewSession>>,
        pub(crate) handle_peer_certificate: Mutex<Option<HandlePeerCertificate>>,

        // Credentials. Set exactly once during startup, read many times during runtime -> OnceLock.
        pub(crate) ca_cert: std::sync::OnceLock<Vec<u8>>, // CA certificate (PEM)
        pub(crate) client_cert: std::sync::OnceLock<Vec<u8>>, // Client certificate (PEM)
        pub(crate) client_private_key: std::sync::OnceLock<Vec<u8>>, // Client private key (PEM)
        pub(crate) server_signing_cert: std::sync::OnceLock<Vec<u8>>, // Server signing certificate (PEM)
        pub(crate) server_signing_private_key: std::sync::OnceLock<Vec<u8>>, // Server signing private key (PEM)
        // Debug: if true, configure OpenSSL to use NULL (eNULL) cipher suites for no-encryption handshakes.
        pub(crate) null_encryption: AtomicBool,
        pub(crate) app_layer_only_verification: AtomicBool,
        pub(crate) dangerous_debug: AtomicBool,
        // Answer DTLS 1.3 (with the X25519MLKEM768 group) as well as 1.2 when a peer connects to
        // us (issue #770).
        dtls13_accept: AtomicBool,
        // Offer DTLS 1.3, with 1.2 as the minimum, when we connect to a peer (issue #770).
        dtls13_originate: AtomicBool,
        // How long a direct session may be silent before a send replaces it (issue #483).
        direct_session_idle_limit: Mutex<std::time::Duration>,
        // How long an inbound handshake may take (ACCEPT_HANDSHAKE_TIMEOUT by default).
        accept_handshake_timeout: Mutex<std::time::Duration>,
        // Makes and checks the HelloVerifyRequest cookies for inbound handshakes.
        cookie_key: Arc<crate::dtls::dtls_cookie::CookieKey>,
        // Where each inbound `Ssl` keeps its peer's endpoint key, for the cookie callbacks.
        peer_key_index: openssl::ex_data::Index<openssl::ssl::Ssl, String>,
        // Where an inbound `Ssl` beside an established session keeps the flag its cookie verify
        // callback sets (issue #761, `PendingAccept::cookie_verified`).
        cookie_verified_index: openssl::ex_data::Index<openssl::ssl::Ssl, CookieVerified>,
        // Issues the generations that mark which thread owns each peer's state (issue #775).
        generations: Arc<Generations>,

        // State placeholders
        // Prepared DTLS server acceptor (DTLSv1.2), built on start()
        pub(crate) acceptor: Mutex<Option<SslAcceptor>>,
        // Combined peer state map: writer and issuer per endpoint
        peer_states: PeerStates,
        // The id each endpoint's peer must verify as, from `expect_peer_id`.
        expected_peer_ids: ExpectedPeerIds,
        // Per-peer reader thread handles, tracked so stop() can join them (they self-terminate
        // when their peer entry is drained/superseded — see run_read_loop_split). Shared as an Arc
        // so the accept-packet handler can register the threads it spawns.
        reader_threads: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>,
        // Lifecycle control for accept loop or background tasks
        pub(crate) stop_flag: Mutex<Option<Arc<AtomicBool>>>,
        pub(crate) server_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
        pub(crate) dtls_async_runtime: Arc<tokio::runtime::Runtime>,
        pub(crate) handle: String,
        pub(crate) span: tracing::Span,
        // This node's public endpoints, for the simultaneous-connect tie-break (issues #288, #501).
        // Shared with the accept handler; set through `Dtls::set_public_endpoint`.
        public_endpoint: Arc<Mutex<PublicEndpoints>>,
    }

    /// What the server-side DTLS handler needs for each inbound packet: the listener's shared
    /// state and callbacks, captured once when the handler is installed.
    #[derive(Clone)]
    struct AcceptContext {
        mux: Arc<crate::dtls::UdpNetworkMux>,
        acceptor: Arc<SslAcceptor>,
        peers: PeerStates,
        dtls_async_runtime: Arc<tokio::runtime::Runtime>,
        handle_message: Option<HandleMessage>,
        handle_new_session: Option<HandleNewSession>,
        peer_cert_handler: Option<HandlePeerCertificate>,
        reader_threads: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>,
        public_endpoint: Arc<Mutex<PublicEndpoints>>,
        handle: String,
        cookie_key: Arc<crate::dtls::dtls_cookie::CookieKey>,
        peer_key_index: openssl::ex_data::Index<openssl::ssl::Ssl, String>,
        cookie_verified_index: openssl::ex_data::Index<openssl::ssl::Ssl, CookieVerified>,
        accept_handshake_timeout: std::time::Duration,
        generations: Arc<Generations>,
    }

    /// A handshake's "the client returned a valid cookie" flag (issue #761).
    type CookieVerified = Arc<std::sync::atomic::AtomicBool>;

    impl DtlsOpenSsl {
        pub fn new(handle: String) -> Self {
            // Ensure test logs print immediately without buffering
            #[allow(unused)]
            {
                crate::util::printing::enable_immediate_prints();
            }
            use std::collections::HashMap;
            use std::sync::{Arc, Mutex};
            let peers: PeerStates = Arc::new(Mutex::new(HashMap::new()));
            let dtls_async_runtime = Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build dtls async runtime"),
            );
            let span = tracing::info_span!("BingleApi", handle = %handle);
            // Build struct with explicit defaults
            Self {
                network_mux: None,
                owned_udp_mux: Mutex::new(None),
                client_mux: Mutex::new(None),
                handle_message: Mutex::new(None),
                handle_new_session: Mutex::new(None),
                handle_new_outbound_session: Mutex::new(None),
                handle_peer_certificate: Mutex::new(None),
                ca_cert: std::sync::OnceLock::new(),
                client_cert: std::sync::OnceLock::new(),
                client_private_key: std::sync::OnceLock::new(),
                server_signing_cert: std::sync::OnceLock::new(),
                server_signing_private_key: std::sync::OnceLock::new(),
                null_encryption: AtomicBool::new(false),
                app_layer_only_verification: AtomicBool::new(false),
                dangerous_debug: AtomicBool::new(false),
                dtls13_accept: AtomicBool::new(false),
                dtls13_originate: AtomicBool::new(false),
                direct_session_idle_limit: Mutex::new(DIRECT_SESSION_IDLE_LIMIT),
                accept_handshake_timeout: Mutex::new(ACCEPT_HANDSHAKE_TIMEOUT),
                cookie_key: Arc::new(
                    crate::dtls::dtls_cookie::CookieKey::new().expect("DTLS cookie secret"),
                ),
                peer_key_index: openssl::ssl::Ssl::new_ex_index::<String>()
                    .expect("DTLS peer key ex_data index"),
                cookie_verified_index: openssl::ssl::Ssl::new_ex_index::<CookieVerified>()
                    .expect("DTLS cookie verified ex_data index"),
                generations: Arc::new(Generations::default()),
                acceptor: Mutex::new(None),
                peer_states: peers,
                expected_peer_ids: ExpectedPeerIds::default(),
                reader_threads: Arc::new(Mutex::new(Vec::new())),
                stop_flag: Mutex::new(None),
                server_thread: Mutex::new(None),
                dtls_async_runtime,
                handle,
                span,
                public_endpoint: Arc::new(Mutex::new(PublicEndpoints::default())),
            }
        }

        /// Close the session for `key`, whose peer isn't the id expected there.
        fn close_session(&self, key: &crate::api::bingle_api::NetworkEndpointKey) {
            if let Ok(mut map) = self.peer_states.lock()
                && let Some(ps) = map.remove(key)
            {
                close_peer_state(ps);
            }
        }

        /// After our outbound connect to `to` failed: if the peer state was taken over by an inbound
        /// accept — the simultaneous-connect tie-break made us yield (issue #288) — wait until that
        /// session's writer is ready (up to `deadline`) and send `data` through it. Returns `None`
        /// when the connect was not taken over, so the caller reports its own failure.
        fn send_over_taken_over_session(
            &self,
            key: &crate::api::bingle_api::NetworkEndpointKey,
            to: &NetworkEndpoint,
            owner_generation: u64,
            data: &[u8],
            deadline: std::time::Instant,
        ) -> Option<Result<()>> {
            let taken_over = self
                .peer_states
                .lock()
                .ok()?
                .get(key)
                .is_some_and(|ps| ps.generation != owner_generation && !ps.is_connecting_peer);
            if !taken_over {
                return None;
            }
            tracing::debug!(
                "[DtlsOpenSsl:::send] connect to {} yielded to the peer's inbound connect; waiting for the accepted session",
                to
            );
            Some(self.send_when_session_ready(key, to, data, deadline))
        }

        /// Wait (up to `deadline`) until the session for `key` has its real writer, then send `data`
        /// through it: a session the peer's inbound connect (issue #288) or another send's outbound
        /// connect (issue #567) is setting up. Fails at once if that session is dropped, as when
        /// its handshake fails.
        fn send_when_session_ready(
            &self,
            key: &crate::api::bingle_api::NetworkEndpointKey,
            to: &NetworkEndpoint,
            data: &[u8],
            deadline: std::time::Instant,
        ) -> Result<()> {
            loop {
                let (exists, session) = match self.peer_states.lock() {
                    Ok(m) => {
                        let ps = m.get(key);
                        (
                            ps.is_some(),
                            ps.filter(|ps| ps.writer_ready)
                                .and_then(|ps| ps.writer.clone().map(|w| (w, ps.issuer.clone()))),
                        )
                    }
                    Err(_) => return Err("peers lock poisoned".to_string()),
                };
                if !exists {
                    return Err(format!(
                        "dtls session to {} was dropped before it was ready",
                        to
                    ));
                }
                if let Some((writer, issuer)) = session {
                    if let Err(e) = self.expected_peer_ids.check(key, to, &issuer) {
                        self.close_session(key);
                        return Err(e);
                    }
                    tracing::info!(
                        "[DtlsOpenSsl:::send] sent to {} over the session it waited for ({} bytes)",
                        to,
                        data.len()
                    );
                    return writer.send(data).map_err(|e| e.to_string());
                }
                if std::time::Instant::now() >= deadline {
                    return Err(format!(
                        "dtls session to {} not ready before the deadline",
                        to
                    ));
                }
                std::thread::sleep(SESSION_READY_POLL);
            }
        }

        // &self accessors for the interior-mutable debug flags.
        fn dangerous_debug(&self) -> bool {
            self.dangerous_debug
                .load(std::sync::atomic::Ordering::SeqCst)
        }
        fn null_encryption(&self) -> bool {
            self.null_encryption
                .load(std::sync::atomic::Ordering::SeqCst)
        }
        fn app_layer_only_verification(&self) -> bool {
            self.app_layer_only_verification
                .load(std::sync::atomic::Ordering::SeqCst)
        }

        /// How long a direct session may go without hearing from its peer before a send starts a
        /// new one; [`DIRECT_SESSION_IDLE_LIMIT`] unless set (issue #483).
        #[cfg_attr(not(feature = "test-hooks"), allow(dead_code))]
        pub fn with_direct_session_idle_limit(self, limit: std::time::Duration) -> Self {
            if let Ok(mut current) = self.direct_session_idle_limit.lock() {
                *current = limit;
            }
            self
        }

        /// Answer DTLS 1.3 with the `X25519MLKEM768` hybrid group, as well as DTLS 1.2, when a
        /// peer connects to us (issue #770). It changes nothing until a peer offers DTLS 1.3.
        /// Off by default; #762 turns it on.
        pub fn with_dtls13_accept(self, enabled: bool) -> Self {
            self.dtls13_accept
                .store(enabled, std::sync::atomic::Ordering::SeqCst);
            self
        }

        /// Offer DTLS 1.3 with the `X25519MLKEM768` hybrid group when we connect to a peer, with
        /// DTLS 1.2 as the minimum (issue #770). A peer that doesn't accept DTLS 1.3 answers
        /// DTLS 1.2 within the same handshake; a failed DTLS 1.3 handshake is never retried as
        /// DTLS 1.2, which would let anyone who can drop packets force the downgrade. Off by
        /// default; #762 turns it on.
        pub fn with_dtls13_originate(self, enabled: bool) -> Self {
            self.dtls13_originate
                .store(enabled, std::sync::atomic::Ordering::SeqCst);
            self
        }

        /// Accept and originate DTLS 1.3 together.
        #[cfg_attr(not(feature = "test-hooks"), allow(dead_code))]
        pub fn with_dtls13(self, enabled: bool) -> Self {
            self.with_dtls13_accept(enabled)
                .with_dtls13_originate(enabled)
        }

        fn dtls13_accept(&self) -> bool {
            self.dtls13_accept.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn dtls13_originate(&self) -> bool {
            self.dtls13_originate
                .load(std::sync::atomic::Ordering::SeqCst)
        }

        /// Test hook: the generation of the peer state for `endpoint`, if there is one (issue
        /// #775).
        #[cfg(feature = "test-hooks")]
        pub fn peer_generation_for_tests(
            &self,
            endpoint: &crate::api::bingle_api::NetworkEndpoint,
        ) -> Option<u64> {
            let key = endpoint.get_key()?;
            let map = self.peer_states.lock().ok()?;
            map.get(&key).map(|ps| ps.generation)
        }

        /// The protocol version and key exchange group negotiated with `endpoint`, once its
        /// handshake has completed.
        pub fn negotiated_protocol(
            &self,
            endpoint: &crate::api::bingle_api::NetworkEndpoint,
        ) -> Option<crate::dtls::dtls13::NegotiatedProtocol> {
            let key = endpoint.get_key()?;
            let map = self.peer_states.lock().ok()?;
            map.get(&key).and_then(|ps| ps.protocol.clone())
        }

        /// How long an inbound handshake may take before it is abandoned (default
        /// [`ACCEPT_HANDSHAKE_TIMEOUT`]). Tests shorten it.
        #[cfg_attr(not(feature = "test-hooks"), allow(dead_code))]
        pub fn with_accept_handshake_timeout(self, timeout: std::time::Duration) -> Self {
            if let Ok(mut current) = self.accept_handshake_timeout.lock() {
                *current = timeout;
            }
            self
        }

        fn accept_handshake_timeout(&self) -> std::time::Duration {
            self.accept_handshake_timeout
                .lock()
                .map(|t| *t)
                .unwrap_or(ACCEPT_HANDSHAKE_TIMEOUT)
        }

        fn direct_session_idle_limit(&self) -> std::time::Duration {
            self.direct_session_idle_limit
                .lock()
                .map(|limit| *limit)
                .unwrap_or(DIRECT_SESSION_IDLE_LIMIT)
        }

        /// Enable NULL (no-encryption) ciphers for debugging. Strongly discouraged for production use.
        #[cfg_attr(not(feature = "test-hooks"), allow(dead_code))]
        pub fn with_null_encryption(self) -> Self {
            if self.dangerous_debug() {
                self.null_encryption
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            } else {
                tracing::error!(
                    "[DtlsOpenSsl] Attempted to enable null encryption without dangerous_debug; ignoring"
                );
            }
            self
        }
        /// Set NULL (no-encryption) ciphers on/off for debugging.
        #[cfg_attr(not(feature = "test-hooks"), allow(dead_code))]
        pub fn set_null_encryption(&mut self, enabled: bool) {
            if self.dangerous_debug() {
                self.null_encryption
                    .store(enabled, std::sync::atomic::Ordering::SeqCst);
            } else if enabled {
                tracing::error!(
                    "[DtlsOpenSsl] Attempted to enable null encryption without dangerous_debug; ignoring"
                );
            }
        }

        // Removed client/server role distinction; context builders are used by send() as-needed
        fn prepare_client_context(&self, rejection: CertRejection) -> Result<SslConnector> {
            // Build a DTLSv1.2 client connector and configure mutual auth + verification.
            let mut builder = SslConnector::builder(SslMethod::dtls())
                .map_err(|e| format!("openssl: build dtls connector: {}", e))?;

            // Restrict to DTLSv1.2 and enable read_ahead.
            configure_dtls12_connector(&mut builder, self.handle.clone(), self.dangerous_debug())?;
            if self.dtls13_originate() {
                crate::dtls::dtls13::allow_dtls13(&mut builder)
                    .map_err(|e| format!("client: {}", e))?;
            }

            // Debug option: allow NULL encryption by lowering security level and selecting eNULL ciphers.
            if self.null_encryption() && self.dangerous_debug() {
                // OpenSSL 3 defaults to security level >=1 which forbids NULL; drop to 0.
                enable_null_encryption_for_connector(&mut builder)?;
            }

            // Optionally load client cert and key if provided, and install a selection callback so the
            // client will always present its certificate even if the server's acceptable CA list is empty.
            if let (Some(cert_pem), Some(key_pem)) = (
                self.client_cert.get().map(|v| v.as_slice()),
                self.client_private_key.get().map(|v| v.as_slice()),
            ) {
                let client_x509 = X509::from_pem(cert_pem)
                    .map_err(|e| format!("client cert PEM parse failed: {}", e))?;
                let client_key = PKey::private_key_from_pem(key_pem)
                    .map_err(|e| format!("client private key PEM parse failed: {}", e))?;
                builder
                    .set_certificate(&client_x509)
                    .map_err(|e| format!("set client certificate failed: {}", e))?;
                builder
                    .set_private_key(&client_key)
                    .map_err(|e| format!("set client private key failed: {}", e))?;
                builder
                    .check_private_key()
                    .map_err(|e| format!("client private key check failed: {}", e))?;

                // Include our CA certificate in the client certificate chain so the server can extract it.
                if let Some(ca_pem) = self.ca_cert.get().map(|v| v.as_slice())
                    && let Ok(ca_x509) = X509::from_pem(ca_pem)
                {
                    // Best effort; ignore error to avoid panics
                    let _ = builder.add_extra_chain_cert(ca_x509);
                }

                // Note: openssl crate version in this repo does not expose a client cert selection callback.
                // We ensure the client certificate is always installed on the connection via the connector context
                // and also directly on the Ssl instance before handshake (see send()).
            }

            // Configure verification per mode
            if self.app_layer_only_verification() {
                // Disable built-in certificate verification; validate at application layer instead.
                builder.set_verify(SslVerifyMode::NONE);
            } else {
                // Enforce handshake-time verification via handler; require a handler to be set.
                let ca = self.ca_cert.get().cloned().unwrap_or_default();
                let h = (*self.handle_peer_certificate.lock().unwrap()).ok_or_else(|| {
                    "missing peer certificate handler for client handshake verification".to_string()
                })?;
                set_verify_with_handler_for_connector(
                    &mut builder,
                    h,
                    ca,
                    self.handle.clone(),
                    rejection,
                );
            }

            // Build and return the configured connector
            Ok(builder.build())
        }

        fn prepare_server_acceptor(&self) -> Result<()> {
            // Build an SslAcceptor for DTLSv1.2. For tests we disable client authentication by default; a custom
            // verify callback can be supplied via handle_peer_certificate to enforce checks if desired.
            // Gate this on dangerous_debug option
            let ca_pem = self
                .ca_cert
                .get()
                .map(|v| v.as_slice())
                .ok_or_else(|| "missing ca_cert".to_string())?;
            let server_cert_pem = self
                .server_signing_cert
                .get()
                .map(|v| v.as_slice())
                .ok_or_else(|| "missing server_signing_cert".to_string())?;
            let server_key_pem = self
                .server_signing_private_key
                .get()
                .map(|v| v.as_slice())
                .ok_or_else(|| "missing server_signing_private_key".to_string())?;

            let server_x509 = X509::from_pem(server_cert_pem)
                .map_err(|e| format!("server: server cert PEM parse failed: {}", e))?;
            let server_key = PKey::private_key_from_pem(server_key_pem)
                .map_err(|e| format!("server: server private key PEM parse failed: {}", e))?;

            // Context builder for DTLS (we will constrain to DTLSv1.2)
            let mut builder = SslAcceptor::mozilla_intermediate_v5(SslMethod::dtls())
                .map_err(|e| format!("server: build SslAcceptor failed: {}", e))?;

            // Load server certificate and private key
            builder
                .set_certificate(&server_x509)
                .map_err(|e| format!("server: set certificate failed: {}", e))?;
            builder
                .set_private_key(&server_key)
                .map_err(|e| format!("server: set private key failed: {}", e))?;
            builder
                .check_private_key()
                .map_err(|e| format!("server: private key check failed: {}", e))?;

            // Include our CA certificate in the server's certificate chain so clients can extract it
            if let Ok(ca_x509) = X509::from_pem(ca_pem) {
                // Best-effort; ignore errors
                let _ = builder.add_extra_chain_cert(ca_x509);
            }

            // Install verify cert store on the server and advertise acceptable CA list so clients
            // know which certificate to present. The acceptable CA is our virtual CA (VIRTUAL_CA).
            //let store = build_ca_store(ca_pem)?;
            //builder.set_verify_cert_store(store).map_err(|e| format!("server: set verify cert store failed: {}", e))?;
            // Build and set the acceptable CA names list sent in CertificateRequest
            // Intentionally do not advertise a client CA list or request client certificates during handshake.
            // Client identity is validated at the application layer via peer_certificate_handler.
            let _ = ca_pem; // suppress unused warning

            // Constrain to DTLSv1.2 only
            configure_dtls12_acceptor(&mut builder, self.handle.clone(), self.dangerous_debug())?;
            if self.dtls13_accept() {
                crate::dtls::dtls13::allow_dtls13(&mut builder)
                    .map_err(|e| format!("server: {}", e))?;
            }

            // Debug option: allow NULL encryption by lowering security level and selecting eNULL ciphers.
            if self.null_encryption() && self.dangerous_debug() {
                enable_null_encryption_for_acceptor(&mut builder)?;
            }

            if self.app_layer_only_verification() && self.dangerous_debug() {
                // Disable built-in certificate verification; validate at application layer instead.
                builder.set_verify(SslVerifyMode::NONE);
            } else {
                // Prefer handshake-time verification via handler when provided; otherwise, do not require it.
                let ca = self.ca_cert.get().cloned().unwrap_or_default();
                if let Some(h) = *self.handle_peer_certificate.lock().unwrap() {
                    // Install verify callback that delegates to the handler and requires a client certificate
                    set_verify_with_handler_for_acceptor(
                        &mut builder,
                        h,
                        ca.clone(),
                        self.handle.clone(),
                    );
                } else {
                    // No handler provided: do not enforce handshake-time verification on the server side.
                    builder.set_verify(SslVerifyMode::NONE);
                }
                // Also advertise an acceptable CA list and set verify store so clients know which cert to send
                if let Ok(ca_x509) = X509::from_pem(&ca) {
                    // Set verify cert store
                    if let Ok(store) = build_ca_store(&ca) {
                        let _ = builder.set_verify_cert_store(store);
                    }
                    // Build acceptable CA names list
                    let mut names = openssl::stack::Stack::new().unwrap();
                    if let Ok(name) = ca_x509.subject_name().to_owned() {
                        let _ = names.push(name);
                    }
                    builder.set_client_ca_list(names);
                    // Some clients also look for explicit CA certs in the list
                    let _ = builder.add_client_ca(&ca_x509);
                }
            }

            // Emit TLS secrets for external analyzers (e.g., Wireshark) using the NSS Key Log Format.
            // builder.set_keylog_callback(keylog_callback("server"));

            // HelloVerifyRequest cookie exchange: every inbound handshake first proves the client
            // receives our replies. The cookie is an HMAC over the peer's endpoint key (stored on
            // each inbound `Ssl`) and a time bucket. The accept path checks the same cookie before
            // it lets a new handshake replace an established session.
            builder.set_options(SslOptions::COOKIE_EXCHANGE);
            let index = self.peer_key_index;
            let generate_key = self.cookie_key.clone();
            builder.set_cookie_generate_cb(move |ssl, cookie| {
                let Some(peer) = ssl.ex_data(index) else {
                    tracing::error!("[DtlsOpenSsl] cookie generate: no peer key on the Ssl");
                    return Err(openssl::error::ErrorStack::get());
                };
                let made = generate_key
                    .make(peer, std::time::SystemTime::now())
                    .map_err(|e| {
                        tracing::error!("[DtlsOpenSsl] cookie generate failed: {}", e);
                        openssl::error::ErrorStack::get()
                    })?;
                let n = made.len().min(cookie.len());
                cookie[..n].copy_from_slice(&made[..n]);
                Ok(n)
            });
            let verify_key = self.cookie_key.clone();
            let verified_index = self.cookie_verified_index;
            // OpenSSL calls this for the DTLS 1.2 HelloVerifyRequest cookie and, from 4.1, for
            // the DTLS 1.3 HelloRetryRequest cookie too. A handshake beside an established
            // session records a valid cookie, so the accept path can hand over (issue #761).
            builder.set_cookie_verify_cb(move |ssl, cookie| match ssl.ex_data(index) {
                Some(peer) => {
                    let ok = verify_key.verify(peer, cookie, std::time::SystemTime::now());
                    if ok && let Some(verified) = ssl.ex_data(verified_index) {
                        verified.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    ok
                }
                None => {
                    tracing::error!("[DtlsOpenSsl] cookie verify: no peer key on the Ssl");
                    false
                }
            });

            // Persist the acceptor for use in the DTLS handshake loop.
            let acceptor = builder.build();
            *self.acceptor.lock().unwrap() = Some(acceptor);
            Ok(())
        }

        /// Central entry point for all inbound DTLS packets received via the NetworkMux.
        ///
        /// This function routes inbound datagrams to the correct per-peer SslStream and manages
        /// DTLS session lifecycles based on packet type and current peer state:
        ///
        /// ### Packet Type Handling
        /// - **ClientHello**:
        ///   - If an established stream already exists, a separate handshake runs beside it (see 2).
        ///   - If a handshake for this peer is already running, it joins that handshake: a
        ///     fragment or retransmission of the same hello never restarts it.
        ///   - If no stream exists, it triggers the creation of a new `SslStream` (unless suppressed).
        /// - **Non-Handshake/Other**:
        ///   - These are enqueued for the existing `SslStream`.
        ///   - If no stream exists, they are dropped: only a `ClientHello` can open a session, and a
        ///     server handshake would discard them and time out. They are typically an established
        ///     session's records arriving from the peer's new NAT port (issue #483).
        ///
        /// ### State-Based Processing
        /// 1. **No Existing State**: Creates a new async queue and `PeerState`, enqueues the
        ///    packet, and initiates a new `SslStream` in `accept_state`.
        ///
        /// 2. **Existing Established Stream**:
        ///    - A `ClientHello` may be the peer restarting, but may also be forged with the peer's
        ///      address. It starts a separate handshake on its own queue, and the established
        ///      session keeps working. Every inbound handshake does the HelloVerifyRequest cookie
        ///      exchange; only when the client returns a valid cookie (proving it receives our
        ///      replies at that address) does the new handshake replace the session. A handshake
        ///      that never gets that far times out and is dropped, leaving the session alone.
        ///    - Otherwise, the packet is simply enqueued for the existing session.
        ///
        /// 3. **Outbound Connect in Progress (`is_connecting_peer`)** — a `ClientHello` arriving
        ///    while our own outbound handshake to the same peer is unfinished means both sides are
        ///    dialling at once (issue #288). Fed to our client stream, that `ClientHello` would
        ///    fail it with `unexpected message`, and the same on the other side. Instead,
        ///    **Simultaneous Connect Tie-Breaking** picks one direction, via
        ///    [`is_designated_client`]:
        ///    - Compares this node's **public** endpoint (a relay's configured `host:port`, a
        ///      client's STUN result; the bound socket only when unknown) with the packet source,
        ///      port then IP, so both peers compare the same pair even behind NAT.
        ///    - The "lower" endpoint is the designated client: it drops the inbound `ClientHello`
        ///      and lets its own outbound connect finish; its retransmits make the peer yield.
        ///    - The "higher" endpoint is the designated server: it abandons its outbound connect
        ///      (a new peer-state generation) and accepts. Its pending send is delivered over the
        ///      accepted session once that is ready (see `send`).
        ///
        /// 4. **Queue Management**: All inbound datagrams are pushed to the peer's `AsyncPeerQueue`,
        ///    which is read by the `CommonNetworkMuxConn` inside the `SslStream`.
        ///
        /// 5. **Inbound Stream Lifecycle**: If a new stream is needed, it creates an `SslStream` in
        ///    `accept_state` and spawns a background `run_read_loop` to handle the handshake and
        ///    subsequent application data.
        fn handle_dtls_accept_packet(ctx: &AcceptContext, from: &NetworkEndpoint, data: &[u8]) {
            let AcceptContext {
                mux,
                acceptor,
                peers,
                dtls_async_runtime,
                handle_message,
                handle_new_session,
                peer_cert_handler,
                reader_threads,
                public_endpoint,
                handle,
                cookie_key,
                peer_key_index,
                cookie_verified_index,
                accept_handshake_timeout,
                generations,
            } = ctx.clone();
            let public_endpoint: &Mutex<PublicEndpoints> = &public_endpoint;
            let tracing_span = tracing::info_span!("BingleApi", handle = %handle);
            let _tracing_span_guard = tracing_span.enter();
            // Check for looping back, verboten here
            let my_ip = mux
                .local_addr()
                .expect("We must have a local address when accepting inbound");
            if !from.is_relay() && my_ip == from.inet_socket_address().unwrap() {
                tracing::error!(
                    "[DtlsOpenSsl:::accept][inbound][{} -> {:?}] <loopback> ({} bytes), ignored",
                    from,
                    my_ip,
                    data.len()
                );
                #[allow(unused)]
                {}
                return;
            }

            // Debug log inbound DTLS packet at the DTLS layer
            if let Ok(json) = crate::dtls::dtls_debug::dtls_udp_to_json(data) {
                tracing::debug!(
                    "[DtlsOpenSsl:::accept][inbound][{} -> {:?}] {}",
                    from,
                    my_ip,
                    json
                );
                #[allow(unused)]
                {}
            } else {
                tracing::warn!(
                    "[DtlsOpenSsl:::accept][inbound][{} -> {:?}] <parse error> ({} bytes)",
                    from,
                    my_ip,
                    data.len()
                );
                #[allow(unused)]
                {}
            }
            // Find or create the async queue and worker handle for this peer.
            let (async_q_arc, peer_handle, accept_generation, cookie_verified) = {
                let key = from.get_key().expect("direct endpoint key");
                let mut pm = peers.lock().unwrap();

                let is_client_hello = is_client_hello(data);

                // No session for this peer, and the datagram can't open one: it belongs to a
                // session we don't have, typically the peer's old session arriving from a new NAT
                // port. A server handshake would drop it silently and time out, so don't start one
                // (issue #483). The peer's next send opens a new session.
                if !is_client_hello && pm.get(&key).is_none_or(|ps| ps.writer.is_none()) {
                    tracing::debug!(
                        "[DtlsOpenSsl:::accept] dropping a {}-byte datagram from {}: no session, and it is not a ClientHello",
                        data.len(),
                        from
                    );
                    return;
                }

                // Simultaneous connect (issue #288): our own outbound handshake to this peer is
                // still running. Decide which direction wins, the same way on both sides.
                if is_client_hello
                    && let Some(ps) = pm.get(&key)
                    && ps.is_connecting_peer
                    && !ps.handshake_logged
                {
                    let remote = from.inet_socket_address();
                    // Our endpoint in the remote's family, as the peer sees it (issue #501).
                    let own = remote
                        .and_then(|r| public_endpoint.lock().ok().and_then(|g| *g.for_addr(&r)))
                        .unwrap_or(my_ip);
                    if let Some(remote) = remote
                        && is_designated_client(own, remote)
                    {
                        tracing::debug!(
                            "[DtlsOpenSsl:::accept] simultaneous connect with {}: {} is the designated client; dropping inbound ClientHello",
                            from,
                            own
                        );
                        return;
                    }
                    let next_generation = generations.next();
                    tracing::info!(
                        "[DtlsOpenSsl:::accept] simultaneous connect with {}: {} is the designated server; yielding outbound connect and accepting (generation={})",
                        from,
                        own,
                        next_generation
                    );
                    if let Some(old) = pm.remove(&key) {
                        close_peer_state(old);
                    }
                    pm.insert(key.clone(), new_peer_state(next_generation));
                }

                // The handshake running beside this peer's established session has seen a
                // valid cookie (issue #761): under DTLS 1.3 that is the only sign, since the
                // cookie isn't in the legacy field `client_hello_cookie` reads. Whatever this
                // datagram is, it belongs to the new handshake.
                let pending_verified = pm
                    .get(&key)
                    .and_then(|ps| ps.pending_accept.as_ref())
                    .is_some_and(|p| p.cookie_verified.load(std::sync::atomic::Ordering::SeqCst));

                // A ClientHello from a peer whose session is established: the peer may have
                // restarted, but the datagram may also be forged with the peer's address, or be a
                // fragment or retransmission of a hello already being handled. Never drop the
                // session on its say-so. Run the new handshake beside it, on its own queue, and
                // replace the session only once the client returns a valid cookie, which it can
                // only do if it receives our HelloVerifyRequest (DTLS 1.2) or HelloRetryRequest
                // (DTLS 1.3) at that address.
                if (is_client_hello || pending_verified)
                    && let Some(ps) = pm.get_mut(&key)
                    && ps.writer_ready
                    && !ps.is_connecting_peer
                {
                    let cookie_ok = pending_verified
                        || crate::dtls::dtls_cookie::client_hello_cookie(data).is_some_and(
                            |cookie| {
                                cookie_key.verify(
                                    &key.to_string(),
                                    cookie,
                                    std::time::SystemTime::now(),
                                )
                            },
                        );
                    let handover = if cookie_ok {
                        ps.pending_accept.take()
                    } else {
                        None
                    };
                    if let Some(pending) = handover {
                        tracing::info!(
                            "[DtlsOpenSsl:::accept] {} returned a valid cookie - replacing the established session, generation={}",
                            from,
                            pending.generation
                        );
                        if let Some(old) = pm.remove(&key) {
                            close_peer_state(old);
                        }
                        let mut next = new_peer_state(pending.generation);
                        next.async_queue = pending.async_queue.clone();
                        // A placeholder writer until `run_accept_stream` installs the real one, so
                        // the datagrams that follow join this handshake.
                        let (placeholder_tx, _placeholder_rx) = mpsc::channel::<Vec<u8>>();
                        next.writer = Some(PeerWriter::from_channel(placeholder_tx));
                        pm.insert(key.clone(), next);
                        if let Some(handler) = handle_new_session.as_ref() {
                            handler(from);
                        }
                        (pending.async_queue, None, None, None)
                    } else if let Some(pending) = ps.pending_accept.as_ref() {
                        (
                            pending.async_queue.clone(),
                            ps.peer_handle.clone(),
                            None,
                            None,
                        )
                    } else {
                        let generation = generations.next();
                        let queue = Arc::new(AsyncPeerQueue::new(ASYNC_PEER_QUEUE_CAPACITY));
                        let verified: CookieVerified =
                            Arc::new(std::sync::atomic::AtomicBool::new(false));
                        ps.pending_accept = Some(PendingAccept {
                            async_queue: queue.clone(),
                            generation,
                            cookie_verified: verified.clone(),
                        });
                        tracing::info!(
                            "[DtlsOpenSsl:::accept] ClientHello from {}, which has an established session - starting a separate handshake (generation={}); the session is kept until the client returns a valid cookie",
                            from,
                            generation
                        );
                        (
                            queue,
                            ps.peer_handle.clone(),
                            Some(generation),
                            Some(verified),
                        )
                    }
                } else {
                    let ps = get_or_create_peer_state(&mut pm, &key);
                    // No session for this peer yet: claim the peer state for an inbound accept now,
                    // in the same critical section as the lookup, before the datagram is queued.
                    // Otherwise a local send could create an outbound connect on this queue in the gap
                    // and its client stream would read the peer's ClientHello (issue #288).
                    let accept_generation = if ps.writer.is_none() {
                        let generation = generations.next();
                        ps.generation = generation;
                        let (placeholder_tx, _placeholder_rx) = mpsc::channel::<Vec<u8>>();
                        // A placeholder writer, so later packets from this peer are queued rather
                        // than starting another stream; `run_accept_stream` installs the real one.
                        ps.writer = Some(PeerWriter::from_channel(placeholder_tx));
                        ps.handshake_logged = false;
                        tracing::debug!(
                            "[DtlsOpenSsl:::accept] reserved peer state for an accept, generation {} for {}",
                            generation,
                            from
                        );
                        Some(generation)
                    } else {
                        None
                    };
                    (
                        ps.async_queue.clone(),
                        ps.peer_handle.clone(),
                        accept_generation,
                        None,
                    )
                }
            };

            if peer_handle.is_none() {
                let peers_for_worker = peers.clone();
                let key_for_worker = from.get_key().expect("direct endpoint key");
                let key_for_worker_lookup = key_for_worker.clone();
                let key_for_worker_log = key_for_worker.clone();
                let peer_label = format!("accept-{}", key_for_worker);
                let new_peer_handle = spawn_peer_worker(&peer_label, &handle, move |cmd| {
                    match cmd {
                        PeerCmd::Send(payload) => {
                            tracing::debug!("[DtlsOpenSsl:::accept] send to worker for {}: {} bytes, locking writer", key_for_worker_log, payload.len());
                            let maybe_writer = if let Ok(map) = peers_for_worker.lock() {
                                tracing::debug!("[DtlsOpenSsl:::accept] lock acquired for {}", key_for_worker_log);
                                map.get(&key_for_worker_lookup).and_then(|ps| ps.writer.clone())
                            } else {
                                tracing::error!("[DtlsOpenSsl:::accept] lock acquisition failed for {}", key_for_worker_log);
                                None
                            };
                            if let Some(writer) = maybe_writer {
                                if let Err(err) = writer.send(&payload) {
                                    tracing::warn!("[DtlsOpenSsl:::accept] peer worker write failed: {}", err);
                                }
                            } else {
                                tracing::warn!("[DtlsOpenSsl:::accept] peer worker send dropped: writer not ready for {}", key_for_worker_log);
                            }
                            true
                        }
                        PeerCmd::Stop => false,
                    }
                }).expect("accept peer worker should spawn");

                if let Ok(mut map) = peers.lock()
                    && let Some(ps) = map.get_mut(&key_for_worker)
                {
                    ps.peer_handle = Some(new_peer_handle.clone());
                }
            }

            tracing::debug!(
                "[DtlsOpenSsl:::accept] enqueue datagram via async queue [{} -> {:?}] ({} bytes)",
                from,
                my_ip,
                data.len()
            );
            #[allow(unused)]
            {}
            if let Err(async_err) = async_q_arc.try_push(data.to_vec())
                && async_err.kind() != std::io::ErrorKind::WouldBlock
            {
                tracing::warn!(
                    "[DtlsOpenSsl:::accept] async inbound enqueue failed for {}: {}",
                    from,
                    async_err
                );
            }

            if let Some(accept_generation) = accept_generation {
                tracing::debug!(
                    "[DtlsOpenSsl:::accept] creating new SslStream (accept_state) for [{} -> {:?}]",
                    from,
                    my_ip
                );
                let mut ssl = openssl::ssl::Ssl::new(acceptor.context()).expect("ssl new");
                ssl.set_accept_state();
                set_dtls_mtu(&mut ssl);
                // The cookie callbacks bind the cookie to this peer's endpoint key.
                ssl.set_ex_data(
                    peer_key_index,
                    from.get_key().expect("direct endpoint key").to_string(),
                );
                if let Some(verified) = cookie_verified {
                    ssl.set_ex_data(cookie_verified_index, verified);
                }
                let conn = CommonNetworkMuxConn {
                    mux: mux.clone(),
                    peer: from.clone(),
                    async_queue: async_q_arc.clone(),
                    read_remainder: Vec::new(),
                };
                let ssl_stream = TokioSslStream::new(ssl, conn).expect("ssl stream new");

                // Spawn a background thread that drives the DTLS accept handshake, extracts
                // SSL state, splits the stream, and runs the post-handshake read loop.
                let peers2 = peers.clone();
                let handle_message2 = handle_message.clone();
                let from2 = from.clone();
                let handle2 = handle.clone();
                let accept_handle = std::thread::spawn(move || {
                    run_accept_stream(
                        ssl_stream,
                        dtls_async_runtime,
                        from2,
                        peers2,
                        handle_message2,
                        peer_cert_handler,
                        accept_generation,
                        accept_handshake_timeout,
                        handle2,
                    );
                });
                register_reader_thread(&reader_threads, accept_handle);
            }
        }

        pub fn start_accept_with_mux(&self, mux: Arc<crate::dtls::UdpNetworkMux>) -> Result<()> {
            use std::sync::Arc;
            // Validate server creds
            if self.server_signing_cert.get().is_none()
                || self.server_signing_private_key.get().is_none()
                || self.ca_cert.get().is_none()
            {
                return Err("missing server credentials or CA".to_string());
            }
            // Prepare and persist acceptor (validates PEMs, configures DTLSv1.2; server-side client verification
            self.prepare_server_acceptor()?;
            let acceptor = Arc::new(
                self.acceptor
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or_else(|| "acceptor missing".to_string())?,
            );

            // Record the provided mux for later client send operations
            *self.client_mux.lock().unwrap() = Some(mux.clone());

            // Shared state maps
            let ctx = AcceptContext {
                mux: mux.clone(),
                acceptor,
                peers: self.peer_states.clone(),
                dtls_async_runtime: self.dtls_async_runtime.clone(),
                handle_message: self.handle_message.lock().unwrap().clone(),
                handle_new_session: self.handle_new_session.lock().unwrap().clone(),
                peer_cert_handler: *self.handle_peer_certificate.lock().unwrap(),
                reader_threads: self.reader_threads.clone(),
                public_endpoint: self.public_endpoint.clone(),
                handle: self.handle.clone(),
                cookie_key: self.cookie_key.clone(),
                peer_key_index: self.peer_key_index,
                cookie_verified_index: self.cookie_verified_index,
                accept_handshake_timeout: self.accept_handshake_timeout(),
                generations: self.generations.clone(),
            };

            // Install a DTLS packet handler that queues datagrams and sets up per-peer SslStreams on first packet.
            mux.set_handle_dtls_arc(Some(Arc::new(move |_source, from, data| {
                Self::handle_dtls_accept_packet(&ctx, from, data);
            })));

            Ok(())
        }
    }

    impl Drop for DtlsOpenSsl {
        fn drop(&mut self) {
            let _ = self.stop();
        }
    }

    impl Dtls for DtlsOpenSsl {
        fn start(&self, mux: Arc<crate::dtls::UdpNetworkMux>) -> Result<()> {
            self.start_accept_with_mux(mux)
        }

        fn stop(&self) -> Result<()> {
            let _guard = self.span.enter();
            tracing::debug!("[DtlsOpenSsl:::stop]");
            if let Some(flag) = self.stop_flag.lock().unwrap().take() {
                use std::sync::atomic::Ordering;
                flag.store(true, Ordering::SeqCst);
            } else {
                tracing::debug!("[DtlsOpenSsl:::stop] already stopped");
            }

            self.expected_peer_ids.clear();
            // Clear peer states and close their async queues to signal EOF to background reader threads
            if let Ok(mut map) = self.peer_states.lock() {
                for (_, ps) in map.drain() {
                    tracing::info!("[DtlsOpenSsl:::stop] close peer state");
                    close_peer_state(ps);
                }
            }

            // Join the per-peer reader threads. Draining the peer map above makes each reader's
            // ownership check fail on its next (<=20ms) iteration, so these joins are bounded and
            // teardown is deterministic (no detached readers lingering across tests).
            let handles: Vec<_> = {
                match self.reader_threads.lock() {
                    Ok(mut v) => v.drain(..).collect(),
                    Err(_) => Vec::new(),
                }
            };
            let joined = handles.len();
            for h in handles {
                let _ = h.join();
            }
            if joined > 0 {
                tracing::debug!("[DtlsOpenSsl:::stop] joined {} reader thread(s)", joined);
            }

            let _ = self.server_thread.lock().unwrap().take();
            // Stop any internally owned UDP mux
            if let Some(mux) = self.owned_udp_mux.lock().unwrap().take() {
                mux.stop();
            } else {
                tracing::info!("[DtlsOpenSsl:::stop] no owned mux");
            }
            tracing::debug!("[DtlsOpenSsl:::stop] done");
            Ok(())
        }

        fn send(&self, to: &NetworkEndpoint, data: &[u8]) -> Result<()> {
            let _guard = self.span.enter();
            // A speculative direct attempt may carry a shorter deadline (issue #501).
            let connect_deadline = to.connect_deadline().unwrap_or(CONNECT_DEADLINE);
            // We require a running UDP mux to perform client handshake and writes
            let mux = self
                .client_mux
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| "client mux not started".to_string())?;

            tracing::info!(
                "[DtlsOpenSsl:::send] {:?} -> {} ({} bytes)",
                mux.local_addr(),
                to,
                data.len()
            );
            // Validate destination key: allow either direct inet address or relay channel+address
            let endpoint: &NetworkEndpoint = if to.inet_socket_address().is_some()
                || (to.relay_channel().is_some()
                    && to.relay_address().is_some()
                    && to.relay_id().is_some())
            {
                to
            } else {
                panic!(
                    "DtlsOpenSsl::send: invalid NetworkSourceKey: need inet_socket_address or (relay_channel + relay_address + relay_id)"
                );
            };

            let key_to = to.get_key().expect("direct endpoint key");

            // If there is an existing peer worker for `to`, enqueue directly through channel.
            // `accept_in_progress`: the peer dialled us and that handshake is still running, so its
            // worker only has a placeholder writer (issue #288). `connect_in_progress`: another
            // send is dialling the peer and its handshake is still running, so the session has no
            // verified id yet (issue #567).
            let idle_limit = self.direct_session_idle_limit();
            let (peer_handle_to_use, accept_in_progress, connect_in_progress, peer_issuer) = {
                let peers = &self.peer_states;
                tracing::info!("[DtlsOpenSsl:::send] Locking peers");
                if let Ok(mut map) = peers.lock() {
                    tracing::info!("[DtlsOpenSsl:::send] locked peers");
                    // A direct session silent past the idle limit may be riding a NAT mapping
                    // that is gone, so the peer would drop what we write into it. Replace it
                    // with a new handshake (issue #483). The new state takes the next generation,
                    // so the old session's read loop no longer owns it and exits.
                    if to.inet_socket_address().is_some()
                        && let Some(ps) = map.get(&key_to)
                        && ps.writer_ready
                        && ps.last_received.elapsed() > idle_limit
                        && let Some(old) = map.remove(&key_to)
                    {
                        tracing::info!(
                            "[DtlsOpenSsl:::send] session to {} silent for {:?} (limit {:?}); starting a new one",
                            to,
                            old.last_received.elapsed(),
                            idle_limit
                        );
                        let next_generation = self.generations.next();
                        close_peer_state(old);
                        map.insert(key_to.clone(), new_peer_state(next_generation));
                    }
                    if let Some(ps) = map.get(&key_to) {
                        (
                            ps.peer_handle.clone(),
                            ps.writer.is_some() && !ps.writer_ready && !ps.is_connecting_peer,
                            ps.is_connecting_peer,
                            ps.issuer.clone(),
                        )
                    } else {
                        (None, false, false, String::new())
                    }
                } else {
                    tracing::error!("[DtlsOpenSsl:::send] peers lock poisoned");
                    (None, false, false, String::new())
                }
            };

            // The peer's inbound handshake is still running: a send through its worker now would hit
            // the placeholder writer and be lost. Wait for that session instead (issue #288).
            if accept_in_progress {
                tracing::debug!(
                    "[DtlsOpenSsl:::send] {} is mid-handshake inbound; waiting for the accepted session",
                    to
                );
                let deadline = std::time::Instant::now() + connect_deadline;
                return self.send_when_session_ready(&key_to, to, data, deadline);
            }

            // Another send's handshake to this peer is still running and the peer must verify as
            // an expected id. Checking that id now would see it empty and close the session,
            // killing the handshake (issue #567); queueing the data instead could write it to the
            // wrong peer once the handshake ends. Wait for the session; its id is checked once it
            // is ready. Without an expected id the data is queued behind the handshake as before.
            if connect_in_progress && self.expected_peer_ids.is_expected(&key_to) {
                tracing::debug!(
                    "[DtlsOpenSsl:::send] {} is mid-handshake outbound; waiting for that session",
                    to
                );
                let deadline = std::time::Instant::now() + connect_deadline;
                return self.send_when_session_ready(&key_to, to, data, deadline);
            }

            if let Some(peer_handle) = peer_handle_to_use {
                if peer_handle.is_healthy() {
                    if let Err(e) = self.expected_peer_ids.check(&key_to, to, &peer_issuer) {
                        self.close_session(&key_to);
                        return Err(e);
                    }
                    tracing::info!(
                        "[DtlsOpenSsl:::send] enqueueing send via existing peer worker for {} ({} bytes)",
                        to,
                        data.len()
                    );
                    if peer_handle.send(PeerCmd::Send(data.to_vec())).is_ok() {
                        return Ok(());
                    }
                }
                // Worker exited after a write failure (network outage) — healthy flag is false.
                // Clear the stale peer state and fall through to create a fresh DTLS connection.
                tracing::warn!(
                    "[DtlsOpenSsl:::send] peer worker unhealthy for {}; dropping stale peer state and reconnecting",
                    to
                );
                if let Ok(mut map) = self.peer_states.lock()
                    && let Some(ps) = map.remove(&key_to)
                {
                    close_peer_state(ps);
                }
            }

            // 3) Otherwise, create a new outbound DTLS connection and persist it for reuse.
            tracing::info!(
                "[DtlsOpenSsl:::send] creating new outbound DTLS connection to {}",
                to
            );
            // Build DTLSv1.2 client connector
            let cert_rejection: CertRejection = Arc::new(Mutex::new(None));
            let connector = self.prepare_client_context(cert_rejection.clone())?;
            let mut ssl = connector
                .configure()
                .map_err(|e| e.to_string())?
                .into_ssl("localhost")
                .map_err(|e| e.to_string())?;
            ssl.set_connect_state();
            set_dtls_mtu(&mut ssl);

            // Create SslStream and publish writer/worker in peer_states BEFORE the handshake.
            let (stream_arc, peer_handle, owner_generation) = {
                let peers = &self.peer_states;
                let mut map = peers
                    .lock()
                    .map_err(|_| "peers lock poisoned".to_string())?;

                let ps = get_or_create_peer_state(&mut map, &key_to);
                // The peer dialled us between our lookup above and here: its accept holds this
                // state. Taking it over would put our client stream on the accept's queue. Use
                // that session instead (issue #288).
                // Likewise another send started dialling it: taking its state over would abandon
                // that handshake. Use the session it is setting up (issue #567).
                if ps.writer.is_some() {
                    drop(map);
                    tracing::debug!(
                        "[DtlsOpenSsl:::send] {} got a session meanwhile; waiting for it",
                        to
                    );
                    return self.send_when_session_ready(
                        &key_to,
                        to,
                        data,
                        std::time::Instant::now() + connect_deadline,
                    );
                }
                let owner_generation = self.generations.next();
                ps.generation = owner_generation;
                let async_q_arc = ps.async_queue.clone();

                let conn = CommonNetworkMuxConn {
                    mux: mux.clone(),
                    peer: endpoint.clone(),
                    async_queue: async_q_arc.clone(),
                    read_remainder: Vec::new(),
                };
                let stream = TokioSslStream::new(ssl, conn).map_err(|e| e.to_string())?;
                let s_arc = Arc::new(Mutex::new(stream));
                let writer =
                    PeerWriter::from_direct(self.dtls_async_runtime.clone(), s_arc.clone());
                let worker_writer = writer.clone();
                let peer_label = format!("send-{}", key_to);
                let key_to2 = key_to.clone();
                let peer_handle = spawn_peer_worker(
                    &peer_label,
                    &self.handle,
                    move |cmd| match cmd {
                        PeerCmd::Send(payload) => {
                            tracing::debug!(
                                "[DtlsOpenSsl:::send] PeerCmd::Send to worker for {}: {} bytes, locking writer",
                                key_to2,
                                payload.len()
                            );
                            if let Err(err) = worker_writer.send(&payload) {
                                tracing::warn!(
                                    "[DtlsOpenSsl:::send] peer worker write failed: {}; stopping worker to trigger reconnect",
                                    err
                                );
                                return false;
                            }
                            tracing::debug!(
                                "[DtlsOpenSsl:::send] PeerCmd::Send to worker for {}: done",
                                key_to2
                            );
                            true
                        }
                        PeerCmd::Stop => false,
                    },
                )?;

                tracing::debug!(
                    "[DtlsOpenSsl:::send] on {:?}, initialize/update peer state with stream and is_connecting_peer=true for {}",
                    mux.local_addr(),
                    to
                );
                ps.writer = Some(writer);
                ps.issuer.clear();
                ps.peer_handle = Some(peer_handle.clone());
                ps.is_connecting_peer = true;
                ps.handshake_logged = false;
                tracing::debug!(
                    "[DtlsOpenSsl:::send] assigned generation {} for {}",
                    owner_generation,
                    to
                );

                (s_arc, peer_handle, owner_generation)
            };

            let mut stream = stream_arc
                .lock()
                .map_err(|_| "newly created stream lock poisoned".to_string())?;

            tracing::info!(
                "[DtlsOpenSsl:::send] starting DTLS connect/handshake to {} with {:?} deadline",
                to,
                connect_deadline
            );
            use std::time::Instant;
            let start = Instant::now();
            let runtime = self.dtls_async_runtime.clone();

            // Complete the handshake and verify the server's certificate before any application
            // data is written, so a peer that fails verification never receives it.
            let peer_cert_handler = *self.handle_peer_certificate.lock().unwrap();
            let mut verified_id: Option<String> = None;
            let io_result = runtime.block_on(async {
                tokio::time::timeout(connect_deadline, async {
                    let mut retransmit = DtlsRetransmitTimer::new();
                    std::future::poll_fn(|cx| {
                        let polled = Pin::new(&mut *stream).poll_do_handshake(cx);
                        // Once the peer state is closed (a connect yielded to the peer's inbound
                        // one, issue #288) writes fail with NotConnected, which OpenSSL retries,
                        // so the handshake would wait out the deadline. End it instead.
                        if polled.is_pending() && stream.get_ref().async_queue.is_closed() {
                            return Poll::Ready(Err("dtls peer state closed".to_string()));
                        }
                        // A lost flight is sent again when its timer is due (issue #647).
                        if polled.is_pending() {
                            retransmit.arm(stream.ssl(), cx);
                            repoll_if_queued(&stream.get_ref().async_queue, cx);
                        }
                        polled.map_err(|e| e.to_string())
                    })
                    .await?;
                    if let Some(h) = peer_cert_handler {
                        verified_id = verify_server_peer_certificate(stream.ssl(), h, to)?;
                    }
                    self.expected_peer_ids.check(
                        &key_to,
                        to,
                        verified_id.as_deref().unwrap_or_default(),
                    )?;
                    stream.write_all(data).await.map_err(|e| e.to_string())
                })
                .await
            });

            match io_result {
                Ok(Ok(())) => {
                    let ms = start.elapsed().as_millis();
                    let ssl = stream.ssl();
                    let selected = ssl
                        .current_cipher()
                        .map(|c| c.name().to_string())
                        .unwrap_or_else(|| "none".to_string());
                    let our_ciphers =
                        "DEFAULT:!aNULL:!eNULL:!LOW:!EXPORT:!MD5:!SDK:!ADH:!DSS:!PSK:!SRP:!RC4";
                    let protocol = crate::dtls::dtls13::negotiated_protocol(ssl);
                    if let Ok(mut m) = self.peer_states.lock()
                        && let Some(ps) = m.get_mut(&key_to)
                    {
                        if ps.generation != owner_generation {
                            tracing::debug!(
                                "[DtlsOpenSsl:::send] skip handshake_logged update for {} due to generation mismatch (owner={}, current={})",
                                to,
                                owner_generation,
                                ps.generation
                            );
                        } else {
                            ps.handshake_logged = true;
                            // Record the suite on the dialling side too, as `accept` does, so a
                            // sender can report what protected its message (issue #292).
                            ps.cipher_suite = Some(selected.clone());
                            ps.protocol = Some(protocol.clone());
                        }
                    }
                    tracing::info!(
                        "[DTLS][handshake {}] completed (client). version={} group={} Selected: {}. Our available: {}",
                        to,
                        protocol.version,
                        protocol.group,
                        selected,
                        our_ciphers
                    );
                    tracing::info!(
                        "[DtlsOpenSsl:::send] first packet sent and handshake completed to {} in {}ms",
                        to,
                        ms
                    );
                }
                Ok(Err(err)) => {
                    if let Ok(mut m) = self.peer_states.lock() {
                        tracing::debug!(
                            "[DtlsOpenSsl:::send] removing peer state for {} (write failure, owner generation={})",
                            to,
                            owner_generation
                        );
                        if let Some(peer_state) =
                            take_peer_state_if_owner(&mut m, &key_to, owner_generation)
                        {
                            close_peer_state(peer_state);
                        } else {
                            tracing::debug!(
                                "[DtlsOpenSsl:::send] skip write-failure cleanup for {} due to generation mismatch",
                                to
                            );
                        }
                    }
                    // Simultaneous connect (issue #288): if we yielded this connect to the peer's
                    // inbound one, deliver the data over that session once it is ready.
                    let deadline = start + connect_deadline;
                    if let Some(result) = self.send_over_taken_over_session(
                        &key_to,
                        to,
                        owner_generation,
                        data,
                        deadline,
                    ) {
                        return result;
                    }
                    // Name the check that rejected the server's certificate, if one did.
                    let rejected = cert_rejection
                        .lock()
                        .ok()
                        .and_then(|g| g.clone())
                        .map(|r| format!(" (server certificate rejected: {r})"))
                        .unwrap_or_default();
                    tracing::warn!(
                        "[DtlsOpenSsl:::send] connect/write FAILURE to {}: {}{}",
                        to,
                        err,
                        rejected
                    );
                    return Err(format!("dtls client write failed: {}{}", err, rejected));
                }
                Err(_) => {
                    if let Ok(mut m) = self.peer_states.lock() {
                        tracing::debug!(
                            "[DtlsOpenSsl:::send] removing peer state for {} (timeout, owner generation={})",
                            to,
                            owner_generation
                        );
                        if let Some(peer_state) =
                            take_peer_state_if_owner(&mut m, &key_to, owner_generation)
                        {
                            close_peer_state(peer_state);
                        } else {
                            tracing::debug!(
                                "[DtlsOpenSsl:::send] skip timeout cleanup for {} due to generation mismatch",
                                to
                            );
                        }
                    }
                    // An unreachable peer is an expected condition; the caller reports the failure
                    // (issue #278).
                    tracing::debug!(
                        "[DtlsOpenSsl:::send] connect/write timeout to {} after {}ms",
                        to,
                        start.elapsed().as_millis()
                    );
                    return Err("dtls client connect timeout".to_string());
                }
            }
            // Connected new DTLS stream
            tracing::info!("[DtlsOpenSsl:::send] connected new DTLS stream to {}", to);
            #[allow(unused)]
            {}

            // Notify observers that a fresh outbound session was established, so the
            // relay listener registration can be refreshed immediately on reconnect
            // rather than waiting for the next periodic tick (issue #50). Clone the
            // handler out before invoking so we never hold the lock across the
            // callback. This is deliberately side-effect-free w.r.t. reliable state
            // (it is not the session-generation/ACK-reset hook).
            let on_outbound = self.handle_new_outbound_session.lock().unwrap().clone();
            if let Some(handler) = on_outbound {
                handler(to);
            }

            // Record the id verified before the first write.
            if let Some(id) = verified_id {
                let _ = self.peer_states.lock().map(|mut m| {
                    if let Some(ps) = m.get_mut(&key_to)
                        && ps.generation == owner_generation
                    {
                        ps.issuer = id;
                    }
                });
            }

            // Release the guard.  Before we can split the stream we must drop all
            // other clones of `stream_arc` — the `PeerWriter::Direct` variant (held by
            // both `ps.writer` and the peer-worker closure via `worker_writer`) still
            // references it.  Switching to a temporary dead channel first drops those
            // references atomically through the shared `Arc<Mutex<PeerWriterKind>>`.
            drop(stream);
            if let Ok(m) = self.peer_states.lock()
                && let Some(ps) = m.get(&key_to)
                && let Some(w) = &ps.writer
            {
                let (dead_tx, _dead_rx) = mpsc::channel::<Vec<u8>>();
                let _ = w.switch_to_channel(dead_tx);
            }

            // Take sole ownership of `stream_arc` to split it. `PeerWriter::send` clones the stream
            // Arc out of its mutex before writing, so the peer worker can hold a brief extra
            // reference during an in-flight write; a single `try_unwrap` then spuriously fails.
            // Retry to let that reference drop (issue #85). If it still cannot be taken, restore a
            // working Direct writer (undoing the dead-channel switch above) and return a retryable
            // error — never leave the peer on the dead channel, or every later write fails and
            // forces a reconnect.
            let inner_stream = match crate::util::arc_retry::try_unwrap_arc_with_retries(
                stream_arc,
                STREAM_SPLIT_MAX_ATTEMPTS,
                STREAM_SPLIT_RETRY_DELAY,
            ) {
                Ok(mutex) => mutex
                    .into_inner()
                    .map_err(|_| "stream mutex poisoned".to_string())?,
                Err(returned) => {
                    if let Ok(m) = self.peer_states.lock()
                        && let Some(ps) = m.get(&key_to)
                        && let Some(w) = &ps.writer
                    {
                        let _ = w.switch_to_direct(self.dtls_async_runtime.clone(), returned);
                    }
                    return Err(
                        "could not split stream: peer worker still writing after retries; kept direct writer, will retry"
                            .to_string(),
                    );
                }
            };
            let (read_half, write_half) = tokio::io::split(inner_stream);

            // Spawn a dedicated writer thread that owns the write half exclusively — no mutex needed.
            let writer_tx = spawn_stream_writer_task_split(
                self.dtls_async_runtime.clone(),
                write_half,
                format!("send-{}", key_to),
            )?;

            // Switch the PeerWriter to the real channel (replacing the temporary dead channel).
            if let Ok(mut m) = self.peer_states.lock()
                && let Some(ps) = m.get_mut(&key_to)
            {
                if ps.generation != owner_generation {
                    tracing::debug!(
                        "[DtlsOpenSsl:::send] skip writer channel install for {} due to generation mismatch (owner={}, current={})",
                        to,
                        owner_generation,
                        ps.generation
                    );
                } else if let Some(w) = &ps.writer {
                    let _ = w.switch_to_channel(writer_tx.clone());
                }
            }

            // Also install/update the writer for this peer in the unified peer_states map.
            {
                let peers = &self.peer_states;
                let _ = peers.lock().map(|mut m| {
                    if let Some(ps) = m.get_mut(&key_to) {
                        if ps.generation == owner_generation {
                            tracing::debug!("[DtlsOpenSsl:::send] change is_connecting_peer to false for {} (post-connect update)", to);
                            ps.peer_handle = Some(peer_handle.clone());
                            ps.is_connecting_peer = false;
                            ps.handshake_logged = true;
                            ps.writer_ready = true;
                            ps.last_received = std::time::Instant::now();
                        } else {
                            tracing::debug!(
                                "[DtlsOpenSsl:::send] skip post-connect state update for {} due to generation mismatch (owner={}, current={})",
                                to,
                                owner_generation,
                                ps.generation
                            );
                        }
                    }
                });
            }

            // Spawn a background reader loop owning the read half exclusively — no mutex contention.
            {
                let handle_message2 = self.handle_message.lock().unwrap().clone();
                let peer_cert_handler2 = *self.handle_peer_certificate.lock().unwrap();
                let from2: NetworkEndpoint = endpoint.clone();
                let peers2: PeerStates = self.peer_states.clone();
                let handle = std::thread::spawn(move || {
                    run_read_loop_split(
                        read_half,
                        runtime,
                        &from2,
                        peers2.clone(),
                        ReadLoopHandlers {
                            handle_message: handle_message2.clone(),
                            peer_cert_handler: peer_cert_handler2,
                        },
                        owner_generation,
                        "::send",
                    );
                });
                register_reader_thread(&self.reader_threads, handle);
            }
            Ok(())
        }

        fn get_handle_message(&self) -> Option<HandleMessage> {
            self.handle_message.lock().unwrap().clone()
        }
        fn set_handle_message(&self, handler: Option<HandleMessage>) {
            *self.handle_message.lock().unwrap() = handler;
        }
        fn with_handle_message(self, handler: HandleMessage) -> Self {
            *self.handle_message.lock().unwrap() = Some(handler);
            self
        }

        fn set_handle_new_session(&self, handler: Option<HandleNewSession>) {
            *self.handle_new_session.lock().unwrap() = handler;
        }

        fn set_handle_new_outbound_session(&self, handler: Option<HandleNewSession>) {
            *self.handle_new_outbound_session.lock().unwrap() = handler;
        }

        fn get_handle_peer_certificate(&self) -> Option<HandlePeerCertificate> {
            *self.handle_peer_certificate.lock().unwrap()
        }
        fn set_public_endpoint(&self, family: crate::stun::AddrFamily, addr: Option<SocketAddr>) {
            if let Ok(mut g) = self.public_endpoint.lock() {
                g.set(family, addr);
            }
        }
        fn set_handle_peer_certificate(&self, handler: Option<HandlePeerCertificate>) {
            *self.handle_peer_certificate.lock().unwrap() = handler;
        }
        fn with_handle_peer_certificate(self, handler: HandlePeerCertificate) -> Self {
            *self.handle_peer_certificate.lock().unwrap() = Some(handler);
            self
        }

        fn get_ca_cert(&self) -> Option<&[u8]> {
            self.ca_cert.get().map(|v| v.as_slice())
        }
        fn set_ca_cert(&self, pem: Option<Vec<u8>>) {
            set_once_cert(&self.ca_cert, pem, "ca_cert");
        }
        fn with_ca_cert(self, pem: Vec<u8>) -> Self {
            let _ = self.ca_cert.set(pem);
            self
        }

        fn get_client_cert(&self) -> Option<&[u8]> {
            self.client_cert.get().map(|v| v.as_slice())
        }
        fn set_client_cert(&self, pem: Option<Vec<u8>>) {
            set_once_cert(&self.client_cert, pem, "client_cert");
        }
        fn with_client_cert(self, pem: Vec<u8>) -> Self {
            let _ = self.client_cert.set(pem);
            self
        }

        fn get_client_private_key(&self) -> Option<&[u8]> {
            self.client_private_key.get().map(|v| v.as_slice())
        }
        fn set_client_private_key(&self, pem: Option<Vec<u8>>) {
            set_once_cert(&self.client_private_key, pem, "client_private_key");
        }
        fn with_client_private_key(self, pem: Vec<u8>) -> Self {
            let _ = self.client_private_key.set(pem);
            self
        }

        fn get_server_signing_cert(&self) -> Option<&[u8]> {
            self.server_signing_cert.get().map(|v| v.as_slice())
        }
        fn set_server_signing_cert(&self, pem: Option<Vec<u8>>) {
            set_once_cert(&self.server_signing_cert, pem, "server_signing_cert");
        }
        fn with_server_signing_cert(self, pem: Vec<u8>) -> Self {
            let _ = self.server_signing_cert.set(pem);
            self
        }

        fn get_server_signing_private_key(&self) -> Option<&[u8]> {
            self.server_signing_private_key.get().map(|v| v.as_slice())
        }
        fn set_server_signing_private_key(&self, pem: Option<Vec<u8>>) {
            set_once_cert(
                &self.server_signing_private_key,
                pem,
                "server_signing_private_key",
            );
        }
        fn with_server_signing_private_key(self, pem: Vec<u8>) -> Self {
            let _ = self.server_signing_private_key.set(pem);
            self
        }

        // Toggle application-layer-only verification mode
        fn set_app_layer_only_verification(&self, enabled: bool) {
            if self.dangerous_debug() {
                self.app_layer_only_verification
                    .store(enabled, std::sync::atomic::Ordering::SeqCst);
            } else if enabled {
                tracing::error!(
                    "[DtlsOpenSsl] Attempted to enable app-layer-only verification without dangerous_debug; ignoring"
                );
            }
        }

        fn with_app_layer_only_verification(self, enabled: bool) -> Self {
            self.set_app_layer_only_verification(enabled);
            self
        }

        fn set_dangerous_debug(&self, enabled: bool) {
            if enabled {
                tracing::error!(
                    "[DtlsOpenSsl][set_dangerous_debug] DANGEROUS DEBUG MODE ENABLED - SECURITY IS COMPROMISED"
                );
            }
            self.dangerous_debug
                .store(enabled, std::sync::atomic::Ordering::SeqCst);
        }

        fn with_dangerous_debug(self, enabled: bool) -> Self {
            self.set_dangerous_debug(enabled);
            self
        }

        fn set_null_encryption(&self, enabled: bool) {
            if self.dangerous_debug() {
                self.null_encryption
                    .store(enabled, std::sync::atomic::Ordering::SeqCst);
            } else if enabled {
                tracing::error!(
                    "[DtlsOpenSsl] Attempted to enable null encryption without dangerous_debug; ignoring"
                );
            }
        }

        fn with_null_encryption(self, enabled: bool) -> Self {
            self.set_null_encryption(enabled);
            self
        }

        fn expect_peer_id(&self, endpoint: &NetworkEndpoint, id: &str) {
            self.expected_peer_ids.expect(endpoint, id);
        }

        fn get_cipher_suite(&self, endpoint: &NetworkEndpoint) -> Option<String> {
            let key = endpoint.get_key()?;
            match self.peer_states.lock() {
                Ok(m) => m.get(&key).and_then(|ps| ps.cipher_suite.clone()),
                Err(_) => None,
            }
        }

        fn get_negotiated_protocol(
            &self,
            endpoint: &NetworkEndpoint,
        ) -> Option<crate::dtls::dtls13::NegotiatedProtocol> {
            self.negotiated_protocol(endpoint)
        }

        fn forget_peers(&self) {
            let _guard = self.span.enter();
            tracing::info!("[DtlsOpenSsl:::forget_peers] clearing all peer states");
            if let Ok(mut map) = self.peer_states.lock() {
                for (_, ps) in map.drain() {
                    close_peer_state(ps);
                }
            }
        }

        fn forget_peer(&self, endpoint: &NetworkEndpoint) {
            let _guard = self.span.enter();
            let Some(key) = endpoint.get_key() else {
                tracing::warn!(
                    "[DtlsOpenSsl:::forget_peer] endpoint has no key; nothing to forget: {}",
                    endpoint
                );
                return;
            };
            tracing::info!(
                "[DtlsOpenSsl:::forget_peer] clearing peer state for {}",
                endpoint
            );
            if let Ok(mut map) = self.peer_states.lock()
                && let Some(ps) = map.remove(&key)
            {
                close_peer_state(ps);
            }
        }
    }
}
