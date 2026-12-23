use crate::api::bingle_api::StartOptions;
use crate::util::config_utils;
use crate::util::logging::LogMode;
use algo_ops::AlgoChainConfig;
use std::net::{Ipv6Addr, SocketAddr};

/// Parse command-line arguments into [`StartOptions`].
///
/// Supported options:
///
/// ```text
///  --handle <handle>
///  <positional_handle> (if --handle not given)
///  --passphrase <text>
///  --relay
///  --static-ip <ipv4:port>   (IPv4 only; an IPv6 static endpoint is --static-ip6)
///  --static-ip6 <ipv6-addr>   (needs --static-ip, whose port it shares)
///  --stun-servers <list>
///  --stun-servers-file <file>
///  --ip-family <auto|v4|v6>
///  --nat64-prefix <addr/len>
///  --reject-legacy-advert-dates
///  --ipv6-triangle-test      (the default; kept so existing command lines work)
///  --no-ipv6-triangle-test   (turn the IPv6 triangle test off)
///  --best-ip-family          (the default; kept so existing command lines work)
///  --no-best-ip-family       (turn IP family ranking off, #601: register over IPv4 unless IPv4
///                             never answers)
///  --dtls13-accept           (answer DTLS 1.3 as well as 1.2 when a peer connects, #770)
///  --dtls13-originate        (offer DTLS 1.3, with 1.2 as the minimum, when connecting, #770)
///  --node-file <file>
///  --auto-migrate
/// ```
///
/// Note: `--auto-migrate` is tolerated here (it does not affect `StartOptions`, mirroring
/// `--debug`, to keep `StartOptions` stable for existing tests). Whether a run should perform the
/// one-time local migration is determined from the raw args by [`args_request_auto_migrate`], which
/// the `bingle_cli run` command consults after its on-chain successor check.
pub fn parse_start_options_from_args<I>(args: I) -> Result<StartOptions, String>
where
    I: IntoIterator<Item = String>,
{
    let mut it = args.into_iter();
    let mut handle: Option<String> = None;
    let mut algo_passphrase: Option<String> = None;
    let mut am_relay = false;
    let mut static_ip: Option<SocketAddr> = None;
    let mut static_ip6: Option<Ipv6Addr> = None;
    let mut stun_hosts: Option<Vec<String>> = None;
    let mut nat64_prefix: Option<String> = None;
    let mut algo_provider_config: Option<AlgoChainConfig> = None;
    let mut algo_network: Option<String> = None;
    let mut cli_app_id: Option<u64> = None;
    let mut cli_asset_id: Option<u64> = None;
    let mut node_app_id: Option<u64> = None;
    let mut node_asset_id: Option<u64> = None;
    let mut log_level: Option<String> = None;
    let mut log_mode = LogMode::Plain;
    let mut handle_cache_expiry: Option<std::time::Duration> = None;
    let mut ip_family = crate::api::bingle_api::IpFamily::Auto;
    let mut reject_legacy_advert_dates = false;
    let mut ipv6_triangle_test = true;
    let mut best_ip_family = true;
    let mut dtls13_accept = false;
    let mut dtls13_originate = false;
    let dangerous_debug = false;

    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--handle" => {
                let h = it.next().ok_or("--handle requires a value")?;
                handle = Some(h);
            }
            "--passphrase" => {
                let p = it.next().ok_or("--passphrase requires a value")?;
                algo_passphrase = Some(p);
            }
            "--relay" => {
                am_relay = true;
            }
            "--static-ip" => {
                let v = it.next().ok_or("--static-ip requires an <ip:port> value")?;
                let addr: SocketAddr = v
                    .parse()
                    .map_err(|e| format!("Invalid --static-ip '{}': {}", v, e))?;
                // The engine's public address is IPv4 (`last_public_addr4`); a relay's IPv6
                // static endpoint is --static-ip6.
                let v4 = crate::util::ip_addr::ipv4_socket_addr(addr).ok_or_else(|| {
                    format!(
                        "Invalid --static-ip '{}': it must be IPv4; give an IPv6 static endpoint with --static-ip6",
                        v
                    )
                })?;
                static_ip = Some(SocketAddr::V4(v4));
            }
            "--static-ip6" => {
                // Validated here; `bingle_cli run` reads it with args_static_ip6 (issue #500).
                let v = it
                    .next()
                    .ok_or("--static-ip6 requires an <ipv6-addr> value")?;
                static_ip6 = Some(parse_static_ip6(&v)?);
            }
            "--stun-servers" => {
                let v = it.next().ok_or("--stun-servers requires a value")?;
                stun_hosts = Some(config_utils::parse_stun_entries(&v)?);
            }
            "--stun-servers-file" => {
                let v = it
                    .next()
                    .ok_or("--stun-servers-file requires a <file> value")?;
                stun_hosts = Some(config_utils::parse_stun_entries_file(&v)?);
            }
            "--node-file" => {
                let v = it.next().ok_or("--node-file requires a <file> value")?;
                let (net, cfg, nid_app, nid_asset) = config_utils::parse_node_file_with_ids(&v)?;
                algo_network = net;
                algo_provider_config = Some(cfg);
                node_app_id = nid_app;
                node_asset_id = nid_asset;
            }
            "--log-level" => {
                let v = it
                    .next()
                    .ok_or("--log-level requires a value (trace|debug|info|warn|error)")?;
                log_level = Some(v);
            }
            "--log-mode" => {
                let v = it
                    .next()
                    .ok_or("--log-mode requires a value (Plain|ANSI|AWS|JS)")?;
                log_mode = match v.to_ascii_lowercase().as_str() {
                    "plain" => LogMode::Plain,
                    "ansi" => LogMode::ANSI,
                    "aws" => LogMode::AWS,
                    "js" => LogMode::JS,
                    _ => {
                        return Err(format!(
                            "Invalid --log-mode '{}': must be Plain|ANSI|AWS|JS",
                            v
                        ));
                    }
                };
            }
            "--app-id" => {
                let v = it.next().ok_or("--app-id requires a value")?;
                cli_app_id = Some(
                    v.parse::<u64>()
                        .map_err(|e| format!("Invalid --app-id '{}': {}", v, e))?,
                );
            }
            "--asset-id" => {
                let v = it.next().ok_or("--asset-id requires a value")?;
                cli_asset_id = Some(
                    v.parse::<u64>()
                        .map_err(|e| format!("Invalid --asset-id '{}': {}", v, e))?,
                );
            }
            "--handle-cache-expiry-secs" => {
                let v = it
                    .next()
                    .ok_or("--handle-cache-expiry-secs requires a <seconds> value")?;
                let secs = v
                    .parse::<u64>()
                    .map_err(|e| format!("Invalid --handle-cache-expiry-secs '{}': {}", v, e))?;
                handle_cache_expiry = Some(std::time::Duration::from_secs(secs));
            }
            "--nat64-prefix" => {
                let v = it
                    .next()
                    .ok_or("--nat64-prefix requires an <addr/len> value, e.g. 64:ff9b::/96")?;
                v.parse::<crate::util::nat64::Nat64Prefix>()
                    .map_err(|e| format!("Invalid --nat64-prefix: {e}"))?;
                nat64_prefix = Some(v);
            }
            "--ip-family" => {
                let v = it
                    .next()
                    .ok_or("--ip-family requires a value: auto|v4|v6")?;
                ip_family = v
                    .parse::<crate::api::bingle_api::IpFamily>()
                    .map_err(|e| format!("Invalid --ip-family: {e}"))?;
            }
            "--reject-legacy-advert-dates" => {
                reject_legacy_advert_dates = true;
            }
            "--ipv6-triangle-test" => {
                ipv6_triangle_test = true;
            }
            "--no-ipv6-triangle-test" => {
                ipv6_triangle_test = false;
            }
            "--best-ip-family" => {
                best_ip_family = true;
            }
            "--no-best-ip-family" => {
                best_ip_family = false;
            }
            "--dtls13-accept" => {
                dtls13_accept = true;
            }
            "--dtls13-originate" => {
                dtls13_originate = true;
            }
            "--debug" => {
                // Accept a --debug flag. The binary may use this to enable verbose output.
                // Intentionally no-op here to keep StartOptions stable for existing tests.
            }
            "--auto-migrate" => {
                // Accept the --auto-migrate flag. Intentionally no-op here (keeps StartOptions
                // stable like --debug); `bingle_cli run` detects it via args_request_auto_migrate
                // and performs the one-time local migration after its successor check.
            }
            s if s.starts_with('-') => {
                return Err(format!("Unknown option: {}", s));
            }
            // positional
            other => {
                if handle.is_none() {
                    handle = Some(other.to_string());
                } else {
                    return Err(format!("Unexpected positional argument: {}", other));
                }
            }
        }
    }

    let handle =
        handle.ok_or("Missing handle: provide --handle <handle> or a positional <handle>")?;

    if static_ip6.is_some() && static_ip.is_none() {
        return Err(
            "--static-ip6 requires --static-ip: the IPv6 static endpoint shares its port"
                .to_string(),
        );
    }

    // A node file and a flag that disagree on an id is the user's error: report it (#315) rather
    // than dropping the ids and failing later on the first thing that needs one.
    config_utils::check_node_and_cli_ids(node_app_id, node_asset_id, cli_app_id, cli_asset_id)?;

    // Try to resolve IDs; if none provided anywhere, leave as None to keep start flexible for tests.
    let (app_id_opt, asset_id_opt) = match config_utils::resolve_app_asset_ids(
        node_app_id,
        node_asset_id,
        cli_app_id,
        cli_asset_id,
    ) {
        Ok((a, b)) => (Some(a), Some(b)),
        Err(_) => (None, None),
    };

    Ok(StartOptions {
        handle,
        algo_passphrase,
        static_ip,
        am_relay,
        stun_servers: None,
        stun_hosts,
        algo_provider_config,
        algo_network,
        app_id: app_id_opt,
        asset_id: asset_id_opt,
        log_level,
        handle_cache_expiry,
        dangerous_debug,
        log_mode,
        wait_response_timeout: None,
        advert_ttl: None,
        ip_family,
        nat64_prefix,
        reject_legacy_advert_dates,
        ipv6_triangle_test,
        best_ip_family,
        dtls13_accept,
        dtls13_originate,
    })
}

