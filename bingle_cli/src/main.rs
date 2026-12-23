mod module_version;

use std::fs;
use std::io::Write;
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};

use algo_ops::error::{AlgoError, AlgoErrorKind};
use algo_ops::{AlgoChainConfig, AlgoOps};
use bingle_core::api::bingle_api::{
    BingleApi, BingleApiInternal, BingleError, OnConnectHandler, OnListeningHandler,
    OnMessageHandler,
};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::blockchain::algo_bingle::AlgoBingle;
use bingle_core::blockchain::relay_endpoint_lifecycle::{
    RegisteredEndpoints, RelayEndpointsAtStart, clear_at_shutdown, register_at_start,
};
use bingle_core::engine::BingleAccess;
use bingle_core::util::cli_utils::{
    args_request_auto_migrate, args_static_ip6, parse_start_options_from_args,
};
use bingle_core::util::config_utils::{
    load_config_and_resolve_ids, parse_algos_decimal_to_microalgos, parse_node_file_with_ids,
    resolve_app_asset_ids,
};
use bingle_core::util::logging::{BingleFormatter, HandleLayer, LogMode};
use bingle_core::util::passphrase_source::{resolve_passphrase_args, take_passphrase_env};
use chrono::Utc;
use ed25519_dalek::SigningKey;
use tracing::warn;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::prelude::*;

/// Install the global tracing subscriber from the logging flags in `args` (stripping them), and
/// return the sink its log lines are written through, so a chat session can keep them above its
/// prompt (issue #81).
fn init_logger_from_args(args: &mut Vec<String>) -> bingle_cli::logging::ConsoleLogSink {
    // Parse and strip global logging flags from args, choose the last-specified level if multiple are present
    let mut chosen: Option<LevelFilter> = None;
    let mut chosen_mode: Option<LogMode> = None;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        // Support --log-level <level> and --log-level=<level>
        if a == "--log-level" {
            if i + 1 < args.len() {
                let val = args[i + 1].to_ascii_lowercase();
                let lvl = match val.as_str() {
                    "trace" => LevelFilter::TRACE,
                    "debug" => LevelFilter::DEBUG,
                    "info" => LevelFilter::INFO,
                    "warn" | "warning" => LevelFilter::WARN,
                    "error" => LevelFilter::ERROR,
                    _ => LevelFilter::INFO,
                };
                chosen = Some(lvl);
                // Remove flag and its value
                args.remove(i); // remove "--log-level"
                args.remove(i); // remove value now at same index
                continue; // re-check current index
            } else {
                // No value provided; drop the flag and continue
                args.remove(i);
                continue;
            }
        } else if let Some(rest) = a.strip_prefix("--log-level=") {
            let val = rest.to_ascii_lowercase();
            let lvl = match val.as_str() {
                "trace" => LevelFilter::TRACE,
                "debug" => LevelFilter::DEBUG,
                "info" => LevelFilter::INFO,
                "warn" | "warning" => LevelFilter::WARN,
                "error" => LevelFilter::ERROR,
                _ => LevelFilter::INFO,
            };
            chosen = Some(lvl);
            args.remove(i);
            continue;
        } else if a == "--log-mode" {
            if i + 1 < args.len() {
                let val = args[i + 1].to_ascii_lowercase();
                let mode = match val.as_str() {
                    "plain" => LogMode::Plain,
                    "ansi" => LogMode::ANSI,
                    "aws" => LogMode::AWS,
                    "js" => LogMode::JS,
                    _ => LogMode::Plain,
                };
                chosen_mode = Some(mode);
                args.remove(i);
                args.remove(i);
                continue;
            } else {
                args.remove(i);
                continue;
            }
        } else if let Some(rest) = a.strip_prefix("--log-mode=") {
            let val = rest.to_ascii_lowercase();
            let mode = match val.as_str() {
                "plain" => LogMode::Plain,
                "ansi" => LogMode::ANSI,
                "aws" => LogMode::AWS,
                "js" => LogMode::JS,
                _ => LogMode::Plain,
            };
            chosen_mode = Some(mode);
            args.remove(i);
            continue;
        }

        let matched = match a {
            // `--warn` is a friendly alias for `--log-warn`/`-q`; `--info` for `--log-info`; and
            // `--debug` for `--log-debug`. These are consumed here (stripped from args) so subcommand
            // parsers never see them and every command honours them uniformly.
            "--log-warn" | "--warn" | "-q" => {
                chosen = Some(LevelFilter::WARN);
                true
            }
            "--log-info" | "--info" => {
                chosen = Some(LevelFilter::INFO);
                true
            }
            "--log-debug" | "--debug" | "-v" => {
                chosen = Some(LevelFilter::DEBUG);
                true
            }
            "--log-trace" | "--vv" | "-vv" => {
                chosen = Some(LevelFilter::TRACE);
                true
            }
            _ => false,
        };
        if matched {
            args.remove(i);
        } else {
            i += 1;
        }
    }
    // With all logging flags stripped, the first remaining arg is the subcommand, which decides the
    // default level when the user passed no explicit --log-* flag (see logging::default_log_level:
    // chat and checkrelays default to WARN, everything else to INFO).
    let default_level = bingle_cli::logging::default_log_level(args.first().map(String::as_str));
    let level = chosen.unwrap_or(default_level);
    let mode = chosen_mode.unwrap_or(LogMode::Plain);
    let sink = if bingle_cli::logging::logs_to_stderr(args.first().map(String::as_str)) {
        bingle_cli::logging::ConsoleLogSink::to_stderr()
    } else {
        bingle_cli::logging::ConsoleLogSink::default()
    };
    let fmt_layer = tracing_subscriber::fmt::layer()
        .event_format(BingleFormatter { mode })
        .with_writer(sink.clone());

    // HTTP client stack detail is capped at WARN; RUST_LOG, when set, overrides (issue #402).
    let rust_log = std::env::var("RUST_LOG").ok();
    let filter = bingle_cli::logging::log_filter(level, rust_log.as_deref());

    let subscriber = tracing_subscriber::registry()
        .with(filter)
        .with(HandleLayer)
        .with(fmt_layer);

    let _ = tracing::subscriber::set_global_default(subscriber);
    sink
}

fn main() {
    // Take BINGLE_PASSPHRASE out of the environment first, so child processes don't inherit it
    // (issue #628).
    // SAFETY: this is the first statement of main, before the logger or any other thread starts,
    // so no other thread can be reading or writing the environment.
    let env_passphrase = unsafe { take_passphrase_env() };
    let mut args: Vec<String> = std::env::args().skip(1).collect();

    // Version is informational and must print cleanly to stdout regardless of any --log-level
    // filtering, so handle it before the logger is initialized and consumes no other args.
    if args.iter().any(|a| a == "-V" || a == "--version") {
        print_version_and_exit();
    }

    // Top-level help (no subcommand yet) is likewise printed cleanly to stdout before the logger
    // starts. A subcommand's own --help (e.g. `run --help`) is handled inside that command.
    if matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
        print_usage_and_exit(0);
    }

    // Initialize logger from global flags and strip them from args (default Info)
    let log_sink = init_logger_from_args(&mut args);

    tracing::info!("Bingle CLI starting. Version: {}", version_string());

    if args.is_empty() {
        print_usage_and_exit(2);
    }

    // Support top-level help appearing after global flags (e.g. `-v --help`)
    if args[0] == "--help" || args[0] == "-h" {
        print_usage_and_exit(0);
    }

    let sub = args.remove(0);
    // Every command sees the phrase as `--passphrase`, whether it came from that flag,
    // --passphrase-file or BINGLE_PASSPHRASE (issue #628).
    let args = match resolve_passphrase_args(args, env_passphrase) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(2);
        }
    };
    match sub.as_str() {
        "run" => cmd_run(args),
        "chat" => cmd_chat(args, log_sink),
        "logclient" => cmd_logclient(args),
        "register" => cmd_register(args),
        "migrate" => cmd_migrate(args),
        "buybingle" => cmd_buybingle(args),
        "sellbingle" => cmd_sellbingle(args),
        "checkrelays" => cmd_checkrelays(args),
        "--help" | "-h" => print_usage_and_exit(0),
        other => {
            warn!("Unknown subcommand: {}", other);
            std::process::exit(2);
        }
    }
}

fn print_usage_and_exit(code: i32) -> ! {
    // One string literal per output line (adjacent literals are concatenated at compile time), so the
    // usage block stays readable in source; each line keeps its trailing `\n` except the last.
    let usage = concat!(
        "Usage: bingle_cli <run|chat|logclient|register|migrate|buybingle|sellbingle|checkrelays> [options]\n",
        "  Common options (for all commands): -h|--help | -V|--version | --log-warn|--warn|-q | --log-info|--info | --log-debug|--debug|-v | --log-trace|--vv|-vv | --log-mode <Plain|ANSI|AWS|JS> | --stun-servers <list> | --stun-servers-file <file>\n",
        "  Note: chat and checkrelays default to WARN-level logs so their output isn't buried under engine tracing; use --info or --debug to see more (or --log-level error for just the result).\n",
        "  Note: wherever a command takes --passphrase <text>, the phrase can instead come from --passphrase-file <path> (add --remove-passphrase-file to delete the file once read) or the BINGLE_PASSPHRASE environment variable; --passphrase takes precedence, then the file. Prefer the file for services: arguments are visible to other processes.\n",
        "  Note: HTTP client detail (h2, hyper, hyper_util, reqwest) is capped at WARN at every level; set RUST_LOG (which overrides the level flags) to see it.\n",
        "  bingle_cli run [--handle <handle>|<handle>] [--passphrase <text>] [--relay] [--static-ip <ip:port>] [--static-ip6 <ipv6-addr>] [--ip-family <auto|v4|v6>] [--reject-legacy-advert-dates] [--no-ipv6-triangle-test] [--no-best-ip-family] [--stun-servers <list>] [--stun-servers-file <file>] [--node-file <file>] [--app-id <id>] [--asset-id <id>] [--sentinel-file <path>] [--print-listening] [--echo] [--auto-migrate] [--log-mode <Plain|ANSI|AWS|JS>]\n",
        "  bingle_cli chat [--handle <handle>|<handle>] [--passphrase <text>] [--to <handle> | --to-id <id>] [--state_file <file>] [--node-file <file>] [--app-id <id>] [--asset-id <id>] [--stun-servers <list>] [--stun-servers-file <file>] [--no-retries] [--store-forward <both|send|receive|none>] [--poll-interval <secs>] [--notify <url>] [--auto-migrate] [--plain] [--info|--debug]\n",
        "  bingle_cli logclient --state_file <file> [--maildir <dir> --from <address>] [--handle <handle>] [--passphrase <text>] [--node-file <file>] [--app-id <id>] [--asset-id <id>] [--stun-servers <list>] [--stun-servers-file <file>] [--store-forward <receive|none>] [--poll-interval <secs>] [--auto-migrate]  (receive messages into a Maildir as emails, or as JSON lines on stdout; logs on stderr)\n",
        "  bingle_cli register --handle <handle> --passphrase <text> --app-id <id> --asset-id <id> --price-units <n> [--node-file <file>] [--stun-servers <list>] [--stun-servers-file <file>] [--log-mode <Plain|ANSI|AWS|JS>]\n",
        "  bingle_cli migrate --passphrase <text> [--node-file <file>] [--app-id <id>] [--asset-id <id>] [--log-mode <Plain|ANSI|AWS|JS>]  (opt-in + migrate local state to the app from a blessed ancestor; handle is copied on-chain)\n",
        "  bingle_cli buybingle [<price_algos>] --passphrase <text> --app-id <id> --asset-id <id> [--node-file <file>] [--stun-servers <list>] [--stun-servers-file <file>] [--log-mode <Plain|ANSI|AWS|JS>]  (omit <price_algos> to pay the on-chain price)\n",
        "  bingle_cli sellbingle <amount_units> <price_algos> --passphrase <text> --app-id <id> --asset-id <id> [--node-file <file>] [--stun-servers <list>] [--stun-servers-file <file>] [--log-mode <Plain|ANSI|AWS|JS>]\n",
        "  bingle_cli checkrelays --passphrase <text> [--node-file <file>] [--app-id <id>] [--asset-id <id>] [--interval-ms <n>] [--auto-migrate] [--stun-servers <list>] [--stun-servers-file <file>] [--log-mode <Plain|ANSI|AWS|JS>]",
    );
    // Help (exit 0) is user-requested output and goes to stdout; a usage error (non-zero) goes to
    // stderr. Both bypass the tracing logger so they are never suppressed by the active log level.
    if code == 0 {
        println!("{usage}");
    } else {
        eprintln!("{usage}");
    }
    std::process::exit(code);
}

