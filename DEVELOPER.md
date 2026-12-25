# Bingle — Developer Guide

Build, test, and deployment reference for working on Bingle itself. If you are new here, start
with the [README](README.md) for an overview and quick start; this document covers the deeper
development workflow.

This repository contains a Rust library with Algorand helpers and the peer-to-peer comms engine. Mobile bindings are provided separately via the React Native JSI bridge in `bingle_jsi/`.

## Prerequisites
- Rust toolchain (stable) via [rustup](https://rustup.rs)

## Networks (mainnet, testnet, localnet)

The published CLI targets **Algorand mainnet** by default (see the [README](README.md) quick
start). For development you will usually want **testnet** or a **local** Algorand network instead.

The CLI selects the network and the Bingle app/asset ids from a node file passed with
`--node-file`. The repository ships a ready-made testnet configuration, `nodely_staging_testnet_node.json`,
which points at Algorand testnet and the deployed Bingle app/asset, so you can run against testnet
without supplying `--app-id` / `--asset-id`:

```bash
bingle_cli register --handle alice --passphrase "word1 ... word25" \
  --node-file nodely_staging_testnet_node.json --price-units 1

bingle_cli run --handle alice --passphrase "word1 ... word25" \
  --node-file nodely_staging_testnet_node.json
```

### Passing the account phrase

Every command that takes `--passphrase <text>` (`run`, `chat`, `logclient`, `register`, `migrate`,
`buybingle`, `sellbingle`, `checkrelays`), and `bingle_webserver`, can take the recovery phrase from
one of three places, in this order of precedence (issue #628):

1. `--passphrase <text>`: convenient interactively, but anything on the host that can list
   processes can read a process's arguments (`ps`, `/proc/<pid>/cmdline`), and so can a crash
   report or a process listing in a support session.
2. `--passphrase-file <path>`: a file holding the phrase; surrounding white space is ignored. Add
   `--remove-passphrase-file` to have the binary delete the file once it has read it, for a file
   written just for this start. This is what services should use.
3. The `BINGLE_PASSPHRASE` environment variable. The binary removes it from its own environment
   once read, so its child processes don't inherit it. On Linux, though, `/proc/<pid>/environ`
   still shows the environment the process started with, to the same user and to root, so a
   long-running service should use a file instead.

For example, to read the phrase into a mode 0600 file without it reaching your shell history (the
subshell keeps the `umask` and the variable from outliving the command):

```bash
(umask 077 && printf 'Recovery phrase: ' && read -rs P && echo && printf '%s' "$P" > tmp/phrase)
```

```bash
bingle_cli run --handle alice --passphrase-file tmp/phrase --remove-passphrase-file --node-file nodely_staging_testnet_node.json
```

The container start scripts (`scripts/docker_start.sh`, `scripts/docker_webserver_start.sh` and
`scripts/docker_gateway_start.sh`) take the phrase from the container's `PASSPHRASE` variable,
write it to a mode 0600 file on `/dev/shm` (a memory-backed file system; set `PASSPHRASE_DIR` to
use another directory), unset `PASSPHRASE`, and start the binary with `--passphrase-file <file>
--remove-passphrase-file`. The binary's arguments and environment then hold no phrase, and the
file is gone once it starts. The container's own configuration still holds `PASSPHRASE` (for
example `docker inspect`, or the ECS task's secret), as before.

Fund a testnet account for free from the
[Algorand testnet dispenser](https://bank.testnet.algorand.network/) (or `algokit dispenser fund`).

For a fully local Algorand network, start one with
[AlgoKit](https://github.com/algorandfoundation/algokit-cli) (`algokit localnet start`); the
localnet integration tests below use it.

## Interactive chat

`bingle_cli chat` is an interactive terminal chat client built on the same engine as `run`. It
sends and receives plaintext messages from a registered account, showing a prompt for the current
recipient and persisting the conversation to a BingleLocal **state file**.

```bash
bingle_cli chat [--handle <handle>|<handle>] [--passphrase <text>] \
  [--to <handle> | --to-id <id>] [--state_file <file>] [--node-file <file>] \
  [--app-id <id>] [--asset-id <id>] [--stun-servers <list>] [--stun-servers-file <file>] \
  [--store-forward <both|send|receive|none>] [--notify <url>] [--poll-interval <secs>] \
  [--no-retries] [--info|--debug]
```

### Flags

- `--state_file <file>` — a BingleLocal store holding the account keypair, known contacts, and
  message history. It is loaded on start and written back as you chat (sent and received messages,
  new contacts). A path that does not exist yet is treated as an empty first-run store. Once the
  account is registered in this file, later runs need neither `--passphrase` nor `--handle`.
- `--to <handle>` / `--to-id <id>` — the initial recipient. `--to` resolves the handle (via known
  contacts, else a chain lookup); `--to-id` targets an account id directly. Without either, the
  prompt starts as `User? > ` until you pick a recipient with `/<handle>`.
- `--handle <handle>` / `--passphrase <text>` — credentials for **first-run registration** (see
  below). Once the state file holds a registered account, both are optional and, if supplied,
  the stored values are used unless overridden.
- `--node-file <file>` — selects the Algorand network and Bingle app/asset ids (see
  [Networks](#networks-mainnet-testnet-localnet)); defaults to mainnet. Use
  `nodely_deployed_mainnet_node.json` to reach the public deployment.
- `--stun-servers-file <file>` / `--stun-servers <list>` — STUN servers for NAT traversal, as
  `host:port`, `ipv4:port` or `[ipv6]:port`. Optional: without them the node uses a built-in list
  (Cloudflare, Google, Nextcloud). The node resolves names at start and after a network change, in
  both address families. The repository's `stunservers.txt` holds the same list.
- `--ip-family <auto|v4|v6>` — which address families the UDP socket uses (default `auto`,
  dual-stack where the host has IPv6).
- `--nat64-prefix <addr/len>` — NAT64 prefix to use instead of discovering one, e.g. `64:ff9b::/96`,
  for test networks without DNS64.
- `--no-ipv6-triangle-test` — don't run the IPv6 triangle test (#499). The test is on by default
  (#587): a node must pass it before its IPv6 reachability counts as `Open`, and it publishes its
  IPv6 address as `endpoint6` in its advert once the test passes (withdrawn when a later test fails
  or the IPv6 mapping changes; global unicast addresses only). It is sent only to a relay that
  advertises an IPv6 endpoint. With it off, no `endpoint6` is published. `--ipv6-triangle-test` is
  still accepted. The app turns it off with `"ipv6_triangle_test": false` in its
  `react-native-bingle-jsi` configuration.
- `--no-best-ip-family` — register with the relay over IPv4 unless IPv4 never answers (#551),
  instead of over the IP family with the best connectivity (#601). Ranking is on by default: IPv4
  full cone or IPv6 open first, then native IPv6 behind a firewall, then IPv4 behind a cone NAT,
  then IPv4 behind a symmetric NAT or through NAT64, IPv6 on a tie; `--ip-family v4` or `v6` pins
  the family. `--best-ip-family` is still accepted. The app turns ranking off with
  `best_ip_family: false` in its `react-native-bingle-jsi` configuration.
- `--dtls13-accept` — answer DTLS (Datagram Transport Layer Security) 1.3 with the post-quantum
  `X25519MLKEM768` key exchange, as well as DTLS 1.2, when a peer connects (#770). It changes
  nothing until a peer offers DTLS 1.3. Off by default.
- `--dtls13-originate` — offer DTLS 1.3 with `X25519MLKEM768` when connecting to a peer, with DTLS
  1.2 as the minimum (#770). A peer that doesn't accept DTLS 1.3 answers DTLS 1.2 in the same
  handshake; a failed DTLS 1.3 handshake is never retried as DTLS 1.2. Off by default. A session is
  DTLS 1.3 only when the connecting side originates it and the other side accepts it. The app sets
  both with `dtls13_accept` and `dtls13_originate` in its `react-native-bingle-jsi` configuration.
- `--store-forward <both|send|receive|none>` — enable store-and-forward via the Sidewinder Mailbox
  (default `none`). `send` posts a message to the recipient's Mailbox when direct delivery gives up;
  `receive` polls your own Mailbox for messages left while you were offline; `both` does both. See
  [Store-and-forward](#store-and-forward-offline-delivery) below. Requires a Bingle app id, or chat exits
  with an error: the Mailbox node is discovered on-chain from the app id and reached over mutual
  Transport Layer Security (mTLS), the only way to reach a node.
- `--notify <url>` — bingle_notify gateway URL to nudge an offline recipient (a content-free push so
  their client wakes and picks up the message). Off when omitted.
- `--poll-interval <secs>` — period of the receive-side backstop Mailbox poll. Only has effect with
  the receive gate on (`--store-forward both|receive`); defaults to 20s when omitted. `0` reads the
  Mailbox once on start, for messages left while offline, and not again.
- `--no-retries` — send each message once and report failure immediately, instead of queuing it for
  background retry. Not needed with store-and-forward send — see
  [Store-and-forward](#store-and-forward-offline-delivery).
- `--info` / `--debug` — chat logs at `WARN` by default to keep the prompt clean; raise the level to
  see connection/session detail.

### Store-and-forward (offline delivery)

By default chat delivers directly, peer to peer, and a message to an offline recipient is queued and
retried until they come back. `--store-forward` adds a Sidewinder Mailbox as a durable relay so a
message survives even if neither party is online at the same time.

- **Send (`--store-forward send` or `both`)** — when a direct send can't reach the recipient, the
  sealed message is posted to their Mailbox and reported as `↪ queued to their mailbox`; they read it
  on their next poll. If the post itself can't complete, the message falls back to the normal
  retry/queue (nothing is dropped).
- **Receive (`--store-forward receive` or `both`)** — chat polls your own Mailbox on connect and then
  every `--poll-interval` seconds, so anything left for you while you were offline is picked up and
  shown like a real-time message. Real-time delivery normally beats the poll, so this is a safety net.

**`--no-retries` is not needed with `--store-forward`.** With the send gate on, an offline send is
handed off to the Mailbox on the first give-up rather than retried, so you get store-and-forward
delivery without `--no-retries`. Leaving retries on is in fact safer: if the Mailbox post can't
complete on the first attempt (e.g. the node is briefly unreachable), the message stays queued and
keeps retrying both direct delivery and the forward until one lands. `--no-retries` only matters when
store-and-forward send is **off**, where it stops a failed direct send from lingering in the queue.

A full offline round-trip therefore uses `--store-forward both` on both ends: the sender's give-up
posts to the recipient's Mailbox, and the recipient's poll drains it on reconnect.

### First-run registration flow

Chat can only run from a **registered** account. On start it resolves the account status from the
state file and the chain, then:

- **Already registered** (state file has a registered keypair) → starts straight away; no
  `--passphrase`/`--handle` needed.
- **No account yet** → pass a funded `--passphrase` and a `--handle`; chat imports the account and
  registers the handle on-chain on first run, then persists it to `--state_file`. (Or register
  ahead of time with `bingle_cli register` and just point chat at the same state file.)
- **Funded but no handle** → pass `--handle` to register it.
- **Not sufficiently funded** → chat prints the address and the ALGO shortfall and exits; fund the
  account and re-run.

### In the REPL

- The prompt shows the current recipient: `[bob] > ` when one is set, or `User? > ` when none is.
- A plain line is sent to the current recipient. On an interactive terminal the line you typed is
  the transcript entry — it is not reprinted.
- `/<handle>` switches the recipient. The handle is prefix-resolved to its canonical registered
  form (e.g. `/echo` → `echo-test-1`), which becomes the new prompt; an unknown prefix prints an
  error and keeps the previous recipient.
- Received messages print above the prompt as `sender: text`.
- `!exit` or Ctrl-D exits cleanly (the engine stops and the state file is saved).

### Worked example: the public echo peer

A handle registered as `echo-test-1` runs on the deployed mainnet as an echo peer — it replies
`Echo: <text>` to whatever it receives — so you can try chat end to end without running your own
peer. Point chat at the mainnet node file and the shipped STUN list, and chat to `echo-test-1`:

```bash
bingle_cli chat --node-file nodely_deployed_mainnet_node.json \
  --passphrase "word1 ... word25" --handle <my-handle> \
  --to echo-test-1 --state_file tmp/<my-handle>_state.json \
  --stun-servers-file stunservers.txt
```

On first run this registers `<my-handle>` on mainnet (the `--passphrase` must name a funded
account); on later runs the account is read from the state file, so `--passphrase`/`--handle` can be
dropped. Then type a message:

```
[echo-test-1] > Hello, echo
echo-test-1: Echo: Hello, echo
[echo-test-1] > !exit
```

Both the sent line and the echoed reply are persisted to `tmp/<my-handle>_state.json`.

Both the sent line and the echoed reply are persisted to `echo-test-1.json`.

## Receiving messages for a mailer (logclient)

`bingle_cli logclient` runs as a registered account and hands on every text message it receives, for
a mailer to forward (epic #63: support messages forwarded by email). It is `chat` without the
prompt: it takes the same connection flags and `--state_file`, receives the same way (real-time
delivery, plus the Sidewinder Mailbox poll), and drops the same messages (protocol messages,
blocked senders, and a second copy of a message already received). It never sends.

```bash
bingle_cli logclient --state_file tmp/support_state.json --maildir tmp/support_maildir --from support@example.com --node-file nodely_deployed_mainnet_node.json --stun-servers-file stunservers.txt
```

- **Maildir output** (`--maildir <dir> --from <address>`): each message becomes one email file in
  `<dir>/new/`, for `scripts/mailer.sh` to send and delete (see [SUPPORT_EMAIL.md](SUPPORT_EMAIL.md)
  for the whole pipeline and the SES setup). A file is written into `<dir>/tmp/`,
  flushed to disk and renamed into `new/`, so `new/` never holds a partial file; the folders are
  created if missing. `--from` is the address the emails come from, which must be a verified
  Amazon Simple Email Service (SES) identity.
- **The email** is a minimal RFC 5322 message with CRLF line endings, so it can be sent as-is:
  `Date` (the sent time), `From: "<handle> (Bingle)" <from address>`,
  `Subject: Bingle message from <handle>`, `Message-ID: <<message id>@bingle>`,
  `X-Bingle-Sender` (the sender's Bingle id, or its handle when the id is not known),
  `MIME-Version`, `Content-Type: text/plain; charset=utf-8` and `Content-Transfer-Encoding`
  (`8bit`, or `quoted-printable` when a line is longer than 998 bytes). There is **no `To:`**: the
  mailer adds the recipient. Control characters are removed from every header value that comes
  from a sender, so a crafted handle cannot add a header.
- **Without `--maildir`**, each message is written to stdout as one JSON line, flushed as it
  arrives: `{"id": "...", "sender": "<handle>", "sender_id": "<id or null>", "sent_time": <epoch ms>, "text": "..."}`.
- **stdout carries messages only.** All logging goes to stderr, at `INFO` by default.
- **What the state file keeps** (issue #724). Once a message has been written to the Maildir (or
  stdout), or the spam limit has dropped it, it is removed from the state file's history. The state
  file keeps only its message ID, the time, and a copy key: a SHA-256 digest of the sender's handle,
  the signed send time and the text, which matches a second copy of the message without keeping its
  text or sender. These entries are in the app record `logclient.delivered` and expire after 30 days
  (`DELIVERED_EXPIRY_MILLIS`); a copy arriving after that is handed on as a new message. If the
  record would pass the app record size limit (256 KiB, about 1,700 entries), the oldest entries
  are dropped first and a warning is logged. The senders are still kept as contacts, as `chat` keeps
  them.
- **Upgrading.** A state file without `logclient.delivered` was written by an older `logclient`.
  On its first start, every message in its history is taken as handed on: it moves into the record
  (timed by when it was received, so ones over 30 days old go at once) and its text is removed.
- **Hand on, then save.** Each message is written to the Maildir (or stdout) before the state file
  is saved, so a crash cannot leave a message in the saved history that was never handed on. The
  save that records a message as handed on is the one that removes its text. A message whose write
  fails is logged as an error and kept in the history, text and all; after the next message that
  is written, it is written too, oldest first.
- `--state_file <file>` is required. On a first run, pass `--passphrase` (and `--handle` to register
  a new account), exactly as for [chat](#first-run-registration-flow); afterwards the state file is
  enough, so the phrase need not stay on the command line of a long-running process.
- `--store-forward receive` is the default, so messages held while `logclient` was offline are
  picked up on start and every `--poll-interval` seconds (default 20; `0` reads it on start only,
  for a client real-time delivery reliably reaches). `--store-forward none` takes
  direct delivery only; `send` and `both` are refused.
- **Spam limit** (`--spam-limit <n>`): once a sender has had `n` messages handed on in a UTC day,
  its later messages that day are dropped, keeping only their IDs as above, until the next UTC
  midnight. A sender is counted by its Bingle id, or by its handle for a Mailbox message from
  someone who isn't a contact yet. The day's counts are kept in the state file (app record
  `logclient.spam_limit`), so a restart doesn't reset them. The first suppressed message from a
  sender each day logs `suppressed messages from <sender> (limit <n> reached)` to stderr, then a
  running count at most once an hour. Without the flag there is no limit.
- Ctrl-C or SIGTERM stops any further Mailbox reads, saves the state file, stops the engine and
  saves again; a second signal exits at once. If a message is still being handled after 10
  seconds, the save goes ahead without waiting for it, so shutdown can't hang. A message handler
  or Mailbox batch that waits for, or holds, the client lock for a second or more is logged.

The chat flags that only affect sending or the prompt (`--to`, `--to-id`, `--no-retries`,
`--notify`, `--plain`) are refused.

## Post-Checkout Setup

To automate the resolution of merge conflicts in `.build_number` files, you must configure a custom merge driver locally. This only needs to be done once after cloning the repository:

```bash
git config merge.build-number-merge.name "Maximize build number merge driver"
git config merge.build-number-merge.driver "./scripts/merge_build_number_driver.sh %O %A %B"
```

## Repository layout
- Active library root: `src/lib.rs` re-exports modules from `src/blockchain/` (e.g., `bingle_core::algo_ops`).
- Rust tests live under `tests/`, organised by module (e.g. `tests/api/`, `tests/dtls/`, `tests/blockchain/`).
- Test helpers shared across test targets are in `tests/test_util.rs` and `tests/setup_localnet.rs`.

## Public API surface
The supported public interface of the published crates (`bingle_core`, `bingle_local`,
`bingle_cli`), the line between supported API and in-workspace-internal `pub`, and the
doc-comment conventions for public items are documented in
[`docs/api-surface.md`](docs/api-surface.md). Generate the reference locally with
`cargo doc --open`.

## Running Desktop (Rust) Tests

Tests are organised into named Cargo test targets. All targets are defined in `Cargo.toml`.

### Test targets

| Target | Command | Description |
|---|---|---|
| `unit` | `cargo test --test unit` | All unit tests — no external resources required, including `bingle_core`, `bingle_jsi`, `bingle_local`, and `bingle_webserver`. |
| `integration` | `cargo test --test integration` | Tests requiring localnet or internet access. |
| `flaky` | `cargo test --test flaky` | Tests that are inherently timing-sensitive. Always run; target-driven. |
| `all` | `cargo test --test all` | All 451 tests combined (unit + integration + flaky). |
| `dtls_peer_worker_stage1` | `cargo test --test dtls_peer_worker_stage1` | Standalone DTLS peer worker stage 1 tests. |
| `endpoint_available` | `cargo test --test endpoint_available` | E2e: checks a testnet relay endpoint is reachable. |
| `ping_registered_node` | `cargo test --test ping_registered_node` | E2e: pings a registered node on testnet. |

### Running unit tests (no external dependencies)

```bash
cargo test --test unit
```

### Running all tests

```bash
cargo test --test all
```

To run all unit tests crate-by-crate and print a summary at the end, use:

```bash
bash scripts/run_unit_tests.sh
```

The runner fails an individual test after 20 seconds by default and runs timed tests in parallel. To use a different limit, set `UNIT_TEST_TIMEOUT_SECONDS`, for example:

```bash
UNIT_TEST_TIMEOUT_SECONDS=60 bash scripts/run_unit_tests.sh
```

The default is two parallel test jobs. To control the number of parallel test jobs, set `UNIT_TEST_JOBS`, for example:

```bash
UNIT_TEST_JOBS=4 bash scripts/run_unit_tests.sh
```

Localnet tests will **fail** (not skip) if algokit localnet is not running. Internet tests require live network access.

### Running localnet integration tests

Localnet tests require a running Algorand localnet. Start one with [algokit](https://github.com/algorandfoundation/algokit-cli):

```bash
algokit localnet start
cargo test --test integration
```

Or run the full suite including localnet:

```bash
algokit localnet start
cargo test --test all
```

Localnet is expected at `http://localhost:4001` with the standard algokit token. If localnet is not running, any test that requires it will fail immediately with a clear error message.

### Running from RustRover (JetBrains)

Pre-configured Run Configurations are provided in the `.run` directory and appear automatically in the RustRover UI. Select the desired configuration from the dropdown and click **Run**.

## Mobile Bindings

Mobile (iOS/Android) bindings are produced by the React Native JSI bridge in `bingle_jsi/`, which generates its bindings from the Rust code via [uniffi](https://mozilla.github.io/uniffi-rs/). See `bingle_jsi/README.md` for building and testing those.

## Contributing

External contributions are welcome via pull request:

1. Fork the repository (or create a branch if you have push access) off `staging`.
2. Make your change with tests, keeping tests in the `tests/` tree per the project layout above.
3. Ensure `cargo test --test unit` passes with no warnings and `scripts/run_quality_checks.sh --strict` is clean.
4. Open a PR against `staging` describing the change.

Releases (crates.io and npm) are cut by the maintainers with `scripts/release.sh`, which hands the
publishing to the `deploy.yml` workflow — see `RELEASING.md`.

## Publishing a release

See `RELEASING.md`: TestNet relays are rolled from `staging` with `scripts/roll_relays.sh`, a release
fast-forwards `deployed` to the commit TestNet ran (`scripts/release.sh`), and `deploy.yml` publishes
the crates and the npm module through Trusted Publishing, with no stored registry token.

## Release hygiene: scanning for leaked build paths

Compilers can embed the build machine's absolute paths (e.g. `/Users/<you>/...`,
`~/.cargo/registry`) into shipped binaries, exposing the builder's username and
filesystem layout. `scripts/scan_native_leaks.sh` guards against this. The
needles are derived from the live environment and generic home roots at run
time, so the script itself carries no personal identifiers.

```bash
# Scan native libraries (.so/.a/.dylib) under one or more paths.
# The iOS and Android build scripts call this automatically after linking.
bash scripts/scan_native_leaks.sh <file-or-dir> [more...]

# Build and scan the distributable packages before publishing.
bash scripts/scan_native_leaks.sh --cargo      # cargo `.crate` tarballs (bingle_core, bingle_local)
bash scripts/scan_native_leaks.sh --npm        # npm `.tgz` (react-native-bingle-jsi)
bash scripts/scan_native_leaks.sh --packages   # both of the above
```

The `--cargo` / `--npm` modes package the crates (`cargo package --no-verify`)
and the npm module (`npm pack`), extract each archive into `tmp/leak-scan/`, and
scan every file inside — so a leak in a bundled native library or a generated
text file is caught before it reaches crates.io or npm. Any embedded build path
makes the scan exit non-zero, so it can gate a release in CI.

## Environment Variables

- `BINGLE_ALGO_DEBUG`: Set to `true` or `1` to enable verbose logging for Algorand blockchain operations (algod/indexer requests, transaction preflights, etc.). Disabled by default.
- `MEASURE_MEMORY`: Set to `1` to enable peak memory usage reporting in Docker containers.
- `BINGLE_PASSPHRASE`: the account's recovery phrase, for `bingle_cli` and `bingle_webserver` when neither `--passphrase` nor `--passphrase-file` is given. See [Passing the account phrase](#passing-the-account-phrase) for its limits.

## Docker Support

This project provides separate Dockerfiles for the application and integration tests:
- `Dockerfile`: Contains `base`, `cli`, and `webserver` stages.
- `Dockerfile.tests`: Contains the `tests` stage for running integration tests in an environment that matches the runtime.

All Docker builds are "runtime-only", meaning they expect the Rust binaries to be prebuilt on the host (e.g., using `cargo zigbuild` for cross-compilation to Linux musl).

The build context is an allowlist (`.dockerignore`): the runtime assets, the `scripts/docker_*.sh` start scripts, `target/<triple>/debug/bingle_cli` and `bingle_webserver`, and `target/docker/test_bin`, where `build_tests_image.sh` stages the test binary. A new file an image copies must be added there.

### Build the Application Image

To build the CLI or Webserver images, use the provided scripts. By default, they target `aarch64-unknown-linux-musl` and use `cargo-zigbuild`.

```bash
# Build the CLI image (bingle:local)
bash scripts/build_cli_image.sh

# Build the Webserver image (bingle-webserver:local)
bash scripts/build_webserver_image.sh
```

### Build the Test Image

To build the integration test image, use:

```bash
# Build the test image (bingle-tests:local)
bash scripts/build_tests_image.sh --test <test_name>
```

Example: `bash scripts/build_tests_image.sh --test endpoint_available`

### Running Testnet Integration Tests

For a full end-to-end test run involving multiple Docker containers (relays, STUN servers, and the test runner), use:

```bash
bash scripts/run_testnet_tests.sh
```

### Measuring Peak Memory Usage

#### 1) Container-Side (Automatic)

The `cli`, `webserver`, and `tests` Docker containers can report their own peak memory usage just before they exit. To enable this, set the `MEASURE_MEMORY=1` environment variable when running the container:

```bash
docker run --rm -e MEASURE_MEMORY=1 bingle:local
```

For the test suite scripts (`scripts/run_testnet_tests.sh` and `scripts/run_webserver_testnet.sh`), setting `MEASURE_MEMORY=1` will propagate this setting to all started containers (relays, pingable, webserver, and test runners) and consolidate their peak memory reports into a single summary at the end of the run.

#### 2) Host-Side Monitoring

A standalone script is provided to monitor any running container from the host by polling `docker stats`. This is useful for long-running containers or those you don't want to modify:

```bash
# Monitor a container named 'bingle_webserver' with 0.5s polling interval
bash scripts/measure_memory.sh bingle_webserver 0.5
```

The script will track and display the highest memory usage observed until the container stops or you press Ctrl+C.

## AWS Deployment

You can deploy the Bingle Relay server to AWS using the provided CloudFormation templates and deployment script.

### Prerequisites
- AWS CLI configured with appropriate permissions.
- Docker installed and running.

### Deploying a Relay

To deploy a relay server to AWS ECS (using an EC2 cluster with Graviton `t4g.nano` by default):

```bash
bash aws/deploy_relay.sh --handle "my-relay" --passphrase "my-secret-passphrase"
```

### Express Mode (Faster Deployment)

If you want a faster and simpler deployment, you can use the `--express` flag. This uses **AWS Fargate** instead of EC2, which skips the time-consuming process of provisioning EC2 instances and waiting for them to join the cluster.

```bash
bash aws/deploy_relay.sh --handle "my-relay" --passphrase "my-secret-passphrase" --express
```

**Why use Express Mode?**
- **Speed**: Deploys in minutes rather than 10-15 minutes.
- **Simplicity**: Fewer AWS resources to manage (no ASGs, Launch Templates, or Instance Profiles).
- **Cost**: For low-traffic relays, Fargate is often more cost-effective as you only pay for the exact CPU/Memory used by the container.

Options:
- `--express`: Use Fargate-based deployment (recommended for rapid setup).
- `--instance-type`: EC2 instance type (default: `t4g.nano`, only used if NOT in express mode).
- `--port`: UDP port to expose (default: `12121`).
- `--stack-name`: CloudFormation stack name.
- `--region`: AWS region.
- `--auto-migrate`: at start, migrate the relay account from a blessed ancestor app when it is registered there but not yet on the configured app. Migration copies the handle, `allow_relay` and `allow_static`, so no manual `bingle_cli migrate` or admin step is needed after an app migration. Without it, an un-migrated relay refuses to start and names the command to run.
- `--dtls13-accept 0|1`: `1` starts the relay with `--dtls13-accept`, so it answers DTLS (Datagram Transport Layer Security) 1.3 with the `X25519MLKEM768` group as well as DTLS 1.2 (issue #770); `0` turns that off. It sets the stack's `Dtls13Accept` parameter. Left out, an existing stack keeps its value and a new one gets `0`. This is for field-testing DTLS 1.3 on TestNet: `1` is refused for a relay whose node file is a MainNet one, until issue #762 turns DTLS 1.3 on for every relay.

The script will:
1. Build the relay Docker image for the `linux/arm64` platform.
2. Create an ECR repository and push the image.
3. Deploy a CloudFormation stack containing a VPC, ECS Cluster, IAM roles, Secrets Manager secret, SSM parameters, and the ECS Service.
4. Create a CloudWatch Dashboard for monitoring CPU and Memory.

### IPv6 (dual stack)

Both relay templates and the email gateway template are dual stack (issue #502): the VPC has an Amazon-provided IPv6 block, the subnet assigns IPv6 addresses, a `::/0` route goes through the internet gateway, and every IPv4 security group rule has an IPv6 twin. IPv4 is unchanged. IPv6 addresses are public (no NAT) and free, while a public IPv4 address costs $0.005 an hour, which is kept for IPv4-only clients.

- **Express, and the email gateway in an express relay's task (Fargate, `awsvpc` networking):** a task gets an IPv6 address only when the Elastic Container Service (ECS) account setting `dualStackIPv6` is enabled in the region. It is a one-off per account and region, which the templates do not change. Check it with `aws ecs list-account-settings --effective-settings --name dualStackIPv6 --region <region>`, and if it is not `enabled`, an account administrator turns it on with `aws ecs put-account-setting-default --name dualStackIPv6 --value enabled --region <region>`.
- **EC2 mode (host networking):** the container shares the instance's network interface, which gets its IPv6 address from the subnet when the instance launches. No account setting is needed. An instance launched before the stack became dual stack has an interface with no IPv6 address, and a stack update never replaces the instance (the Auto Scaling group has no update policy). So every deploy of an existing ec2 stack, and so every `scripts/roll_relays.sh`, gives it one first (issue #502, `aws/lib/ec2_ipv6.sh`):
  - it finds the instance through the stack's Auto Scaling group, and its primary network interface;
  - when the subnet has an IPv6 block and the interface has no IPv6 address, it runs `aws ec2 assign-ipv6-addresses --network-interface-id <eni> --ipv6-address-count 1`, then waits until 150 seconds have passed since (`IPV6_SETTLE_SECONDS`) before the relay task is replaced, so `docker_start.sh` finds the address when the new task starts;
  - otherwise it logs one line and changes nothing; `--dry-run` prints the assignment it would make; a failed lookup or assignment is a warning, and the relay keeps running over IPv4.

  The ECS-optimised Amazon Linux 2023 image configures an address added after boot by itself: systemd-networkd's DHCPv6 client renews the lease every 70 seconds and picks the new address up. If a relay's log still shows `No external IPv6 address` after the roll, check the address reached the instance with `aws ssm send-command --instance-ids <instance> --document-name AWS-RunShellScript --parameters 'commands=["ip -6 addr show scope global"]' --region <region>`, then restart the relay with `aws ecs update-service --cluster <cluster> --service <service> --force-new-deployment --region <region>`. Replacing the instance also works, with the relay down meanwhile: `aws autoscaling start-instance-refresh --auto-scaling-group-name <asg> --region <region>`.
- **Existing stacks** become dual stack on their next deploy, full or `--redeploy-only` (and so on the next `scripts/roll_relays.sh`), since a redeploy now applies the checked-out template (#528). The networking changes are outside a roll's expected changes, so the roll shows them and asks before executing, unless `--yes`.
- **Address lifecycle:** a task's IPv6 address belongs to its network interface for the task's lifetime and changes only when the task is replaced, the same lifecycle as the relay's on-chain static endpoint (issue #500): published at start and cleared on SIGTERM. The relay containers' `StopTimeout` is 120 seconds, far longer than the 3-5 seconds the clear transaction takes to confirm, and the service stops the old task before it starts the new one. So no IPv6 Elastic IP or load balancer is needed.
- `scripts/docker_start.sh` detects the external IPv6 address (or takes it from `EXTERNAL_IP6`) and, when it is global unicast and the relay has a `--static-ip`, passes it as `--static-ip6`, so the relay publishes it on chain beside its IPv4 endpoint (issue #500). The relay listens on IPv6 once the dual-stack socket (issue #494) is in its build.

### Redeploying after a change

If you have made changes to the code and want to redeploy the relay:

1. **Full redeploy** (re-runs CloudFormation):
   ```bash
   bash aws/deploy_relay.sh --handle "my-relay" --passphrase "my-secret-passphrase"
   ```
   The stack references the pushed image by its digest, so any rebuilt image (even under an unchanged `.build_number`) is a change that CloudFormation deploys. If CloudFormation does not redeploy the service, the script forces a new ECS deployment. It reports success only once the service is running the pushed image.

2. **Redeploy** (applies the checked-out template and the new image, keeping every other parameter's value):
   ```bash
   bash aws/deploy_relay.sh --handle "my-relay" --redeploy-only
   ```
   The passphrase is not needed: it stays in the stack's Secrets Manager secret. The template is the one the stack was made from (`aws/relay_stack.yaml` for an ec2 stack, which has an `InstanceType` parameter, otherwise `aws/relay_express.yaml`). The update goes through a CloudFormation change set (`aws/lib/changeset.sh`, issue #528):
   - its resource changes are printed first;
   - it runs without asking when it only replaces the task definition and updates the service (a new image, or a task definition change such as a new environment variable);
   - anything else (IAM, networking or security groups, another replacement, an added or removed resource) asks y/N first; `--yes` runs it without asking;
   - a template parameter the stack lacks takes its default, and one with no default stops the redeploy (do a full deploy);
   - an empty change set (same image, same template) changes nothing, and the service is restarted on its image, so a redeploy always restarts the relay once;
   - `--dry-run` creates and prints the change set, then deletes it, without building, pushing or changing anything.

Either form builds the image first. Add `--no-build` to deploy an image already built as `bingle-relay:<tag>` (with `scripts/build_cli_image.sh --platform linux/arm64 --tag bingle-relay:<tag>`), as `scripts/roll_relays.sh` does.

### Rolling every relay of a network (`scripts/roll_relays.sh`)

Once more than one relay runs, `scripts/roll_relays.sh` redeploys all of a network's relays onto one commit, checks each one started, and records the roll (issue #399). Which relays you run is your own deployment, so they are listed in an inventory file outside this repository; `aws/relays.example.env` documents the format (one `RELAY=<handle> <stack> <region> <ec2|express> <node file>` line per relay). Point `BINGLE_RELAYS_FILE` at it, set `BINGLE_NETWORK` to `testnet` or `mainnet`, sign in to the network's AWS account, and run from a clean checkout:

```bash
scripts/roll_relays.sh --dry-run
```

```bash
scripts/roll_relays.sh
```

- **TestNet** rolls the commit checked out, which must be on `origin/staging` (normally its head). **MainNet** rolls only `origin/deployed`, and only when its `vX.Y.Z` tag names it. The image is tagged `X.Y.Z-<commit>` on TestNet and `X.Y.Z` on MainNet.
- Before changing anything it refuses an AWS account other than the inventory's `ACCOUNT_ID`, an inventory for another network, and a stack whose `Handle` or `NodeFile` differs from the inventory.
- The relay image is built once, as `bingle-relay:<tag>`. Every relay runs the same image, since its handle and passphrase come from its stack.
- Relays roll one at a time, in inventory order, with `deploy_relay.sh --redeploy-only --no-build`, which pushes and deploys that image without rebuilding it. Each redeploy also applies the checked-out template through a change set (see "Redeploying after a change" above, issue #528), so template changes ship with the roll. Before it builds or changes anything, a pre-flight creates, prints and deletes every stack's change set (issue #548). A stack that cannot be previewed stops the roll there. The stacks whose change sets go beyond the expected task definition and service update are listed, and the roll asks once whether to roll them all; a refusal changes no stack, and `--yes` answers yes. During the roll, a stack whose real change set has only the changes approved at the start runs without asking again; one with a change that was not approved stops at a y/N prompt for that stack, and a refusal there stops the roll as a failure would. The roll also refuses a stack whose template (ec2 or express) differs from the inventory's mode. `--dry-run` is the pre-flight alone. Each must then log a start of this commit's build (`Bingle CLI starting ... (git <sha>`) within `START_TIMEOUT` seconds (300), and no `RELAY STARTUP ABORTED`. The first failure stops the roll and the remaining relays keep their old image.
- **The email gateway (MainNet):** an inventory may also have `GATEWAY=<gateway stack> <relay stack> <region>` lines (issue #489). After every relay has rolled, the gateway image is built once, as `bingle-gateway:<tag>`, and each gateway is deployed with `deploy_gateway.sh --redeploy-only --no-build`, which keeps its recipient, sender and other settings. The gateway runs in its relay's task (issue #672), so this sets that relay stack's gateway image and restarts the relay a second time. It must then log a start of this commit's build in `/bingle/gateway/<stack>`. A failed gateway fails the roll; the relays keep the new image. A `GATEWAY` line in a TestNet inventory is refused, since there is no TestNet gateway.
- `--check-relays <ACCOUNT>` also runs `bingle_cli checkrelays` afterwards, as the account file `<ACCOUNT>.json` in `BINGLE_ACCOUNTS_DIR`.
- The roll is recorded as a GitHub deployment in the `testnet` or `mainnet` environment (commit, version, image tag, relay and gateway counts and outcome; no AWS account, stack or handle, as the repository is public). The release checks the `testnet` record. `BINGLE_NO_RECORD=1` skips it.
- `--dtls13-accept 0|1` sets every relay stack's `Dtls13Accept` in the same change set as the new image, so each relay restarts once. Left out, each stack keeps its value. A stack from before the parameter takes its default, `0`. `--dtls13-accept 1` is refused on MainNet. If the network already runs this commit, add `--force` to change only the setting, for example: `scripts/roll_relays.sh --dtls13-accept 1 --force`
- `scripts/roll_relays.sh --check-inventory <file>` checks an inventory file without AWS.

### Shutting Down and Deleting Resources

To shut down the relay and delete all AWS resources created by the CloudFormation stack:

```bash
bash aws/destroy_relay.sh --stack-name "bingle-relay"
```

Options:
- `--stack-name`: The name of the stack to delete (default: `bingle-relay`).
- `--region`: AWS region.
- `--delete-repo`: Also delete the ECR repository (useful for a complete cleanup).

### Deploying the email gateway

The gateway that forwards messages sent to one account (such as the app's report account) to an
email address runs as two more containers in an express relay's task (issue #672), with its storage,
permissions and alarms in a gateway stack of its own:
`aws/deploy_gateway.sh --relay-stack <relay stack> --to <inbox> --from <verified address>`. See
[SUPPORT_EMAIL.md](SUPPORT_EMAIL.md#deploying-on-aws) for the first deploy, which imports the
account, for redeploying, and for moving a gateway deployed before #672 into its relay's task.

### A TestNet test peer on an Open IPv6 network (`aws/test_peer.sh`)

Some checks need a peer whose network lets unsolicited UDP in on any port, so that the IPv6 triangle test succeeds (`Open`), such as the 0.4.0 post-release checks for #587 and #501. Home routers usually filter inbound IPv6, and some (Starlink's, for one) can't be changed. `aws/test_peer.sh` creates a temporary EC2 instance for this in the TestNet account, from `aws/test_peer.yaml`:

- its own dual-stack VPC, with a public IPv4 and a public IPv6 address;
- a security group that allows inbound UDP on ports 1024 to 65535, over IPv4 and IPv6, and no other inbound traffic, or with `--inbound closed`, no inbound traffic at all;
- no SSH: the shell is a Session Manager (SSM) session, so the AWS CLI's Session Manager plugin is needed;
- `bingle_cli` runs from the `bingle-relay` image in the account's Elastic Container Registry (ECR), with host networking, so it sees the instance's own addresses.

Run it after `source ~/.config/bingle/bingle_env.sh testnet`. It refuses any other network.

1. Create it: `aws/test_peer.sh up`
2. Run the check (below), or open a shell with `aws/test_peer.sh shell`. The shell prints the commands to paste there: pull the image (the newest version tag, or `--tag x.y.z`); start `bingle_cli chat` in a detached container, so it outlives the session, after prompting for a TestNet account's passphrase; watch its log; and attach to send. Fill in `--handle` (the account's own) and `--to`. The passphrase is typed into the session; it stays in the container's arguments until `down` deletes the instance.
3. Delete it when the check is done: `aws/test_peer.sh down`. It costs a few cents an hour while it runs.

#### The IPv6 triangle check (#653)

`aws/test_peer.sh triangle` runs `bingle_cli run` on the peer for two minutes (`--seconds` to change it) and prints the client's triangle and NAT lines, then a verdict line such as `VERDICT ipv6_triangle=Succeeded ipv4_nat=FullCone no_corner_lines=0 inbound_udp=open`. With `--relay-logs` it also prints the relays' CloudWatch lines for the peer's addresses, so the corner relay's TriangleTest3 and its outcome show.

Use a registered TestNet account that nothing else is running as: the run moves its registration to the peer. The passphrase file holds the phrase and nothing else. The phrase is stored in a temporary SSM SecureString parameter that only the peer can read, copied to a file in `/dev/shm` that `bingle_cli` deletes once read, and the parameter is deleted when the run ends. It never appears in a command line or in the Run Command history.

1. `aws/test_peer.sh up --inbound open`
2. `aws/test_peer.sh triangle --handle <handle> --passphrase-file <file> --relay-logs`: expect `ipv6_triangle=Succeeded`.
3. `aws/test_peer.sh up --inbound closed`: the same instance, with no inbound rule.
4. Repeat step 2: expect `ipv6_triangle=Failed`. A pass here would be a false positive.
5. `aws/test_peer.sh down`

`triangle` uses the newest version tag in ECR, which the TestNet relay roll pushes; `--tag` picks another. The image must be 0.4.1 or later, for `--passphrase-file` (#628); with an older one the run stops with `RESULT image-too-old`.

#### Corners and relay selection (#711)

A triangle test needs a corner relay the client hasn't sent to over that family (#347): `TriangleTest1` lists every endpoint the client has sent to in the last 10 minutes, and the home relay skips them. Relay selection is therefore careful not to contact more relays than it needs.

- **One candidate at a time:** selection probes the preferred relay first. It probes the next one only if the first fails, or if the first's connection isn't up within the preference grace (`RELAY_PREFERENCE_GRACE`, 3 s).
- **A connected candidate isn't raced:** if its DTLS connection is up by then, it's alive, and selection waits for its answer. That answer is bounded by the 5 s status response timeout.
- **Why it matters:** on a slow path (a 200 ms round trip takes about a second just for the handshake), racing would spend the second relay as the IPv4 corner for nothing. With two relays, that leaves `noCornerNode` and IPv4 classified `Restricted` however open the NAT is.

On a natlab lab with an AWS full-cone uplink (`aws-open`), the client should report `nat_type=FullCone`.

**In your own AWS account:** with credentials for your account and `BINGLE_NETWORK=testnet` (no inventory file needed), run `aws/test_peer.sh image` first. It builds the arm64 `bingle-relay` image of your checkout and pushes it to your account's ECR as `<version>-<commit>`; it needs Docker. Then run steps 1 to 5. `--relay-logs` finds relay logs only in your account, under `/bingle/relay/`, so without relays of your own it prints none; the client's lines and the verdict are still complete.

### The network configuration matrix (`scripts/natlab_matrix.sh`, #709)

`scripts/natlab_matrix.sh` runs `bingle_cli` through each network configuration that a natlab lab router offers, and through mid-session network changes, and checks what the engine reports. natlab is a Raspberry Pi Wi-Fi router whose IP configuration is a setting (maintained outside the Bingle Foundation). Its lab client is a network namespace on the Pi that gets exactly what a phone on the lab's Wi-Fi gets, so `bingle_cli` runs there with no Docker or VPN.

It needs:
- a natlab Pi with the `client` command, reachable by ssh with key login and passwordless sudo for `/usr/local/sbin/natlab`;
- `cargo-zigbuild` on the Mac, as for `scripts/build_cli_image.sh`;
- a registered TestNet account that nothing else is running as, and a file holding its passphrase and nothing else.

It runs in this order:
1. Builds `bingle_cli` from your checkout as a static `aarch64-unknown-linux-musl` binary, so what's tested is your branch (or pass `--binary`).
2. Copies it to `~/natlab-bingle` on the Pi, with the TestNet node file, `stunservers.txt`, the expectations file and `scripts/natlab/matrix_remote.sh`.
3. Passes the passphrase over ssh's standard input into `/dev/shm/natlab-bingle`. Each run reads its own copy with `--remove-passphrase-file`, and everything is deleted when the matrix ends. The phrase never appears in a command line.
4. Runs the matrix. `bingle_cli run --print-listening` prints each listening report the engine gives the app as one line, for example `LISTENING listening=true nat_type=Restricted nat_type_v6=OpenFirewalled ip_family_in_use=V6 ipv4_via_nat64=false`.
   - **Presets:** for each of `dual`, `v4only`, `v6only`, `nat64` and `symmetric`, it runs `bingle_cli` for `--seconds` (default 120), then compares the last report with that preset's line in the expectations file.
   - **Scenarios:** each changes the network while `bingle_cli` runs.
     - `v4-lost-and-back` (#707): IPv4 blocked, then restored. IPv4 must be classified again within 150 s.
     - `network-gone` (#706) and `network-gone-v6` (#720): the client's link goes down while registered over IPv4 (`--ip-family v4`) or over IPv6 (`--ip-family v6`). Both families must read no connection (`nat_type=NoConnection` with `nat_type_v6` `None` or `NoConnection`, or `listening=false`) within 45 s, about one keep-alive. `ip_family_in_use=None` alone doesn't count, as it was reported at once while the types still showed a connection.
     - `v6-lost` (#689): IPv6 blocked while registered over it. The client must move to IPv4 without stopping. This is skipped if the client never registered over IPv6.
     - `move-to-aws-open` (#721): the client starts on `dual`, then the lab switches to `aws-open` and the client rejoins, as a phone moving networks does. Without a restart it must report `nat_type=FullCone nat_type_v6=Open` within 240 s. It needs the AWS entry node (`--aws`), and is skipped without one.
5. Prints a `RESULT <name> PASS|FAIL|SKIP <detail>` line for each, copies the logs to `tmp/natlab_matrix/<time>/`, and exits non-zero on any failure. The lab's mode is restored at the end.

The expectations depend on the lab's uplink. `scripts/natlab/expect_starlink.conf` is for Starlink: IPv4 behind carrier-grade NAT, and an IPv6 firewall that blocks unsolicited inbound, so IPv6 is `OpenFirewalled` at best. For another uplink, copy it and pass `--expect`.

`scripts/natlab_matrix.sh --host <user@pi> --handle <handle> --passphrase-file <file>` runs everything, in about 20 minutes. Add `--only v4-lost-and-back,network-gone` for a subset.

### Monitoring

Logs are available in CloudWatch Logs under the group `/bingle/relay`. A dashboard named `<stack-name>-Dashboard` is also created in CloudWatch.

## `initBingleJsi` Call Stack

The exported TypeScript function `initBingleJsi` is defined in `bingle_jsi/ts/index.ts`.
It initialises the native Bingle API on both iOS and Android via React Native's bridge.
The call flows through the following layers on each platform:

### TypeScript (common)

```
initBingleJsi(config)                        — bingle_jsi/ts/index.ts
  └─ NativeModules.BingleJsi.initialize(config)
```

`NativeModules.BingleJsi` resolves to the platform native module registered
under the name **"BingleJsi"**.

### iOS

```
NativeModules.BingleJsi.initialize(config)
  │
  ├─ ObjC registration (RCT_EXTERN_METHOD)   — bingle_jsi/ios/BingleJsiBridge.m
  │    Exposes the Swift method to React Native's bridge via
  │    RCT_EXTERN_MODULE(BingleJsi, RCTEventEmitter).
  │
  ├─ Swift bridge                             — bingle_jsi/ios/BingleJsiBridge.swift
  │    BingleJsiBridge.initialize(_:resolver:rejecter:)
  │    Converts the NSDictionary config into a uniffi BingleJsiConfig struct
  │    and dispatches to a background queue.
  │
  ├─ uniffi-generated Swift binding
  │    createBingleApi(config: BingleJsiConfig)
  │    Auto-generated by uniffi from the #[uniffi::export] annotation.
  │
  └─ Rust                                    — bingle_jsi/src/lib.rs
       create_bingle_api(config)
         └─ BingleJsiApiImpl::init(config)   — bingle_jsi/src/api/bingle_jsi_api_impl.rs
```

### Android

```
NativeModules.BingleJsi.initialize(config)
  │
  ├─ Package registration                    — .../com/bingle/jsi/BingleJsiPackage.kt
  │    BingleJsiPackage.createNativeModules() returns BingleJsiModule,
  │    which registers itself under getName() = "BingleJsi".
  │
  ├─ Kotlin bridge                           — .../com/bingle/jsi/BingleJsiModule.kt
  │    BingleJsiModule.initialize(config, promise)
  │    Annotated with @ReactMethod. Converts the ReadableMap config into
  │    a uniffi BingleJsiConfig data class on a background thread.
  │
  ├─ uniffi-generated Kotlin binding
  │    createBingleApi(jsiConfig)
  │    Auto-generated by uniffi from the #[uniffi::export] annotation.
  │
  └─ Rust                                    — bingle_jsi/src/lib.rs
       create_bingle_api(config)
         └─ BingleJsiApiImpl::init(config)   — bingle_jsi/src/api/bingle_jsi_api_impl.rs
```

### Key source files

| Layer | iOS | Android |
|---|---|---|
| TypeScript entry | `bingle_jsi/ts/index.ts` | `bingle_jsi/ts/index.ts` |
| ObjC bridge macro | `bingle_jsi/ios/BingleJsiBridge.m` | — |
| Native module | `bingle_jsi/ios/BingleJsiBridge.swift` | `bingle_jsi/android/src/main/java/com/bingle/jsi/BingleJsiModule.kt` |
| Package registration | — | `bingle_jsi/android/src/main/java/com/bingle/jsi/BingleJsiPackage.kt` |
| uniffi scaffolding | auto-generated Swift | auto-generated Kotlin (`bingle_jsi/android/generated/uniffi/bingle_jsi/bingle_jsi.kt`) |
| Rust entry point | `bingle_jsi/src/lib.rs` (`create_bingle_api`) | `bingle_jsi/src/lib.rs` (`create_bingle_api`) |
| Rust implementation | `bingle_jsi/src/api/bingle_jsi_api_impl.rs` (`BingleJsiApiImpl::init`) | `bingle_jsi/src/api/bingle_jsi_api_impl.rs` (`BingleJsiApiImpl::init`) |

## Changelog

2026-06-18
- Added Post-Checkout Setup instructions for the build number merge driver.

2026-06-11
- Removed `RUST_COMMS_RUN_LOCALNET` and `RUST_COMMS_RUN_RELAY_UPDATER_LOCALNET_E2E` environment variable gates; localnet tests now fail immediately if localnet is unavailable.
- Removed `RUST_COMMS_RUN_FLAKY` gate; flaky tests always run and are target-driven via the `flaky` test target.
- Updated README to reflect current test targets and how to run tests on desktop and iOS.

2025-08-29
- DTLS (non-iOS, OpenSSL) server: Implemented DTLSv1.2 accept loop with per-peer SSL streams and callbacks.
  - Handlers now receive a reference to the Dtls instance (&dyn Dtls) so they can reply via server.send(to, data).
  - Added DTLS cookie callbacks and read_ahead for better DTLS behavior.
- DTLS client: Handshake over UDP via OpenSSL, send application data, and deliver responses to the configured with_handle_message callback. The client handler receives a lightweight handle that can write back on the same DTLS connection.
- Echo semantics in tests: Server echo handler prepends "ECHOED: " to payloads; client echo handler prepends "CLIENT ECHOED: ".
- Dynamic PKI for tests: Integration tests now generate an Ed25519 CA and ECDSA P-256 server/client certs with the openssl CLI (tests/pki.rs). No static PEMs are required.
- New integration tests:
  - tests/dtls_openssl_smoke.rs: Starts a DTLS server and verifies the handler observes application data from a DTLS client.
  - tests/dtls_loopback_e2e.rs: End-to-end loopback where the server echoes back with the required prefix; client validates echoed data and server records original payload.
  - tests/dtls_client_echo_roundtrip.rs: Two-way messaging where server triggers a Ping and client echoes back with the client prefix; server validates "CLIENT ECHOED: Ping".
- Cleanup:
  - Removed plaintext UDP fallback paths and unused scaffolding types; warnings reduced.
  - Centralized client context preparation; tests pass locally.

2026-03-16
- Added `scripts/run_unit_tests.sh` to provide a single command for running unit tests crate-by-crate with a summary.
- Fixed several orphaned test files in the `tests/` tree that were not being executed by standard `cargo test`.
- Consolidated all integration tests into the `all` test target.

Notes
- For simplicity in tests, peer verification is currently disabled (SslVerifyMode::NONE). The HandlePeerCertificate callback API exists and can be re-enabled for strict verification when needed.
