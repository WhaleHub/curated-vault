#![cfg(test)]
extern crate std;

use super::*;
use mock_4626::{MockVault4626, MockVault4626Client};
use mock_defindex::{MockDeFindex, MockDeFindexClient};
use mock_xoxno::{MockXoxno, MockXoxnoClient};
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::StellarAssetClient,
    vec, Address, BytesN, Env,
};

const DAY: u64 = 86_400;
pub const U: i128 = 10_000_000; // 1 USDC (7 decimals)

pub struct T<'a> {
    pub env: Env,
    pub usdc: Address,
    pub mint: StellarAssetClient<'a>,
    pub token: TokenClient<'a>,
    pub x: MockXoxnoClient<'a>,
    pub m4: MockVault4626Client<'a>,
    pub dfx: MockDeFindexClient<'a>,
    pub v: CuratedVaultClient<'a>,
    pub owner: Address,
    pub curator: Address,
    pub allocator: Address,
    pub guardian: Address,
    pub fee_to: Address,
}

/// Vault with markets hub 1 (cap 1000) and hub 2 (cap 500), no timelock while
/// setting up, then `timelock` applied.
pub fn setup<'a>(timelock: u64) -> T<'a> {
    let env = Env::default();
    env.mock_all_auths();
    env.cost_estimate().budget().reset_unlimited();
    let admin = Address::generate(&env);
    let usdc = env.register_stellar_asset_contract_v2(admin).address();
    let xid = env.register(MockXoxno, ());
    let x = MockXoxnoClient::new(&env, &xid);
    for h in [1u32, 2, 3] {
        x.add_market(&h);
    }
    let m4_admin = Address::generate(&env);
    let m4id = env.register(MockVault4626, (usdc.clone(), m4_admin, 3600u64));
    let m4 = MockVault4626Client::new(&env, &m4id);
    let dfxid = env.register(MockDeFindex, (usdc.clone(), Address::generate(&env)));
    let dfx = MockDeFindexClient::new(&env, &dfxid);
    let owner = Address::generate(&env);
    let curator = Address::generate(&env);
    let allocator = Address::generate(&env);
    let guardian = Address::generate(&env);
    let fee_to = Address::generate(&env);
    let vid = env.register(
        CuratedVault,
        (
            usdc.clone(),
            xid.clone(),
            owner.clone(),
            curator.clone(),
            allocator.clone(),
            guardian.clone(),
            fee_to.clone(),
            0u64,
        ),
    );
    let v = CuratedVaultClient::new(&env, &vid);
    v.submit_cap(&curator, &1, &xo(1, 1), &(1000 * U));
    v.submit_cap(&curator, &2, &xo(2, 1), &(500 * U));
    if timelock > 0 {
        v.submit_timelock(&owner, &timelock);
    }
    T {
        mint: StellarAssetClient::new(&env, &usdc),
        token: TokenClient::new(&env, &usdc),
        env,
        usdc,
        x,
        m4,
        dfx,
        v,
        owner,
        curator,
        allocator,
        guardian,
        fee_to,
    }
}

fn xo(hub_id: u32, spoke_id: u32) -> MarketKind {
    MarketKind::Xoxno(XoxnoMarket { hub_id, spoke_id })
}

pub fn user(t: &T, amount: i128) -> Address {
    let u = Address::generate(&t.env);
    t.mint.mint(&u, &amount);
    u
}

fn supplied(t: &T, hub: u32) -> i128 {
    t.v.markets().iter().find(|m| m.id == hub).unwrap().supplied
}

fn skip(t: &T, secs: u64) {
    t.env.ledger().with_mut(|l| l.timestamp += secs);
}

#[test]
fn deposit_fills_markets_in_queue_order_and_respects_caps() {
    let t = setup(0);
    let a = user(&t, 2000 * U);
    t.v.deposit(&a, &(1200 * U), &0);
    assert_eq!(supplied(&t, 1), 1000 * U); // full
    assert_eq!(supplied(&t, 2), 200 * U);
    assert_eq!(t.v.max_deposit(), 300 * U);
    // the vault never takes more than its caps add up to
    assert_eq!(t.v.try_deposit(&a, &(300 * U + 1), &0), Err(Ok(e(Error::CapExceeded))));
    t.v.deposit(&a, &(300 * U), &0);
    assert_eq!(supplied(&t, 2), 500 * U); // full
    assert_eq!(t.v.info().idle, 0);
    assert_eq!(t.v.max_deposit(), 0);
    assert_eq!(t.v.total_assets(), 1500 * U);
    assert!((t.v.assets_of(&a) - 1500 * U).abs() <= 1); // floor rounding
    // a frozen market lowers the limit, and leaving still works
    t.v.freeze_market(&t.guardian, &2);
    assert_eq!(t.v.max_deposit(), 0);
    t.v.withdraw(&a, &(t.v.balance(&a) / 2), &0);
    assert!(t.v.max_deposit() > 0);
    t.v.set_paused(&t.guardian, &true);
    assert_eq!(t.v.max_deposit(), 0);
}

#[test]
fn withdraw_uses_idle_first_then_withdraw_queue() {
    let t = setup(0);
    let a = user(&t, 1700 * U);
    add4626(&t, 300 * U, false);
    t.v.set_supply_queue(&t.allocator, &vec![&t.env, 1, 2]); // the third market gets nothing
    t.v.deposit(&a, &(1700 * U), &0); // 1000 hub1, 500 hub2, 200 idle
    let shares = t.v.balance(&a);
    let got = t.v.withdraw(&a, &(shares / 2), &0);
    assert!((got - 850 * U).abs() <= 1);
    assert!(t.v.info().idle <= 1); // +1 unit pulled to absorb rounding
    assert!((supplied(&t, 1) - 350 * U).abs() <= 2); // hub1 is first in withdraw queue
    assert_eq!(supplied(&t, 2), 500 * U);
    t.v.withdraw(&a, &t.v.balance(&a), &0);
    assert!(t.token.balance(&a) >= 1700 * U - 2);
    assert!(t.v.total_assets() <= 2);
}

#[test]
fn emptied_xoxno_account_is_reopened_on_next_deposit() {
    let t = setup(0);
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(100 * U), &0);
    let first = t.v.markets().get(0).unwrap().account_id;
    t.v.withdraw(&a, &t.v.balance(&a), &0); // whole position -> XOXNO deletes the account
    assert!(!t.x.account_exists(&first));
    let b = user(&t, 50 * U);
    t.v.deposit(&b, &(50 * U), &0);
    let m = t.v.markets().get(0).unwrap();
    assert_ne!(m.account_id, first);
    assert_eq!(m.supplied, 50 * U);
}

#[test]
fn interest_raises_share_price_and_fee_takes_only_its_cut() {
    let t = setup(0);
    t.v.set_fee(&t.owner, &1000); // 10%
    let a = user(&t, 1000 * U);
    t.v.deposit(&a, &(1000 * U), &0);
    let acct = t.v.markets().get(0).unwrap().account_id;
    // 100 USDC interest arrives in hub 1
    t.mint.mint(&t.x.address, &(100 * U));
    t.x.add_interest(&acct, &1, &(100 * U));
    assert_eq!(t.v.total_assets(), 1100 * U);
    // any action accrues the fee: a tiny deposit
    let b = user(&t, U);
    t.v.deposit(&b, &U, &0);
    let fee_value = t.v.assets_of(&t.fee_to);
    assert!((fee_value - 10 * U).abs() <= 2, "fee {}", fee_value);
    let a_value = t.v.assets_of(&a);
    assert!((a_value - 1090 * U).abs() <= 2, "a {}", a_value);
}

#[test]
fn no_fee_without_interest() {
    let t = setup(0);
    t.v.set_fee(&t.owner, &2000);
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(100 * U), &0);
    let b = user(&t, U);
    t.v.deposit(&b, &U, &0);
    assert_eq!(t.v.balance(&t.fee_to), 0);
}

#[test]
fn fee_is_capped_at_25_percent() {
    let t = setup(0);
    assert_eq!(t.v.try_set_fee(&t.owner, &2501), Err(Ok(e(Error::FeeTooHigh))));
}

#[test]
fn raising_a_cap_waits_for_the_timelock_lowering_is_instant() {
    let t = setup(DAY);
    t.v.submit_cap(&t.curator, &1, &xo(1, 1), &(5000 * U));
    assert_eq!(t.v.markets().get(0).unwrap().cap, 1000 * U);
    assert_eq!(t.v.try_accept_cap(&1), Err(Ok(e(Error::TimelockNotOver))));
    skip(&t, DAY);
    t.v.accept_cap(&1);
    assert_eq!(t.v.markets().get(0).unwrap().cap, 5000 * U);
    t.v.submit_cap(&t.curator, &1, &xo(1, 1), &(10 * U));
    assert_eq!(t.v.markets().get(0).unwrap().cap, 10 * U);
}

#[test]
fn guardian_can_cancel_a_pending_cap() {
    let t = setup(DAY);
    t.v.submit_cap(&t.curator, &3, &xo(3, 1), &(100 * U)); // new market
    assert!(t.v.pending_cap(&3).is_some());
    t.v.revoke_cap(&t.guardian, &3);
    skip(&t, DAY);
    assert_eq!(t.v.try_accept_cap(&3), Err(Ok(e(Error::NothingPending))));
    assert_eq!(t.v.markets().len(), 2);
}

#[test]
fn adding_a_market_that_xoxno_does_not_have_fails() {
    let t = setup(0);
    assert!(t.v.try_submit_cap(&t.curator, &99, &xo(99, 1), &(1 * U)).is_err());
}

#[test]
fn spoke_cannot_change_for_an_existing_market() {
    let t = setup(0);
    assert_eq!(
        t.v.try_submit_cap(&t.curator, &1, &xo(1, 2), &U),
        Err(Ok(e(Error::KindMismatch)))
    );
}