/// Parse a `--static-ip6` value: an IPv6 address a relay may advertise (see
/// [`is_advertisable_ipv6`](crate::ddb::is_advertisable_ipv6)), without brackets or port (the
/// relay publishes it on its `--static-ip` port).
pub fn parse_static_ip6(value: &str) -> Result<Ipv6Addr, String> {
    let ip: Ipv6Addr = value.parse().map_err(|e| {
        format!(
            "Invalid --static-ip6 '{}': {} (expected an IPv6 address)",
            value, e
        )
    })?;
    if !crate::ddb::is_advertisable_ipv6(&ip) {
        return Err(format!(
            "Invalid --static-ip6 '{}': not a global IPv6 address (link-local, unique local, multicast, IPv4-mapped and unspecified addresses can't be advertised)",
            value
        ));
    }
    Ok(ip)
}

/// The `--static-ip6 <ipv6-addr>` value in the CLI args, if present (issue #500): the relay's
/// IPv6 static endpoint address, which it publishes on chain beside its `--static-ip` endpoint.
///
/// Kept out of `StartOptions`, like [`args_request_auto_migrate`], since only `bingle_cli run`'s
/// on-chain registration uses it. [`parse_start_options_from_args`] validates it too, so a bad
/// value fails the parse with the same error.
pub fn args_static_ip6(args: &[String]) -> Result<Option<Ipv6Addr>, String> {
    let mut found = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--static-ip6" {
            let v = it
                .next()
                .ok_or("--static-ip6 requires an <ipv6-addr> value")?;
            found = Some(parse_static_ip6(v)?);
        }
    }
    Ok(found)
}

/// True if `--auto-migrate` is present in the CLI args.
///
/// `bingle_cli run` consults this to decide whether to copy the user's local state from the
/// creator-blessed ancestor app into the current app on startup (a one-time, idempotent
/// `migrate_local`). Kept as a standalone predicate rather than a `StartOptions` field so the flag
/// does not perturb the many `StartOptions` construction sites (mirrors `--debug`/`--echo`).
pub fn args_request_auto_migrate(args: &[String]) -> bool {
    args.iter().any(|a| a == "--auto-migrate")
}
