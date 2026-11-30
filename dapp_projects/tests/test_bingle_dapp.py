import algosdk.logic
import pytest
from algopy import Account, OnCompleteAction, String, UInt64, op
from algopy_testing import AlgopyTestContext, algopy_testing_context

from smart_contracts.bingle_dapp.contract import (
    BIT_BLOCKED_USER,
    BIT_MIGRATED,
    BIT_RELAY,
    BIT_STATIC,
    BIT_SW_CLIENT,
    BIT_SW_CLIENT_REVOKED,
    BIT_SW_NODE,
    BingleDapp,
)

MIN_BALANCE = 100_000
# migrate_reserve keeps one min_txn_fee back per potential inner txn so the app stays at min balance.
MIN_TXN_FEE = 1_000


@pytest.fixture()
def ctx() -> AlgopyTestContext:
    with algopy_testing_context() as context:
        yield context


def _deploy(ctx: AlgopyTestContext) -> tuple[BingleDapp, object, object]:
    """Return (contract, admin_account, withdrawer_account)."""
    contract = BingleDapp()
    admin = ctx.any.account()
    withdrawer = ctx.any.account()
    contract.create(admin, withdrawer)
    return contract, admin, withdrawer


def _fund_app(ctx: AlgopyTestContext, contract: BingleDapp, balance: int) -> None:
    app_address = algosdk.logic.get_application_address(contract.__app_id__)
    ctx.ledger.update_account(app_address, balance=UInt64(balance), min_balance=UInt64(MIN_BALANCE))


