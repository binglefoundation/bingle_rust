//! The `logclient` subcommand (epic #63, issue #64): run as a registered account and hand every
//! inbound text message to a [`MessageSink`], for a mailer to forward.
//!
//! `logclient` is `chat` without the REPL. It takes the same connection flags and `--state_file`
//! bridge, receives through the same paths (the engine's `on_message` callback into
//! [`accept_message`], and the store-and-forward Mailbox poll), and so inherits their filtering:
//! protocol messages, blocked senders and second copies of a message are dropped before the sink
//! sees them. It never sends, so the chat flags that only affect sending or the prompt are refused.
//!
//! With `--maildir <dir> --from <address>` each message is written into a Maildir as an email
//! (issue #65, see [`crate::maildir`]); otherwise it is written to stdout as a JSON line.
//!
//! With `--spam-limit <n>` at most `n` messages a UTC day from each sender are handed on (issue #66,
//! see [`crate::spam_limit`]); the rest are dropped and logged.
//!
//! **Keep only the id once handed on** (issue #724). Once the sink has a message, or the spam limit
//! has dropped it, `logclient` removes it from the state file's history and keeps only its id, the
//! time and a copy key in the [`DeliveredLog`], so a second copy is still dropped without the text
//! being kept. A message the sink couldn't take stays in the history, text and all, and is handed on
//! again after the next message the sink takes. On the first start after upgrading, the history
//! already in the state file is moved into the [`DeliveredLog`] the same way.
//!
//! **Hand on, then save.** A message is handed to the sink *before* the state file is saved, so a
//! crash can never leave a message in the saved history that the sink did not get, or record it as
//! handed on when the sink did not get it: the sink side is at-least-once. The save that records a
//! message as handed on is the one that removes its text. (The real-time sender and the Mailbox both
//! treat a message as delivered once this client has it in memory, so a crash before the sink
//! writes it still loses it; that window is the time between receipt and the sink's write.)
//!
//! The engine wiring and process exit live in `main.rs`; this module holds the pure parts so they can
//! be unit tested from the test tree.

use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use bingle_local::api::bingle_local_api::Message;
use bingle_local::api::bingle_local_api_impl::APP_RECORD_VALUE_MAX;
use serde_json::{Value, json};

use crate::chat::{ChatArgs, StoreForwardMode, parse_chat_args};
use crate::chat_receive::accept_message;
use crate::chat_state::ChatState;
use crate::delivered_log::{DELIVERED_RECORD, DeliveredLog};
use crate::maildir::{Maildir, format_email, validate_from_address};
use crate::spam_limit::{Admission, Clock, SPAM_LIMIT_RECORD, SpamLimiter, SystemClock};

/// Chat flags `logclient` refuses: they only affect sending or the interactive prompt, so accepting
/// them would suggest they do something.
const REFUSED_CHAT_FLAGS: [&str; 6] = [
    "--to",
    "--to-id",
    "--no-retries",
    "--no-retry",
    "--notify",
    "--plain",
];

/// Parsed arguments for `bingle_cli logclient`.
#[derive(Debug)]
pub struct LogClientArgs {
    /// The connection, state-file and receive options, in the form the shared `chat` startup takes.
    /// `to`/`to_id` are always `None`, and `state_file` is always `Some`.
    pub chat: ChatArgs,
    /// `--maildir <dir>`: write each message into this Maildir as an email. Set exactly when
    /// [`from`](LogClientArgs::from) is.
    pub maildir: Option<String>,
    /// `--from <address>`: the SES-verified address the emails are from.
    pub from: Option<String>,
    /// `--spam-limit <n>`: hand on at most `n` messages per sender per UTC day; `None` for no limit.
    pub spam_limit: Option<u32>,
}