/// Compact one-line version summary for the startup log.
fn version_string() -> String {
    let v = module_version::get_version();
    match v.git_sha.as_deref() {
        Some(sha) => format!("{} (git {sha}, built {})", v.version, v.build_timestamp),
        None => format!("{} (built {})", v.version, v.build_timestamp),
    }
}

/// Print version information to stdout and exit successfully. Backs `-V` / `--version`.
fn print_version_and_exit() -> ! {
    let cli = module_version::get_version();
    let core = bingle_core::module_version::get_version();
    println!("bingle_cli {}", cli.version);
    println!("bingle_core {}", core.version);
    if let Some(sha) = cli.git_sha.as_deref() {
        println!("git sha: {sha}");
    }
    println!("built: {}", cli.build_timestamp);
    std::process::exit(0);
}

fn cmd_run(mut args: Vec<String>) {
    // Support subcommand help
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "Usage: bingle_cli run [--handle <handle>|<handle>] [--passphrase <text>] [--relay] [--static-ip <ip:port>] [--static-ip6 <ipv6-addr>] [--ip-family <auto|v4|v6>] [--stun-servers <list>] [--stun-servers-file <file>] [--node-file <file>] [--sentinel-file <path>] [--print-listening] [--echo] [--auto-migrate]"
        );
        std::process::exit(0);
    }

    // Extract and remove optional --sentinel-file <path>, --echo and --print-listening from args
    // before StartOptions parsing
    let mut sentinel_file: Option<String> = None;
    let mut echo_mode = false;
    let mut print_listening = false;
    let mut i = 0usize;
    while i < args.len() {
        if args[i] == "--sentinel-file" {
            if i + 1 >= args.len() {
                warn!("--sentinel-file requires a <path> value");
                std::process::exit(2);
            }
            sentinel_file = Some(args[i + 1].clone());
            // Remove the flag and its value
            args.remove(i); // remove flag
            args.remove(i); // remove value now at same index
            // Do not increment i; continue scanning
            continue;
        }
        if args[i] == "--echo" {
            echo_mode = true;
            args.remove(i);
            continue;
        }
        if args[i] == "--print-listening" {
            print_listening = true;
            args.remove(i);
            continue;
        }
        i += 1;
    }

    // Whether to migrate local state from an ancestor app on startup (see below). Detected from
    // the raw args rather than StartOptions so the flag does not perturb StartOptions constructions.
    let auto_migrate = args_request_auto_migrate(&args);

    // Parse CLI args into StartOptions
    let opts = match parse_start_options_from_args(args.clone()) {
        Ok(o) => o,
        Err(e) => {
            warn!(
                "Error: {}\nUsage: bingle_cli run [--handle <handle>|<handle>] [--passphrase <text>] [--relay] [--static-ip <ip:port>] [--static-ip6 <ipv6-addr>] [--ip-family <auto|v4|v6>] [--stun-servers <list>] [--stun-servers-file <file>] [--node-file <file>] [--sentinel-file <path>] [--print-listening] [--auto-migrate]",
                e
            );
            std::process::exit(2);
        }
    };

    // The relay's IPv6 static endpoint address (issue #500), validated by the parse above. Read from
    // the raw args, like --auto-migrate, so it does not perturb the StartOptions constructions.
    let static_ip6 = match args_static_ip6(&args) {
        Ok(v) => v,
        Err(e) => {
            warn!("Error: {}", e);
            std::process::exit(2);
        }
    };

    // Verify the app we are being started with (resolved from --app-id, --node-file, or the
    // APP_ID env) is still supported before doing anything on-chain. When the creator supersedes
    // an app with a newer one, a stale client must upgrade rather than run against the dead app —
    // its state-changing methods are hard-blocked on-chain anyway (see spec/block_old_app.md).
    let app_id_for_check = opts.app_id.or_else(|| {
        std::env::var("APP_ID")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
    });
    if let Some(app_id) = app_id_for_check {
        let ops = AlgoOps::new_for_algorand(None, None, opts.algo_provider_config.clone());
        let asset_id_for_ctor = opts
            .asset_id
            .or_else(|| opts.algo_provider_config.as_ref().and_then(|c| c.asset_id))
            .unwrap_or(0);
        let bingle = AlgoBingle::new(ops, app_id, asset_id_for_ctor);
        // Read the successor pointer, retrying while the node is unreachable (mirrors the start
        // loop); any other read error is treated as best-effort and lets start proceed.
        let successor = loop {
            match bingle.successor_app(app_id) {
                Ok(s) => break s,
                Err(e) => {
                    if let Some(ae) = e.downcast_ref::<AlgoError>()
                        && ae.kind == AlgoErrorKind::HostUnreachable
                    {
                        tracing::error!("Algorand node unreachable: {}. Retrying in 60s...", ae);
                        std::thread::sleep(Duration::from_secs(60));
                        continue;
                    }
                    warn!(
                        "Could not verify app {} is supported ({}); continuing to start",
                        app_id, e
                    );
                    break None;
                }
            }
        };
        if let AppSupport::Superseded { app_id, successor } =
            resolve_app_support(Some(app_id), successor)
        {
            warn!(
                "App {} has been superseded by app {}; this client is out of date. Please upgrade to the latest Bingle. Refusing to start.",
                app_id, successor
            );
            std::process::exit(1);
        }
    }

    // After the successor check (so we only act on a live app): optionally migrate the account
    // from a blessed ancestor, then refuse to start unless it is registered on the app (#314).
    match (app_id_for_check, opts.algo_passphrase.as_ref()) {
        (Some(app_id), Some(passphrase)) => {
            let ops = AlgoOps::new_for_algorand(
                Some(passphrase.clone()),
                None,
                opts.algo_provider_config.clone(),
            );
            let asset_id_for_ctor = opts
                .asset_id
                .or_else(|| opts.algo_provider_config.as_ref().and_then(|c| c.asset_id))
                .unwrap_or(0);
            ensure_account_ready_or_exit(
                ops,
                app_id,
                asset_id_for_ctor,
                auto_migrate,
                WhenUnregistered::Fail,
                opts.am_relay,
            );
        }
        (_, None) if auto_migrate => {
            warn!("--auto-migrate set but no --passphrase; skipping local migration")
        }
        _ => {}
    }

    // The records this process registered on-chain at startup; used on shutdown to make sure we
    // only clear our own registrations (see resolve_shutdown_action).
    let mut registered_endpoints = RegisteredEndpoints::default();

    // If a static IP was provided, register it (and the --static-ip6 address, if any) on-chain for
    // discovery BEFORE starting the protocol. Both records go in one atomic group (issue #500).
    if let Some(static_addr) = opts.static_ip {
        // Resolve app_id from StartOptions or APP_ID env
        warn!(
            "Registering static IP {} (IPv6 {:?}) for on-chain discovery, opts={}",
            static_addr, static_ip6, opts
        );
        let app_id_opt = opts.app_id.or_else(|| {
            std::env::var("APP_ID")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
        });
        match app_id_opt {
            Some(app_id) => {
                // Require a passphrase to sign the transaction
                if opts.algo_passphrase.is_none() {
                    warn!(
                        "--static-ip was provided but no Algorand passphrase (--passphrase) was set; skipping on-chain register_endpoint"
                    );
                } else {
                    let ops = AlgoOps::new_for_algorand(
                        opts.algo_passphrase.clone(),
                        None,
                        opts.algo_provider_config.clone(),
                    );
                    let asset_id_for_ctor = opts
                        .asset_id
                        .or_else(|| opts.algo_provider_config.as_ref().and_then(|c| c.asset_id))
                        .unwrap_or(0);
                    let bingle = AlgoBingle::new(ops.clone(), app_id, asset_id_for_ctor);

                    let addr_opt = ops.address.clone();
                    let sk_res = ops.private_key_bytes();

                    match (addr_opt, sk_res) {
                        (Some(addr), Ok(sk_bytes)) => {
                            let sk_arr: [u8; 32] =
                                sk_bytes.try_into().expect("Secret key must be 32 bytes");
                            let signing_key = SigningKey::from_bytes(&sk_arr);
                            let unix_secs = u64::try_from(Utc::now().timestamp()).unwrap_or(0);
                            registered_endpoints = register_at_start(
                                &bingle,
                                &RelayEndpointsAtStart {
                                    app_id,
                                    address: &addr,
                                    signing_key: &signing_key,
                                    static_ip: static_addr,
                                    static_ip6,
                                    am_relay: opts.am_relay,
                                    unix_secs,
                                },
                            );
                        }
                        _ => {
                            warn!(
                                "--static-ip was provided but could not derive account from passphrase; skipping on-chain register_endpoint"
                            );
                        }
                    }
                }
            }
            None => {
                warn!(
                    "--static-ip was provided but app_id is missing; set --node-file with app_id or APP_ID env to enable on-chain register_endpoint"
                );
            }
        }
    }

    // Initialize API
    let api = BingleApiImpl::new(&opts);

    // Install handlers (requires mutable access to the Arc contents; CLI owns the only strong ref here)
    {
        let api_for_echo = api.clone();
        api.access(|api_mut| {
            let on_message: Arc<OnMessageHandler> =
                Arc::new(move |sender, sender_handle, message| {
                    tracing::info!(
                        "on_message: sender={} sender_handle={} message={}",
                        sender,
                        sender_handle,
                        bingle_core::util::logging::LogMessage(&message)
                    );
                    if echo_mode {
                        // Check if this is a PlainTextMessage: has "text" field and no non-null "app"/"type"
                        if let Some(text) = message.get("text").and_then(|v| v.as_str()) {
                            let is_plain = message.get("app").is_none_or(|v| v.is_null())
                                && message.get("type").is_none_or(|v| v.is_null());
                            if is_plain {
                                let echo_text = format!("Echo: {}", text);
                                let echo_msg = serde_json::json!({ "text": echo_text });
                                tracing::info!("[echo] Echoing back to {}: {}", sender, echo_msg);
                                let ok = api_for_echo.send_message_to_id(&sender, echo_msg, None);
                                if !matches!(ok, Ok(true)) {
                                    tracing::warn!(
                                        "[echo] Failed to send echo to {}: {:?}",
                                        sender,
                                        ok
                                    );
                                }
                            }
                        }
                    }
                });
            api_mut.set_on_message(Some(on_message));

            let on_connect: Arc<OnConnectHandler> = Arc::new(move |sender, sender_handle| {
                tracing::info!(
                    "on_connect: sender={} sender_handle={}",
                    sender,
                    sender_handle
                );
            });
            api_mut.set_on_connect(Some(on_connect));

            // Optional: install an OnListening handler that manages a sentinel file and/or prints
            // each report as a line on stdout (--print-listening, #709)
            if sentinel_file.is_some() || print_listening {
                let sentinel = sentinel_file.clone();
                let on_listening: Arc<OnListeningHandler> = Arc::new(
                    move |report: &bingle_core::api::bingle_api::ListeningReport| {
                        if print_listening {
                            let mut out = std::io::stdout().lock();
                            let _ = writeln!(
                                out,
                                "{}",
                                bingle_cli::listening_report::listening_report_line(report)
                            );
                            let _ = out.flush();
                        }
                        let Some(p) = sentinel.as_ref() else {
                            return;
                        };
                        if report.listening {
                            match fs::OpenOptions::new()
                                .create(true)
                                .write(true)
                                .truncate(true)
                                .open(p)
                            {
                                Ok(mut f) => {
                                    let _ = writeln!(f, "listening");
                                    tracing::info!("Created sentinel file: {}", p);
                                }
                                Err(e) => {
                                    tracing::warn!("Failed to create sentinel file '{}': {}", p, e);
                                }
                            }
                        } else {
                            match fs::remove_file(p) {
                                Ok(()) => tracing::info!("Removed sentinel file: {}", p),
                                Err(e) => {
                                    tracing::warn!("Failed to remove sentinel file '{}': {}", p, e)
                                }
                            }
                        }
                    },
                );
                api_mut.set_on_listening(Some(on_listening));
            }
        });
    }

    // Start API
    loop {
        let mut start_res = Ok(());
        api.access(|api_mut| {
            start_res = api_mut.start(&opts);
        });

        match start_res {
            Ok(_) => break,
            Err(e) => {
                if let BingleError::Algo(ae) = &e
                    && ae.kind == AlgoErrorKind::HostUnreachable
                {
                    tracing::error!("Algorand node unreachable: {}. Retrying in 60s...", ae);
                    std::thread::sleep(Duration::from_secs(60));
                    continue;
                }
                warn!("Failed to start: {}", e);
                std::process::exit(1);
            }
        }
    }

    // Install Ctrl-C handler
    let (tx, rx) = channel::<()>();
    install_ctrlc_handler(tx);
    tracing::info!("Started. Press Ctrl-C or send SIGTERM to stop.");

    // Wait until Ctrl-C
    let _ = rx.recv();

    tracing::info!("Received shutdown signal. Stopping...");

    // Determine shutdown action and execute if needed
    let app_id_env = std::env::var("APP_ID")
        .ok()
        .and_then(|s| s.parse::<u64>().ok());
    let action = resolve_shutdown_action(&opts, app_id_env);
    match action {
        ShutdownAction::Unregister {
            app_id,
            passphrase,
            algo_provider_config,
            asset_id,
        } => {
            let ops =
                AlgoOps::new_for_algorand(Some(passphrase), None, algo_provider_config.clone());
            let asset_id_for_ctor = asset_id
                .or_else(|| algo_provider_config.as_ref().and_then(|c| c.asset_id))
                .unwrap_or(0);
            let bingle = AlgoBingle::new(ops.clone(), app_id, asset_id_for_ctor);
            // Guard against the redeploy race: a replacement task may already have registered
            // newer records under the same account, so only clear the records this process wrote
            // at startup.
            clear_at_shutdown(
                &bingle,
                app_id,
                ops.address.as_deref(),
                &registered_endpoints,
            );
        }
        ShutdownAction::NoStaticIp => {
            tracing::debug!("[cmd_run] No static IP configured; skipping endpoint unregistration");
        }
        ShutdownAction::NoAppId => {
            tracing::debug!("[cmd_run] No app_id available; skipping endpoint unregistration");
        }
        ShutdownAction::NoPassphrase => {
            tracing::debug!("[cmd_run] No passphrase available; skipping endpoint unregistration");
        }
    }

    // Tell a relay we are leaving so it removes our DDB entry. Best-effort:
    // relies on the transport ACK, and a failure here must not block shutdown.
    match api.ddb_signoff() {
        Ok(()) => tracing::info!("[cmd_run] Sent DDB signoff"),
        Err(e) => tracing::warn!("[cmd_run] DDB signoff failed (continuing shutdown): {}", e),
    }

    // Stop API
    {
        api.access(|api_mut| {
            api_mut.stop();
        });
    }
    tracing::info!("Stopped.");
}

