// Tests for aws/deploy_relay.sh --dtls13-accept: a redeploy sets the stack's Dtls13Accept in its
// change set, and refuses to turn it on for a MainNet relay (#762), with the harness of
// relay_ipv6.rs (the real script against a stub aws).
#![cfg(unix)]

use super::relay_ipv6::{Deploy, STACK, printed};

const MAINNET_NODE_FILE: &str = "/app/nodely_deployed_mainnet_node.json";

#[test]
pub fn a_testnet_relay_can_turn_dtls13_accept_on() {
    let deploy = Deploy::new();
    let out = deploy.run(&["--dtls13-accept", "1"]);
    let text = printed(&out);
    assert!(out.status.success(), "the redeploy failed: {text}");
    assert!(
        deploy.log().contains(&format!("execute {STACK}")),
        "the change set runs: {text}"
    );
}

#[test]
pub fn a_mainnet_relay_refuses_dtls13_accept() {
    let mut deploy = Deploy::new();
    deploy.node_file = MAINNET_NODE_FILE;
    let out = deploy.run(&["--dtls13-accept", "1"]);
    let text = printed(&out);
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("--dtls13-accept 1 is for TestNet relays only"),
        "{text}"
    );
    assert!(
        !deploy.log().contains(&format!("execute {STACK}")),
        "no change set runs: {text}"
    );
}

#[test]
pub fn a_mainnet_relay_can_turn_dtls13_accept_off() {
    let mut deploy = Deploy::new();
    deploy.node_file = MAINNET_NODE_FILE;
    let out = deploy.run(&["--dtls13-accept", "0"]);
    let text = printed(&out);
    assert!(out.status.success(), "the redeploy failed: {text}");
    assert!(
        deploy.log().contains(&format!("execute {STACK}")),
        "the change set runs: {text}"
    );
}