/// Parse the arguments following `logclient` into a [`LogClientArgs`].
///
/// `--state_file` is required: it holds the account and the history that drops duplicate copies.
/// `--maildir` and `--from` go together. `--spam-limit` takes a whole number of at least 1.
/// The store-and-forward receive gate is on by default (`--store-forward receive`), since a support
/// inbox must pick up messages held while it was offline; pass `--store-forward none` to turn it off.
/// Returns a human-readable error on any parse or validation failure; callers map it to a usage
/// error (exit 2).
pub fn parse_logclient_args(args: Vec<String>) -> Result<LogClientArgs, String> {
    if let Some(flag) = args
        .iter()
        .find(|a| REFUSED_CHAT_FLAGS.contains(&a.as_str()))
    {
        return Err(format!(
            "{flag} is not supported by logclient, which only receives"
        ));
    }

    let mut maildir: Option<String> = None;
    let mut from: Option<String> = None;
    let mut spam_limit: Option<u32> = None;
    let mut rest: Vec<String> = Vec::with_capacity(args.len());
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--maildir" => maildir = Some(it.next().ok_or("--maildir requires a <dir> value")?),
            "--from" => from = Some(it.next().ok_or("--from requires an <address> value")?),
            "--spam-limit" => {
                let value = it.next().ok_or("--spam-limit requires an <n> value")?;
                match value.parse::<u32>() {
                    Ok(n) if n >= 1 => spam_limit = Some(n),
                    _ => {
                        return Err(format!(
                            "--spam-limit must be a whole number of at least 1, got '{value}'"
                        ));
                    }
                }
            }
            _ => rest.push(arg),
        }
    }
    match (&maildir, &from) {
        (Some(_), None) => return Err("--maildir needs --from <address>".to_string()),
        (None, Some(_)) => return Err("--from is only used with --maildir <dir>".to_string()),
        (Some(_), Some(address)) => validate_from_address(address)?,
        (None, None) => {}
    }

    let mut args = rest;
    if !args.iter().any(|a| a == "--store-forward") {
        args.push("--store-forward".to_string());
        args.push("receive".to_string());
    }

    let chat = parse_chat_args(args)?;
    if chat.state_file.is_none() {
        return Err("--state_file <file> is required".to_string());
    }
    if chat.store_forward == StoreForwardMode::Send || chat.store_forward == StoreForwardMode::Both
    {
        return Err(
            "--store-forward must be receive or none for logclient, which never sends".to_string(),
        );
    }
    Ok(LogClientArgs {
        chat,
        maildir,
        from,
        spam_limit,
    })
}

/// A wait or hold of the client lock at least this long is logged, so a stuck holder shows up in
/// the log (issue #481).
pub const SLOW_LOCK: Duration = Duration::from_secs(1);

/// Lock `mutex`, waiting at most `wait`, for the shutdown path (issue #481): `None` when it is still
/// held then, so shutdown can save without it rather than hang until it is killed. A poisoned lock
/// is taken anyway, since shutdown only needs to save.
pub fn lock_within<T>(mutex: &Mutex<T>, wait: Duration) -> Option<MutexGuard<'_, T>> {
    let deadline = Instant::now() + wait;
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Run `f` on the client under its lock for `what` (the message callback or the Mailbox poller),
/// logging a wait for the lock, or a hold of it, of at least [`SLOW_LOCK`] (issue #481). Returns
/// `None`, logging it, when the lock is poisoned.
pub fn with_client<T, R>(client: &Mutex<T>, what: &str, f: impl FnOnce(&mut T) -> R) -> Option<R> {
    let asked = Instant::now();
    let mut guard = match client.lock() {
        Ok(guard) => guard,
        Err(e) => {
            tracing::error!("logclient: state lock poisoned; {what} dropped: {e}");
            return None;
        }
    };
    let waited = asked.elapsed();
    if waited >= SLOW_LOCK {
        tracing::warn!("logclient: {what} waited {waited:?} for the client lock");
    }
    let held = Instant::now();
    let result = f(&mut guard);
    let held = held.elapsed();
    if held >= SLOW_LOCK {
        tracing::warn!("logclient: {what} held the client lock for {held:?}");
    }
    Some(result)
}