/// `chat` subcommand: parse arguments, bridge the BingleLocal `--state_file`, then run the first-run
/// registration flow (issue #59). A user can chat only from a registered account, reached either by
/// running `bingle_cli register` beforehand or by passing a funded `--passphrase` + `--handle` here;
/// on later runs the saved state file suffices with no credentials. The interactive session loop is
/// a later subtask of the chat epic (#56); this command takes the account to the point of being
/// registered and ready. The pure startup decision lives in `bingle_cli::chat_register` for testing.
fn cmd_chat(args: Vec<String>, log_sink: bingle_cli::logging::ConsoleLogSink) {
    // One string literal per output line (adjacent literals concatenate at compile time) for
    // readability in source; each keeps its trailing `\n` except the last.
    const USAGE: &str = concat!(
        "Usage: bingle_cli chat [--handle <handle>|<handle>] [--passphrase <text>] [--to <handle> | --to-id <id>] [--state_file <file>] [--node-file <file>] [--app-id <id>] [--asset-id <id>] [--stun-servers <list>] [--stun-servers-file <file>] [--no-retries] [--store-forward <both|send|receive|none>] [--poll-interval <secs>] [--notify <url>] [--auto-migrate] [--plain] [--info|--debug]\n",
        "  --plain: no line editing; log lines print straight to the terminal instead of above the prompt.\n",
        "  --store-forward: enable Sidewinder Mailbox store-and-forward. The node is discovered on-chain from the Bingle app id and reached over mutual TLS. both=send+receive, send=post on give-up, receive=poll inbox, none=off (default).\n",
        "  --poll-interval <secs>: with --store-forward receive or both, read the Mailbox on start and then every <secs> seconds (default 20); 0 reads it on start only.\n",
        "  --notify <url>: nudge the bingle_notify gateway at <url> when a direct send gives up.",
    );

    // Subcommand help prints to stdout and exits 0, mirroring the other subcommands.
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        std::process::exit(0);
    }

    let chat_args = match parse_chat_args(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("Error: {e}\n{USAGE}");
            std::process::exit(2);
        }
    };

    let state = prepare_chat_state_or_exit(&chat_args, USAGE);

    // Start the engine and run the interactive REPL (send / receive / switch) until exit.
    let poll_interval = bingle_cli::chat_poll::resolve_poll_interval(chat_args.poll_interval_secs);
    run_chat_session(
        state,
        chat_args.to.clone(),
        chat_args.to_id.clone(),
        !chat_args.no_retries,
        poll_interval,
        ChatOutput {
            plain: chat_args.plain,
            log_sink,
        },
    );
}

/// Bridge the state file and bring the account to a ready (registered, funded) state for `chat` and
/// `logclient`: migrate from an ancestor app if needed (#314), import from `--passphrase` and register
/// with `--handle` on a first run. Exits non-zero with a clear message when the account cannot be made
/// ready; `usage` is printed after a state-file error.
fn prepare_chat_state_or_exit(chat_args: &ChatArgs, usage: &str) -> ChatState {
    // Capture the credentials the user supplied on the *command line* (before the state-file bridge
    // may fill them in from the file). The registration decision distinguishes a CLI-supplied handle
    // (to detect a mismatch with an already-registered one) from one resolved out of the file.
    let cli_handle: Option<String> = Some(chat_args.opts.handle.clone()).filter(|h| !h.is_empty());
    let cli_passphrase: Option<String> = chat_args.opts.algo_passphrase.clone();

    // Bridge the state file: resolves handle/passphrase from the stored keypair and seeds contacts.
    let mut state = match ChatState::from_chat_args(chat_args) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Error: {e}\n{usage}");
            std::process::exit(2);
        }
    };

    // An account registered only on an ancestor app must migrate, not register a fresh handle on
    // this one (#314). An account with nothing anywhere falls through to first-run registration.
    if let Some(app_id) = state.opts.app_id {
        let ops = if state.has_keypair() {
            state.algo_ops().ok()
        } else {
            cli_passphrase.as_ref().map(|p| {
                AlgoOps::new_for_algorand(
                    Some(p.clone()),
                    None,
                    state.opts.algo_provider_config.clone(),
                )
            })
        };
        if let Some(ops) = ops {
            ensure_account_ready_or_exit(
                ops,
                app_id,
                state.opts.asset_id.unwrap_or(0),
                chat_args.auto_migrate,
                WhenUnregistered::Continue,
                false,
            );
        }
    }

    // Ensure the account is registered and funded (exits non-zero with a clear message otherwise).
    run_chat_startup(&mut state, cli_handle.as_deref(), cli_passphrase.as_deref());
    state
}

/// Start the engine, retrying every 60s while the Algorand node is unreachable (mirrors cmd_run).
/// Any other start failure is logged under `label` and exits 1.
fn start_engine_or_exit(api: &Arc<BingleApiImpl>, opts: &StartOptions, label: &str) {
    loop {
        let mut start_res = Ok(());
        api.access(|api_mut| {
            start_res = api_mut.start(opts);
        });
        match start_res {
            Ok(_) => return,
            Err(e) => {
                if let BingleError::Algo(ae) = &e
                    && ae.kind == AlgoErrorKind::HostUnreachable
                {
                    tracing::error!("Algorand node unreachable: {}. Retrying in 60s...", ae);
                    std::thread::sleep(Duration::from_secs(60));
                    continue;
                }
                warn!("{label}: failed to start: {}", e);
                std::process::exit(1);
            }
        }
    }
}

/// Spawn the background store-and-forward receive poller (issue #274): drain this account's Mailbox
/// now and then every `poll_interval` (or only now when it is `None`, issue #473), handing each
/// non-empty batch to `on_read`. Polls run on the shared local store handle, off any session lock,
/// so a poll's network wait (up to 120s) never blocks the caller or shutdown (issue #276). Setting
/// `stop` ends it before its next poll (issue #481): a read takes messages off the node, so none
/// may start once shutdown has begun. A batch already read is still handed to `on_read`.
fn spawn_mailbox_poller(
    local: Arc<BingleApiLocalImpl>,
    state_file: Option<String>,
    poll_interval: Option<Duration>,
    stop: Arc<AtomicBool>,
    on_read: impl Fn(&[Message]) + Send + 'static,
) {
    std::thread::spawn(move || {
        match poll_interval {
            Some(interval) => tracing::info!("mailbox poller started (every {:?})", interval),
            None => tracing::info!("mailbox: reading once on start (--poll-interval 0)"),
        }
        loop {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let read = bingle_cli::chat_poll::poll_shared(&local, state_file.as_deref());
            if !read.is_empty() {
                on_read(&read);
            }
            let Some(interval) = poll_interval else {
                return;
            };
            // Sleep in short steps, so a stop is seen within a second.
            let wake = Instant::now() + interval;
            while Instant::now() < wake {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1).min(wake - Instant::now()));
            }
        }
    });
}

/// How the chat session presents its output (issue #81).
struct ChatOutput {
    /// `--plain`: no line editor, and log lines go straight to the terminal.
    plain: bool,
    /// The log sink, attached to the console when line editing is on.
    log_sink: bingle_cli::logging::ConsoleLogSink,
}

/// How often the shared pending-message sender looks for a message to retry when nothing wakes it.
/// A message is only eligible once its per-message backoff has elapsed, so this is just the
/// scheduler tick, not the retry interval (that is `bingle_local::api::send_retry::RETRY_BACKOFF`).
const RETRY_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// How long the chat REPL waits for the node to reach the listening state before showing the prompt
/// (issue #91). On timeout it proceeds best-effort so the REPL never hangs — outbound messages are
/// still queued and retried by the background worker.
const LISTENING_WAIT_TIMEOUT: Duration = Duration::from_secs(45);

