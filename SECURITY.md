# Security policy

## Reporting a vulnerability

Please report security problems privately, not in a public issue or pull request.

Use GitHub's private vulnerability reporting: open the repository's **Security** tab and choose **Report a vulnerability**, or go to https://github.com/binglefoundation/bingle_rust/security/advisories/new.

Your report stays private between you and the maintainers. We'll reply in the report, keep you updated while we work on a fix, and credit you when we publish an advisory, unless you'd rather not be named.

Helpful details to include:

- the affected component (for example `bingle_core`, `bingle_jsi`, `bingle_cli`, a relay, or the DApp smart contract) and version;
- the network (MainNet, TestNet or LocalNet), if it matters;
- steps to reproduce, or a proof of concept;
- what an attacker could do with it.

## Supported versions

Fixes go into the latest release. The `react-native-bingle-jsi` npm package and the `bingle_cli` crate get them in their next published version.

## Scope

This repository covers the Bingle Rust core, the mobile bindings (`bingle_jsi`), the command-line client, the relay and web server, and the Bingle DApp smart contract. Problems in third-party dependencies are welcome too when they affect Bingle; we'll pass them upstream as needed.