/// How often `logclient` logs a [`Heartbeat`] line while it is listening (issue #487).
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(3600);

/// The hourly heartbeat that shows the gateway is alive (issue #487). The gateway stack's alarm
/// counts [`heartbeat_line`]s in the log and fires when there are none for two hours, which covers
/// a stopped task, a restart loop and a logclient that has lost its relay: a heartbeat is due only
/// while the engine reports it is listening.
///
/// The first heartbeat is due as soon as the client first listens, so a restart shows up at once.
/// After that one is due every `interval`. While not listening none is due; on listening again one
/// is due `interval` after the last, or at once if that has passed, so a connection that drops and
/// comes back often does not log more than one an interval. Time is passed in, so tests drive it.
pub struct Heartbeat {
    interval: Duration,
    listening: bool,
    last_beat: Option<Instant>,
}

impl Heartbeat {
    /// A heartbeat due every `interval` while listening; not listening yet.
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            listening: false,
            last_beat: None,
        }
    }

    /// Record whether the engine is listening.
    pub fn set_listening(&mut self, listening: bool) {
        self.listening = listening;
    }

    /// Whether a heartbeat is due at `now`. When it is, the heartbeat counts as logged at `now`.
    pub fn due(&mut self, now: Instant) -> bool {
        if !self.listening {
            return false;
        }
        let due = match self.last_beat {
            None => true,
            Some(last) => now.saturating_duration_since(last) >= self.interval,
        };
        if due {
            self.last_beat = Some(now);
        }
        due
    }
}

/// The heartbeat log line, with how many messages this session has handed on. The gateway stack's
/// heartbeat metric filter matches its `logclient: heartbeat:` prefix.
pub fn heartbeat_line(delivered: u64) -> String {
    format!("logclient: heartbeat: listening, {delivered} message(s) delivered")
}

/// Where `logclient` hands each received message.
pub trait MessageSink: Send {
    /// Deliver one received message, from the sender with Bingle id `sender_id` when it is known.
    /// An error is logged by the caller, and the message stays in the state-file history to be
    /// handed on again later (issue #724).
    fn deliver(&mut self, message: &Message, sender_id: Option<&str>) -> Result<(), String>;
}

/// A [`MessageSink`] that writes each message as one JSON object per line, flushing after each:
/// `{"id": …, "sender": …, "sender_id": …, "sent_time": …, "text": …}`, where `id` is the stable
/// message id (issue #209), `sender` the sender's handle (or id, when the handle is unknown),
/// `sender_id` its Bingle id (`null` when unknown) and `sent_time` the [`Message::order_time`] in
/// epoch milliseconds.
///
/// JSON keeps a message with line breaks on one line. Used when no Maildir is configured.
pub struct JsonLinesSink<W: Write + Send> {
    out: W,
}

impl<W: Write + Send> JsonLinesSink<W> {
    /// A sink writing to `out`.
    pub fn new(out: W) -> Self {
        Self { out }
    }

    /// The writer, for tests to inspect what was written.
    pub fn into_inner(self) -> W {
        self.out
    }
}

impl<W: Write + Send> MessageSink for JsonLinesSink<W> {
    fn deliver(&mut self, message: &Message, sender_id: Option<&str>) -> Result<(), String> {
        let line = json!({
            "id": message.id,
            "sender": message.sender_handle,
            "sender_id": sender_id,
            "sent_time": message.order_time(),
            "text": message.text,
        });
        writeln!(self.out, "{line}").map_err(|e| e.to_string())?;
        self.out.flush().map_err(|e| e.to_string())
    }
}

/// A [`MessageSink`] that writes each message into a Maildir as an email from a fixed address.
pub struct MaildirSink {
    maildir: Maildir,
    from: String,
}