/// Print one line of exit output and flush, so it shows before the process exits.
fn print_flushed(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

/// Start the P2P engine for a ready (registered, funded) account and run the interactive REPL:
/// receive/print/persist incoming messages, and prompt for outgoing ones. Plain input sends to the
/// current recipient (persisted + retried via the pending-message model); `/prefix` switches the
/// recipient (resolved to its canonical handle via `handle_lookup_partial`); `!exit`, Ctrl-D and
/// Ctrl-C exit cleanly through the shared [`SessionShutdown`]. In a terminal, input is line-edited
/// with in-memory session history (issue #336). Mirrors `cmd_run`'s start loop.
///
/// When the store-and-forward receive gate is on, a background poller drains this account's Sidewinder
/// Mailbox on connect and then every `poll_interval` (`None`: only on connect), surfacing messages held while offline (#274).
fn run_chat_session(
    state: ChatState,
    to: Option<String>,
    to_id: Option<String>,
    retries_enabled: bool,
    poll_interval: Option<Duration>,
    output: ChatOutput,
) {
    let opts = state.opts.clone();
    // Shared with the engine callback and the retry worker: all mutate the one ChatState.
    let shared = Arc::new(std::sync::Mutex::new(state));
    let api = BingleApiImpl::new(&opts);
    // Line source and output (issue #336): output from other threads (received messages, send
    // results, connection changes) prints above the prompt and keeps a half-typed line intact.
    let mut console = if output.plain {
        ChatConsole::plain()
    } else {
        ChatConsole::new()
    };
    let out = console.out();
    // With the line editor, log lines print above the prompt too, rather than breaking into the
    // half-typed line (issue #81). Plain output keeps them on stdout as before.
    if console.is_editing() {
        output.log_sink.attach(out.clone());
    }
    // Readiness gate: flipped true by the `on_listening(true, …)` callback once the node is actually
    // listening on the network. The REPL waits on this before showing the prompt so the user cannot
    // send (and lose) a message before there is a return path (issue #91).
    let listening_gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    // Whether the node is listening right now: the shared sender only sends while it is.
    let listening_now = Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Shared background sender (issue #283): the same pending-message sender the React Native client
    // uses. It attempts each queued message as soon as the REPL wakes it, retries transient failures
    // with per-message backoff (unless --no-retries), and hands failed messages to the recipient's
    // Mailbox when the store-and-forward send gate is on. It runs off the REPL thread and off the
    // session lock, so the prompt returns immediately even when the recipient is offline. Outcomes
    // print above the current prompt, which is then redrawn. Started before the receive callback is
    // installed, so hearing from a peer can end its offline window (issue #278); nothing is sent
    // until the node is listening.
    let outbound = match shared.lock() {
        Ok(guard) => guard.outbound_store(),
        Err(_) => {
            warn!("chat: state lock poisoned");
            return;
        }
    };
    // Kept for the exit flush's "finishing N queued messages" line (issue #282).
    let exit_store = outbound.clone();
    let pending_sender = Arc::new({
        let report_out = out.clone();
        let ready_listening = listening_now.clone();
        PendingSender::start(
            Arc::new(outbound),
            Arc::new(ChatDelivery::new(api.clone())),
            PendingSenderOptions {
                tick: RETRY_POLL_INTERVAL,
                retries_enabled,
                ..PendingSenderOptions::new()
            },
            Arc::new(move || ready_listening.load(std::sync::atomic::Ordering::SeqCst)),
            Arc::new(move |report| {
                if let Some(line) = report_line(&report) {
                    report_out.print_line(&line);
                }
            }),
        )
    });

    {
        let shared_for_msg = shared.clone();
        let out_for_msg = out.clone();
        let sender_for_msg = pending_sender.clone();
        let listening_gate_cb = listening_gate.clone();
        let listening_now_cb = listening_now.clone();
        let out_for_listening = out.clone();
        api.access(|api_mut| {
            let on_message: Arc<OnMessageHandler> =
                Arc::new(move |sender, sender_handle, message| {
                    // Hearing from a peer means it is online: end any offline window so the next
                    // send to it is attempted direct (issue #278).
                    sender_for_msg.peer_seen(&sender);
                    if !sender_handle.is_empty() {
                        sender_for_msg.peer_seen(&sender_handle);
                    }
                    let received = {
                        let mut guard = match shared_for_msg.lock() {
                            Ok(g) => g,
                            Err(e) => {
                                tracing::error!("chat: state lock poisoned; dropping message: {e}");
                                return;
                            }
                        };
                        bingle_cli::chat_receive::receive_message(
                            &mut guard,
                            &sender,
                            &sender_handle,
                            &message,
                        )
                    };
                    if let Some(received) = received {
                        // Print above the prompt, keeping a half-typed line intact.
                        out_for_msg
                            .print_line(&format!("{}: {}", received.sender_handle, received.text));
                    }
                });
            api_mut.set_on_message(Some(on_message));

            // Connection/listening status callbacks log at debug, so they are silent at the default
            // WARN level and only surface under `--debug` (or `--info` does not show them). Installed
            // unconditionally — the level filter, not this wiring, decides whether they are seen.
            let on_connect: Arc<OnConnectHandler> = Arc::new(move |sender, sender_handle| {
                tracing::debug!("chat: connected sender={} handle={}", sender, sender_handle);
            });
            api_mut.set_on_connect(Some(on_connect));

            let on_listening: Arc<OnListeningHandler> = Arc::new(
                move |report: &bingle_core::api::bingle_api::ListeningReport| {
                    let listening = report.listening;
                    tracing::debug!("chat: listening={}", listening);
                    let was = listening_now_cb.swap(listening, std::sync::atomic::Ordering::SeqCst);
                    // Say when the connection drops or comes back, so a queued message is explained
                    // without --debug (issue #400).
                    let connected_before = listening_gate_cb.0.lock().map(|g| *g).unwrap_or(false);
                    if let Some(line) =
                        bingle_cli::chat_send::listening_line(was, listening, connected_before)
                    {
                        out_for_listening.print_line(line);
                    }
                    // Signal the readiness gate once (and only once) the node is listening, so the REPL
                    // can stop waiting and show the prompt (issue #91).
                    if listening
                        && let Ok(mut ready) = listening_gate_cb.0.lock()
                        && !*ready
                    {
                        *ready = true;
                        listening_gate_cb.1.notify_all();
                    }
                },
            );
            api_mut.set_on_listening(Some(on_listening));
        });
    }

    start_engine_or_exit(&api, &opts, "chat");

    // The clean shutdown every way of leaving shares (issue #336): flush what is still queued to the
    // recipients' Mailboxes (issue #282), stop the engine, save.
    //
    // The final save runs on the shared local store handle, NOT the session lock. A background poll can
    // hold the session state for the length of its network wait (up to 120s, issue #274); a shutdown
    // that blocked on that lock could not exit until the poll finished — leaving `kill -9` as the
    // only way out (issue #276). `save` (`&self`) touches only the store's own short-lived internal
    // locks and never waits on the network, so shutdown always exits promptly.
    let shutdown = {
        let api_stop = api.clone();
        let (local, state_file) = match shared.lock() {
            Ok(guard) => (guard.local_handle(), guard.state_file_path()),
            Err(_) => {
                warn!("chat: state lock poisoned");
                return;
            }
        };
        Arc::new(SessionShutdown::new(
            pending_sender.clone(),
            exit_store,
            Box::new(move || api_stop.access(|api_mut| api_mut.stop())),
            local,
            state_file,
        ))
    };

    // Ctrl-C (when the prompt is not reading) and SIGTERM. The handler runs the shutdown on its own
    // thread so it returns at once: a second Ctrl-C then finds shutdown under way and exits
    // immediately. At the line editor's prompt Ctrl-C arrives as a key instead (see the loop below).
    {
        let shutdown_sig = shutdown.clone();
        if let Err(e) = ctrlc::set_handler(move || {
            if !shutdown_sig.claim() {
                std::process::exit(130);
            }
            tracing::info!("chat: received signal; shutting down");
            let shutdown_sig = shutdown_sig.clone();
            std::thread::spawn(move || {
                shutdown_sig.run(&print_flushed);
                std::process::exit(0);
            });
        }) {
            warn!("chat: failed to install signal handler: {}", e);
        }
    }

    // Background store-and-forward receive poller (issue #274): when the receive gate is on, drain
    // this account's Sidewinder Mailbox now (it may have been offline) and then every `poll_interval`,
    // so messages held while offline are picked up and shown like real-time ones. `poll_once` is a
    // no-op when the gate is off, but we only spawn the thread when it is on to avoid an idle wake-up.
    // Take a clone of the shared local store handle (and the state-file path) up front, so the poller
    // runs off the session lock. Holding the session lock across a poll — whose network wait can be up
    // to 120s — froze the REPL and, worse, blocked Ctrl-C/SIGTERM shutdown behind the in-flight poll
    // (issue #276). The store is interior-mutable, so a poll and a concurrent interactive send are safe.
    let (receive_enabled, poll_local, poll_state_file) = match shared.lock() {
        Ok(guard) => (
            guard.store_and_forward_receive_enabled(),
            Some(guard.local_handle()),
            guard.state_file_path(),
        ),
        Err(_) => (false, None, None),
    };
    if let (true, Some(poll_local)) = (receive_enabled, poll_local) {
        let poll_out = out.clone();
        let poll_sender = pending_sender.clone();
        // chat exits the process on shutdown, which ends the poller with it.
        let never_stop = Arc::new(AtomicBool::new(false));
        spawn_mailbox_poller(
            poll_local,
            poll_state_file,
            poll_interval,
            never_stop,
            move |read| {
                // Print each held message above the prompt — the same presentation as a real-time
                // message.
                for msg in read {
                    // A Mailbox message shows the sender is back online (issue #278).
                    poll_sender.peer_seen(&msg.sender_handle);
                    poll_out.print_line(&format!("{}: {}", msg.sender_handle, msg.text));
                }
            },
        );
    }

    tracing::info!(
        "chat: started as '{}'. Type a message, /handle to switch recipient, or !exit.",
        opts.handle
    );

    // Wait for the node to actually be listening before showing the prompt, so the first typed
    // message is not sent (and its reply lost) before there is a return path (issue #91). Incoming
    // messages and retry results still print during the wait — their callbacks/thread are already
    // installed. Bounded by a timeout so an unreachable network never wedges the REPL.
    {
        println!("Connecting to the network…");
        let _ = std::io::stdout().flush();
        let (lock, cvar) = &*listening_gate;
        let ready = match lock.lock() {
            Ok(guard) => cvar
                .wait_timeout_while(guard, LISTENING_WAIT_TIMEOUT, |ready| !*ready)
                .map(|(guard, _)| *guard)
                .unwrap_or(false),
            Err(_) => false,
        };
        if ready {
            println!("Connected — ready to chat.");
        } else {
            warn!(
                "chat: still connecting after {}s; proceeding best-effort.",
                LISTENING_WAIT_TIMEOUT.as_secs()
            );
            let hint = if retries_enabled {
                "messages you send will be queued and retried until the connection is ready"
            } else {
                "a message you send now may fail if the connection is not yet ready"
            };
            println!("Still connecting; {hint}.");
        }
        let _ = std::io::stdout().flush();
    }

    // Interactive loop on the main thread (engine, sender and poller run on their own threads).
    let mut recipient = CurrentRecipient::from_args(to.as_deref(), to_id.as_deref());
    // Ctrl-D / EOF, or Ctrl-C read as a key by the line editor, ends the loop: leave through the
    // shared shutdown, as the signal handler does.
    while let ReadLine::Line(line) = console.read_line(&recipient.prompt()) {
        match parse_input(&line) {
            ChatInput::Empty => continue,
            ChatInput::Exit => break,
            ChatInput::Switch { prefix } => {
                if prefix.is_empty() {
                    println!("usage: /<handle-prefix>");
                    continue;
                }
                match api.handle_lookup_partial(&prefix) {
                    Ok(Some((id, canonical))) => {
                        recipient = CurrentRecipient::Handle {
                            handle: canonical.clone(),
                            id: Some(id.clone()),
                        };
                        if let Ok(mut guard) = shared.lock()
                            && let Err(e) = guard.add_received_contact(&canonical, &id)
                        {
                            warn!("chat: could not record contact '{}': {}", canonical, e);
                        }
                    }
                    Ok(None) => println!("no handle matching '{prefix}'"),
                    Err(e) => println!("lookup failed: {e}"),
                }
            }
            ChatInput::Send { text } => match recipient.target() {
                None => println!("no recipient; use /<handle> to pick one, or start with --to"),
                Some(target) => {
                    // Persist as pending (a brief lock), then wake the sender; the outcome prints
                    // when it is known.
                    let queued = match shared.lock() {
                        Ok(mut guard) => guard.queue_outbound(target.label(), &text),
                        Err(_) => Err("state lock poisoned".to_string()),
                    };
                    match queued {
                        Ok(_) => pending_sender.wake(),
                        Err(e) => println!("! send to {} failed: {}", target.label(), e),
                    }
                }
            },
        }
    }

    tracing::info!("chat: shutting down...");
    // Flush what is still queued before the engine stops (issue #282); a Ctrl-C meanwhile quits.
    if shutdown.claim() {
        shutdown.run(&print_flushed);
        tracing::info!("chat: stopped.");
    } else {
        // The signal handler is already running the shutdown and exits the process when it is
        // done; returning now would cut its flush short.
        loop {
            std::thread::park();
        }
    }
}

fn cmd_logclient(args: Vec<String>) {
    // One string literal per output line, as for `chat`.
    const USAGE: &str = concat!(
        "Usage: bingle_cli logclient --state_file <file> [--maildir <dir> --from <address>] [--handle <handle>] [--passphrase <text>] [--node-file <file>] [--app-id <id>] [--asset-id <id>] [--stun-servers <list>] [--stun-servers-file <file>] [--store-forward <receive|none>] [--poll-interval <secs>] [--spam-limit <n>] [--auto-migrate]\n",
        "  Runs as the account in --state_file and hands on each received text message. Logs go to stderr.\n",
        "  --maildir <dir> --from <address>: write each message into the Maildir <dir> as an email from <address> (an SES-verified address), for scripts/mailer.sh to send.\n",
        "  Without --maildir, each message is written to stdout as one JSON line: {\"id\", \"sender\", \"sender_id\", \"sent_time\", \"text\"}.\n",
        "  --handle/--passphrase: only needed on a first run, to import (and register) the account; afterwards the state file is enough.\n",
        "  --store-forward: receive (default) also drains the Sidewinder Mailbox on start and every --poll-interval seconds (0: on start only); none takes direct delivery only.\n",
        "  --spam-limit <n>: hand on at most <n> messages per sender per UTC day; later ones are kept in the state file only.",
    );

    // Subcommand help prints to stdout and exits 0, mirroring the other subcommands.
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        std::process::exit(0);
    }

    let parsed = match parse_logclient_args(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("Error: {e}\n{USAGE}");
            std::process::exit(2);
        }
    };
    // Open the sink before the account startup, so a bad Maildir fails fast.
    let sink: Box<dyn MessageSink> = match (&parsed.maildir, &parsed.from) {
        (Some(dir), Some(from)) => match MaildirSink::open(std::path::Path::new(dir), from) {
            Ok(sink) => Box::new(sink),
            Err(e) => {
                eprintln!("Error: {e}");
                std::process::exit(2);
            }
        },
        _ => Box::new(JsonLinesSink::new(std::io::stdout())),
    };
    let chat_args = parsed.chat;
    let state = prepare_chat_state_or_exit(&chat_args, USAGE);
    let poll_interval = bingle_cli::chat_poll::resolve_poll_interval(chat_args.poll_interval_secs);
    let mut client = LogClient::new(state, sink);
    if let Some(limit) = parsed.spam_limit {
        client = client.with_spam_limit(SpamLimiter::new(limit, Box::new(SystemClock)));
        tracing::info!("logclient: handing on at most {limit} messages per sender per UTC day");
    }
    run_logclient_session(client, poll_interval);
}

