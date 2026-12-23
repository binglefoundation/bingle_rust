# CI: integration (localnet) tests

The `integration` suite runs in CI against a real, in-CI **algokit localnet** on a Linux runner
(issue #136). It is separate from the pull-request checks (`CI-UNIT-TESTS.md`) because it needs
Docker/localnet and is heavier, and from the Android e2e (`CI-E2E.md`) though it reuses the same
localnet + puya-compile tooling (issue #32).

| Workflow | Job | What it does |
| --- | --- | --- |
| `.github/workflows/integration-tests.yml` | `integration` | installs the Sidewinder node (`sw-node`), starts algokit localnet, compiles the dapp, runs the `integration` test target for `bingle_core` + `bingle_cli` including the store-and-forward end-to-end (e2e) cases |

## Why Linux (and post-merge)

The tests deploy the BingleDapp, register handles/relays on-chain, and drive chain + transport end to
end, so they need `algokit localnet` (Docker). `ubuntu-latest` has **native Docker** (unlike
GitHub-hosted macOS runners — see #110), so localnet runs hermetically in CI. The suite is heavy and
needs a live localnet, so it runs **post-merge on `staging`**, not on every pull request.

## What runs, and when

| Trigger | Event |
| --- | --- |
| Push to `staging` | `push` (post-merge run) |
| Push to an `integration-*` branch (#491) | `push`: tests stories together before each releases to `staging` |
| Manual | `workflow_dispatch` |
| Release (`deploy.yml`, on a push to `deployed`) | `workflow_call`: the same gate re-run on the release commit (`RELEASING.md`) |

A `concurrency` group with `cancel-in-progress` means a newer push to `staging` cancels the older
in-flight run rather than queueing behind it ("heap not queue", issue #136).

## What the job does

1. Checks out the code and installs the stable Rust toolchain (`edition = "2024"`). OpenSSL is
   vendored, so it compiles from source — no system packages required.
2. Caches the cargo registry and `target/` (`Swatinem/rust-cache`) and installs `cargo-nextest`.
3. **Installs `sw-node`**, the Sidewinder node binary, from crates.io: `cargo install sidewinder-node`
   at the version pinned in `SW_NODE_VERSION`, cached by that version (issue #224). The
   store-and-forward e2e starts a one-node Mailbox network with it, in `on-chain-identity` mode
   (mutual TLS, #246). `scripts/e2e_sidewinder_localnet.sh` reads the same `SW_NODE_VERSION` and
   refuses any other installed version, because its node config is written for that release.
4. **Starts `algokit localnet`** (native Docker) and waits until algod (`localhost:4001`) and the
   indexer (`8980`) are reachable. This wait is a real gate: the tests probe algod and *skip cleanly*
   when it is down, so without it a broken localnet would silently pass.
5. **Compiles the dapp artifacts** with puya (`dapp_projects`) — the harness deploys the BingleDapp
   from its `.approval.teal` / `.clear.teal` / `.arc56.json`, which are gitignored build outputs. Same
   puya invocation as e2e-android.
6. **Builds** the `integration` test target for `bingle_core` + `bingle_cli` with `--locked` and
   `--features bingle_cli/sidewinder_localnet`. A compile break here fails the job.
7. **Runs** `cargo nextest run --profile integration --test integration` across those crates, with
   the same feature.
8. Publishes a pass/fail table (`dorny/test-reporter`), even on failure.
9. On failure, uploads the Sidewinder node log as the `sw-node-logs` artifact.

A 45-minute `timeout-minutes` bounds the run. `RUSTFLAGS: -D warnings` turns any compiler warning into
a failure, matching the "no warnings" rule in `CLAUDE.md`.

## The `integration` nextest profile

`[profile.integration]` in `.config/nextest.toml` runs the suite **single-threaded**
(`test-threads = 1`). The cases share one localnet and its fixed test accounts, so they must not run
concurrently; `serial_test`'s `#[serial]` only locks *within* a process, which cannot serialize
nextest's process-per-test model — so nextest itself must run one test process at a time. The profile
also gives a generous `slow-timeout` (300s period, hard kill at 600s) because chain deploys and
indexer waits are slow, and sets `retries = 0`: several cases mutate on-chain state (e.g. handle
registration), so a retry would hit a collision rather than a clean rerun.

## Which tests

The `bingle_core` `integration` target (`tests/integration_all.rs`) covers the localnet blockchain,
API, engine, and relay cases plus the live-internet STUN case; the `bingle_cli` `integration` target
(`tests/integration.rs`) drives the compiled `chat` binary over localnet. The `integration_blockchain`
target is a Docker-run subset of the same cases and is not run here.

### Store-and-forward end-to-end

The `sidewinder_localnet` feature of `bingle_cli` adds the store-and-forward cases
(`tests/store_and_forward_e2e.rs`, issue #224) to its `integration` target: a Mailbox post and pop
round trip, an offline send that is read when the recipient reconnects, and the exit flush. Each
starts its own one-node Sidewinder network on the localnet through
`scripts/e2e_sidewinder_localnet.sh`, which drives the installed `sw-node`. Unlike the other localnet
cases they **fail, not skip**, when `sw-node` or localnet is missing, so a red run means
store-and-forward really broke. The feature stays off in the unit and quality gates.

The `sw-node` version is pinned as `SW_NODE_VERSION` in both `integration-tests.yml` and
`e2e-android.yml`. Bump the two together, and deliberately: the script drives the node's command
line and config.

## Reproduce locally

`scripts/run_localnet_tests.sh` runs the same command as the workflow's "Run integration tests" step, store-and-forward cases included:

```bash
scripts/run_localnet_tests.sh
```

It starts algokit localnet if it's down and waits for algod (port 4001) and the indexer (port 8980). It fails, printing the command that fixes it, when `algokit`, `cargo-nextest`, the pinned `sw-node` (read from `SW_NODE_VERSION` in the workflow) or the dapp artifacts are missing, and when nextest selects no tests. Extra arguments go to `cargo nextest run`, so a filter works:

```bash
scripts/run_localnet_tests.sh -E 'test(store_and_forward_e2e)'
```

Or run nextest directly against a running localnet:

```bash
cargo nextest run --profile integration -p bingle_core -p bingle_cli --test integration
```

The dapp artifacts must exist first (`scripts/build_dapp.sh`, or the puya compile in the workflow).

To include the store-and-forward cases, install the node (`cargo install sidewinder-node --version 0.1.1 --locked`) and add the feature:

```bash
cargo nextest run --profile integration -p bingle_core -p bingle_cli --features bingle_cli/sidewinder_localnet --test integration
```

Or only those cases:

```bash
cargo nextest run --profile integration -p bingle_cli --features sidewinder_localnet --test integration -E 'test(store_and_forward_e2e)'
```