#[test]
fn only_the_right_roles_can_act() {
    let t = setup(0);
    let rando = Address::generate(&t.env);
    assert_eq!(t.v.try_submit_cap(&rando, &1, &xo(1, 1), &U), Err(Ok(e(Error::NotAllowed))));
    assert_eq!(t.v.try_set_fee(&t.curator, &100), Err(Ok(e(Error::NotAllowed))));
    assert_eq!(
        t.v.try_reallocate(&rando, &vec![&t.env], &vec![&t.env]),
        Err(Ok(e(Error::NotAllowed)))
    );
    assert_eq!(t.v.try_set_paused(&t.allocator, &true), Err(Ok(e(Error::NotAllowed))));
    assert_eq!(
        t.v.try_submit_upgrade(&t.curator, &BytesN::from_array(&t.env, &[0; 32])),
        Err(Ok(e(Error::NotAllowed)))
    );
}

#[test]
fn reallocate_moves_money_within_caps() {
    let t = setup(0);
    let a = user(&t, 600 * U);
    t.v.deposit(&a, &(600 * U), &0); // all in hub 1
    t.v.reallocate(
        &t.allocator,
        &vec![&t.env, (1u32, 400 * U)],
        &vec![&t.env, (2u32, 400 * U)],
    );
    assert_eq!(supplied(&t, 1), 200 * U);
    assert_eq!(supplied(&t, 2), 400 * U);
    assert_eq!(t.v.total_assets(), 600 * U);
    // hub 2 cap is 500: 200 more breaks it
    assert_eq!(
        t.v.try_reallocate(
            &t.allocator,
            &vec![&t.env, (1u32, 200 * U)],
            &vec![&t.env, (2u32, 200 * U)]
        ),
        Err(Ok(e(Error::CapExceeded)))
    );
}

#[test]
fn pause_stops_deposits_but_never_withdrawals() {
    let t = setup(0);
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(50 * U), &0);
    t.v.set_paused(&t.guardian, &true);
    assert_eq!(t.v.try_deposit(&a, &(10 * U), &0), Err(Ok(e(Error::Paused))));
    t.v.withdraw(&a, &t.v.balance(&a), &0);
}

#[test]
fn withdraw_fails_cleanly_when_markets_are_fully_borrowed() {
    let t = setup(0);
    let a = user(&t, 1200 * U);
    t.v.deposit(&a, &(1200 * U), &0); // 1000 hub1, 200 hub2
    t.x.set_borrowed(&1, &(900 * U)); // hub1 cash 100
    t.x.set_borrowed(&2, &(150 * U)); // hub2 cash 50
    assert_eq!(t.v.liquidity(), 150 * U);
    // 140 is payable from 100 + 50
    let s = t.v.preview_deposit(&(140 * U));
    t.v.withdraw(&a, &s, &0);
    // the rest is not
    assert_eq!(
        t.v.try_withdraw(&a, &t.v.balance(&a), &0),
        Err(Ok(e(Error::NotEnoughLiquidity)))
    );
}

#[test]
fn xoxno_supply_cap_leaves_money_idle_instead_of_failing() {
    let t = setup(0);
    t.x.set_cap(&1, &(10 * U));
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(100 * U), &0); // hub1 refuses, hub2 takes it
    assert_eq!(supplied(&t, 1), 0);
    assert_eq!(supplied(&t, 2), 100 * U);
}

#[test]
fn first_depositor_cannot_steal_with_a_donation() {
    let t = setup(0);
    t.v.submit_cap(&t.curator, &1, &xo(1, 1), &(20_000 * U));
    let attacker = user(&t, 10_001 * U);
    t.v.deposit(&attacker, &1, &0); // 1 stroop
    t.token.transfer(&attacker, &t.v.address, &(10_000 * U)); // donate
    let victim = user(&t, 1000 * U);
    t.v.deposit(&victim, &(1000 * U), &0);
    let lost = 1000 * U - t.v.assets_of(&victim);
    assert!(lost < U / 100, "victim lost {}", lost); // < 0.01 USDC
}

#[test]
fn slippage_guard_on_deposit_and_withdraw() {
    let t = setup(0);
    let a = user(&t, 100 * U);
    let s = t.v.preview_deposit(&(100 * U));
    assert_eq!(t.v.try_deposit(&a, &(100 * U), &(s + 1)), Err(Ok(e(Error::Slippage))));
    t.v.deposit(&a, &(100 * U), &s);
    assert_eq!(t.v.try_withdraw(&a, &s, &(100 * U + 1)), Err(Ok(e(Error::Slippage))));
}

#[test]
fn remove_market_only_when_empty_and_capped_to_zero() {
    let t = setup(0);
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(100 * U), &0);
    assert_eq!(t.v.try_remove_market(&t.curator, &1), Err(Ok(e(Error::MarketNotEmpty))));
    t.v.submit_cap(&t.curator, &1, &xo(1, 1), &0);
    assert_eq!(t.v.try_remove_market(&t.curator, &1), Err(Ok(e(Error::MarketNotEmpty))));
    t.v.reallocate(&t.allocator, &vec![&t.env, (1u32, 100 * U)], &vec![&t.env, (2u32, 100 * U)]);
    t.v.remove_market(&t.curator, &1);
    assert_eq!(t.v.markets().len(), 1);
    assert_eq!(t.v.info().withdraw_queue, vec![&t.env, 2u32]);
}

#[test]
fn shorter_timelock_and_upgrades_wait_for_the_current_timelock() {
    let t = setup(DAY);
    t.v.submit_timelock(&t.owner, &60);
    assert_eq!(t.v.info().timelock, DAY);
    assert_eq!(t.v.try_accept_timelock(), Err(Ok(e(Error::TimelockNotOver))));
    t.v.submit_upgrade(&t.owner, &BytesN::from_array(&t.env, &[7; 32]));
    assert_eq!(t.v.try_accept_upgrade(&t.owner), Err(Ok(e(Error::TimelockNotOver))));
    t.v.revoke_upgrade(&t.guardian);
    assert!(t.v.pending_upgrade().is_none());
    skip(&t, DAY);
    t.v.accept_timelock();
    assert_eq!(t.v.info().timelock, 60);
}

#[test]
fn queues_must_be_valid() {
    let t = setup(0);
    assert_eq!(
        t.v.try_set_withdraw_queue(&t.allocator, &vec![&t.env, 1u32]),
        Err(Ok(e(Error::BadQueue))) // must list every market
    );
    assert_eq!(
        t.v.try_set_supply_queue(&t.allocator, &vec![&t.env, 1u32, 1u32]),
        Err(Ok(e(Error::BadQueue))) // duplicate
    );
    t.v.set_supply_queue(&t.allocator, &vec![&t.env, 2u32, 1u32]);
    let a = user(&t, 10 * U);
    t.v.deposit(&a, &(10 * U), &0);
    assert_eq!(supplied(&t, 2), 10 * U);
}

#[test]
fn renew_keeps_xoxno_accounts_alive() {
    let t = setup(0);
    let a = user(&t, 1200 * U);
    t.v.deposit(&a, &(1200 * U), &0);
    t.v.renew();
    for m in t.v.markets().iter() {
        assert_eq!(t.x.renewals(&m.account_id), 1);
    }
}

#[test]
fn owner_change_is_two_step() {
    let t = setup(0);
    let next = Address::generate(&t.env);
    t.v.propose_owner(&t.owner, &next);
    assert_eq!(t.v.info().roles.owner, t.owner);
    t.v.accept_owner(&next);
    assert_eq!(t.v.info().roles.owner, next);
    let _ = &t.usdc;
}


// ---------------------------------------------------------------- v2: 4626 markets

const M4: u32 = 10;

fn k4(t: &T) -> MarketKind {
    MarketKind::Vault4626(Vault4626Market { proxy: t.m4.address.clone(), share_token: t.m4.address.clone() })
}

/// Add the mock 4626 vault as market 10 (timelock must be 0) and make it the only
/// supply target when `only` is set.
pub fn add4626(t: &T, cap: i128, only: bool) {
    t.v.submit_cap(&t.curator, &M4, &k4(t), &cap);
    if only {
        t.v.set_supply_queue(&t.allocator, &vec![&t.env, M4]);
    }
}

fn near(a: i128, b: i128, tol: i128) -> bool {
    (a - b).abs() <= tol
}

#[test]
fn v4626_deposit_and_withdraw() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 300 * U);
    t.v.deposit(&a, &(300 * U), &0);
    assert_eq!(t.token.balance(&t.m4.address), 300 * U);
    assert!(near(supplied(&t, M4), 300 * U, 1));
    assert_eq!(t.v.info().idle, 0);
    assert!(near(t.v.total_assets(), 300 * U, 1));
    let got = t.v.withdraw(&a, &t.v.balance(&a), &0);
    assert!(near(got, 300 * U, 2));
    assert_eq!(t.v.markets().iter().find(|m| m.id == M4).unwrap().shares, 0);
}

#[test]
fn v4626_market_must_hold_the_same_asset() {
    let t = setup(0);
    let other = t.env.register_stellar_asset_contract_v2(Address::generate(&t.env)).address();
    let m = t.env.register(MockVault4626, (other, Address::generate(&t.env), 0u64));
    let kind = MarketKind::Vault4626(Vault4626Market { proxy: m.clone(), share_token: m });
    assert_eq!(t.v.try_submit_cap(&t.curator, &11, &kind, &U), Err(Ok(e(Error::WrongAsset))));
    // and an id cannot switch kind
    assert_eq!(t.v.try_submit_cap(&t.curator, &1, &k4(&t), &U), Err(Ok(e(Error::KindMismatch))));
}