def test_update_application_by_creator(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    with ctx.txn.create_group(
        active_txn_overrides={"on_completion": OnCompleteAction.UpdateApplication}
    ):
        contract.update_application()


def test_update_application_by_non_creator_fails(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    non_creator = ctx.any.account()
    with ctx.txn.create_group(
        active_txn_overrides={
            "on_completion": OnCompleteAction.UpdateApplication,
            "sender": non_creator,
        }
    ):
        with pytest.raises(AssertionError):
            contract.update_application()


def test_delete_application_by_creator(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    with ctx.txn.create_group(
        active_txn_overrides={"on_completion": OnCompleteAction.DeleteApplication}
    ):
        contract.delete_application()


def test_delete_application_by_non_creator_fails(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    non_creator = ctx.any.account()
    with ctx.txn.create_group(
        active_txn_overrides={
            "on_completion": OnCompleteAction.DeleteApplication,
            "sender": non_creator,
        }
    ):
        with pytest.raises(AssertionError):
            contract.delete_application()


def test_create_sets_admin_and_withdrawer(ctx: AlgopyTestContext) -> None:
    contract = BingleDapp()
    admin = ctx.any.account()
    withdrawer = ctx.any.account()
    contract.create(admin, withdrawer)
    assert contract.app_admin.value == admin
    assert contract.app_withdrawer.value == withdrawer


def test_set_app_admin_by_creator(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    new_admin = ctx.any.account()
    contract.set_app_admin(new_admin)
    assert contract.app_admin.value == new_admin


def test_set_app_admin_by_non_creator_fails(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    non_creator = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": non_creator}):
        with pytest.raises(AssertionError):
            contract.set_app_admin(ctx.any.account())


def test_set_app_withdrawer_by_creator(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    new_withdrawer = ctx.any.account()
    contract.set_app_withdrawer(new_withdrawer)
    assert contract.app_withdrawer.value == new_withdrawer


def test_set_app_withdrawer_by_non_creator_fails(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    non_creator = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": non_creator}):
        with pytest.raises(AssertionError):
            contract.set_app_withdrawer(ctx.any.account())


def test_withdraw_exact_amount(ctx: AlgopyTestContext) -> None:
    contract, _, withdrawer = _deploy(ctx)
    _fund_app(ctx, contract, 1_000_000)
    recipient = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": withdrawer}):
        contract.withdraw(recipient, UInt64(500_000), UInt64(0), UInt64(0))
    itxn = ctx.txn.last_group.last_itxn.payment
    assert itxn.receiver == recipient
    assert itxn.amount == UInt64(500_000)


def test_withdraw_capped_to_balance_minus_min(ctx: AlgopyTestContext) -> None:
    contract, _, withdrawer = _deploy(ctx)
    _fund_app(ctx, contract, 1_000_000)
    recipient = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": withdrawer}):
        contract.withdraw(recipient, UInt64(2_000_000), UInt64(0), UInt64(0))
    itxn = ctx.txn.last_group.last_itxn.payment
    assert itxn.receiver == recipient
    assert itxn.amount == UInt64(1_000_000 - MIN_BALANCE)


def test_withdraw_by_non_withdrawer_fails(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    _fund_app(ctx, contract, 1_000_000)
    non_withdrawer = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": non_withdrawer}):
        with pytest.raises(AssertionError):
            contract.withdraw(ctx.any.account(), UInt64(500_000), UInt64(0), UInt64(0))


def test_withdraw_nothing_available_fails(ctx: AlgopyTestContext) -> None:
    contract, _, withdrawer = _deploy(ctx)
    _fund_app(ctx, contract, MIN_BALANCE)
    with ctx.txn.create_group(active_txn_overrides={"sender": withdrawer}):
        with pytest.raises(AssertionError):
            contract.withdraw(ctx.any.account(), UInt64(1), UInt64(0), UInt64(0))


def test_withdraw_asset(ctx: AlgopyTestContext) -> None:
    contract, _, withdrawer = _deploy(ctx)
    app_address = algosdk.logic.get_application_address(contract.__app_id__)
    asset = ctx.any.asset()
    ctx.ledger.update_asset_holdings(asset, app_address, balance=500)
    recipient = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": withdrawer}):
        contract.withdraw(recipient, UInt64(0), asset.id, UInt64(200))
    itxn = ctx.txn.last_group.last_itxn.asset_transfer
    assert itxn.asset_receiver == recipient
    assert itxn.asset_amount == UInt64(200)
    assert itxn.xfer_asset == asset


def test_migrate_reserve_transfers_to_new_app(ctx: AlgopyTestContext) -> None:
    from algopy import Application
    contract, _, _ = _deploy(ctx)
    _fund_app(ctx, contract, 1_000_000)
    new_app = ctx.any.application()
    contract.migrate_reserve(new_app, UInt64(0))
    itxn = ctx.txn.last_group.last_itxn.payment
    assert itxn.receiver == Application(new_app.id).address
    # one min_txn_fee is held back for the payment inner txn
    assert itxn.amount == UInt64(1_000_000 - MIN_BALANCE - MIN_TXN_FEE)


def test_migrate_reserve_by_non_creator_fails(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    _fund_app(ctx, contract, 1_000_000)
    non_creator = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": non_creator}):
        with pytest.raises(AssertionError):
            contract.migrate_reserve(ctx.any.application(), UInt64(0))


def test_migrate_reserve_with_zero_algo_is_noop(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    _fund_app(ctx, contract, MIN_BALANCE)
    contract.migrate_reserve(ctx.any.application(), UInt64(0))


def test_migrate_reserve_transfers_asset(ctx: AlgopyTestContext) -> None:
    from algopy import Application
    contract, _, _ = _deploy(ctx)
    _fund_app(ctx, contract, 1_000_000)
    app_address = algosdk.logic.get_application_address(contract.__app_id__)
    asset = ctx.any.asset()
    ctx.ledger.update_asset_holdings(asset, app_address, balance=9_000)
    new_app = ctx.any.application()
    contract.migrate_reserve(new_app, asset.id)
    asset_itxn = ctx.txn.last_group.last_itxn.asset_transfer
    assert asset_itxn.asset_receiver == Application(new_app.id).address
    assert asset_itxn.asset_amount == UInt64(9_000)


def test_set_predecessor_app_by_creator(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    # Lineage is the packed 8-byte id of the immediate predecessor.
    assert contract.ancestor_apps.value == op.itob(old_app.id)


def test_set_predecessor_app_accumulates_lineage(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    grandparent = ctx.any.application()
    parent = ctx.any.application()
    # parent (deployed with the new contract) already carries grandparent in its lineage
    ctx.ledger.set_global_state(parent, b"AncestorApps", op.itob(grandparent.id))
    contract.set_predecessor_app(parent)
    assert contract.ancestor_apps.value == op.itob(parent.id) + op.itob(grandparent.id)


def test_set_predecessor_app_bridges_legacy_predecessor(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    legacy_parent = ctx.any.application()
    legacy_grandparent = ctx.any.application()
    # legacy_parent was deployed with the OLD contract: a single PredecessorApp pointer
    ctx.ledger.set_global_state(legacy_parent, b"PredecessorApp", legacy_grandparent.id)
    contract.set_predecessor_app(legacy_parent)
    assert contract.ancestor_apps.value == op.itob(legacy_parent.id) + op.itob(legacy_grandparent.id)


def test_migrate_local_accepts_non_immediate_ancestor(ctx: AlgopyTestContext) -> None:
    from algopy import String
    contract, _, _ = _deploy(ctx)
    grandparent = ctx.any.application()
    parent = ctx.any.application()
    ctx.ledger.set_global_state(parent, b"AncestorApps", op.itob(grandparent.id))
    contract.set_predecessor_app(parent)  # lineage = {parent, grandparent}
    user = ctx.any.account()
    # user's data lives two versions back, on the grandparent
    ctx.ledger.set_local_state(grandparent, user, b"Handle", b"carol")
    ctx.ledger.set_local_state(grandparent, user, b"HandleTime", 1000)
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(grandparent)
    assert contract.handle[user] == String("carol")
    assert contract.handle_time[user] == UInt64(1000)


def test_set_predecessor_app_by_non_creator_fails(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    non_creator = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": non_creator}):
        with pytest.raises(AssertionError):
            contract.set_predecessor_app(ctx.any.application())


def test_migrate_local_fails_without_predecessor(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    with pytest.raises(AssertionError):
        contract.migrate_local(ctx.any.application())


def test_migrate_local_fails_with_wrong_app(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    wrong_app = ctx.any.application()
    with pytest.raises(AssertionError):
        contract.migrate_local(wrong_app)


def test_migrate_local_copies_handle(ctx: AlgopyTestContext) -> None:
    from algopy import Application, String
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    user = ctx.any.account()
    ctx.ledger.set_local_state(old_app, user, b"Handle", b"alice")
    ctx.ledger.set_local_state(old_app, user, b"HandleTime", 1000)
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    assert contract.handle[user] == String("alice")
    assert contract.handle_time[user] == UInt64(1000)
    assert contract.last_handle_time.value == UInt64(1000)


def test_migrate_local_handle_time_bumped_when_conflict(ctx: AlgopyTestContext) -> None:
    from algopy import Application, String
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    # simulate new app already having a later registration
    contract.last_handle_time.value = UInt64(2000)
    user = ctx.any.account()
    ctx.ledger.set_local_state(old_app, user, b"Handle", b"bob")
    ctx.ledger.set_local_state(old_app, user, b"HandleTime", 1000)
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    assert contract.handle[user] == String("bob")
    assert contract.handle_time[user] == UInt64(2001)
    assert contract.last_handle_time.value == UInt64(2001)


def test_migrate_local_skips_handle_if_already_registered(ctx: AlgopyTestContext) -> None:
    from algopy import Application, String
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    user = ctx.any.account()
    # pre-register on new app
    contract.handle[user] = String("existing")
    contract.handle_time[user] = UInt64(500)
    ctx.ledger.set_local_state(old_app, user, b"Handle", b"old_handle")
    ctx.ledger.set_local_state(old_app, user, b"HandleTime", 200)
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    assert contract.handle[user] == String("existing")
    assert contract.handle_time[user] == UInt64(500)


def test_migrate_local_copies_allow_static_and_endpoint(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    user = ctx.any.account()
    # Old app holds the legacy scalar; migrate copies it verbatim (the reader folds it, and the
    # account converts to packed on its next set_allow_* write — no migrate-time fold).
    ctx.ledger.set_local_state(old_app, user, b"allow_static", 1)
    ctx.ledger.set_local_state(old_app, user, b"static_endpoint", b"https://example.com/ep")
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    assert contract.config_bitfield[user] == UInt64(1)
    # Static-allowed (bit 0), so the endpoint is copied.
    assert contract.static_endpoint[user] == String("https://example.com/ep")


def test_migrate_local_does_not_copy_endpoint_when_allow_static_zero(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    user = ctx.any.account()
    ctx.ledger.set_local_state(old_app, user, b"allow_static", 0)
    ctx.ledger.set_local_state(old_app, user, b"static_endpoint", b"https://example.com/ep")
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    assert contract.config_bitfield[user] == UInt64(0)
    # Not static-allowed, so the endpoint is not copied.
    _, exists = contract.static_endpoint.maybe(user)
    assert not exists


def test_migrate_local_copies_allow_relay(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    user = ctx.any.account()
    ctx.ledger.set_local_state(old_app, user, b"allow_relay", 1)
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    # The legacy relay scalar is copied verbatim into the legacy slot; the reader folds it to bit 1.
    assert contract.legacy_allow_relay[user] == UInt64(1)


def test_set_allow_static_sets_bit_and_migrates(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(1))
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_STATIC)


def test_set_allow_relay_sets_bit(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_relay(user, UInt64(1))
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_RELAY)


def test_set_allow_sw_node_sets_bit(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_sw_node(user, UInt64(1))
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_SW_NODE)


def test_set_allow_sw_client_sets_bit(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_sw_client(user, UInt64(1))
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_SW_CLIENT)


def test_set_allow_preserves_other_bits(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_sw_node(user, UInt64(1))
    # Second setter leaves the static bit intact.
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_STATIC | BIT_SW_NODE)


def test_set_allow_clear_bit_keeps_others(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_relay(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_relay(user, UInt64(0))
    # Clearing relay leaves static set and the sentinel intact.
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_STATIC)


def test_set_allow_folds_legacy_scalars_on_first_write(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    # An un-migrated account holding the legacy separate scalars in this app.
    ctx.ledger.set_local_state(contract, user, b"allow_static", 1)
    ctx.ledger.set_local_state(contract, user, b"allow_relay", 1)
    # First write migrates: folds both legacy grants into the packed field and adds the new bit.
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_sw_client(user, UInt64(1))
    assert contract.config_bitfield[user] == UInt64(
        BIT_MIGRATED | BIT_STATIC | BIT_RELAY | BIT_SW_CLIENT
    )


def test_set_allow_by_non_admin_fails(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    user = ctx.any.account()
    non_admin = ctx.any.account()
    with pytest.raises(Exception):
        with ctx.txn.create_group(active_txn_overrides={"sender": non_admin}):
            contract.set_allow_sw_node(user, UInt64(1))


def test_set_blocked_user_sets_and_clears_bit_keeping_others(ctx: AlgopyTestContext) -> None:
    # Issue #490: block sets bit 5, unblock clears it, and other flags are untouched both ways.
    assert BIT_BLOCKED_USER == 1 << 5
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_sw_client(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_blocked_user(user, UInt64(1))
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_SW_CLIENT | BIT_BLOCKED_USER)
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_blocked_user(user, UInt64(0))
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_SW_CLIENT)


def test_set_blocked_user_by_non_admin_fails(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    user = ctx.any.account()
    non_admin = ctx.any.account()
    with pytest.raises(Exception):
        with ctx.txn.create_group(active_txn_overrides={"sender": non_admin}):
            contract.set_blocked_user(user, UInt64(1))


def test_blocked_user_survives_migrate_local(ctx: AlgopyTestContext) -> None:
    # migrate_local copies the bitfield verbatim, so a blocked account stays blocked on the new app.
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    user = ctx.any.account()
    ctx.ledger.set_local_state(old_app, user, b"allow_static", BIT_MIGRATED | BIT_BLOCKED_USER)
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_BLOCKED_USER)


def test_set_allow_static_clear_deletes_endpoint(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_endpoint(String("1.2.3.4:5678"))
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(0))
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED)
    _, exists = contract.static_endpoint.maybe(user)
    assert not exists


def test_register_endpoint_allowed_via_legacy_scalar(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    user = ctx.any.account()
    # Un-migrated legacy allow_static scalar (sentinel clear) must still authorise the caller.
    ctx.ledger.set_local_state(contract, user, b"allow_static", 1)
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_endpoint(String("1.2.3.4:5678"))
    assert contract.static_endpoint[user] == String("1.2.3.4:5678")


def test_register_endpoint_allowed_via_packed_bit(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_endpoint(String("1.2.3.4:5678"))
    assert contract.static_endpoint[user] == String("1.2.3.4:5678")


def test_register_endpoint_denied_without_static_bit(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    # Granting only relay leaves the static bit clear, so register_endpoint must be rejected.
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_relay(user, UInt64(1))
    with pytest.raises(Exception):
        with ctx.txn.create_group(active_txn_overrides={"sender": user}):
            contract.register_endpoint(String("1.2.3.4:5678"))


def test_set_successor_app_by_creator(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    successor = ctx.any.application()
    contract.set_successor_app(successor)
    assert contract.successor_app.value == op.itob(successor.id)


def test_set_successor_app_by_non_creator_fails(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    non_creator = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": non_creator}):
        with pytest.raises(AssertionError):
            contract.set_successor_app(ctx.any.application())


def test_register_fails_when_superseded(ctx: AlgopyTestContext) -> None:
    from algopy import String
    contract, _, _ = _deploy(ctx)
    contract.set_successor_app(ctx.any.application())
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        with pytest.raises(AssertionError):
            contract.register(String("dave"))


def test_buy_bingle_fails_when_superseded(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    contract.set_successor_app(ctx.any.application())
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        with pytest.raises(AssertionError):
            contract.buy_bingle()


def test_sell_bingle_fails_when_superseded(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    contract.set_successor_app(ctx.any.application())
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        with pytest.raises(AssertionError):
            contract.sell_bingle(UInt64(1))


def test_register_endpoint_fails_when_superseded(ctx: AlgopyTestContext) -> None:
    from algopy import String
    contract, _, _ = _deploy(ctx)
    contract.set_successor_app(ctx.any.application())
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        with pytest.raises(AssertionError):
            contract.register_endpoint(String("1.2.3.4:5678"))


def test_register_sidewinder_endpoint_allowed_via_sw_node_bit(ctx: AlgopyTestContext) -> None:
    from algopy import Bytes
    from algopy.arc4 import DynamicBytes

    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    # The stored value is the opaque base64-wrapped record; the contract keeps it verbatim.
    record = b"AQ23AAABE4g="
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_sw_node(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_sidewinder_endpoint(DynamicBytes(record))
    assert contract.sidewinder_endpoint[user] == Bytes(record)


def test_register_sidewinder_endpoint_denied_without_sw_node_bit(ctx: AlgopyTestContext) -> None:
    from algopy.arc4 import DynamicBytes

    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    # Granting only sw_client leaves the sw_node bit clear, so publishing must be rejected.
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_sw_client(user, UInt64(1))
    with pytest.raises(Exception):
        with ctx.txn.create_group(active_txn_overrides={"sender": user}):
            contract.register_sidewinder_endpoint(DynamicBytes(b"AQ23AAABE4g="))


def test_register_sidewinder_endpoint_empty_clears_key(ctx: AlgopyTestContext) -> None:
    from algopy.arc4 import DynamicBytes

    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_sw_node(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_sidewinder_endpoint(DynamicBytes(b"AQ23AAABE4g="))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_sidewinder_endpoint(DynamicBytes(b""))
    _, exists = contract.sidewinder_endpoint.maybe(user)
    assert not exists


def test_set_allow_sw_node_clear_deletes_sidewinder_endpoint(ctx: AlgopyTestContext) -> None:
    from algopy.arc4 import DynamicBytes

    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_sw_node(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_sidewinder_endpoint(DynamicBytes(b"AQ23AAABE4g="))
    # Revoking the node permission also clears the published endpoint (mirrors set_allow_static).
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_sw_node(user, UInt64(0))
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED)
    _, exists = contract.sidewinder_endpoint.maybe(user)
    assert not exists


def test_register_sidewinder_endpoint_fails_when_superseded(ctx: AlgopyTestContext) -> None:
    from algopy.arc4 import DynamicBytes

    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_sw_node(user, UInt64(1))
    contract.set_successor_app(ctx.any.application())
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        with pytest.raises(AssertionError):
            contract.register_sidewinder_endpoint(DynamicBytes(b"AQ23AAABE4g="))


def test_migrate_local_copies_sidewinder_endpoint_when_sw_node_allowed(
    ctx: AlgopyTestContext,
) -> None:
    from algopy import Application, Bytes

    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    user = ctx.any.account()
    # A packed ancestor value with the sw_node bit set, plus a published endpoint under rsvd_l_b1.
    ctx.ledger.set_local_state(
        old_app, user, b"allow_static", BIT_MIGRATED | BIT_SW_NODE
    )
    ctx.ledger.set_local_state(old_app, user, b"rsvd_l_b1", b"AQ23AAABE4g=")
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    assert contract.sidewinder_endpoint[user] == Bytes(b"AQ23AAABE4g=")


def test_migrate_local_skips_sidewinder_endpoint_without_sw_node(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    user = ctx.any.account()
    # sw_node bit clear (only static allowed), so the endpoint must not be copied.
    ctx.ledger.set_local_state(old_app, user, b"allow_static", BIT_MIGRATED | BIT_STATIC)
    ctx.ledger.set_local_state(old_app, user, b"rsvd_l_b1", b"AQ23AAABE4g=")
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    _, exists = contract.sidewinder_endpoint.maybe(user)
    assert not exists


def test_withdraw_still_works_when_superseded(ctx: AlgopyTestContext) -> None:
    # Admin/creator winddown paths stay callable after the app is superseded so the old
    # app can be drained; only the user-facing state-changing methods are hard-blocked.
    contract, _, withdrawer = _deploy(ctx)
    _fund_app(ctx, contract, 1_000_000)
    contract.set_successor_app(ctx.any.application())
    recipient = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": withdrawer}):
        contract.withdraw(recipient, UInt64(500_000), UInt64(0), UInt64(0))
    itxn = ctx.txn.last_group.last_itxn.payment
    assert itxn.receiver == recipient
    assert itxn.amount == UInt64(500_000)


# --- Sidewinder client self-grant (issue #239) --------------------------------------------------


def _register(ctx: AlgopyTestContext, contract: BingleDapp, user: object, handle: str) -> None:
    """Call register as `user`, grouped with the 1 Bingle$ asset transfer it requires."""
    asset = ctx.any.asset()
    app_address = Account(algosdk.logic.get_application_address(contract.__app_id__))
    axfer = ctx.any.txn.asset_transfer(
        sender=user, asset_receiver=app_address, xfer_asset=asset, asset_amount=UInt64(1)
    )
    appl = ctx.any.txn.application_call(
        app_id=ctx.ledger.get_app(contract.__app_id__), sender=user, assets=[asset]
    )
    with ctx.txn.create_group(gtxns=[axfer, appl], active_txn_index=1):
        contract.register(String(handle))


def _set_sw_client(ctx: AlgopyTestContext, contract: BingleDapp, admin: object, user: object, allow: int) -> None:
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_sw_client(user, UInt64(allow))


def _enrol(ctx: AlgopyTestContext, contract: BingleDapp, user: object) -> None:
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.enrol_sw_client()


def test_register_grants_sw_client_without_admin(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    user = ctx.any.account()
    _register(ctx, contract, user, "alice")
    assert contract.handle[user] == String("alice")
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_SW_CLIENT)


def test_register_grants_only_the_client_bit_and_keeps_others(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    user = ctx.any.account()
    # An un-migrated account with a legacy relay grant: the self-grant folds it, never adds sw_node.
    ctx.ledger.set_local_state(contract, user, b"allow_relay", 1)
    _register(ctx, contract, user, "alice")
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_RELAY | BIT_SW_CLIENT)


def test_register_does_not_touch_other_accounts(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    user = ctx.any.account()
    other = ctx.any.account()
    _register(ctx, contract, user, "alice")
    _value, exists = contract.config_bitfield.maybe(other)
    assert not exists


def test_admin_revoke_clears_client_and_marks_revoked(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    _register(ctx, contract, user, "alice")
    _set_sw_client(ctx, contract, admin, user, 0)
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_SW_CLIENT_REVOKED)


def test_register_again_does_not_undo_a_revoke(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    _register(ctx, contract, user, "alice")
    _set_sw_client(ctx, contract, admin, user, 0)
    _register(ctx, contract, user, "alice")
    assert (contract.config_bitfield[user] & UInt64(BIT_SW_CLIENT)) == UInt64(0)


def test_admin_enable_after_revoke_clears_the_revoke(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    _register(ctx, contract, user, "alice")
    _set_sw_client(ctx, contract, admin, user, 0)
    _set_sw_client(ctx, contract, admin, user, 1)
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_SW_CLIENT)
    # A later revoke and self-enrol behave as before.
    _set_sw_client(ctx, contract, admin, user, 0)
    _enrol(ctx, contract, user)
    assert (contract.config_bitfield[user] & UInt64(BIT_SW_CLIENT)) == UInt64(0)


def test_enrol_grants_an_already_registered_account(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    user = ctx.any.account()
    # Registered before the self-grant existed: a handle and no allow bits.
    ctx.ledger.set_local_state(contract, user, b"Handle", b"alice")
    _enrol(ctx, contract, user)
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_SW_CLIENT)


def test_enrol_without_a_handle_fails(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        with pytest.raises(AssertionError):
            contract.enrol_sw_client()


def test_enrol_with_an_empty_handle_fails(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    user = ctx.any.account()
    ctx.ledger.set_local_state(contract, user, b"Handle", b"")
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        with pytest.raises(AssertionError):
            contract.enrol_sw_client()


def test_enrol_after_revoke_does_not_grant(ctx: AlgopyTestContext) -> None:
    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    ctx.ledger.set_local_state(contract, user, b"Handle", b"alice")
    _set_sw_client(ctx, contract, admin, user, 0)
    _enrol(ctx, contract, user)
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_SW_CLIENT_REVOKED)


def test_enrol_fails_when_superseded(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    contract.set_successor_app(ctx.any.application())
    user = ctx.any.account()
    ctx.ledger.set_local_state(contract, user, b"Handle", b"alice")
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        with pytest.raises(AssertionError):
            contract.enrol_sw_client()


def test_migrate_local_grants_sw_client(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    user = ctx.any.account()
    ctx.ledger.set_local_state(old_app, user, b"Handle", b"alice")
    # A legacy static grant on the ancestor is kept alongside the new client bit.
    ctx.ledger.set_local_state(old_app, user, b"allow_static", 1)
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_STATIC | BIT_SW_CLIENT)


def test_migrate_local_without_a_handle_does_not_grant(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    _value, exists = contract.config_bitfield.maybe(user)
    assert not exists


def test_migrate_local_keeps_an_ancestor_revoke(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    user = ctx.any.account()
    ctx.ledger.set_local_state(old_app, user, b"Handle", b"alice")
    ctx.ledger.set_local_state(old_app, user, b"allow_static", BIT_MIGRATED | BIT_SW_CLIENT_REVOKED)
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    assert contract.config_bitfield[user] == UInt64(BIT_MIGRATED | BIT_SW_CLIENT_REVOKED)


# IPv6 static endpoint (issue #500): a signed compact record in the repurposed `rsvd_l_b0`, gated by
# allow_static like register_endpoint. The contract stores it opaquely.
ENDPOINT6_RECORD = b"\x81" + bytes(90)


def test_register_endpoint6_allowed_via_static_bit(ctx: AlgopyTestContext) -> None:
    from algopy import Bytes
    from algopy.arc4 import DynamicBytes

    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_endpoint6(DynamicBytes(ENDPOINT6_RECORD))
    assert contract.static_endpoint6[user] == Bytes(ENDPOINT6_RECORD)


def test_register_endpoint6_denied_without_static_bit(ctx: AlgopyTestContext) -> None:
    from algopy.arc4 import DynamicBytes

    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    # Granting only relay leaves the static bit clear, so publishing must be rejected.
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_relay(user, UInt64(1))
    with pytest.raises(Exception):
        with ctx.txn.create_group(active_txn_overrides={"sender": user}):
            contract.register_endpoint6(DynamicBytes(ENDPOINT6_RECORD))


def test_register_endpoint6_accepts_119_bytes_and_rejects_120(ctx: AlgopyTestContext) -> None:
    from algopy import Bytes
    from algopy.arc4 import DynamicBytes

    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_endpoint6(DynamicBytes(bytes(119)))
    assert contract.static_endpoint6[user] == Bytes(bytes(119))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        with pytest.raises(AssertionError):
            contract.register_endpoint6(DynamicBytes(bytes(120)))


def test_register_endpoint6_empty_clears_key(ctx: AlgopyTestContext) -> None:
    from algopy.arc4 import DynamicBytes

    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_endpoint6(DynamicBytes(ENDPOINT6_RECORD))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_endpoint6(DynamicBytes(b""))
    _, exists = contract.static_endpoint6.maybe(user)
    assert not exists


def test_register_endpoint6_leaves_the_ipv4_record(ctx: AlgopyTestContext) -> None:
    from algopy.arc4 import DynamicBytes

    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_endpoint(String("1.2.3.4:5678"))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_endpoint6(DynamicBytes(ENDPOINT6_RECORD))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_endpoint6(DynamicBytes(b""))
    assert contract.static_endpoint[user] == String("1.2.3.4:5678")


def test_set_allow_static_clear_deletes_endpoint6(ctx: AlgopyTestContext) -> None:
    from algopy.arc4 import DynamicBytes

    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(1))
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.register_endpoint(String("1.2.3.4:5678"))
        contract.register_endpoint6(DynamicBytes(ENDPOINT6_RECORD))
    # Revoking the static permission clears both the IPv4 and the IPv6 record.
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(0))
    _, exists6 = contract.static_endpoint6.maybe(user)
    assert not exists6
    _, exists4 = contract.static_endpoint.maybe(user)
    assert not exists4


def test_register_endpoint6_fails_when_superseded(ctx: AlgopyTestContext) -> None:
    from algopy.arc4 import DynamicBytes

    contract, admin, _ = _deploy(ctx)
    user = ctx.any.account()
    with ctx.txn.create_group(active_txn_overrides={"sender": admin}):
        contract.set_allow_static(user, UInt64(1))
    contract.set_successor_app(ctx.any.application())
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        with pytest.raises(AssertionError):
            contract.register_endpoint6(DynamicBytes(ENDPOINT6_RECORD))


def test_migrate_local_does_not_copy_endpoint6(ctx: AlgopyTestContext) -> None:
    contract, _, _ = _deploy(ctx)
    old_app = ctx.any.application()
    contract.set_predecessor_app(old_app)
    user = ctx.any.account()
    # Static-allowed with both records on the old app: the IPv4 record is copied, the IPv6 one is not
    # (the relay restarts onto the new app and registers it again).
    ctx.ledger.set_local_state(old_app, user, b"allow_static", 1)
    ctx.ledger.set_local_state(old_app, user, b"static_endpoint", b"1.2.3.4:5678")
    ctx.ledger.set_local_state(old_app, user, b"rsvd_l_b0", ENDPOINT6_RECORD)
    with ctx.txn.create_group(active_txn_overrides={"sender": user}):
        contract.migrate_local(old_app)
    assert contract.static_endpoint[user] == String("1.2.3.4:5678")
    _, exists6 = contract.static_endpoint6.maybe(user)
    assert not exists6