/// Start the engine for a ready account and hand every received text message to `client` until
/// SIGINT/SIGTERM: real-time messages through the engine's `on_message` callback, and, when the
/// store-and-forward receive gate is on, Mailbox messages from the background poller. The client
/// applies any spam limit (issue #66) and hands each message to its sink before the state file is
/// saved (issue #65), so every save happens under the client lock. On a signal it stops the engine and saves the state file; a second signal exits at
/// once.
fn run_logclient_session(client: LogClient, poll_interval: Option<Duration>) {
    let state = client.state();
    let opts = state.opts.clone();
    let receive_enabled = state.store_and_forward_receive_enabled();
    let local = state.local_handle();
    let state_file = state.state_file_path();
    // Shared with the engine callback and the poller: both deliver through the one client.
    let client = Arc::new(Mutex::new(client));
    let api = BingleApiImpl::new(&opts);
    let heartbeat = Arc::new(Mutex::new(Heartbeat::new(HEARTBEAT_INTERVAL)));

    {
        let client_for_msg = client.clone();
        let heartbeat_for_listening = heartbeat.clone();
        let listening_now = Arc::new(AtomicBool::new(false));
        api.access(|api_mut| {
            let on_message: Arc<OnMessageHandler> =
                Arc::new(move |sender, sender_handle, message| {
                    with_client(&client_for_msg, "a received message", |c| {
                        c.receive(&sender, &sender_handle, &message)
                    });
                });
            api_mut.set_on_message(Some(on_message));

            // Log only changes, so a reconnect is visible in the log without repeating every call.
            let on_listening: Arc<OnListeningHandler> = Arc::new(
                move |report: &bingle_core::api::bingle_api::ListeningReport| {
                    let listening = report.listening;
                    if listening_now.swap(listening, Ordering::SeqCst) == listening {
                        return;
                    }
                    if let Ok(mut h) = heartbeat_for_listening.lock() {
                        h.set_listening(listening);
                    }
                    if listening {
                        tracing::info!("logclient: listening for messages");
                    } else {
                        warn!("logclient: connection lost; reconnecting");
                    }
                },
            );
            api_mut.set_on_listening(Some(on_listening));
        });
    }

    start_engine_or_exit(&api, &opts, "logclient");

    let stop_polling = Arc::new(AtomicBool::new(false));
    if receive_enabled {
        let client_for_poll = client.clone();
        // No state file for the poll itself: deliver_polled saves after handing the batch on.
        spawn_mailbox_poller(
            local.clone(),
            None,
            poll_interval,
            stop_polling.clone(),
            move |read| {
                with_client(&client_for_poll, "a Mailbox batch", |c| {
                    c.deliver_polled(read)
                });
            },
        );
    }

    spawn_heartbeat(heartbeat, client.clone(), stop_polling.clone());

    tracing::info!("logclient: receiving as '{}'", opts.handle);

    // Wait for SIGINT/SIGTERM. A second signal while shutting down exits immediately.
    let (tx, rx) = channel::<()>();
    let signalled = AtomicBool::new(false);
    if let Err(e) = ctrlc::set_handler(move || {
        if signalled.swap(true, Ordering::SeqCst) {
            std::process::exit(130);
        }
        let _ = tx.send(());
    }) {
        warn!("logclient: failed to install signal handler: {}", e);
    }
    let _ = rx.recv();

    tracing::info!("logclient: shutting down");
    // No new Mailbox read from here on: a read takes messages off the node (issue #481).
    stop_polling.store(true, Ordering::SeqCst);
    // Save before stopping the engine as well as after, so a shutdown that is cut short still has
    // the latest state.
    save_for_shutdown(&client, &local, state_file.as_deref());
    api.access(|api_mut| api_mut.stop());
    let delivered = save_for_shutdown(&client, &local, state_file.as_deref());
    tracing::info!("logclient: stopped after delivering {delivered} message(s)");
}

/// How long the heartbeat waits for the client lock, to read the delivered count, before it skips
/// the beat (issue #487). A lock held that long means delivery is stuck, so no heartbeat is right.
const HEARTBEAT_LOCK_WAIT: Duration = Duration::from_secs(30);

