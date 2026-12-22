# Project guidelines

The maintainers load a shared way of working for all Bingle repositories (issues, security bugs, worktrees and the pull request flow) from their own Claude settings. This file holds what is specific to this repository, including the code and test conventions every contributor follows. It wins where the two differ.

## Code and test conventions

- Put unit and integration tests in the `tests` directory, in a subfolder matching the `src` subfolder (tests for `src/api` go in `tests/api`). Don't put tests inline with the code.
- Mark every test with `#[test]`, with any `#[cfg(...)]` as a separate attribute, so IntelliJ can discover it.
- Reference every test in `Cargo.toml`.
- Don't give traits default method bodies outside test-only code. A default used for testing must panic if called in non-test code.
- Keep state in a struct, not global or thread-local storage, except in very special cases: ask first.
- Check that a call returning `Option` succeeded before using the value.
- Don't prefix an in-use parameter name with `_`: that prefix marks a parameter as intentionally unused.
- Don't use Title Case in comments.
- Expand acronyms on first use in documents.
- Any shell command you write, in docs, PRs or issues, must be a single line with no backslash continuations, so it can be copied, pasted and run as-is.

## Worktrees

- The prime working checkout is `.claude/worktrees/staging`.

## Before creating a PR

1. Run the `unit` test target and verify all tests pass with no warnings.
2. Ensure the `tests`, `bingle_jsi`, `bingle_local`, `bingle_cli` and `bingle_webserver` trees all compile.
3. Ensure `scripts/run_quality_checks.sh --strict` passes.

## Dependency updates

Dependabot security updates open PRs that bump a single package. Continuous integration (CI) doesn't cover two kinds of bump, so check these before merging one, whether Dependabot or a person made it.

- **Native code in the bingle_jsi tree** (for example `aws-lc-sys`, `aws-lc-rs`, `ring`, `openssl-sys`, or any crate that compiles C): CI never builds for iOS or Android; the native builds first run in `deploy.yml` at release. Cross-compile bingle_jsi for both, which runs the C build scripts (about 6 minutes each from cold):
  - iOS: `cargo check -p bingle_jsi --lib --target aarch64-apple-ios`
  - Android: `NB=$(ls -d ~/Library/Android/sdk/ndk/* | sort -V | tail -1)/toolchains/llvm/prebuilt/darwin-x86_64/bin; PATH="$NB:$PATH" CC_aarch64_linux_android=aarch64-linux-android21-clang AR_aarch64_linux_android=$NB/llvm-ar CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$NB/aarch64-linux-android21-clang cargo check -p bingle_jsi --lib --target aarch64-linux-android`
  - If the full native build or its build-path leak scan then fails at release, look at that bump first.
  - A small version bump can hide a major library change. `openssl-sys` 0.9.119 makes `vendored` build OpenSSL 4 instead of 3.x, so moving to it is the OpenSSL 4 upgrade (#738), not a patch: do it only through #738.
- **`dapp_projects/poetry.lock`**: the lockfile includes the puya compiler, so a bump can change the DApp's compiled TEAL, which CI doesn't compare. In `dapp_projects`, compile with the PR's lockfile and with `staging`'s, and check the outputs are identical:
  1. `poetry install --sync && poetry run algokit --no-color compile python smart_contracts/bingle_dapp/contract.py --out-dir "$PWD/tmp/teal_new" && poetry run pytest -q tests`
  2. `git show origin/staging:dapp_projects/poetry.lock > poetry.lock && poetry install --sync && poetry run algokit --no-color compile python smart_contracts/bingle_dapp/contract.py --out-dir "$PWD/tmp/teal_old"; git checkout poetry.lock && poetry install --sync`
  3. `diff -r tmp/teal_old tmp/teal_new && echo identical`
  - If the TEAL differs, the PR changes the contract: treat it as a DApp change and run the localnet integration suite before merging.

## Post-release checks

- When a PR leaves a check that can only run after a release (on a device, in the app, or on MainNet), add an entry to `POST_RELEASE_CHECKS.md` in the same PR, and write "Part of #N" so the issue stays open.
- After the check passes, close the issue and remove its entry.

## Integration branches

Integration branches (`integration-*`, #491) test stories together before they release, for example `integration-ipv6` for the IPv6 work. They are a test lane, not a release path: nothing merges from an integration branch into `staging`.

- A story branch starts from `staging`. Its PR into the integration branch may be marked ready (`pr-base-guard` allows `integration-*`) and is merged there, so the localnet integration suite runs on the combination.
- The same story releases through its own PR into `staging`: kept in draft, rebased on `staging`, and marked ready when it is its turn to ship. Stories that depend on each other release in order.
- A fix found on the integration branch goes on the story branch and is merged into the integration branch again. Never commit directly on the integration branch.
- Rebuild the integration branch from `staging` (re-merging the story branches not yet released) as stories land, instead of merging `staging` into it, so it doesn't collect rebased duplicates of released commits.
- Delete the integration branch when its last story has released.