#[test]
fn v4626_exits_are_limited_to_its_idle_cash() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 500 * U);
    t.v.deposit(&a, &(500 * U), &0);
    t.m4.lend(&(450 * U)); // Templar deployed 450 into its own markets
    assert!(near(t.v.total_assets(), 500 * U, 1)); // NAV unchanged
    assert!(near(t.v.liquidity(), 50 * U, 1));
    let s100 = t.v.preview_deposit(&(100 * U));
    assert_eq!(t.v.try_withdraw(&a, &s100, &0), Err(Ok(e(Error::NotEnoughLiquidity))));
    let s40 = t.v.preview_deposit(&(40 * U));
    let got = t.v.withdraw(&a, &s40, &0);
    assert!(near(got, 40 * U, 1));
}

#[test]
fn v4626_withdraw_skips_to_xoxno_when_4626_is_illiquid() {
    let t = setup(0);
    add4626(&t, 1000 * U, false);
    t.v.set_supply_queue(&t.allocator, &vec![&t.env, M4, 1u32]);
    t.v.set_withdraw_queue(&t.allocator, &vec![&t.env, M4, 1u32, 2u32]);
    let a = user(&t, 1500 * U);
    t.v.deposit(&a, &(1500 * U), &0); // 1000 in 4626, 500 in hub 1
    t.m4.lend(&(1000 * U)); // 4626 has no cash
    let s = t.v.preview_deposit(&(300 * U));
    let got = t.v.withdraw(&a, &s, &0);
    assert!(near(got, 300 * U, 1));
    assert!(near(supplied(&t, 1), 200 * U, 2));
}

#[test]
fn v4626_request_keeps_claim_in_total_assets_until_paid() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 500 * U);
    t.v.deposit(&a, &(500 * U), &0);
    t.m4.lend(&(500 * U)); // fully deployed: no atomic exit possible
    let before = t.v.total_assets();
    let shares = t.v.markets().get(2).unwrap().shares;
    let claim = t.v.request_market_withdraw(&t.allocator, &M4, &shares);
    assert!(near(claim, 500 * U, 1));
    assert_eq!(t.v.total_assets(), before); // escrowed shares still counted, as a claim
    let r = t.v.receivables();
    assert_eq!(r.len(), 1);
    assert_eq!(r.get(0).unwrap().pending_assets, claim);
    skip(&t, 2 * DAY);
    assert_eq!(t.v.receivables().get(0).unwrap().oldest_age_secs, 2 * DAY);
    assert_eq!(t.v.pending_receivable(), claim);
    // the claim is not liquid
    assert_eq!(t.v.try_withdraw(&a, &t.v.balance(&a), &0), Err(Ok(e(Error::NotEnoughLiquidity))));
    // Templar recalls cash and pays the queue head (pushed to the vault)
    t.m4.repay(&(500 * U));
    t.m4.execute_withdraw(&t.m4.admin());
    assert_eq!(t.token.balance(&t.v.address), claim);
    assert_eq!(t.v.total_assets(), before); // paid, not double counted
    t.v.sync();
    assert_eq!(t.v.info().idle, claim);
    assert_eq!(t.v.receivables().len(), 0);
    assert_eq!(t.v.total_assets(), before);
    let got = t.v.withdraw(&a, &t.v.balance(&a), &0);
    assert!(near(got, 500 * U, 2));
}

#[test]
fn v4626_aborted_request_brings_shares_back() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 200 * U);
    t.v.deposit(&a, &(200 * U), &0);
    let shares = t.v.markets().get(2).unwrap().shares;
    t.v.request_market_withdraw(&t.allocator, &M4, &(shares / 2));
    let before = t.v.total_assets();
    t.m4.abort_head(&t.m4.admin());
    assert_eq!(t.v.total_assets(), before);
    t.v.sync();
    let m = t.v.markets().get(2).unwrap();
    assert_eq!(m.shares, shares);
    assert_eq!(m.pending_requests, 0);
    assert!(near(t.v.total_assets(), before, 1));
}

#[test]
fn v4626_refund_after_a_price_drop_needs_allocator_settle() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 1000 * U);
    t.v.deposit(&a, &(1000 * U), &0);
    let shares = t.v.markets().get(2).unwrap().shares;
    t.v.request_market_withdraw(&t.allocator, &M4, &(shares / 2)); // claim ~500
    t.m4.lend(&(500 * U));
    t.m4.set_external(&(400 * U)); // 100 lost: share price -10%
    t.m4.abort_head(&t.m4.admin()); // refund: shares now worth ~450 < 99% of 500
    t.v.sync();
    assert_eq!(t.v.markets().get(2).unwrap().pending_requests, 1); // not auto-closed
    let rando = Address::generate(&t.env);
    assert_eq!(t.v.try_settle_market_withdraw(&rando, &M4), Err(Ok(e(Error::NotAllowed))));
    t.v.settle_market_withdraw(&t.allocator, &M4);
    let m = t.v.markets().get(2).unwrap();
    assert_eq!(m.pending_requests, 0);
    assert_eq!(m.shares, shares);
    assert_eq!(m.cap, 0); // the payment failed: frozen
    assert!(near(t.v.total_assets(), 900 * U, 2)); // loss now shows
    assert_eq!(t.v.try_settle_market_withdraw(&t.allocator, &M4), Err(Ok(e(Error::NothingPending))));
}

/// D1: a payment that fails freezes the market by itself: cap 0, out of the supply queue, and a
/// cap raise already waiting in the timelock is dropped. Money inside can still leave.
#[test]
fn v4626_failed_payout_freezes_the_market() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 400 * U);
    t.v.deposit(&a, &(200 * U), &0);
    let shares = mview(&t, M4).shares;
    t.v.submit_timelock(&t.owner, &DAY);
    t.v.submit_cap(&t.curator, &M4, &t.v.market(&M4).kind, &(2000 * U));
    t.v.request_market_withdraw(&t.allocator, &M4, &(shares / 2));
    t.m4.abort_head(&t.m4.admin());
    assert_eq!(mview(&t, M4).cap, 0); // views show it before anyone syncs
    t.v.deposit(&a, &(100 * U), &0); // the next deposit books the failure and must go elsewhere
    let m = mview(&t, M4);
    assert_eq!((m.cap, m.shares, m.pending_requests), (0, shares, 0));
    assert!(!t.v.info().supply_queue.contains(M4));
    assert_eq!(t.v.pending_cap(&M4), None);
    skip(&t, 2 * DAY);
    assert_eq!(t.v.try_accept_cap(&M4), Err(Ok(e(Error::NothingPending))));
    let got = t.v.withdraw(&a, &t.v.balance(&a), &0);
    assert!(near(got, 300 * U, 5));
}

#[test]
fn v4626_part_paid_claim_reconciles_and_freezes() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 200 * U);
    t.v.deposit(&a, &(200 * U), &0);
    let shares = mview(&t, M4).shares;
    let claim = t.v.request_market_withdraw(&t.allocator, &M4, &shares);
    let before = t.v.total_assets();
    t.m4.part_pay_head(&6_000); // 60% in cash, 40% of the shares back
    t.v.sync();
    let m = mview(&t, M4);
    assert_eq!((m.cap, m.shares, m.pending_requests), (0, shares - shares * 6 / 10, 0));
    assert_eq!(t.token.balance(&t.v.address), claim * 6 / 10);
    assert!(near(t.v.total_assets(), before, 2));
}

/// Nobody can freeze a market by sending a few shares while a claim is being paid.
#[test]
fn v4626_share_dust_does_not_freeze_a_paid_claim() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 200 * U);
    t.v.deposit(&a, &(200 * U), &0);
    let shares = mview(&t, M4).shares;
    t.v.request_market_withdraw(&t.allocator, &M4, &(shares / 2));
    let griefer = user(&t, 10 * U);
    let dust = t.m4.deposit(&griefer, &(U / 10), &griefer);
    t.m4.transfer(&griefer, &t.v.address, &dust);
    skip(&t, 2 * DAY);
    t.m4.execute_withdraw(&t.m4.admin());
    t.v.sync();
    let m = mview(&t, M4);
    assert_eq!(m.pending_requests, 0);
    assert_eq!(m.cap, 1000 * U);
}

#[test]
fn v4626_donation_cannot_close_a_claim_or_be_counted_while_open() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 500 * U);
    t.v.deposit(&a, &(500 * U), &0);
    t.m4.lend(&(500 * U));
    let shares = t.v.markets().get(2).unwrap().shares;
    t.v.request_market_withdraw(&t.allocator, &M4, &shares);
    let before = t.v.total_assets();
    let griefer = user(&t, 100 * U);
    t.token.transfer(&griefer, &t.v.address, &(100 * U)); // 20% of the claim
    t.v.sync();
    assert_eq!(t.v.markets().get(2).unwrap().pending_requests, 1);
    assert_eq!(t.v.total_assets(), before); // donation ignored while a claim is open
    assert_eq!(t.v.info().idle, 0);
    // once the claim is paid the donation is swept in like v1
    skip(&t, 3600);
    t.m4.repay(&(500 * U));
    t.m4.execute_withdraw(&t.m4.admin());
    t.v.sync();
    assert!(near(t.v.total_assets(), before + 100 * U, 1));
}

#[test]
fn v4626_nav_up_and_down_moves_share_price() {
    let t = setup(0);
    add4626(&t, 2000 * U, true);
    let a = user(&t, 1000 * U);
    t.v.deposit(&a, &(1000 * U), &0);
    t.m4.set_external(&(100 * U)); // +10% NAV
    assert!(near(t.v.assets_of(&a), 1100 * U, 2));
    t.m4.lend(&(300 * U));
    t.m4.set_external(&(200 * U)); // now -100 vs start (lent 300, worth 200)
    assert!(near(t.v.assets_of(&a), 900 * U, 2));
}

