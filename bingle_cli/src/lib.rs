//! `bingle_cli` is the command-line client for Bingle: register a handle on Algorand, run a
//! node/relay, and send and receive messages.
//!
//! The supported interface of this crate is the **command line itself** — see `bingle_cli --help`
//! and the developer guide (`DEVELOPER.md`) in the repository. It is not a library API.
//!
//! The binary keeps its command dispatch and process-exiting logic in `main.rs`. This library
//! target exists only so the pure argument parsers can be unit tested from the test tree; its
//! modules are internal and are hidden from this reference.
#![warn(missing_docs)]

#[doc(hidden)]
pub mod account_check;
#[doc(hidden)]
pub mod chat;
#[doc(hidden)]
pub mod chat_console;
#[doc(hidden)]
pub mod chat_poll;
#[doc(hidden)]
pub mod chat_receive;
#[doc(hidden)]
pub mod chat_register;
#[doc(hidden)]
pub mod chat_repl;
#[doc(hidden)]
pub mod chat_send;
#[doc(hidden)]
pub mod chat_state;
#[doc(hidden)]
pub mod checkrelays;
#[doc(hidden)]
pub mod delivered_log;
#[doc(hidden)]
pub mod listening_report;
#[doc(hidden)]
pub mod logclient;
#[doc(hidden)]
pub mod logging;
#[doc(hidden)]
pub mod maildir;
#[doc(hidden)]
pub mod spam_limit;
