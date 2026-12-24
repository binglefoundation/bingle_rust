// Localnet test for Bingle's address authority (issue #749): once an address is rekeyed on chain,
// signatures for it verify with the authorised account's key and its original key is refused.

use std::sync::Arc;
use std::time::Duration;

use algo_ops::AlgoOps;
use algonaut::core::ToMsgPack as _;
use algonaut::transaction::account::Account;
use bingle_core::crypto::alg::{
    AlgorandAddress, BingleAuthority, DenyReason, MemoryAuthStates, TypedPublicKey, TypedSignature,
    VerifyError, verify_for_address,
};
use ed25519_dalek::Signer as _;
use serial_test::serial;

use crate::setup_localnet;
use crate::util::test_util;
use test_util::{ADDRESS_10MIL, PASSPHRASE_10MIL, localnet_config, ops_from_mnemonic};

fn funder() -> AlgoOps {
    test_util::assert_localnet_available();
    setup_localnet::ensure_localnet_accounts_funded(&localnet_config(), &[ADDRESS_10MIL])
        .expect("fund the localnet funder; install algokit and start localnet");
    ops_from_mnemonic(ADDRESS_10MIL, PASSPHRASE_10MIL, localnet_config())
}

/// A new account, funded with 1 Algo so it can pay a rekey transaction's fee.
fn funded_account(funder: &AlgoOps) -> Account {
    let account = Account::generate();
    funder
        .send_algo(&account.address().to_string(), 1.0)
        .expect("fund a new localnet account");
    account
}

fn address_of(account: &Account) -> AlgorandAddress {
    AlgorandAddress::from_bytes(account.address().0)
}

fn key_of(account: &Account) -> TypedPublicKey {
    TypedPublicKey::ed25519(account.address().0).unwrap()
}

/// A plain Ed25519 signature over `message` (algonaut's own signing adds Algorand's domain tag).
fn sign(account: &Account, message: &[u8]) -> TypedSignature {
    let key = ed25519_dalek::SigningKey::from_bytes(&account.seed());
    TypedSignature::ed25519(key.sign(message).to_bytes())
}

/// Rekeys `account` to `auth_addr` with a zero payment to itself, and waits for it to confirm.
fn rekey(account: &Account, auth_addr: &AlgorandAddress) {
    let ops = AlgoOps::new_for_algorand(None, None, Some(localnet_config()));
    let client = ops.algod_client().unwrap();
    let params = ops.algod_call(|| client.suggested_params()).unwrap();
    let txn = algonaut::transaction::Pay::new(
        account.address(),
        account.address(),
        algonaut::core::MicroAlgos(0),
    )
    .note(AlgoOps::unique_note())
    .rekey_to(algonaut::core::Address::new(*auth_addr.as_bytes()))
    .build(&params)
    .unwrap();
    let signed = account.sign(txn).unwrap().to_msg_pack().unwrap();
    let tx_id = ops.algod_call(|| client.send_raw(&signed)).unwrap().tx_id;
    ops.wait_for_confirmation(&tx_id, 10).unwrap();
}

/// Bingle's authority over a store holding `address`'s rekey state as the chain has it now.
fn authority_for(ops: &AlgoOps, address: &AlgorandAddress) -> BingleAuthority {
    let states = Arc::new(MemoryAuthStates::new(Duration::from_secs(3600)));
    let snapshot = ops
        .auth_snapshot(&address.to_string())
        .expect("read the address's rekey state on localnet");
    states.insert(*address, snapshot);
    BingleAuthority::new(states)
}

#[test]
#[cfg(not(target_os = "ios"))]
#[serial]
fn a_rekeyed_address_verifies_with_its_authorised_key_and_refuses_its_original_key() {
    let funder = funder();
    let account = funded_account(&funder);
    let authorised = Account::generate();
    let address = address_of(&account);
    let message = b"signed for a rekeyed address";

    // Before the rekey, the address's own key signs for it.
    let before = authority_for(&funder, &address);
    assert!(
        verify_for_address(
            &address,
            message,
            &key_of(&account),
            &sign(&account, message),
            &before
        )
        .is_ok()
    );

    rekey(&account, &address_of(&authorised));
    let after = authority_for(&funder, &address);

    let accepted = verify_for_address(
        &address,
        message,
        &key_of(&authorised),
        &sign(&authorised, message),
        &after,
    );
    assert!(
        accepted.is_ok(),
        "the authorised key signs after the rekey: {accepted:?}"
    );

    let refused = verify_for_address(
        &address,
        message,
        &key_of(&account),
        &sign(&account, message),
        &after,
    );
    assert!(
        matches!(
            refused,
            Err(VerifyError::NotAuthorised(DenyReason::Rekeyed { .. }))
        ),
        "the original key is refused after the rekey: {refused:?}"
    );
}