#[test]
fn caps_hold_across_both_kinds_and_count_pending_claims() {
    let t = setup(0);
    add4626(&t, 300 * U, false); // queue: hub1 (1000), hub2 (500), 4626 (300)
    let a = user(&t, 2000 * U);
    t.v.deposit(&a, &(1800 * U), &0);
    t.mint.mint(&t.v.address, &(200 * U)); // a gift, booked as idle
    t.v.sync();
    assert_eq!(supplied(&t, 1), 1000 * U);
    assert_eq!(supplied(&t, 2), 500 * U);
    assert!(near(supplied(&t, M4), 300 * U, 1));
    assert_eq!(t.v.info().idle, 200 * U);
    assert_eq!(
        t.v.try_reallocate(&t.allocator, &vec![&t.env], &vec![&t.env, (M4, 10 * U)]),
        Err(Ok(e(Error::CapExceeded)))
    );
    // a pending claim still uses the cap
    t.m4.lend(&(300 * U));
    let sh = t.v.markets().get(2).unwrap().shares;
    t.v.request_market_withdraw(&t.allocator, &M4, &(sh / 2));
    assert_eq!(
        t.v.try_reallocate(&t.allocator, &vec![&t.env], &vec![&t.env, (M4, 10 * U)]),
        Err(Ok(e(Error::CapExceeded)))
    );
}

#[test]
fn guardian_freezes_and_curator_force_removes_after_timelock() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    t.v.submit_timelock(&t.owner, &DAY);
    let a = user(&t, 400 * U);
    t.v.deposit(&a, &(300 * U), &0);
    let rando = Address::generate(&t.env);
    assert_eq!(t.v.try_freeze_market(&rando, &M4), Err(Ok(e(Error::NotAllowed))));
    t.v.freeze_market(&t.guardian, &M4);
    assert_eq!(t.v.markets().get(2).unwrap().cap, 0);
    assert_eq!(t.v.info().supply_queue.len(), 0);
    t.v.deposit(&a, &(100 * U), &0); // stays idle now
    assert_eq!(t.v.info().idle, 100 * U);
    assert_eq!(t.v.try_remove_market(&t.curator, &M4), Err(Ok(e(Error::MarketNotEmpty))));
    t.v.submit_market_removal(&t.curator, &M4);
    assert_eq!(t.v.try_remove_market(&t.curator, &M4), Err(Ok(e(Error::TimelockNotOver))));
    t.v.revoke_market_removal(&t.guardian, &M4);
    skip(&t, DAY);
    assert_eq!(t.v.try_remove_market(&t.curator, &M4), Err(Ok(e(Error::MarketNotEmpty))));
    t.v.submit_market_removal(&t.curator, &M4);
    skip(&t, DAY);
    t.v.remove_market(&t.curator, &M4);
    assert_eq!(t.v.markets().len(), 2);
    assert_eq!(t.v.total_assets(), 100 * U); // written off
    // removal needs cap 0 first
    assert_eq!(t.v.try_submit_market_removal(&t.curator, &1), Err(Ok(e(Error::CapNotZero))));
}

#[test]
fn fee_accrues_on_interest_from_both_kinds() {
    let t = setup(0);
    add4626(&t, 1000 * U, false);
    t.v.set_supply_queue(&t.allocator, &vec![&t.env, 1u32, M4]);
    t.v.set_fee(&t.owner, &1000);
    let a = user(&t, 1500 * U);
    t.v.deposit(&a, &(1500 * U), &0); // 1000 hub1, 500 4626
    let acct = t.v.markets().get(0).unwrap().account_id;
    t.mint.mint(&t.x.address, &(50 * U));
    t.x.add_interest(&acct, &1, &(50 * U));
    t.m4.set_external(&(50 * U));
    assert!(near(t.v.total_assets(), 1600 * U, 2));
    t.v.sync();
    assert!(near(t.v.assets_of(&t.fee_to), 10 * U, 3), "fee {}", t.v.assets_of(&t.fee_to));
    assert!(near(t.v.assets_of(&a), 1590 * U, 3));
}

#[test]
fn v4626_inflated_share_price_does_not_eat_a_deposit() {
    let t = setup(0);
    add4626(&t, 100_000 * U, true);
    // attacker owns the whole mock vault with 1 stroop, then donates to it
    let attacker = user(&t, 10_001 * U);
    t.m4.deposit(&attacker, &1, &attacker);
    t.token.transfer(&attacker, &t.m4.address, &(10_000 * U));
    let victim = user(&t, 1000 * U);
    match t.v.try_deposit(&victim, &(1000 * U), &0) {
        Ok(Ok(_)) => {
            let lost = 1000 * U - t.v.assets_of(&victim);
            assert!(lost * 1000 <= 1000 * U, "lost {}", lost); // <= 0.1%
        }
        other => assert_eq!(other, Err(Ok(e(Error::MarketLoss)))),
    }
}

#[test]
fn broken_4626_market_does_not_block_the_vault() {
    let t = setup(0);
    add4626(&t, 1000 * U, false);
    t.v.set_supply_queue(&t.allocator, &vec![&t.env, M4, 1u32]);
    t.v.set_withdraw_queue(&t.allocator, &vec![&t.env, M4, 1u32, 2u32]);
    let a = user(&t, 1500 * U);
    t.v.deposit(&a, &(500 * U), &0); // all in 4626
    t.m4.set_fail(&true, &true);
    assert!(near(t.v.total_assets(), 500 * U, 1)); // last value used
    t.v.deposit(&a, &(400 * U), &0); // 4626 refuses, hub 1 takes it
    assert_eq!(supplied(&t, 1), 400 * U);
    let s = t.v.preview_deposit(&(300 * U));
    let got = t.v.withdraw(&a, &s, &0); // 4626 skipped, hub 1 pays
    assert!(near(got, 300 * U, 1));
}

#[test]
fn whitelisted_4626_market_leaves_money_idle() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    t.m4.set_whitelist(&Some(vec![&t.env, Address::generate(&t.env)]));
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(100 * U), &0);
    assert_eq!(t.v.info().idle, 100 * U);
    assert!(t.v.try_reallocate(&t.allocator, &vec![&t.env], &vec![&t.env, (M4, 50 * U)]).is_err());
}

#[test]
fn request_withdraw_only_for_4626_and_within_holdings() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(100 * U), &0);
    let sh = t.v.markets().get(2).unwrap().shares;
    assert_eq!(t.v.try_request_market_withdraw(&t.allocator, &1, &1), Err(Ok(e(Error::NotA4626Market))));
    assert_eq!(t.v.try_request_market_withdraw(&t.allocator, &M4, &(sh + 1)), Err(Ok(e(Error::NotEnoughShares))));
    let rando = Address::generate(&t.env);
    assert_eq!(t.v.try_request_market_withdraw(&rando, &M4, &sh), Err(Ok(e(Error::NotAllowed))));
}

#[test]
fn requests_stay_on_one_4626_market_at_a_time() {
    // Payouts arrive as plain USDC. If two 4626 markets had open requests, a payout from
    // one could close the other's claim, so a second market must wait its turn.
    let t = setup(0);
    let m5_admin = Address::generate(&t.env);
    let m5id = t.env.register(MockVault4626, (t.usdc.clone(), m5_admin, 3600u64));
    let m5 = MockVault4626Client::new(&t.env, &m5id);
    const M5: u32 = 14;
    let k5 = MarketKind::Vault4626(Vault4626Market { proxy: m5id.clone(), share_token: m5id.clone() });
    add4626(&t, 50 * U, false);
    t.v.submit_cap(&t.curator, &M5, &k5, &(50 * U));
    t.v.set_supply_queue(&t.allocator, &vec![&t.env, M4, M5]);
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(100 * U), &0);
    let s4 = t.v.market(&M4).shares;
    let s5 = t.v.market(&M5).shares;
    assert!(s4 > 0 && s5 > 0);
    let before = t.v.total_assets();

    let claim4 = t.v.request_market_withdraw(&t.allocator, &M4, &(s4 / 2));
    assert_eq!(
        t.v.try_request_market_withdraw(&t.allocator, &M5, &(s5 / 2)),
        Err(Ok(e(Error::RequestOpenElsewhere)))
    );
    // more requests on the same market are fine
    t.v.request_market_withdraw(&t.allocator, &M4, &(s4 / 4));

    // M4 pays both, sync books them, then M5 may queue
    skip(&t, 2 * 3600);
    t.m4.execute_withdraw(&t.m4.admin());
    t.m4.execute_withdraw(&t.m4.admin());
    t.v.sync();
    assert_eq!(t.v.receivables().len(), 0);
    assert!(t.v.info().idle >= claim4);
    assert!(near(t.v.total_assets(), before, 2));
    let claim5 = t.v.request_market_withdraw(&t.allocator, &M5, &(s5 / 2));
    let r = t.v.receivables();
    assert_eq!(r.len(), 1);
    assert_eq!(r.get(0).unwrap().market_id, M5);
    assert_eq!(r.get(0).unwrap().pending_assets, claim5);
}

#[test]
fn payload_bytes_match_templar_wire_format() {
    // Captured from a mainnet simulation of proxy.deposit(operator=receiver=
    // CBXRNDQMAJFG4VUKMKFEMFS75UUXE2SPSNV4LEEFCSNBCN66PYRWBKXO, 10 USDC).
    let env = Env::default();
    let me = Address::from_str(&env, "CBXRNDQMAJFG4VUKMKFEMFS75UUXE2SPSNV4LEEFCSNBCN66PYRWBKXO");
    let got = vault4626::deposit(&env, &me, 100_000_000, 0);
    let hex = "0038000000434258524e44514d414a46473456554b4d4b46454d4653373555555845325350534e56344c45454643534e42434e363650595257424b584f38000000434258524e44514d414a46473456554b4d4b46454d4653373555555845325350534e56344c45454643534e42434e363650595257424b584f00e1f50500000000000000000000000000000000000000000000000000000000";
    let mut want = std::vec::Vec::new();
    for i in (0..hex.len()).step_by(2) {
        want.push(u8::from_str_radix(&hex[i..i + 2], 16).unwrap());
    }
    assert_eq!(got, soroban_sdk::Bytes::from_slice(&env, &want));
}