/// Spawn the thread that logs the [`Heartbeat`] line while logclient is listening (issue #487),
/// checking every second until `stop` is set.
fn spawn_heartbeat(
    heartbeat: Arc<Mutex<Heartbeat>>,
    client: Arc<Mutex<LogClient>>,
    stop: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            let due = heartbeat
                .lock()
                .map(|mut h| h.due(Instant::now()))
                .unwrap_or(false);
            if due {
                match lock_within(&client, HEARTBEAT_LOCK_WAIT) {
                    Some(c) => tracing::info!("{}", heartbeat_line(c.delivered())),
                    None => warn!(
                        "logclient: heartbeat skipped: the client lock was held for {:?}",
                        HEARTBEAT_LOCK_WAIT
                    ),
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

/// How long shutdown waits for the client lock before saving without it (issue #481).
const SHUTDOWN_LOCK_WAIT: Duration = Duration::from_secs(10);

/// Save the state file for shutdown, under the client lock so the save cannot land between a
/// message's acceptance and its delivery, and return how many messages were delivered. If the lock
/// is still held after [`SHUTDOWN_LOCK_WAIT`], save through the shared store without it and return
/// 0: a process about to be killed would lose that message anyway, and waiting longer only ends in
/// the kill (issue #481).
fn save_for_shutdown(
    client: &Mutex<LogClient>,
    local: &BingleApiLocalImpl,
    state_file: Option<&str>,
) -> u64 {
    match lock_within(client, SHUTDOWN_LOCK_WAIT) {
        Some(c) => {
            c.save();
            c.delivered()
        }
        None => {
            warn!(
                "logclient: client lock still held after {:?}; saving without it",
                SHUTDOWN_LOCK_WAIT
            );
            bingle_cli::chat_poll::save_shared(local, state_file);
            0
        }
    }
}

/// Drive the first-run registration state machine to a ready account, or exit non-zero with a clear
/// message. On success (the account is registered and adequately funded) it logs readiness and
/// returns; the interactive session loop lands in a later subtask. Never logs the passphrase.
fn run_chat_startup(state: &mut ChatState, cli_handle: Option<&str>, cli_passphrase: Option<&str>) {
    let have_passphrase = cli_passphrase.is_some();
    let mut status = resolve_status_or_exit(state);

    // The loop re-decides after each state-changing step (import, register). Each step strictly
    // advances the account (NoKeypair -> Funded/Active/Unfunded; Funded -> Active), so a small cap
    // is a safety net against an unexpected non-converging status rather than normal flow.
    for _ in 0..6 {
        match decide_startup(&status, cli_handle, have_passphrase) {
            StartupDecision::Proceed { handle } => {
                state.adopt_handle(&handle);
                tracing::info!(
                    "chat: account '{}' is registered and funded ({} known contact(s)); ready to chat",
                    handle,
                    state.contacts.len()
                );
                return;
            }
            StartupDecision::NeedCredentials { gap } => {
                let msg = match gap {
                    CredentialGap::NoAccount => {
                        "no registered account: pass --passphrase with the account's recovery phrase (and --handle as well to register a new account), or run `bingle_cli register` first"
                    }
                    CredentialGap::FundedNeedsHandle => {
                        "account is funded but has no handle: pass --handle to register it"
                    }
                };
                eprintln!("Error: {msg}");
                std::process::exit(2);
            }
            StartupDecision::Fund { id, needed_algos } => {
                eprintln!(
                    "Error: account {id} is not sufficiently funded. Add {needed_algos:.6} ALGO to this address, then re-run."
                );
                std::process::exit(1);
            }
            StartupDecision::HandleMismatch { existing, supplied } => {
                eprintln!(
                    "Error: this account is already registered as '{existing}'; it cannot be re-registered as '{supplied}'. Omit --handle or pass '{existing}'."
                );
                std::process::exit(1);
            }
            StartupDecision::Import => {
                // Import from the CLI passphrase on a first run, then re-decide against the freshly
                // resolved status (the account may turn out to be already registered, funded, or
                // still unfunded).
                let Some(passphrase) = cli_passphrase else {
                    // decide_startup only returns Import when a passphrase is present, so this is
                    // unreachable in practice; guard defensively.
                    eprintln!("Error: --passphrase is required to import an account");
                    std::process::exit(2);
                };
                if let Err(e) = state.import_keypair(passphrase) {
                    eprintln!("Error: could not import account from passphrase: {e}");
                    std::process::exit(2);
                }
                status = resolve_status_or_exit(state);
            }
            StartupDecision::Register { handle } => {
                // Keypair present and funded but unregistered: register now, then re-resolve.
                match state.register(&handle) {
                    Ok(()) => {
                        tracing::info!("chat: registered handle '{handle}'");
                        status = resolve_status_or_exit(state);
                    }
                    Err(RegisterError::HandleTaken(owner)) => {
                        eprintln!(
                            "Error: handle '{handle}' is already in use by {owner}; choose another handle."
                        );
                        std::process::exit(1);
                    }
                    Err(RegisterError::Other(msg)) => {
                        eprintln!("Error: registration failed: {msg}");
                        std::process::exit(1);
                    }
                }
            }
        }
    }

    eprintln!("Error: could not reach a ready account state; please check funding and try again.");
    std::process::exit(1);
}

/// Resolve the account status or exit non-zero with the error (e.g. blockchain unreachable).
fn resolve_status_or_exit(state: &ChatState) -> chat_register::AccountStatus {
    match state.resolve_account_status() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }
}

use bingle_cli::account_check::{self, AccountReadiness};
use bingle_cli::chat::{ChatArgs, parse_chat_args};
use bingle_cli::chat_console::{ChatConsole, ReadLine, SessionShutdown};
use bingle_cli::chat_register::{self, CredentialGap, StartupDecision, decide_startup};
use bingle_cli::chat_repl::{ChatInput, CurrentRecipient, parse_input};
use bingle_cli::chat_send::{ChatDelivery, report_line};
use bingle_cli::chat_state::ChatState;
use bingle_cli::chat_state::RegisterError;
use bingle_cli::checkrelays;
use bingle_cli::logclient::{
    HEARTBEAT_INTERVAL, Heartbeat, JsonLinesSink, LogClient, MaildirSink, MessageSink,
    heartbeat_line, lock_within, parse_logclient_args, with_client,
};
use bingle_cli::spam_limit::{SpamLimiter, SystemClock};
use bingle_core::api::bingle_api::StartOptions;
use bingle_core::api::network_endpoint::NetworkEndpoint;
use bingle_local::api::bingle_local_api::Message;
use bingle_local::api::bingle_local_api_impl::BingleApiLocalImpl;
use bingle_local::api::pending_sender::{PendingSender, PendingSenderOptions};
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use std::time::Instant;

fn cmd_checkrelays(mut args: Vec<String>) {
    // Support subcommand help
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "Usage: bingle_cli checkrelays --passphrase <text> [--node-file <file>] [--app-id <id>] [--asset-id <id>] [--interval-ms <n>] [--once] [--auto-migrate] [--stun-servers <list>] [--stun-servers-file <file>]\n\
              Notes: by default this command repeats indefinitely, sleeping --interval-ms between runs. Use --once to run a single iteration."
        );
        std::process::exit(0);
    }

    // Extract optional --interval-ms <n>
    let mut interval_ms: u64 = 5000;
    let mut once: bool = false;
    let mut i = 0usize;
    while i < args.len() {
        if args[i] == "--interval-ms" {
            if i + 1 >= args.len() {
                warn!("--interval-ms requires a value");
                std::process::exit(2);
            }
            match args[i + 1].parse::<u64>() {
                Ok(v) => interval_ms = v,
                Err(e) => {
                    warn!("invalid --interval-ms: {}", e);
                    std::process::exit(2);
                }
            }
            args.remove(i); // flag
            args.remove(i); // value
            continue;
        } else if args[i] == "--once" {
            once = true;
            args.remove(i);
            continue;
        }
        i += 1;
    }

    // Manually parse only the options needed for checkrelays (no handle required)
    let mut passphrase: Option<String> = None;
    let mut node_file: Option<String> = None;
    let mut cli_app_id: Option<u64> = None;
    let mut cli_asset_id: Option<u64> = None;
    let mut stun_servers: Option<Vec<SocketAddr>> = None;
    let mut auto_migrate = false;
    let dangerous_debug = false;

    // Remaining args after --interval-ms extraction
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--passphrase" => {
                let p = it.next().unwrap_or_else(|| {
                    warn!("--passphrase requires a value");
                    std::process::exit(2);
                });
                passphrase = Some(p);
            }
            "--node-file" => {
                let nf = it.next().unwrap_or_else(|| {
                    warn!("--node-file requires a <file> value");
                    std::process::exit(2);
                });
                node_file = Some(nf);
            }
            "--app-id" => {
                let v = it.next().unwrap_or_else(|| {
                    warn!("--app-id requires a value");
                    std::process::exit(2);
                });
                match v.parse::<u64>() {
                    Ok(id) => cli_app_id = Some(id),
                    Err(e) => {
                        warn!("Invalid --app-id '{}': {}", v, e);
                        std::process::exit(2);
                    }
                }
            }
            "--asset-id" => {
                let v = it.next().unwrap_or_else(|| {
                    warn!("--asset-id requires a value");
                    std::process::exit(2);
                });
                match v.parse::<u64>() {
                    Ok(id) => cli_asset_id = Some(id),
                    Err(e) => {
                        warn!("Invalid --asset-id '{}': {}", v, e);
                        std::process::exit(2);
                    }
                }
            }
            "--stun-servers" => {
                let v = it.next().unwrap_or_else(|| {
                    warn!("--stun-servers requires a value");
                    std::process::exit(2);
                });
                match bingle_core::util::config_utils::parse_stun_list(&v) {
                    Ok(list) => stun_servers = Some(list),
                    Err(e) => {
                        warn!("{}", e);
                        std::process::exit(2);
                    }
                }
            }
            "--stun-servers-file" => {
                let v = it.next().unwrap_or_else(|| {
                    warn!("--stun-servers-file requires a <file> value");
                    std::process::exit(2);
                });
                match bingle_core::util::config_utils::parse_stun_file(&v) {
                    Ok(list) => stun_servers = Some(list),
                    Err(e) => {
                        warn!("{}", e);
                        std::process::exit(2);
                    }
                }
            }
            "--auto-migrate" => auto_migrate = true,
            s if s.starts_with('-') => {
                warn!("Unknown option: {}", s);
                std::process::exit(2);
            }
            other => {
                // Positional arguments are not expected for checkrelays
                warn!("Unexpected positional argument: {}", other);
                std::process::exit(2);
            }
        }
    }

    // Require passphrase so we can derive our id and access blockchain if needed
    let pass = match passphrase {
        Some(p) if !p.is_empty() => p,
        _ => {
            warn!("--passphrase is required");
            std::process::exit(2);
        }
    };

    // Load node file config if provided
    let (algo_network, algo_provider_config, node_app_id, node_asset_id) =
        if let Some(nf) = node_file.clone() {
            match parse_node_file_with_ids(&nf) {
                Ok((net, cfg, a, b)) => (net, Some(cfg), a, b),
                Err(e) => {
                    warn!("{}", e);
                    std::process::exit(2);
                }
            }
        } else {
            (None, None, None, None)
        };

    // Resolve app/asset ids (prefer values from node file or CLI; else environment)
    let (app_id, asset_id) =
        match resolve_app_asset_ids(node_app_id, node_asset_id, cli_app_id, cli_asset_id) {
            Ok((a, b)) => (a, b),
            Err(e) => {
                warn!("{}", e);
                std::process::exit(2);
            }
        };

    // Build AlgoOps for discovery using same config
    let ops = AlgoOps::new_for_algorand(Some(pass.clone()), None, algo_provider_config.clone());
    let my_address = match &ops.address {
        Some(a) => a.clone(),
        None => {
            warn!("Unable to derive address from passphrase");
            std::process::exit(2);
        }
    };

    // Relays drop requests from an account that is not registered on the app, which would surface
    // only as "no relays", so check (and optionally migrate) first (#314).
    ensure_account_ready_or_exit(
        ops.clone(),
        app_id,
        asset_id,
        auto_migrate,
        WhenUnregistered::Fail,
        false,
    );

    // Construct minimal StartOptions without requiring user-provided handle
    let opts = bingle_core::api::bingle_api::StartOptions {
        handle: my_address.clone(), // synthetic handle: use our address to satisfy Engine
        algo_passphrase: Some(pass.clone()),
        static_ip: None,
        am_relay: false,
        stun_servers,
        algo_provider_config: algo_provider_config.clone(),
        algo_network,
        app_id: Some(app_id),
        asset_id: Some(asset_id),
        log_level: None,
        handle_cache_expiry: None,
        dangerous_debug,
        log_mode: LogMode::Plain,
        wait_response_timeout: None,
        advert_ttl: None,
        ip_family: bingle_core::api::bingle_api::IpFamily::Auto,
        stun_hosts: None,
        nat64_prefix: None,
        reject_legacy_advert_dates: false,
        ipv6_triangle_test: false,
        // checkrelays is a diagnostic: it keeps the IPv4-first registration, as it keeps the IPv6
        // triangle test off (#601).
        best_ip_family: false,
        dtls13_accept: false,
        dtls13_originate: false,
    };

    // Create API and start engine minimal
    let api = BingleApiImpl::new(&opts);
    loop {
        let mut start_res = Ok(());
        api.access(|api_mut| {
            start_res = api_mut.start(&opts);
        });

        match start_res {
            Ok(_) => break,
            Err(e) => {
                if let BingleError::Algo(ae) = &e
                    && ae.kind == AlgoErrorKind::HostUnreachable
                {
                    tracing::error!("Algorand node unreachable: {}. Retrying in 60s...", ae);
                    std::thread::sleep(Duration::from_secs(60));
                    continue;
                }
                warn!("Failed to start API: {}", e);
                std::process::exit(2);
            }
        }
    }

    // Wait for relay discovery to settle — the engine registering with a relay, or a relay
    // refusing this account — rather than a fixed few seconds, so an in-flight relay selection is
    // not reported as "no relays" (issue #313).
    let api_both: Arc<dyn bingle_core::api::bingle_api::BingleApiBoth> = api.clone();
    let wait_start = Instant::now();
    while wait_start.elapsed() < checkrelays::DISCOVERY_WAIT {
        if api_both.get_state() == bingle_core::engine::EngineState::Registered
            || !api.peer_refusals().is_empty()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let waited = wait_start.elapsed();

    // Helper for a single check that returns Ok(duration_ms) or Err(()) using Ping/PingResponse
    let do_check = |relay_id: &str, addr: SocketAddr| -> Result<u128, ()> {
        let nsk = NetworkEndpoint::new_direct(addr);
        // Send a Ping with text and expect a PingResponse with ACK text
        let req = json!({ "app": "ping", "type": "ping", "text": "bingle-cli probe" });
        let start = Instant::now();
        match api.send_message_to_network_with_response(&nsk, &relay_id.to_string(), req, None) {
            Ok(resp) => {
                let app_ok = resp.get("app").and_then(|v| v.as_str()) == Some("ping");
                let type_ok = resp.get("type").and_then(|v| v.as_str()) == Some("response");
                let text_ok = resp
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(|s| s.starts_with("ACK:"))
                    .unwrap_or(false);
                if app_ok && type_ok && text_ok {
                    Ok(start.elapsed().as_millis())
                } else {
                    Err(())
                }
            }
            Err(_) => Err(()),
        }
    };

    // Repeat loop (unless --once)
    loop {
        // The engine's relay finder only exists once a relay has been selected, so list through it
        // only when registered; otherwise explain the silence from refusals and chain discovery.
        let relays = if api_both.get_state() == bingle_core::engine::EngineState::Registered {
            api.list_all_relays(false)
        } else {
            Vec::new()
        };
        let to_ref = |r: &bingle_core::relay::relay_finder::RelayInfo| checkrelays::RelayRef {
            id: r.id().to_string(),
            address: r.address().to_string(),
        };
        let listed: Vec<checkrelays::RelayRef> = relays.iter().map(to_ref).collect();
        let refusals: Vec<checkrelays::RelayRefusal> = api
            .peer_refusals()
            .into_iter()
            .map(|r| checkrelays::RelayRefusal {
                relay_id: r.peer_id,
                reason: r.reason,
            })
            .collect();
        let discovered: Vec<checkrelays::RelayRef> = if listed.is_empty() && refusals.is_empty() {
            bingle_core::relay::discovery::indexer_discover_closure(
                app_id,
                algo_provider_config.clone(),
                None,
            )()
            .iter()
            .filter(|r| r.id() != my_address)
            .map(to_ref)
            .collect()
        } else {
            Vec::new()
        };
        let plan = checkrelays::plan_relay_check(listed, discovered, refusals);
        if !matches!(plan, checkrelays::RelayCheckPlan::Probe(_)) {
            // Only a refusal needs our own registration checked on chain to name its cause.
            let own_handle_registered = if matches!(plan, checkrelays::RelayCheckPlan::Refused(_)) {
                let lookup_ops =
                    AlgoOps::new_for_algorand(None, None, algo_provider_config.clone());
                AlgoBingle::new(lookup_ops, app_id, asset_id)
                    .handle_for_address(app_id, &my_address)
                    .ok()
                    .map(|h| h.is_some())
            } else {
                None
            };
            for line in checkrelays::describe_plan(
                &plan,
                app_id,
                &my_address,
                own_handle_registered,
                waited,
            ) {
                tracing::warn!("{line}");
            }
        } else {
            for r in &relays {
                let mut ok: u32 = 0;
                let mut fail: u32 = 0;
                let mut times: Vec<u128> = Vec::new();
                for _ in 0..5 {
                    match do_check(r.id(), r.address()) {
                        Ok(ms) => {
                            ok += 1;
                            times.push(ms);
                        }
                        Err(()) => {
                            fail += 1;
                        }
                    }
                }
                times.sort();
                let p50 = times
                    .get((times.len().saturating_sub(1)) / 2)
                    .copied()
                    .unwrap_or(0);
                let p95 = if !times.is_empty() {
                    let idx = ((times.len() as f64) * 0.95).ceil() as usize - 1;
                    *times.get(idx.min(times.len() - 1)).unwrap_or(&0)
                } else {
                    0
                };
                let avg = if !times.is_empty() {
                    times.iter().sum::<u128>() as f64 / times.len() as f64
                } else {
                    0.0
                };
                let rate = if ok + fail > 0 {
                    fail as f64 / (ok + fail) as f64
                } else {
                    1.0
                };
                println!(
                    "relay {} @ {} -> ok={} fail={} fail_rate={:.0}% avg={:.1}ms p50={}ms p95={}ms ipv6={}",
                    r.id(),
                    r.address(),
                    ok,
                    fail,
                    rate * 100.0,
                    avg,
                    p50,
                    p95,
                    // the relay's discovered IPv6 static endpoint (#500), if any
                    r.endpoint6
                        .map(|a| a.to_string())
                        .unwrap_or_else(|| "none".to_string())
                );
            }
        }

        if once {
            break;
        }
        std::thread::sleep(Duration::from_millis(interval_ms));
    }

    // Stop API before exit
    api.access(|api_mut| api_mut.stop());
}

