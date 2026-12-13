use crate::api::types::{BingleMessage, MailboxCheckStage};

/// Callback interface for incoming messages.
///
/// Implement this trait on the React Native / TypeScript side to receive
/// messages as they arrive. Register via `set_message_callback`.
#[uniffi::export(callback_interface)]
pub trait MessageCallback: Send + Sync {
    /// Called when a message is received.
    ///
    /// Parameters:
    /// - sender_id: the Algorand address of the sender
    /// - sender_handle: the handle of the sender
    /// - message: the received message
    fn on_message(&self, sender_id: String, sender_handle: String, message: BingleMessage);
}

/// Callback interface for log output.
///
/// Implement this trait on the React Native / TypeScript side to receive
/// log messages. Register via `set_log_callback`.
#[uniffi::export(callback_interface)]
pub trait LogCallback: Send + Sync {
    /// Called for each log message.
    ///
    /// Parameters:
    /// - timestamp: milliseconds since Unix epoch
    /// - level: log level string (TRACE, DEBUG, INFO, WARN, ERROR)
    /// - message: the log message text
    fn on_log(&self, timestamp: i64, level: String, message: String);
}

/// Callback interface asking the host to start iOS push registration.
///
/// The APNs device token can only be obtained from the platform (UIKit delivers it to the
/// AppDelegate), so Rust cannot request it directly. When [`request_push_registration`] is called,
/// Rust invokes this callback and the host's thin Swift bridge performs the actual platform calls
/// (`requestAuthorization` + `registerForRemoteNotifications`). The resulting raw token is handed
/// back via [`register_apns_token`]; there is no logic in the bridge.
///
/// Register via `set_push_registration_callback`.
#[uniffi::export(callback_interface)]
pub trait PushRegistrationCallback: Send + Sync {
    /// Called when the host should ask iOS for an APNs device token (permission prompt + register).
    fn on_request_registration(&self);
}

/// Callback interface for listening state changes.
///
/// Implement this trait on the React Native / TypeScript side to receive
/// notifications when the engine starts or stops listening.
/// Register via `set_listening_callback`.
#[uniffi::export(callback_interface)]
pub trait ListeningCallback: Send + Sync {
    /// Called when the listening state changes.
    ///
    /// Parameters:
    /// - listening: true when the engine is listening, false when it stops
    /// - nat_type: the detected IPv4 NAT type as a string
    ///   ("Unknown", "NoConnection", "Symmetric", "Restricted", "FullCone"); "Unknown" while not
    ///   listening
    /// - nat_type_v6: the IPv6 reachability as a string
    ///   ("Unknown", "None", "NoConnection", "OpenFirewalled", "Open"), classified independently of
    ///   IPv4 (issue #498). An IPv6-only change is reported with `listening` unchanged.
    /// - ip_family_in_use: the families the node can be reached over now, as a string
    ///   ("None", "V4", "V6", "Both"; issue #601). A change is reported with `listening` unchanged.
    /// - ipv4_via_nat64: true while IPv4 traffic to the home relay goes through NAT64.
    fn on_listening(
        &self,
        listening: bool,
        nat_type: String,
        nat_type_v6: String,
        ip_family_in_use: String,
        ipv4_via_nat64: bool,
    );
}

/// Callback interface for finished Mailbox checks (issue #358).
///
/// Implement this trait on the React Native / TypeScript side to learn when a store-and-forward
/// Mailbox check has finished, for example to clear a "checking for messages" indicator when
/// nothing arrived, and to follow its progress. Register via `set_mailbox_check_callback`.
#[uniffi::export(callback_interface)]
pub trait MailboxCheckCallback: Send + Sync {
    /// Called after each Mailbox poll that reached the node and read it until it was empty.
    ///
    /// Parameters:
    /// - read: the number of new messages read by this check (0 when there were none); each one
    ///   has already been passed to the message callback, as it was read
    fn on_mailbox_checked(&self, read: u32);

    /// Called as a Mailbox check progresses (bingle_rust #447): when it starts connecting to the
    /// node, before each read, and when the node could not be reached. Each message read is passed
    /// to the message callback as soon as it is read, before the check finishes.
    ///
    /// Parameters:
    /// - stage: how far the check has got
    /// - read: the number of new messages read so far by this check
    /// - retry_in_secs: for [`MailboxCheckStage::Unreachable`], how long until the check is retried;
    ///   `None` for the other stages
    fn on_mailbox_progress(&self, stage: MailboxCheckStage, read: u32, retry_in_secs: Option<u32>);
}