// ---------------------------------------------------------------- v2: DeFindex markets

const MD: u32 = 12;

fn kd(t: &T) -> MarketKind {
    MarketKind::DeFindex(DeFindexMarket { vault: t.dfx.address.clone() })
}

/// Seed the mock DeFindex vault with an outside depositor (as on mainnet, so our vault is
/// never the first depositor), then add it as market 12 (timelock must be 0).
pub fn add_dfx(t: &T, cap: i128, only: bool) -> Address {
    let other = user(t, 100 * U);
    t.dfx.deposit(&vec![&t.env, 100 * U], &vec![&t.env, 0], &other, &true);
    t.v.submit_cap(&t.curator, &MD, &kd(t), &cap);
    if only {
        t.v.set_supply_queue(&t.allocator, &vec![&t.env, MD]);
    }
    other
}

fn mview(t: &T, id: u32) -> MarketView {
    t.v.markets().iter().find(|m| m.id == id).unwrap()
}

/// Shares add up and each holder's assets add up to total_assets (rounding aside).
fn assert_books(t: &T, holders: &[&Address]) {
    let mut s = 0;
    let mut a = 0;
    for h in holders.iter() {
        s += t.v.balance(h);
        a += t.v.assets_of(h);
    }
    assert_eq!(s, t.v.total_shares());
    let ta = t.v.total_assets();
    assert!(a <= ta && ta - a <= holders.len() as i128 + 1, "assets {} vs total {}", a, ta);
    let mut sum = t.v.info().idle;
    for m in t.v.markets().iter() {
        sum += m.supplied;
    }
    assert_eq!(sum, ta);
}

#[test]
fn dfx_deposit_and_withdraw() {
    let t = setup(0);
    add_dfx(&t, 1000 * U, true);
    let a = user(&t, 300 * U);
    t.v.deposit(&a, &(300 * U), &0);
    assert_eq!(t.token.balance(&t.dfx.address), 400 * U); // 100 seed + 300 ours
    assert!(near(supplied(&t, MD), 300 * U, 1));
    assert_eq!(mview(&t, MD).shares, t.dfx.balance(&t.v.address));
    assert_eq!(t.v.info().idle, 0);
    assert_books(&t, &[&a]);
    let got = t.v.withdraw(&a, &t.v.balance(&a), &0);
    assert!(near(got, 300 * U, 2));
    assert_eq!(mview(&t, MD).shares, 0);
    assert_eq!(t.dfx.balance(&t.v.address), 0);
}

#[test]
fn dfx_market_must_hold_the_same_asset() {
    let t = setup(0);
    let other = t.env.register_stellar_asset_contract_v2(Address::generate(&t.env)).address();
    let d = t.env.register(MockDeFindex, (other, Address::generate(&t.env)));
    let kind = MarketKind::DeFindex(DeFindexMarket { vault: d });
    assert_eq!(t.v.try_submit_cap(&t.curator, &MD, &kind, &U), Err(Ok(e(Error::WrongAsset))));
    assert_eq!(t.v.try_submit_cap(&t.curator, &1, &kd(&t), &U), Err(Ok(e(Error::KindMismatch))));
    add_dfx(&t, U, false);
    assert_eq!(t.v.try_submit_cap(&t.curator, &MD, &k4(&t), &U), Err(Ok(e(Error::KindMismatch))));
}

#[test]
fn dfx_value_is_what_a_withdraw_pays_after_its_fees() {
    let t = setup(0);
    add_dfx(&t, 2000 * U, true);
    t.dfx.set_fee(&1000); // DeFindex keeps 10% of strategy gains
    let a = user(&t, 1000 * U);
    t.v.deposit(&a, &(1000 * U), &0);
    // strategy earns 110 on 1100 managed: 99 net after DeFindex's fee, ~90 of it ours
    t.mint.mint(&t.dfx.address, &(110 * U));
    t.dfx.gain(&(110 * U));
    assert_eq!(t.dfx.locked_fee(), 11 * U);
    let v = supplied(&t, MD);
    assert!(near(v, 1090 * U, 2), "value {}", v);
    let quote = t.dfx.get_asset_amounts_per_shares(&mview(&t, MD).shares).get(0).unwrap();
    assert_eq!(v, quote);
    let got = t.v.withdraw(&a, &t.v.balance(&a), &0);
    assert!(near(got, 1090 * U, 3), "got {}", got);
}

#[test]
fn dfx_rounding_never_favours_the_user_over_the_vault() {
    let t = setup(0);
    add_dfx(&t, 2000 * U, true);
    t.mint.mint(&t.dfx.address, &(7 * U + 3));
    t.dfx.gain(&(7 * U + 3)); // odd share price
    let a = user(&t, 1000 * U);
    let b = user(&t, 1000 * U);
    t.v.deposit(&a, &(333 * U + 7), &0);
    t.v.deposit(&b, &1, &0); // too small for DeFindex: stays idle
    t.v.deposit(&b, &(500 * U + 1), &0);
    assert_books(&t, &[&a, &b]);
    for _ in 0..5 {
        let s = t.v.balance(&a) / 7;
        t.v.withdraw(&a, &s, &0);
        assert_books(&t, &[&a, &b]);
    }
    t.v.withdraw(&a, &t.v.balance(&a), &0);
    t.v.withdraw(&b, &t.v.balance(&b), &0);
    // together the users never get out more than they put in; each is within dust
    let (ga, gb) = (t.token.balance(&a), t.token.balance(&b));
    assert!(ga + gb <= 2000 * U, "a {} b {}", ga, gb);
    assert!(near(ga, 1000 * U, 10) && near(gb, 1000 * U, 10), "a {} b {}", ga, gb);
    assert!(t.v.total_assets() <= 10, "left {}", t.v.total_assets());
}

#[test]
fn dfx_exit_falls_back_to_its_idle_cash_when_the_strategy_cannot_pay() {
    let t = setup(0);
    add_dfx(&t, 1000 * U, false);
    t.v.set_supply_queue(&t.allocator, &vec![&t.env, MD, 1u32]);
    t.v.set_withdraw_queue(&t.allocator, &vec![&t.env, MD, 1u32, 2u32]);
    let a = user(&t, 1500 * U);
    t.v.deposit(&a, &(1000 * U), &0); // all invested in the DeFindex strategy
    t.v.deposit(&a, &(500 * U), &0); // hub 1 (DeFindex market is not full, cap 1000: goes there)
    // DeFindex unwinds 200 to idle, then its strategy (Blend) runs out of cash
    t.dfx.unwind(&(200 * U));
    t.dfx.set_strategy_cash(&Some(0));
    let s = t.v.preview_deposit(&(300 * U));
    let before = supplied(&t, MD);
    let got = t.v.withdraw(&a, &s, &0);
    assert!(near(got, 300 * U, 1));
    // DeFindex paid its 200 idle, hub 1 the rest
    assert!(near(before - supplied(&t, MD), 200 * U, 3), "dfx paid {}", before - supplied(&t, MD));
    assert!(t.dfx.idle_amount() <= 2);
    // the allocator's strict exit for more than idle fails loudly
    assert!(t.v.try_reallocate(&t.allocator, &vec![&t.env, (MD, 10 * U)], &vec![&t.env]).is_err());
    assert_books(&t, &[&a]);
}

#[test]
fn dfx_small_strategy_rounding_is_absorbed_big_shortfall_is_refused() {
    let t = setup(0);
    add_dfx(&t, 1000 * U, true);
    let a = user(&t, 500 * U);
    t.v.deposit(&a, &(500 * U), &0);
    t.dfx.set_haircut(&3); // Blend-style: 3 units short on every unwind
    let s = t.v.preview_deposit(&(100 * U));
    let got = t.v.withdraw(&a, &s, &0);
    assert!(near(got, 100 * U, 1));
    assert!(t.v.info().idle <= 5); // pad pulled a little extra
    // a market that pays 1% less than it computed is treated as broken
    t.dfx.set_haircut(&U);
    assert_eq!(
        t.v.try_reallocate(&t.allocator, &vec![&t.env, (MD, 50 * U)], &vec![&t.env]),
        Err(Ok(e(Error::MarketLoss)))
    );
}

#[test]
fn dfx_failing_market_is_skipped_and_last_value_is_kept() {
    let t = setup(0);
    add_dfx(&t, 1000 * U, false);
    t.v.set_supply_queue(&t.allocator, &vec![&t.env, MD, 1u32]);
    t.v.set_withdraw_queue(&t.allocator, &vec![&t.env, MD, 1u32, 2u32]);
    let a = user(&t, 1500 * U);
    t.v.deposit(&a, &(500 * U), &0); // all in DeFindex
    t.dfx.set_fail(&false, &true, &false); // DeFindex deposit/withdraw revert
    t.v.deposit(&a, &(400 * U), &0); // skipped: hub 1 takes it
    assert_eq!(supplied(&t, 1), 400 * U);
    let s = t.v.preview_deposit(&(300 * U));
    let got = t.v.withdraw(&a, &s, &0); // DeFindex skipped, hub 1 pays
    assert!(near(got, 300 * U, 1));
    t.dfx.set_fail(&true, &true, &false); // reads fail too
    assert!(near(supplied(&t, MD), 500 * U, 1)); // last value used
    assert!(near(t.v.total_assets(), 600 * U, 2));
    // an invest failure inside DeFindex also just skips the market
    t.dfx.set_fail(&false, &false, &true);
    t.v.deposit(&a, &(50 * U), &0);
    assert!(near(supplied(&t, 1), 150 * U, 2));
    assert!(near(supplied(&t, MD), 500 * U, 1));
}