fn cmd_register(args: Vec<String>) {
    // Simple manual parsing to keep dependencies minimal
    let mut it = args.into_iter();
    let mut handle: Option<String> = None;
    let mut app_id: Option<u64> = None;
    let mut asset_id: Option<u64> = None;
    let mut price_units: Option<u64> = None;
    let mut node_file: Option<String> = None;
    let mut passphrase: Option<String> = None;

    if it.clone().any(|a| a == "--help" || a == "-h") {
        println!(
            "Usage: bingle_cli register --handle <handle> --passphrase <text> --app-id <id> --asset-id <id> --price-units <n> [--node-file <file>] [--stun-servers <list>] [--stun-servers-file <file>]"
        );
        std::process::exit(0);
    }

    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--handle" => {
                handle = Some(req_value(&mut it, "--handle"));
            }
            "--passphrase" => {
                passphrase = Some(req_value(&mut it, "--passphrase"));
            }
            "--app-id" => {
                app_id = Some(parse_u64(req_value(&mut it, "--app-id"), "--app-id"));
            }
            "--asset-id" => {
                asset_id = Some(parse_u64(req_value(&mut it, "--asset-id"), "--asset-id"));
            }
            "--price-units" => {
                price_units = Some(parse_u64(
                    req_value(&mut it, "--price-units"),
                    "--price-units",
                ));
            }
            "--node-file" => {
                node_file = Some(req_value(&mut it, "--node-file"));
            }
            // Accept common STUN options for consistency across commands; ignored for register
            "--stun-servers" => {
                let _ = req_value(&mut it, "--stun-servers");
            }
            "--stun-servers-file" => {
                let _ = req_value(&mut it, "--stun-servers-file");
            }
            s => {
                warn!("Unknown option for register: {}", s);
                std::process::exit(2);
            }
        }
    }

    let handle = match handle {
        Some(h) => h,
        None => {
            warn!("register requires --handle <handle>");
            std::process::exit(2);
        }
    };
    let passphrase = match passphrase {
        Some(p) => p,
        None => {
            warn!("register requires --passphrase <text>");
            std::process::exit(2);
        }
    };
    let price_units = match price_units {
        Some(v) => v,
        None => {
            warn!("register requires --price-units <n>");
            std::process::exit(2);
        }
    };

    let (ops, app_id, asset_id, address) = setup_chain_ops(node_file, app_id, asset_id, passphrase);

    // Ensure the account is funded
    let bal_algos = loop {
        match ops.account_balance() {
            Ok(Some(b)) => break b,
            Ok(None) => {
                warn!(
                    "Account {} not found or balance unavailable. Please ensure the account exists and is funded.",
                    address
                );
                std::process::exit(2);
            }
            Err(e) => {
                if let Some(ae) = e.downcast_ref::<AlgoError>()
                    && ae.kind == AlgoErrorKind::HostUnreachable
                {
                    tracing::error!("Algorand node unreachable: {}. Retrying in 60s...", ae);
                    std::thread::sleep(Duration::from_secs(60));
                    continue;
                }
                warn!("Failed to query account balance: {}", e);
                std::process::exit(2);
            }
        }
    };
    if bal_algos <= 0.0 {
        warn!(
            "Account {} has zero balance. Please fund it and retry.",
            address
        );
        std::process::exit(2);
    }
    tracing::info!(
        "Using funded account {} (balance {:.6} ALGO)",
        address,
        bal_algos
    );

    // Preflight: registration pays `price_units` Bingle$ to the app in an atomic asset transfer
    // (AlgoBingle::register_unchecked). A sender holding fewer units fails on-chain with an opaque
    // "underflow on subtracting N from sender amount 0", so check the holding first and point at
    // buybingle. asset_holding returns 0 for a not-opted-in account, so this also catches that.
    match ops.asset_holding(&address, asset_id) {
        Ok(held) if held < price_units => {
            warn!(
                "Account {} holds {} Bingle$ (asset {}) but registering '{}' costs {} — acquire \
                 Bingle$ first with `bingle_cli buybingle` (each buy yields 1 unit), then retry.",
                address, held, asset_id, handle, price_units
            );
            std::process::exit(2);
        }
        Ok(held) => {
            tracing::info!(
                "Bingle$ balance {} covers the {}-unit registration price",
                held,
                price_units
            );
        }
        // A read failure here is non-fatal: don't block a legitimate register on a transient error;
        // the on-chain group still enforces the balance (just with a less friendly message).
        Err(e) => {
            tracing::warn!("could not read Bingle$ balance for preflight ({e}); proceeding");
        }
    }

    // Register the handle on-chain
    let bingle = AlgoBingle::new(ops.clone(), app_id, asset_id);
    loop {
        match bingle.register(app_id, asset_id, &handle, price_units) {
            Ok(txid) => {
                tracing::info!(
                    "Successfully registered handle '{}' for {} (tx: {})",
                    handle,
                    address,
                    txid
                );
                break;
            }
            Err(e) => {
                if let Some(ae) = e.downcast_ref::<AlgoError>()
                    && ae.kind == AlgoErrorKind::HostUnreachable
                {
                    tracing::error!("Algorand node unreachable: {}. Retrying in 60s...", ae);
                    std::thread::sleep(Duration::from_secs(60));
                    continue;
                }
                warn!("Failed to register handle: {}", e);
                std::process::exit(1);
            }
        }
    }
}

/// Shared preamble for the one-shot on-chain subcommands (register / migrate / buybingle /
/// sellbingle): load the optional node file, resolve the app/asset ids (node file or flags, else
/// the `APP_ID`/`ASSET_ID` env — erroring if both a flag and the node file set one), build
/// `AlgoOps` from the passphrase, and derive the sender address. Exits(2) with a clear message on a
/// node-file / id-resolution / passphrase error. Returns `(ops, app_id, asset_id, address)`.
/// What [`ensure_account_ready_or_exit`] does with an account that has no state on the app or any
/// ancestor.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WhenUnregistered {
    /// Exit: the command needs a registered account.
    Fail,
    /// Carry on: the command registers the account itself (`chat` on first run).
    Continue,
}

/// Start-up check for every command that starts the engine (issue #314). With `auto_migrate`,
/// first migrate the account from a blessed ancestor (best-effort, as `run --auto-migrate` always
/// did). Then exit non-zero, naming the account, the app and the command to run, unless the account
/// is registered on `app_id` — or, with [`WhenUnregistered::Continue`], has nothing anywhere yet.
/// A failed chain read is logged and does not block start-up. `am_relay` adds the
/// `RELAY STARTUP ABORTED` marker that `aws/deploy_relay.sh` looks for in the container logs.
fn ensure_account_ready_or_exit(
    ops: AlgoOps,
    app_id: u64,
    asset_id: u64,
    auto_migrate: bool,
    when_unregistered: WhenUnregistered,
    am_relay: bool,
) {
    let Some(account) = ops.address.clone() else {
        warn!("could not derive an account from the passphrase; skipping the registration check");
        return;
    };
    let bingle = AlgoBingle::new(ops, app_id, asset_id);
    if auto_migrate {
        match bingle.ensure_local_migrated(app_id) {
            Ok(Some(txid)) => tracing::info!(
                "auto-migrate: migrated local state to app {} (txid {})",
                app_id,
                txid
            ),
            Ok(None) => tracing::info!("auto-migrate: nothing to migrate for app {}", app_id),
            Err(e) => warn!("auto-migrate: skipped ({})", e),
        }
    }
    let message = match account_check::readiness_on_chain(&bingle, app_id, &account) {
        Ok(AccountReadiness::Registered) => return,
        Ok(AccountReadiness::NeedsMigration { ancestor }) => {
            account_check::migration_needed_message(&account, app_id, ancestor)
        }
        Ok(AccountReadiness::Unregistered) => match when_unregistered {
            WhenUnregistered::Continue => return,
            WhenUnregistered::Fail => account_check::registration_needed_message(&account, app_id),
        },
        Err(e) => {
            warn!(
                "could not verify that account {} is registered on app {} ({}); continuing",
                account, app_id, e
            );
            return;
        }
    };
    if am_relay {
        eprintln!("RELAY STARTUP ABORTED — account is not registered on the configured app");
    }
    eprintln!("Error: {message}");
    std::process::exit(1);
}

fn setup_chain_ops(
    node_file: Option<String>,
    cli_app_id: Option<u64>,
    cli_asset_id: Option<u64>,
    passphrase: String,
) -> (AlgoOps, u64, u64, String) {
    let (cfg, app_id, asset_id) =
        match load_config_and_resolve_ids(node_file.as_deref(), cli_app_id, cli_asset_id) {
            Ok(v) => v,
            Err(e) => {
                warn!("{}", e);
                std::process::exit(2);
            }
        };
    let ops = AlgoOps::new_for_algorand(Some(passphrase), None, Some(cfg));
    let address = ops.address.as_ref().cloned().unwrap_or_else(|| {
        warn!(
            "Invalid passphrase: unable to derive address. Provide a valid Algorand mnemonic or supported secret format."
        );
        std::process::exit(2);
    });
    (ops, app_id, asset_id, address)
}

fn cmd_migrate(args: Vec<String>) {
    // One-shot local-state migration to the configured app: opt into the app (idempotent) and copy
    // this account's local state (handle, allow flags, endpoints) from the nearest blessed ancestor,
    // then exit. Unlike `run --auto-migrate` this needs no handle — `migrate_local` copies the Handle
    // from the ancestor on-chain — and it does not start the node/protocol, so no Ctrl-C dance.
    // Usage help: an explicit --help prints to stdout and exits 0; missing args is an error to stderr.
    const USAGE: &str = "Usage: bingle_cli migrate --passphrase <text> [--node-file <file>] [--app-id <id>] [--asset-id <id>]\n  Opts in and migrates local state to the app from a blessed ancestor. app_id/asset_id come from --node-file or the flags (not both).";
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        std::process::exit(0);
    }

    let mut app_id: Option<u64> = None;
    let mut asset_id: Option<u64> = None;
    let mut node_file: Option<String> = None;
    let mut passphrase: Option<String> = None;

    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--app-id" => app_id = Some(parse_u64(req_value(&mut it, "--app-id"), "--app-id")),
            "--asset-id" => {
                asset_id = Some(parse_u64(req_value(&mut it, "--asset-id"), "--asset-id"))
            }
            "--node-file" => node_file = Some(req_value(&mut it, "--node-file")),
            "--passphrase" => passphrase = Some(req_value(&mut it, "--passphrase")),
            // Accept common STUN options for consistency across commands; ignored for migrate.
            "--stun-servers" => {
                let _ = req_value(&mut it, "--stun-servers");
            }
            "--stun-servers-file" => {
                let _ = req_value(&mut it, "--stun-servers-file");
            }
            other => {
                warn!("Unknown option for migrate: {}", other);
                std::process::exit(2);
            }
        }
    }

    let passphrase = match passphrase {
        Some(p) => p,
        None => {
            warn!("migrate requires --passphrase <text>");
            std::process::exit(2);
        }
    };

    let (ops, app_id, asset_id, address) = setup_chain_ops(node_file, app_id, asset_id, passphrase);
    tracing::info!("Migrating local state for {} to app {}", address, app_id);

    let bingle = AlgoBingle::new(ops, app_id, asset_id);
    loop {
        match bingle.ensure_local_migrated(app_id) {
            Ok(Some(txid)) => {
                tracing::info!("migrated local state to app {} (tx: {})", app_id, txid);
                break;
            }
            Ok(None) => {
                // Either already migrated (holds a Handle on this app) or nothing on any blessed
                // ancestor to copy (a fresh account, which must `register` instead).
                tracing::info!(
                    "nothing to migrate for app {} (already migrated, or no blessed ancestor holds this account's state — a fresh account must `register`)",
                    app_id
                );
                break;
            }
            Err(e) => {
                if let Some(ae) = e.downcast_ref::<AlgoError>()
                    && ae.kind == AlgoErrorKind::HostUnreachable
                {
                    tracing::error!("Algorand node unreachable: {}. Retrying in 60s...", ae);
                    std::thread::sleep(Duration::from_secs(60));
                    continue;
                }
                warn!("migrate failed: {}", e);
                std::process::exit(1);
            }
        }
    }
}