impl MaildirSink {
    /// A sink writing into the Maildir at `dir` (created if missing), with emails from `from`.
    pub fn open(dir: &Path, from: &str) -> Result<MaildirSink, String> {
        validate_from_address(from)?;
        Ok(MaildirSink {
            maildir: Maildir::open(dir)?,
            from: from.to_string(),
        })
    }
}

impl MessageSink for MaildirSink {
    fn deliver(&mut self, message: &Message, sender_id: Option<&str>) -> Result<(), String> {
        let email = format_email(message, sender_id, &self.from);
        self.maildir.deliver(email.as_bytes()).map(|_| ())
    }
}

/// The receive side of a `logclient` session: the account state, the sink messages go to, the
/// record of what has been handed on and the optional spam limit.
///
/// Shared (behind a mutex) between the engine's `on_message` callback and the Mailbox poller.
pub struct LogClient {
    state: ChatState,
    sink: Box<dyn MessageSink>,
    delivered: u64,
    limiter: Option<SpamLimiter>,
    suppressed: u64,
    /// Whether a failure to store the limiter's counts has been logged, so it is logged once.
    record_error_logged: bool,
    /// The messages handed on or suppressed, kept in place of their text (issue #724).
    delivered_log: DeliveredLog,
    /// The ids of messages the sink couldn't take, still in the history to be handed on again.
    undelivered: Vec<String>,
    /// Where the time for the [`DeliveredLog`] comes from.
    clock: Box<dyn Clock>,
}

impl LogClient {
    /// A client over a ready account's `state`, delivering to `sink`. See
    /// [`with_clock`](LogClient::with_clock).
    pub fn new(state: ChatState, sink: Box<dyn MessageSink>) -> Self {
        Self::with_clock(state, sink, Box::new(SystemClock))
    }

    /// A client over a ready account's `state`, delivering to `sink` and reading the time from
    /// `clock`.
    ///
    /// Reads the [`DeliveredLog`] from the state file. A state file without one was written before
    /// issue #724, or is new: every message in its history is taken as handed on, moved into the
    /// log and removed from the history, and the state file is saved. Otherwise the messages left in
    /// the history are ones the sink couldn't take, to be handed on again.
    pub fn with_clock(state: ChatState, sink: Box<dyn MessageSink>, clock: Box<dyn Clock>) -> Self {
        let (delivered_log, upgrade) = match state.app_record(DELIVERED_RECORD) {
            Ok(Some(record)) => match DeliveredLog::restore(&record) {
                Ok(log) => (log, false),
                Err(e) => {
                    tracing::warn!("logclient: ignoring the stored delivered-message record ({e})");
                    (DeliveredLog::new(), false)
                }
            },
            Ok(None) => (DeliveredLog::new(), true),
            Err(e) => {
                tracing::warn!("logclient: could not read the delivered-message record: {e}");
                (DeliveredLog::new(), false)
            }
        };
        let mut client = Self {
            state,
            sink,
            delivered: 0,
            limiter: None,
            suppressed: 0,
            record_error_logged: false,
            delivered_log,
            undelivered: Vec::new(),
            clock,
        };
        if upgrade {
            client.retire_history();
        } else {
            let own_handle = client.state.opts.handle.clone();
            client.undelivered = client
                .history()
                .into_iter()
                .filter(|m| m.sender_handle != own_handle)
                .map(|m| m.id)
                .collect();
        }
        client
    }

    /// Move every message in the history into the [`DeliveredLog`], timed by when it was stored,
    /// and save: the upgrade from a state file written before issue #724.
    fn retire_history(&mut self) {
        let history = self.history();
        for message in &history {
            self.delivered_log.add(message, message.timestamp);
        }
        let ids: Vec<String> = history.into_iter().map(|m| m.id).collect();
        if let Err(e) = self.state.remove_messages(&ids) {
            tracing::warn!("logclient: could not remove the history's text: {e}");
        }
        if !ids.is_empty() {
            tracing::info!(
                "logclient: removed the text of {} message(s) handed on before this version",
                ids.len()
            );
        }
        self.finish(false);
    }