#[test]
fn dfx_freeze_and_removal() {
    let t = setup(0);
    add_dfx(&t, 1000 * U, true);
    t.v.submit_timelock(&t.owner, &DAY);
    let a = user(&t, 400 * U);
    t.v.deposit(&a, &(300 * U), &0);
    t.v.freeze_market(&t.guardian, &MD);
    assert_eq!(mview(&t, MD).cap, 0);
    assert_eq!(t.v.info().supply_queue.len(), 0);
    t.v.deposit(&a, &(100 * U), &0);
    assert_eq!(t.v.info().idle, 100 * U);
    // the allocator can still take money out of a frozen market
    t.v.reallocate(&t.allocator, &vec![&t.env, (MD, 100 * U)], &vec![&t.env]);
    assert!(near(supplied(&t, MD), 200 * U, 2));
    assert_eq!(t.v.try_remove_market(&t.curator, &MD), Err(Ok(e(Error::MarketNotEmpty))));
    t.v.submit_market_removal(&t.curator, &MD);
    assert_eq!(t.v.try_remove_market(&t.curator, &MD), Err(Ok(e(Error::TimelockNotOver))));
    skip(&t, DAY);
    t.v.remove_market(&t.curator, &MD);
    assert!(t.v.markets().iter().all(|m| m.id != MD));
    assert!(near(t.v.total_assets(), 200 * U, 2)); // ~200 written off
    // re-adding the id later waits for the timelock again
    t.v.submit_cap(&t.curator, &MD, &kd(&t), &U);
    assert!(t.v.pending_cap(&MD).is_some());
}

#[test]
fn dfx_empty_market_is_removed_without_a_timelock() {
    let t = setup(0);
    add_dfx(&t, 1000 * U, true);
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(100 * U), &0);
    t.v.withdraw(&a, &t.v.balance(&a), &0);
    t.v.freeze_market(&t.guardian, &MD);
    t.v.remove_market(&t.curator, &MD);
    assert_eq!(t.v.markets().len(), 2);
}

#[test]
fn dfx_has_no_async_requests_and_respects_caps() {
    let t = setup(0);
    add_dfx(&t, 200 * U, true);
    let a = user(&t, 500 * U);
    t.v.deposit(&a, &(300 * U), &0);
    assert!(near(supplied(&t, MD), 200 * U, 1));
    assert_eq!(t.v.info().idle, 100 * U);
    assert_eq!(
        t.v.try_request_market_withdraw(&t.allocator, &MD, &1),
        Err(Ok(e(Error::NotA4626Market)))
    );
    assert_eq!(
        t.v.try_reallocate(&t.allocator, &vec![&t.env], &vec![&t.env, (MD, 10 * U)]),
        Err(Ok(e(Error::CapExceeded)))
    );
}

#[test]
fn dfx_inflated_share_price_does_not_eat_a_deposit() {
    let t = setup(0);
    // attacker is the first DeFindex depositor with the minimum, then donates
    let attacker = user(&t, 10_001 * U);
    t.dfx.deposit(&vec![&t.env, 1001], &vec![&t.env, 0], &attacker, &false);
    t.token.transfer(&attacker, &t.dfx.address, &(10_000 * U));
    t.v.submit_cap(&t.curator, &MD, &kd(&t), &(100_000 * U));
    t.v.set_supply_queue(&t.allocator, &vec![&t.env, MD]);
    let victim = user(&t, 1000 * U);
    t.v.deposit(&victim, &(1000 * U), &0);
    // either DeFindex was skipped (money idle) or the entry loss was <= 0.1%
    let lost = 1000 * U - t.v.assets_of(&victim);
    assert!(lost * 1000 <= 1000 * U, "lost {}", lost);
}

#[test]
fn dfx_loss_lowers_share_price_and_fee_only_on_gains() {
    let t = setup(0);
    add_dfx(&t, 2000 * U, true);
    t.v.set_fee(&t.owner, &1000);
    let a = user(&t, 1000 * U);
    t.v.deposit(&a, &(1000 * U), &0);
    t.dfx.loss(&(110 * U)); // 10% of DeFindex's 1100
    t.v.sync();
    assert!(near(t.v.assets_of(&a), 900 * U, 2));
    assert_eq!(t.v.balance(&t.fee_to), 0);
    t.mint.mint(&t.dfx.address, &(220 * U));
    t.dfx.gain(&(220 * U)); // back to +10% over the start
    t.v.sync();
    // winning back the loss (900 -> 1000) is free, only 1000 -> 1100 pays: 10% of 100
    assert!(near(t.v.assets_of(&t.fee_to), 10 * U, 3), "fee {}", t.v.assets_of(&t.fee_to));
}

#[test]
fn three_kinds_allocate_reallocate_and_keep_the_books() {
    let t = setup(0);
    add4626(&t, 400 * U, false);
    add_dfx(&t, 400 * U, false);
    t.v.set_supply_queue(&t.allocator, &vec![&t.env, 1u32, M4, MD, 2u32]);
    t.v.submit_cap(&t.curator, &1, &xo(1, 1), &(300 * U)); // lower: instant
    t.v.set_withdraw_queue(&t.allocator, &vec![&t.env, MD, M4, 1u32, 2u32]);
    let a = user(&t, 2000 * U);
    let b = user(&t, 2000 * U);
    t.v.deposit(&a, &(900 * U), &0); // 300 hub1, 400 4626, 200 DeFindex
    assert_eq!(supplied(&t, 1), 300 * U);
    assert!(near(supplied(&t, M4), 400 * U, 1));
    assert!(near(supplied(&t, MD), 200 * U, 1));
    t.v.deposit(&b, &(500 * U), &0); // 200 more DeFindex (full), 300 hub2
    assert!(near(supplied(&t, MD), 400 * U, 2));
    assert_eq!(supplied(&t, 2), 300 * U);
    assert_books(&t, &[&a, &b]);
    // allocator: DeFindex -150 -> 4626 cannot (full), hub 2 +150
    t.v.reallocate(&t.allocator, &vec![&t.env, (MD, 150 * U)], &vec![&t.env, (2u32, 150 * U)]);
    assert!(near(supplied(&t, MD), 250 * U, 2));
    assert!(near(supplied(&t, 2), 450 * U, 1));
    assert_books(&t, &[&a, &b]);
    // interest everywhere, paid in cash so a full exit is possible
    t.mint.mint(&t.m4.address, &(40 * U));
    t.mint.mint(&t.dfx.address, &(35 * U));
    t.dfx.gain(&(35 * U));
    let acct = mview(&t, 1).account_id;
    t.mint.mint(&t.x.address, &(30 * U));
    t.x.add_interest(&acct, &1, &(30 * U));
    assert_books(&t, &[&a, &b]);
    // a withdraws everything: drawn from DeFindex first, then 4626, then XOXNO
    let got = t.v.withdraw(&a, &t.v.balance(&a), &0);
    assert!(got > 900 * U);
    assert_books(&t, &[&a, &b]);
    t.v.withdraw(&b, &t.v.balance(&b), &0);
    assert!(t.v.total_assets() <= 10);
    assert_eq!(t.v.total_shares(), 0);
}

fn e(err: Error) -> soroban_sdk::Error {
    soroban_sdk::Error::from_contract_error(err as u32)
}

// ---------------------------------------------------------------- pre-mainnet hardening

/// An old, elapsed removal must not survive the market being used again: it would let the
/// curator write off depositor money with no notice.
#[test]
fn raising_a_cap_voids_an_old_removal() {
    let t = setup(DAY);
    t.v.submit_cap(&t.curator, &1, &xo(1, 1), &0);
    t.v.submit_market_removal(&t.curator, &1);
    skip(&t, DAY);
    t.v.submit_cap(&t.curator, &1, &xo(1, 1), &(1000 * U));
    skip(&t, DAY);
    t.v.accept_cap(&1);
    t.v.set_supply_queue(&t.allocator, &vec![&t.env, 1]);
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(100 * U), &0);
    t.v.submit_cap(&t.curator, &1, &xo(1, 1), &0);
    assert_eq!(t.v.try_remove_market(&t.curator, &1), Err(Ok(e(Error::MarketNotEmpty))));
    assert_eq!(t.v.total_assets(), 100 * U);
}

/// A few units of room under a cap must never make deposits revert.
#[test]
fn a_sliver_of_room_does_not_block_deposits() {
    for room in [1i128, 2, 7, 500, 999] {
        let t = setup(0);
        add_dfx(&t, 100 * U, true);
        // make DeFindex shares worth an uneven amount so tiny deposits round badly
        t.mint.mint(&t.dfx.address, &(3 * U + 1));
        let a = user(&t, 1000 * U);
        t.v.deposit(&a, &(100 * U - room), &0);
        let held = mview(&t, MD).supplied;
        t.v.submit_cap(&t.curator, &MD, &kd(&t), &(held + room));
        t.v.deposit(&a, &(10 * U), &0);
        assert!(t.v.info().idle >= 10 * U - room - 1, "room {}", room);
    }
}

/// Blend pays a few units short. That must not block a user who is only owed a few units
/// more than the vault's idle cash.
#[test]
fn small_exits_survive_strategy_rounding() {
    let t = setup(0);
    add_dfx(&t, 1000 * U, true);
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(100 * U), &0);
    t.dfx.set_haircut(&3);
    let one_unit = VIRTUAL_SHARES;
    for n in [2i128, 5, 40, 900, 5_000] {
        let got = t.v.withdraw(&a, &(n * one_unit), &0);
        assert!(got == n || got == n - 1, "asked {} got {}", n, got); // floor rounding
    }
}

/// XOXNO refusing withdrawals (paused hub) must not trap money that sits elsewhere.
#[test]
fn a_paused_xoxno_hub_is_skipped_on_withdraw() {
    let t = setup(0);
    let a = user(&t, 1500 * U);
    t.v.deposit(&a, &(1500 * U), &0); // 1000 in hub 1, 500 in hub 2
    t.x.set_fail(&1, &false, &true);
    let s = t.v.balance(&a);
    let got = t.v.withdraw(&a, &(s / 4), &0); // 375, hub 1 is first in the queue
    assert!((got - 375 * U).abs() <= 1);
}