fn cmd_buybingle(args: Vec<String>) {
    // Usage help: an explicit --help prints to stdout and exits 0; missing args is an error to stderr.
    const USAGE: &str = "Usage: bingle_cli buybingle [<price_algos>] --passphrase <text> --app-id <id> --asset-id <id> [--node-file <file>] [--stun-servers <list>] [--stun-servers-file <file>]\n  <price_algos> is optional: omit it to pay the current on-chain BinglePrice; if given it must equal that price.";
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        std::process::exit(0);
    }

    let mut it = args.into_iter().peekable();
    // Optional first positional: price in ALGOs (decimal), converted to microAlgos. Omit it to pay
    // the current on-chain BinglePrice (the app asserts the payment equals it exactly). A leading
    // token starting with '-' is a flag, not a price.
    let price_micro_opt: Option<u64> = match it.peek() {
        Some(first) if !first.starts_with('-') => {
            let price_str = it.next().expect("peeked a value");
            match parse_algos_decimal_to_microalgos(&price_str) {
                Ok(v) => Some(v),
                Err(e) => {
                    warn!("Invalid <price_algos> '{}': {}", price_str, e);
                    std::process::exit(2);
                }
            }
        }
        _ => None,
    };

    let mut app_id: Option<u64> = None;
    let mut asset_id: Option<u64> = None;
    let mut node_file: Option<String> = None;
    let mut passphrase: Option<String> = None;

    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--app-id" => {
                app_id = Some(parse_u64(req_value(&mut it, "--app-id"), "--app-id"));
            }
            "--asset-id" => {
                asset_id = Some(parse_u64(req_value(&mut it, "--asset-id"), "--asset-id"));
            }
            "--node-file" => {
                node_file = Some(req_value(&mut it, "--node-file"));
            }
            "--passphrase" => {
                passphrase = Some(req_value(&mut it, "--passphrase"));
            }
            // Accept common STUN options for consistency across commands; ignored for buybingle
            "--stun-servers" => {
                let _ = req_value(&mut it, "--stun-servers");
            }
            "--stun-servers-file" => {
                let _ = req_value(&mut it, "--stun-servers-file");
            }
            other => {
                warn!("Unknown option for buybingle: {}", other);
                std::process::exit(2);
            }
        }
    }

    let passphrase = match passphrase {
        Some(p) => p,
        None => {
            warn!("buybingle requires --passphrase <text>");
            std::process::exit(2);
        }
    };

    let (ops, app_id, asset_id, address) = setup_chain_ops(node_file, app_id, asset_id, passphrase);
    let bal_algos = loop {
        match ops.account_balance() {
            Ok(Some(b)) => break b,
            Ok(None) => break 0.0,
            Err(e) => {
                if let Some(ae) = e.downcast_ref::<AlgoError>()
                    && ae.kind == AlgoErrorKind::HostUnreachable
                {
                    tracing::error!("Algorand node unreachable: {}. Retrying in 60s...", ae);
                    std::thread::sleep(Duration::from_secs(60));
                    continue;
                }
                break 0.0;
            }
        }
    };
    if bal_algos <= 0.0 {
        warn!(
            "Account {} has zero/unavailable balance. Please fund it and retry.",
            address
        );
        std::process::exit(2);
    }
    tracing::info!("Using account {} (balance {:.6} ALGO)", address, bal_algos);

    let bingle = AlgoBingle::new(ops.clone(), app_id, asset_id);

    // The app asserts the payment equals its configured BinglePrice exactly (global state), so read
    // it rather than trusting a hand-supplied amount. Omitting <price_algos> uses the on-chain price;
    // supplying one that mismatches is almost always a mistake (an opaque on-chain assert failure),
    // so reject it up front and show both values.
    let onchain_price = loop {
        match bingle.get_bingle_price(app_id) {
            Ok(p) => break p,
            Err(e) => {
                if let Some(ae) = e.downcast_ref::<AlgoError>()
                    && ae.kind == AlgoErrorKind::HostUnreachable
                {
                    tracing::error!("Algorand node unreachable: {}. Retrying in 60s...", ae);
                    std::thread::sleep(Duration::from_secs(60));
                    continue;
                }
                warn!("could not read the on-chain Bingle$ price: {}", e);
                std::process::exit(1);
            }
        }
    };
    let price_micro = match price_micro_opt {
        None => {
            tracing::info!(
                "using on-chain Bingle$ price: {} microAlgos ({:.6} ALGO)",
                onchain_price,
                onchain_price as f64 / 1_000_000.0
            );
            onchain_price
        }
        Some(p) if p == onchain_price => p,
        Some(p) => {
            warn!(
                "requested price {} microAlgos ({:.6} ALGO) does not match the on-chain Bingle$ \
                 price of {} microAlgos ({:.6} ALGO); omit <price_algos> to pay the on-chain price",
                p,
                p as f64 / 1_000_000.0,
                onchain_price,
                onchain_price as f64 / 1_000_000.0
            );
            std::process::exit(2);
        }
    };

    loop {
        match bingle.buy_bingle(app_id, asset_id, price_micro) {
            Ok(txid) => {
                tracing::info!("buybingle submitted (tx: {})", txid);
                break;
            }
            Err(e) => {
                if let Some(ae) = e.downcast_ref::<AlgoError>()
                    && ae.kind == AlgoErrorKind::HostUnreachable
                {
                    tracing::error!("Algorand node unreachable: {}. Retrying in 60s...", ae);
                    std::thread::sleep(Duration::from_secs(60));
                    continue;
                }
                warn!("buybingle failed: {}", e);
                std::process::exit(1);
            }
        }
    }
}

fn cmd_sellbingle(args: Vec<String>) {
    // Usage help: an explicit --help prints to stdout and exits 0; missing args is an error to stderr.
    const USAGE: &str = "Usage: bingle_cli sellbingle <amount_units> <price_algos> --passphrase <text> --app-id <id> --asset-id <id> [--node-file <file>] [--stun-servers <list>] [--stun-servers-file <file>]";
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        std::process::exit(0);
    }
    if args.is_empty() {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }

    let mut it = args.into_iter();
    let amount_str = it.next().expect("checked non-empty");
    let amount_units = match amount_str.parse::<u64>() {
        Ok(v) => v,
        Err(e) => {
            warn!("Invalid <amount_units> '{}': {}", amount_str, e);
            std::process::exit(2);
        }
    };
    let price_str = match it.next() {
        Some(s) => s,
        None => {
            warn!("sellbingle requires <price_algos> positional argument");
            std::process::exit(2);
        }
    };
    let price_micro = match parse_algos_decimal_to_microalgos(&price_str) {
        Ok(v) => v,
        Err(e) => {
            warn!("Invalid <price_algos> '{}': {}", price_str, e);
            std::process::exit(2);
        }
    };

    let mut app_id: Option<u64> = None;
    let mut asset_id: Option<u64> = None;
    let mut node_file: Option<String> = None;
    let mut passphrase: Option<String> = None;

    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--app-id" => {
                app_id = Some(parse_u64(req_value(&mut it, "--app-id"), "--app-id"));
            }
            "--asset-id" => {
                asset_id = Some(parse_u64(req_value(&mut it, "--asset-id"), "--asset-id"));
            }
            "--node-file" => {
                node_file = Some(req_value(&mut it, "--node-file"));
            }
            "--passphrase" => {
                passphrase = Some(req_value(&mut it, "--passphrase"));
            }
            // Accept common STUN options for consistency across commands; ignored for sellbingle
            "--stun-servers" => {
                let _ = req_value(&mut it, "--stun-servers");
            }
            "--stun-servers-file" => {
                let _ = req_value(&mut it, "--stun-servers-file");
            }
            other => {
                warn!("Unknown option for sellbingle: {}", other);
                std::process::exit(2);
            }
        }
    }

    let passphrase = match passphrase {
        Some(p) => p,
        None => {
            warn!("sellbingle requires --passphrase <text>");
            std::process::exit(2);
        }
    };

    let (ops, app_id, asset_id, address) = setup_chain_ops(node_file, app_id, asset_id, passphrase);
    let bal_algos = loop {
        match ops.account_balance() {
            Ok(Some(b)) => break b,
            Ok(None) => break 0.0,
            Err(e) => {
                if let Some(ae) = e.downcast_ref::<AlgoError>()
                    && ae.kind == AlgoErrorKind::HostUnreachable
                {
                    tracing::error!("Algorand node unreachable: {}. Retrying in 60s...", ae);
                    std::thread::sleep(Duration::from_secs(60));
                    continue;
                }
                break 0.0;
            }
        }
    };
    if bal_algos <= 0.0 {
        warn!(
            "Account {} has zero/unavailable balance. Please fund it and retry.",
            address
        );
        std::process::exit(2);
    }
    tracing::info!("Using account {} (balance {:.6} ALGO)", address, bal_algos);

    let bingle = AlgoBingle::new(ops.clone(), app_id, asset_id);
    loop {
        match bingle.sell_bingle(app_id, asset_id, amount_units, price_micro) {
            Ok(txid) => {
                tracing::info!("sellbingle submitted (tx: {})", txid);
                break;
            }
            Err(e) => {
                if let Some(ae) = e.downcast_ref::<AlgoError>()
                    && ae.kind == AlgoErrorKind::HostUnreachable
                {
                    tracing::error!("Algorand node unreachable: {}. Retrying in 60s...", ae);
                    std::thread::sleep(Duration::from_secs(60));
                    continue;
                }
                warn!("sellbingle failed: {}", e);
                std::process::exit(1);
            }
        }
    }
}

fn req_value(it: &mut impl Iterator<Item = String>, name: &str) -> String {
    match it.next() {
        Some(v) => v,
        None => {
            warn!("{} requires a value", name);
            std::process::exit(2);
        }
    }
}

fn parse_u64(v: String, name: &str) -> u64 {
    match v.parse::<u64>() {
        Ok(n) => n,
        Err(e) => {
            warn!("Invalid value for {} '{}': {}", name, v, e);
            std::process::exit(2);
        }
    }
}

#[allow(dead_code)]
fn write_text_file(path: &str, content: &str) -> std::io::Result<()> {
    let mut f = fs::File::create(path)?;
    f.write_all(content.as_bytes())
}

/// Outcome of the pre-start check that the configured app is still supported (not superseded
/// by a newer app). Kept as a pure decision so it can be unit-tested without a live node.
#[derive(Debug, PartialEq, Eq)]
enum AppSupport {
    /// No app_id was configured; there is nothing to check.
    NoAppId,
    /// The app is current and clients may run against it.
    Supported,
    /// The app has been superseded by `successor`; the client must upgrade.
    Superseded { app_id: u64, successor: u64 },
}

/// Decide whether the configured app is still supported, given the app_id (if any) and the
/// successor pointer read from chain (`None` when the app is not superseded).
fn resolve_app_support(app_id: Option<u64>, successor_app: Option<u64>) -> AppSupport {
    match app_id {
        None => AppSupport::NoAppId,
        Some(app_id) => match successor_app {
            Some(successor) => AppSupport::Superseded { app_id, successor },
            None => AppSupport::Supported,
        },
    }
}

/// Describes the action to take on shutdown regarding static endpoint unregistration.
#[derive(Debug, PartialEq, Eq)]
// `Unregister` carries an `AlgoChainConfig` (~200 bytes since algo_ops 0.7.5 added the
// optional throttle/budget fields); this is a cold, single-use CLI action descriptor, so
// the size difference across variants is irrelevant. Box the field only if it ever gets hot.
#[allow(clippy::large_enum_variant)]
enum ShutdownAction {
    /// No static IP was configured; nothing to unregister.
    NoStaticIp,
    /// Static IP was configured but no app_id is available.
    NoAppId,
    /// Static IP and app_id are available but no passphrase.
    NoPassphrase,
    /// All parameters are available; unregister the endpoint.
    Unregister {
        app_id: u64,
        passphrase: String,
        algo_provider_config: Option<AlgoChainConfig>,
        asset_id: Option<u64>,
    },
}

/// Determine the shutdown action based on the current StartOptions.
/// The app_id_env parameter allows injecting the APP_ID environment variable for testability.
fn resolve_shutdown_action(
    opts: &bingle_core::api::bingle_api::StartOptions,
    app_id_env: Option<u64>,
) -> ShutdownAction {
    if opts.static_ip.is_none() {
        return ShutdownAction::NoStaticIp;
    }
    let app_id_opt = opts.app_id.or(app_id_env);
    match app_id_opt {
        None => ShutdownAction::NoAppId,
        Some(app_id) => match opts.algo_passphrase {
            Some(ref passphrase) => ShutdownAction::Unregister {
                app_id,
                passphrase: passphrase.clone(),
                algo_provider_config: opts.algo_provider_config.clone(),
                asset_id: opts.asset_id,
            },
            None => ShutdownAction::NoPassphrase,
        },
    }
}

fn install_ctrlc_handler(tx: Sender<()>) {
    if let Err(e) = ctrlc::set_handler(move || {
        tracing::info!(
            "Received shutdown signal (SIGINT/SIGTERM); sending message to main thread to exit"
        );
        let _ = tx.send(());
    }) {
        warn!("Failed to install signal handler: {}", e);
    }
}