    /// The history, or empty (logged) when it can't be read.
    fn history(&self) -> Vec<Message> {
        self.state.messages().unwrap_or_else(|e| {
            tracing::warn!("logclient: could not read the history: {e}");
            Vec::new()
        })
    }

    /// Apply `limiter` to every message, starting from the counts kept in the state file by an
    /// earlier run. Unreadable counts are logged and start from zero.
    pub fn with_spam_limit(mut self, mut limiter: SpamLimiter) -> Self {
        match self.state.app_record(SPAM_LIMIT_RECORD) {
            Ok(Some(record)) => {
                if let Err(e) = limiter.restore(&record) {
                    tracing::warn!("logclient: ignoring stored spam-limit counts ({e})");
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("logclient: could not read stored spam-limit counts: {e}"),
        }
        self.limiter = Some(limiter);
        self
    }

    /// The account state.
    pub fn state(&self) -> &ChatState {
        &self.state
    }

    /// How many messages the sink has accepted this session.
    pub fn delivered(&self) -> u64 {
        self.delivered
    }

    /// How many messages the spam limit kept from the sink this session.
    pub fn suppressed(&self) -> u64 {
        self.suppressed
    }

    /// The spam limiter, when `--spam-limit` is set.
    pub fn limiter(&self) -> Option<&SpamLimiter> {
        self.limiter.as_ref()
    }

    /// The record of messages handed on or suppressed (issue #724).
    pub fn delivered_log(&self) -> &DeliveredLog {
        &self.delivered_log
    }

    /// Handle a message from the engine's `on_message` callback: accept it through the `chat`
    /// receive path and, when that takes it as a new text message, deliver it, then save the state
    /// file. Returns whether the sink accepted a message.
    pub fn receive(&mut self, sender_id: &str, sender_handle: &str, message: &Value) -> bool {
        let Some(stored) = accept_message(&mut self.state, sender_id, sender_handle, message)
        else {
            return false;
        };
        let delivered = self.deliver(&stored, Some(sender_id));
        self.finish(delivered);
        delivered
    }

    /// Deliver messages read from the Mailbox, which the poll has recorded in memory but not saved,
    /// then save the state file. Returns how many the sink accepted.
    pub fn deliver_polled(&mut self, read: &[Message]) -> usize {
        let mut delivered = 0;
        for message in read {
            // A Mailbox message names its sender by handle; the id is known only for a contact.
            let sender_id = self
                .state
                .resolve_recipient(&message.sender_handle)
                .map(str::to_string);
            if self.deliver(message, sender_id.as_deref()) {
                delivered += 1;
            }
        }
        if !read.is_empty() {
            self.finish(delivered > 0);
        }
        delivered
    }

    /// Save the state file, logging a failure.
    pub fn save(&self) {
        if let Err(e) = self.state.save_state() {
            tracing::warn!("logclient: could not save state: {e}");
        }
    }

    /// End a receive: when the sink took a message, hand on the ones it couldn't take earlier; then
    /// expire old [`DeliveredLog`] entries, store the log and save, so the save that records a
    /// message as handed on is the one that drops its text.
    fn finish(&mut self, sink_took_one: bool) {
        if sink_took_one {
            self.retry_undelivered();
        }
        let now = self.clock.now_millis();
        self.delivered_log.expire(now);
        let trimmed = self.delivered_log.trim_to(APP_RECORD_VALUE_MAX);
        if trimmed > 0 {
            tracing::warn!(
                "logclient: dropped the {trimmed} oldest delivered-message entries to fit the state file's record limit; a copy of one of them would be handed on again"
            );
        }
        if let Err(e) = self
            .state
            .set_app_record(DELIVERED_RECORD, self.delivered_log.record())
        {
            tracing::warn!("logclient: could not store the delivered-message record: {e}");
        }
        self.save();
    }

    /// Hand on the messages the sink couldn't take before, oldest first, stopping at the first it
    /// still can't take. They have passed the spam limit already.
    fn retry_undelivered(&mut self) {
        if self.undelivered.is_empty() {
            return;
        }
        let waiting: Vec<Message> = self
            .history()
            .into_iter()
            .filter(|m| self.undelivered.contains(&m.id))
            .collect();
        // Forget ids no longer in the history.
        self.undelivered
            .retain(|id| waiting.iter().any(|m| &m.id == id));
        for message in waiting {
            let sender_id = self
                .state
                .resolve_recipient(&message.sender_handle)
                .map(str::to_string);
            match self.sink.deliver(&message, sender_id.as_deref()) {
                Ok(()) => {
                    self.delivered += 1;
                    self.undelivered.retain(|id| id != &message.id);
                    self.retire(&message);
                    tracing::info!(
                        "logclient: delivered message {} from {} after an earlier failure",
                        message.id,
                        message.sender_handle
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        "logclient: still could not deliver message {} from {}: {e}",
                        message.id,
                        message.sender_handle
                    );
                    return;
                }
            }
        }
    }

    /// Record `message` in the [`DeliveredLog`] and remove it, text and all, from the history.
    fn retire(&mut self, message: &Message) {
        let now = self.clock.now_millis();
        self.delivered_log.add(message, now);
        self.drop_from_history(message);
    }

    fn drop_from_history(&mut self, message: &Message) {
        if let Err(e) = self
            .state
            .remove_messages(std::slice::from_ref(&message.id))
        {
            tracing::warn!(
                "logclient: could not remove message {} from the history: {e}",
                message.id
            );
        }
    }

    fn deliver(&mut self, message: &Message, sender_id: Option<&str>) -> bool {
        // A copy of a message already handed on, whose text is no longer in the history.
        if self
            .delivered_log
            .holds_copy_of(message, self.clock.now_millis())
        {
            tracing::debug!(
                "logclient: dropping a copy of a message from {} already delivered",
                message.sender_handle
            );
            self.drop_from_history(message);
            return false;
        }
        if !self.admit(message, sender_id) {
            // Suppressed: keep only its id, so its text doesn't stay in the state file.
            self.retire(message);
            return false;
        }
        match self.sink.deliver(message, sender_id) {
            Ok(()) => {
                self.delivered += 1;
                self.retire(message);
                true
            }
            Err(e) => {
                // Kept in the history, to be handed on after the sink next takes a message.
                tracing::error!(
                    "logclient: could not deliver message {} from {}: {e}",
                    message.id,
                    message.sender_handle
                );
                self.undelivered.push(message.id.clone());
                false
            }
        }
    }

    /// Apply the spam limit to `message`, keyed by its sender's id (or handle, when the id isn't
    /// known), and keep the counts in the state for the next save. Returns whether to hand it on.
    fn admit(&mut self, message: &Message, sender_id: Option<&str>) -> bool {
        let Some(limiter) = self.limiter.as_mut() else {
            return true;
        };
        let admission = limiter.admit(sender_id.unwrap_or(&message.sender_handle));
        let record = limiter.record();
        if let Some(record) = record
            && let Err(e) = self.state.set_app_record(SPAM_LIMIT_RECORD, record)
            && !self.record_error_logged
        {
            // The counts still apply in memory; only a restart would reset them.
            tracing::warn!("logclient: could not store spam-limit counts: {e}");
            self.record_error_logged = true;
        }
        match admission {
            Admission::Forward => true,
            Admission::Suppress { log } => {
                if let Some(line) = log {
                    tracing::warn!("logclient: {line}");
                }
                self.suppressed += 1;
                false
            }
        }
    }
}