/// XOXNO reads failing must not brick the vault or drop the share price to zero.
#[test]
fn an_unreadable_xoxno_hub_keeps_its_last_value() {
    let t = setup(0);
    let a = user(&t, 1500 * U);
    t.v.deposit(&a, &(1500 * U), &0);
    t.x.set_fail(&1, &true, &true);
    assert_eq!(t.v.total_assets(), 1500 * U);
    assert_eq!(t.v.markets().len(), 2);
    assert_eq!(t.v.liquidity(), 500 * U);
    let got = t.v.withdraw(&a, &(t.v.balance(&a) / 4), &0);
    assert!((got - 375 * U).abs() <= 1);
}

/// Fee rises wait for the timelock (as published); cuts are instant.
#[test]
fn raising_the_fee_waits_for_the_timelock() {
    let t = setup(DAY);
    t.v.set_fee(&t.owner, &1000);
    assert_eq!(t.v.info().fee_bps, 0);
    assert_eq!(t.v.try_accept_fee(), Err(Ok(e(Error::TimelockNotOver))));
    skip(&t, DAY);
    t.v.accept_fee();
    assert_eq!(t.v.info().fee_bps, 1000);
    t.v.set_fee(&t.owner, &500);
    assert_eq!(t.v.info().fee_bps, 500);
    t.v.set_fee(&t.owner, &900);
    t.v.revoke_fee(&t.guardian);
    skip(&t, DAY);
    assert_eq!(t.v.try_accept_fee(), Err(Ok(e(Error::NothingPending))));
}

/// Templar refunds the first request and pays the second before the vault syncs. The refund
/// must not swallow the second request's cash (found by the property tests).
#[test]
fn a_refund_and_a_payout_close_their_own_claims() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 500 * U);
    t.v.deposit(&a, &(500 * U), &0);
    let total = t.v.total_assets();
    let s = mview(&t, M4).shares;
    t.v.request_market_withdraw(&t.allocator, &M4, &(s / 2));
    t.v.request_market_withdraw(&t.allocator, &M4, &(s / 100));
    skip(&t, 2 * DAY);
    t.m4.abort_head(&t.m4.admin()); // shares of request 1 come back
    t.m4.execute_withdraw(&t.m4.admin()); // cash for request 2 arrives
    t.v.sync();
    assert_eq!(t.v.receivables().len(), 0);
    assert!(near(t.v.total_assets(), total, 5), "{} vs {}", t.v.total_assets(), total);
    let got = t.v.withdraw(&a, &t.v.balance(&a), &0);
    assert!(near(got, 500 * U, 5));
}

// ------------------------------------------------------------ D4: who may call what

/// Every role-guarded entry point, called by every role and by a stranger. `$ok` lists the
/// roles that may call it (o owner, c curator, a allocator, g guardian).
#[test]
fn role_matrix() {
    let no = Error::NotAllowed as u32;
    macro_rules! check {
        ($name:literal, $ok:literal, |$t:ident, $who:ident| $call:expr) => {
            for (role, signed) in [("o", true), ("c", true), ("a", true), ("g", true), ("x", true), ("o", false)] {
                let $t = &setup(0);
                let $who = &match role {
                    "o" => $t.owner.clone(),
                    "c" => $t.curator.clone(),
                    "a" => $t.allocator.clone(),
                    "g" => $t.guardian.clone(),
                    _ => Address::generate(&$t.env),
                };
                if !signed {
                    $t.env.set_auths(&[]);
                    assert!($call.is_err(), "{} works without a signature", $name);
                    continue;
                }
                let refused = matches!($call, Err(Ok(e)) if e == soroban_sdk::Error::from_contract_error(no));
                assert_eq!(!refused, $ok.contains(role), "{} called by {}", $name, role);
            }
        };
    }
    let hash = |t: &T| BytesN::from_array(&t.env, &[7; 32]);
    check!("reallocate", "oca", |t, w| t.v.try_reallocate(w, &vec![&t.env], &vec![&t.env]));
    check!("request_market_withdraw", "oca", |t, w| t.v.try_request_market_withdraw(w, &1, &1));
    check!("settle_market_withdraw", "oca", |t, w| t.v.try_settle_market_withdraw(w, &1));
    check!("set_supply_queue", "oca", |t, w| t.v.try_set_supply_queue(w, &vec![&t.env, 1]));
    check!("set_withdraw_queue", "oca", |t, w| t.v.try_set_withdraw_queue(w, &vec![&t.env, 2, 1]));
    check!("submit_cap", "oc", |t, w| t.v.try_submit_cap(w, &1, &xo(1, 1), &5));
    check!("revoke_cap", "ocg", |t, w| t.v.try_revoke_cap(w, &1));
    check!("freeze_market", "ocg", |t, w| t.v.try_freeze_market(w, &1));
    check!("submit_market_removal", "oc", |t, w| t.v.try_submit_market_removal(w, &1));
    check!("revoke_market_removal", "ocg", |t, w| t.v.try_revoke_market_removal(w, &1));
    check!("remove_market", "oc", |t, w| t.v.try_remove_market(w, &1));
    check!("set_paused", "og", |t, w| t.v.try_set_paused(w, &true));
    check!("set_fee", "o", |t, w| t.v.try_set_fee(w, &1));
    check!("revoke_fee", "og", |t, w| t.v.try_revoke_fee(w));
    check!("set_fee_recipient", "o", |t, w| t.v.try_set_fee_recipient(w, w));
    check!("set_curator", "o", |t, w| t.v.try_set_curator(w, w));
    check!("set_allocator", "o", |t, w| t.v.try_set_allocator(w, w));
    check!("set_guardian", "o", |t, w| t.v.try_set_guardian(w, w));
    check!("propose_owner", "o", |t, w| t.v.try_propose_owner(w, w));
    check!("submit_timelock", "o", |t, w| t.v.try_submit_timelock(w, &60));
    check!("revoke_timelock", "og", |t, w| t.v.try_revoke_timelock(w));
    check!("submit_upgrade", "o", |t, w| t.v.try_submit_upgrade(w, &hash(t)));
    check!("accept_upgrade", "o", |t, w| t.v.try_accept_upgrade(w));
    check!("revoke_upgrade", "og", |t, w| t.v.try_revoke_upgrade(w));
}

/// The matrix must not fall behind the contract: each `only(` guard needs a line in it.
#[test]
fn role_matrix_is_complete() {
    let (code, tests) = (include_str!("lib.rs"), include_str!("test.rs"));
    let mut name = "";
    for line in code.lines() {
        if let Some(rest) = line.strip_prefix("    pub fn ") {
            name = rest.split('(').next().unwrap();
        }
        if line.trim_start().starts_with("only(&env") {
            assert!(tests.contains(&std::format!("check!(\"{name}\"")), "{name} is not in role_matrix");
        }
    }
}

#[test]
fn role_setters_and_pending_views() {
    let t = setup(DAY);
    let (v, new) = (&t.v, Address::generate(&t.env));
    v.set_curator(&t.owner, &new);
    v.set_allocator(&t.owner, &new);
    v.set_guardian(&t.owner, &new);
    v.set_fee_recipient(&t.owner, &new);
    let i = v.info();
    assert!(i.roles.curator == new && i.roles.allocator == new && i.roles.guardian == new);
    assert_eq!(i.fee_recipient, new);
    // the old holders are out at once
    assert!(v.try_freeze_market(&t.guardian, &1).is_err());
    // a shorter timelock is pending, readable, and can be vetoed
    v.submit_timelock(&t.owner, &60);
    let p = v.pending_timelock().unwrap();
    assert_eq!(p.valid_at, t.env.ledger().timestamp() + DAY);
    v.revoke_timelock(&new);
    assert!(v.pending_timelock().is_none());
    assert_eq!(v.info().timelock, DAY);
    // a removal shows when it becomes possible
    v.submit_cap(&new, &1, &xo(1, 1), &0);
    v.submit_market_removal(&new, &1);
    assert_eq!(v.pending_removal(&1), Some(t.env.ledger().timestamp() + DAY));
    v.revoke_market_removal(&new, &1);
    assert_eq!(v.pending_removal(&1), None);
    v.set_fee(&t.owner, &500);
    assert_eq!(v.pending_fee().unwrap().fee_bps, 500);
}

/// XOXNO's newer code refuses amount 0, so a full exit has to name the exact balance.
#[test]
fn a_full_xoxno_exit_names_the_amount() {
    let t = setup(0);
    let a = user(&t, 200 * U);
    t.v.deposit(&a, &(100 * U), &0);
    assert_eq!(t.v.withdraw(&a, &t.v.balance(&a), &0), 100 * U);
    assert_eq!(t.v.market(&1).account_id, 0);
    // and the emptied hub takes money again
    t.v.deposit(&a, &(100 * U), &0);
    assert_eq!(t.v.total_assets(), 100 * U);
}

/// A venue that rounds a payout down by a unit must not block the last holder's exit, but the
/// holder's own minimum still counts.
#[test]
fn a_rounding_unit_does_not_block_an_exit() {
    let t = setup(0);
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(100 * U), &0);
    t.x.set_short_by(&1);
    let all = t.v.balance(&a);
    assert!(t.v.try_withdraw(&a, &all, &(100 * U)).is_err());
    assert_eq!(t.v.withdraw(&a, &all, &(100 * U - 1)), 100 * U - 1);
    // more than rounding is still refused
    let b = user(&t, 100 * U);
    t.v.deposit(&b, &(100 * U), &0);
    t.x.set_short_by(&(DUST + 5));
    assert!(t.v.try_withdraw(&b, &t.v.balance(&b), &0).is_err());
}

/// Code rent is paid by the upkeep call, never by a depositor.
#[test]
fn only_renew_pays_for_the_code() {
    use soroban_sdk::testutils::Deployer;
    let t = setup(0);
    let a = user(&t, 100 * U);
    t.v.deposit(&a, &(10 * U), &0);
    let d = t.env.deployer();
    let day = 17_280u32;
    let code = d.get_contract_code_ttl(&t.v.address);
    t.v.sync();
    assert_eq!(d.get_contract_code_ttl(&t.v.address), code, "a normal call paid for the code");
    assert!(d.get_contract_instance_ttl(&t.v.address) >= 119 * day);
    t.v.renew();
    assert!(d.get_contract_code_ttl(&t.v.address) >= 119 * day);
}

// ------------------------------------------------------------ review of 28 December 2026

/// The allocator is a hot key. It must not be able to close a claim against a speck of cash: the
/// share price would drop by the whole claim, and whoever deposits then takes the real payout.
#[test]
fn a_claim_cannot_be_closed_against_dust() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let (a, thief) = (user(&t, 1000 * U), user(&t, 1000 * U));
    t.v.deposit(&a, &(1000 * U), &0);
    t.v.request_market_withdraw(&t.allocator, &M4, &(mview(&t, M4).shares * 9 / 10));
    let before = t.v.total_assets();
    t.token.transfer(&thief, &t.v.address, &1);
    assert_eq!(t.v.try_settle_market_withdraw(&t.allocator, &M4), Err(Ok(e(Error::NothingArrived))));
    // half the cash is not enough either: the other half is still owed
    t.token.transfer(&thief, &t.v.address, &(450 * U));
    assert_eq!(t.v.try_settle_market_withdraw(&t.allocator, &M4), Err(Ok(e(Error::NothingArrived))));
    assert_eq!(t.v.total_assets(), before);
    // the owner may accept a real loss
    t.v.settle_market_withdraw(&t.owner, &M4);
    assert_eq!(mview(&t, M4).pending_requests, 0);
}

/// One venue under two ids: its shares would be counted twice.
#[test]
fn a_venue_cannot_be_listed_twice() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 500 * U);
    t.v.deposit(&a, &(500 * U), &0);
    let before = t.v.total_assets();
    let other_proxy = MarketKind::Vault4626(Vault4626Market { proxy: Address::generate(&t.env), share_token: t.m4.address.clone() });
    for kind in [k4(&t), xo(1, 1), other_proxy] {
        assert_eq!(t.v.try_submit_cap(&t.curator, &11, &kind, &(1000 * U)), Err(Ok(e(Error::AlreadyListed))));
    }
    assert_eq!(t.v.total_assets(), before);
    // two proposals for the same venue may wait in the timelock, only one gets in
    add_dfx(&t, 0, false);
    t.v.remove_market(&t.curator, &MD);
    t.v.submit_timelock(&t.owner, &DAY);
    for id in [20, 21] {
        t.v.submit_cap(&t.curator, &id, &kd(&t), &(100 * U));
    }
    skip(&t, DAY);
    t.v.accept_cap(&20);
    assert_eq!(t.v.try_accept_cap(&21), Err(Ok(e(Error::AlreadyListed))));
}

/// A failed payment drops a waiting cap raise also when the cap was already 0.
#[test]
fn a_failed_payout_drops_a_waiting_raise_at_cap_zero() {
    for by_allocator in [false, true] {
        let t = setup(0);
        add4626(&t, 1000 * U, true);
        let a = user(&t, 400 * U);
        t.v.deposit(&a, &(400 * U), &0);
        t.v.submit_cap(&t.curator, &M4, &k4(&t), &0);
        t.v.submit_timelock(&t.owner, &DAY);
        t.v.submit_cap(&t.curator, &M4, &k4(&t), &(2000 * U));
        t.v.request_market_withdraw(&t.allocator, &M4, &(mview(&t, M4).shares / 2));
        if by_allocator {
            t.m4.lend(&(200 * U));
            t.m4.set_external(&(100 * U));
        }
        t.m4.abort_head(&t.m4.admin());
        t.v.sync();
        if by_allocator {
            t.v.settle_market_withdraw(&t.allocator, &M4);
        }
        assert_eq!(mview(&t, M4).pending_requests, 0);
        assert_eq!(t.v.pending_cap(&M4), None);
    }
}

/// Every role action leaves an event (threat Repudiate.1 in the technical documentation).
#[test]
fn every_role_action_emits_an_event() {
    use soroban_sdk::testutils::Events;
    let t = setup(DAY);
    let who = Address::generate(&t.env);
    let logged = |what: &str| {
        let n = t.env.events().all().filter_by_contract(&t.v.address).events().len();
        assert!(n > 0, "{what} left no event");
    };
    t.v.set_supply_queue(&t.allocator, &vec![&t.env, 2u32, 1u32]);
    logged("set_supply_queue");
    t.v.set_withdraw_queue(&t.allocator, &vec![&t.env, 2u32, 1u32]);
    logged("set_withdraw_queue");
    t.v.set_fee(&t.owner, &100);
    t.v.revoke_fee(&t.guardian);
    logged("revoke_fee");
    t.v.set_fee_recipient(&t.owner, &who);
    logged("set_fee_recipient");
    t.v.set_curator(&t.owner, &t.curator);
    logged("set_curator");
    t.v.set_allocator(&t.owner, &t.allocator);
    logged("set_allocator");
    t.v.set_guardian(&t.owner, &t.guardian);
    logged("set_guardian");
    t.v.revoke_market_removal(&t.guardian, &1);
    logged("revoke_market_removal");
    t.v.submit_timelock(&t.owner, &(DAY / 2));
    logged("submit_timelock, shorter");
    t.v.revoke_timelock(&t.guardian);
    logged("revoke_timelock");
    t.v.submit_timelock(&t.owner, &(DAY / 2));
    skip(&t, DAY);
    t.v.accept_timelock();
    logged("accept_timelock");
    t.v.submit_timelock(&t.owner, &DAY);
    logged("submit_timelock, longer");
    t.v.submit_upgrade(&t.owner, &BytesN::from_array(&t.env, &[1; 32]));
    t.v.revoke_upgrade(&t.guardian);
    logged("revoke_upgrade");
    t.v.propose_owner(&t.owner, &who);
    logged("propose_owner");
    t.v.accept_owner(&who);
    logged("accept_owner");
}

/// Templar loses money, refunds claim 1 in shares and pays claim 2 in cash. Claim 1 must not take
/// claim 2's cash: total assets would then overstate what is really there.
#[test]
fn a_refund_after_a_loss_takes_no_cash_from_the_next_claim() {
    let t = setup(0);
    add4626(&t, 1000 * U, true);
    let a = user(&t, 1000 * U);
    t.v.deposit(&a, &(1000 * U), &0);
    let shares = mview(&t, M4).shares;
    t.v.request_market_withdraw(&t.allocator, &M4, &(shares / 4));
    let second = t.v.request_market_withdraw(&t.allocator, &M4, &(shares / 4));
    t.m4.lend(&(500 * U));
    t.m4.set_external(&(400 * U)); // share price down 10%
    t.m4.abort_head(&t.m4.admin());
    skip(&t, DAY);
    t.m4.execute_withdraw(&t.m4.admin());
    t.v.sync();
    if mview(&t, M4).pending_requests > 0 {
        t.v.settle_market_withdraw(&t.allocator, &M4);
        t.v.sync();
    }
    let m = mview(&t, M4);
    assert_eq!((m.pending_requests, m.cap), (0, 0));
    assert_eq!(t.v.info().idle, second);
    assert_eq!(t.v.total_assets(), t.token.balance(&t.v.address) + t.m4.preview_redeem(&m.shares));
}

/// After a loss there is no fee until the share price passes its old high, also for money that
/// joins or leaves in between, and with calls to `sync` at every dip.
#[test]
fn no_fee_until_the_old_high_is_passed() {
    let t = setup(0);
    t.v.set_fee(&t.owner, &1000);
    add4626(&t, 5000 * U, true);
    let (a, b) = (user(&t, 1000 * U), user(&t, 900 * U));
    t.v.deposit(&a, &(1000 * U), &0);
    t.m4.lend(&(1000 * U));
    for ext in [900, 950, 920, 990] {
        t.m4.set_external(&(ext * U));
        t.v.sync();
        assert_eq!(t.v.balance(&t.fee_to), 0, "fee at {ext}");
    }
    t.m4.set_external(&(900 * U));
    t.v.deposit(&b, &(900 * U), &0); // joins at 0.9: 1800 in all, the old high is worth 2000
    t.m4.set_external(&(1090 * U)); // 1990
    t.v.sync();
    assert_eq!(t.v.balance(&t.fee_to), 0);
    t.v.withdraw(&a, &(t.v.balance(&a) / 2), &0); // three quarters stay: the old high is worth 1500
    let here = t.v.total_assets();
    t.m4.set_external(&(1090 * U + 1500 * U - here - U)); // 1 USDC below it
    t.v.sync();
    assert_eq!(t.v.balance(&t.fee_to), 0);
    t.m4.set_external(&(1090 * U + 1600 * U - here)); // 100 above it
    t.v.sync();
    assert!(near(t.v.assets_of(&t.fee_to), 10 * U, 20), "{}", t.v.assets_of(&t.fee_to));
}

/// A vault upgraded from the older code has no mark yet: interest not yet charged is still charged
/// once, and nothing before it.
#[test]
fn the_fee_mark_starts_from_the_old_record() {
    let t = setup(0);
    t.v.set_fee(&t.owner, &1000);
    add4626(&t, 5000 * U, true);
    let a = user(&t, 1000 * U);
    t.v.deposit(&a, &(1000 * U), &0);
    t.env.as_contract(&t.v.address, || {
        t.env.storage().instance().remove(&DataKey::HighPrice);
        t.env.storage().instance().set(&DataKey::LastTotalAssets, &(1000 * U));
    });
    t.mint.mint(&t.m4.address, &(100 * U));
    t.v.sync();
    assert!(near(t.v.assets_of(&t.fee_to), 10 * U, 20), "{}", t.v.assets_of(&t.fee_to));
}
