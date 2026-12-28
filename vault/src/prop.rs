#![cfg(test)]
//! Property tests (D4): random sequences of user, allocator, market and outage actions.
//! After every action the books must balance; at the end everybody can leave and nobody
//! gets more than their share.
extern crate std;

use super::test::*;
use super::{DUST, VIRTUAL_SHARES};
use proptest::prelude::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    vec as svec, Address,
};
use std::{vec, vec::Vec};

const M4: u32 = 10;
const MD: u32 = 12;

#[derive(Clone, Debug)]
enum Op {
    Deposit(usize, i128),
    Withdraw(usize, i128), // thousandths of the holder's shares
    HubInterest(u32, i128),
    DfxGain(i128),
    DfxLoss(i128),
    M4Lend(i128),
    M4Repay,
    Borrow(u32, i128),
    HubDown(u32, bool, bool),
    DfxDown(bool, bool),
    Move(u32, u32, i128),
    Request(i128),
    Pay,
    Abort,
    Freeze(u32),
    Donate(i128),
    Fee(u32),
    Wait(u64),
    Sync,
}

fn mkt() -> impl Strategy<Value = u32> {
    prop_oneof![Just(1u32), Just(2), Just(M4), Just(MD)]
}

fn amount() -> impl Strategy<Value = i128> {
    // dust, ordinary and large amounts are all interesting
    prop_oneof![1i128..2_000, 2_000i128..10 * U, 10 * U..400 * U]
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        6 => (0usize..3, amount()).prop_map(|(u, a)| Op::Deposit(u, a)),
        5 => (0usize..3, 1i128..=1000).prop_map(|(u, p)| Op::Withdraw(u, p)),
        2 => (1u32..3, amount()).prop_map(|(h, a)| Op::HubInterest(h, a / 20 + 1)),
        2 => amount().prop_map(|a| Op::DfxGain(a / 20 + 1)),
        1 => amount().prop_map(|a| Op::DfxLoss(a / 50 + 1)),
        1 => amount().prop_map(Op::M4Lend),
        1 => Just(Op::M4Repay),
        1 => (1u32..3, 0i128..500 * U).prop_map(|(h, a)| Op::Borrow(h, a)),
        1 => (1u32..3, any::<bool>(), any::<bool>()).prop_map(|(h, r, w)| Op::HubDown(h, r, w)),
        1 => (any::<bool>(), any::<bool>()).prop_map(|(r, w)| Op::DfxDown(r, w)),
        4 => (mkt(), mkt(), amount()).prop_map(|(a, b, x)| Op::Move(a, b, x)),
        2 => (1i128..=1000).prop_map(Op::Request),
        2 => Just(Op::Pay),
        1 => Just(Op::Abort),
        1 => mkt().prop_map(Op::Freeze),
        1 => (1i128..5 * U).prop_map(Op::Donate),
        1 => (0u32..=2500).prop_map(Op::Fee),
        1 => (1u64..100_000).prop_map(Op::Wait),
        2 => Just(Op::Sync),
    ]
}

struct Sim<'a> {
    t: T<'a>,
    users: Vec<Address>,
    /// Gifts not yet booked: they are swept in when the open claims close.
    gifts: std::cell::Cell<i128>,
}

impl Sim<'_> {
    /// Books balance: shares add up, claims never exceed assets, total = idle + markets, and
    /// booked idle is really there.
    fn check(&self, after: &Op) -> Result<(), TestCaseError> {
        let v = &self.t.v;
        let ta = v.total_assets();
        let (mut s, mut a) = (v.balance(&self.t.fee_to), v.assets_of(&self.t.fee_to));
        for u in &self.users {
            s += v.balance(u);
            a += v.assets_of(u);
        }
        prop_assert_eq!(s, v.total_shares(), "shares after {:?}", after);
        prop_assert!(a <= ta, "holders are owed {} of {} after {:?}", a, ta, after);
        let info = v.info();
        let sum: i128 = info.idle + v.markets().iter().map(|m| m.supplied).sum::<i128>();
        prop_assert_eq!(sum, ta, "assets after {:?}", after);
        prop_assert!(info.idle <= self.t.token.balance(&v.address), "idle after {:?}", after);
        prop_assert!(info.idle >= 0);
        prop_assert!(v.liquidity() <= ta, "liquidity after {:?}", after);
        Ok(())
    }

    /// USDC per 1e12 shares, for "users cannot move the price" checks.
    fn price(&self) -> i128 {
        self.t.v.preview_withdraw(&1_000_000_000_000)
    }

    fn all_up(&self) -> bool {
        // reads working everywhere: otherwise values are "last seen" and may jump on recovery
        self.t.v.try_sync().is_ok()
    }

    fn apply(&self, op: &Op) -> Result<(), TestCaseError> {
        let t = &self.t;
        let v = &t.v;
        let (before_a, before_p) = (v.total_assets(), self.price());
        match op {
            Op::Deposit(u, a) => {
                let who = &self.users[*u];
                t.mint.mint(who, a);
                v.sync(); // fee first, so the comparison below is about the deposit alone
                let (a0, p0) = (v.total_assets(), self.price());
                let caps: Vec<(u32, i128)> = v.markets().iter().map(|m| (m.id, m.supplied)).collect();
                if v.try_deposit(who, a, &0).is_ok() {
                    let tol = 5 * DUST + a / 1000;
                    prop_assert!((v.total_assets() - a0 - a).abs() <= tol, "deposit {} moved assets by {}", a, v.total_assets() - a0);
                    if a0 > U {
                        prop_assert!(self.price() >= p0 - p0 / 1000 - 1, "deposit cut the price {} -> {}", p0, self.price());
                    }
                    for m in v.markets().iter() {
                        let was = caps.iter().find(|c| c.0 == m.id).unwrap().1;
                        prop_assert!(m.supplied <= m.cap.max(was) + DUST, "cap broken by a deposit in {}", m.id);
                    }
                }
            }
            Op::Withdraw(u, p) => {
                let who = &self.users[*u];
                let sh = v.balance(who) * p / 1000;
                if sh > 0 {
                    v.sync();
                    let (due, w0, a0) = (v.preview_withdraw(&sh), t.token.balance(who), v.total_assets());
                    if let Ok(Ok(got)) = v.try_withdraw(who, &sh, &0) {
                        prop_assert_eq!(t.token.balance(who) - w0, got);
                        prop_assert!(got <= due && got + DUST >= due, "paid {} but quoted {}", got, due);
                        prop_assert!((a0 - got - v.total_assets()).abs() <= 5 * DUST + got / 1000);
                    }
                }
            }
            Op::HubInterest(h, a) => {
                let acct = v.market(h).account_id;
                if acct != 0 && t.x.account_exists(&acct) {
                    t.mint.mint(&t.x.address, a);
                    t.x.add_interest(&acct, h, a);
                }
            }
            Op::DfxGain(a) => {
                t.mint.mint(&t.dfx.address, a);
                t.dfx.gain(a);
            }
            Op::DfxLoss(a) => {
                let inv = t.token.balance(&t.dfx.address) - t.dfx.idle_amount();
                if inv > a * 4 {
                    t.dfx.loss(a);
                }
            }
            Op::M4Lend(a) => {
                let free = t.m4.idle_assets();
                if free > 0 {
                    t.m4.lend(&(*a).min(free));
                }
            }
            Op::M4Repay => {
                let out = t.m4.total_assets() - t.m4.idle_assets();
                if out > 0 {
                    let _ = t.m4.try_repay(&out);
                }
            }
            Op::Borrow(h, a) => t.x.set_borrowed(h, a),
            Op::HubDown(h, r, w) => t.x.set_fail(h, r, w),
            Op::DfxDown(r, w) => t.dfx.set_fail(r, w, &false),
            Op::Move(a, b, x) => {
                let _ = v.try_reallocate(&t.allocator, &svec![&t.env, (*a, *x)], &svec![&t.env, (*b, *x)]);
            }
            Op::Request(p) => {
                let sh = v.market(&M4).shares * p / 1000;
                if sh > 0 && v.try_request_market_withdraw(&t.allocator, &M4, &sh).is_ok() {
                    prop_assert!((v.total_assets() - before_a).abs() <= 2, "a request moved total assets");
                }
            }
            Op::Pay => {
                if t.m4.try_execute_withdraw(&t.m4.admin()).is_ok() {
                    let up = v.total_assets() - before_a;
                    prop_assert!(up >= -DUST && up <= DUST + self.gifts.get(), "a payout was double counted or lost: {} -> {}", before_a, v.total_assets());
                }
            }
            Op::Abort => {
                let _ = t.m4.try_abort_head(&t.m4.admin());
            }
            Op::Freeze(id) => v.freeze_market(&t.guardian, id),
            Op::Donate(a) => {
                t.mint.mint(&v.address, a);
                self.gifts.set(self.gifts.get() + a);
            }
            Op::Fee(b) => v.set_fee(&t.owner, b),
            Op::Wait(s) => t.env.ledger().with_mut(|l| l.timestamp += s),
            Op::Sync => {
                v.sync();
                prop_assert!(self.price() <= before_p + 1, "sync raised the price");
            }
        }
        Ok(())
    }

    /// Everything recovers, open claims are paid: every holder must be able to leave.
    fn everyone_leaves(&self) -> Result<(), TestCaseError> {
        let t = &self.t;
        let v = &t.v;
        for h in [1u32, 2] {
            t.x.set_fail(&h, &false, &false);
            t.x.set_borrowed(&h, &0);
        }
        t.dfx.set_fail(&false, &false, &false);
        t.env.ledger().with_mut(|l| l.timestamp += 10_000_000);
        self.apply(&Op::M4Repay)?;
        while !t.m4.queue().is_empty() {
            t.m4.execute_withdraw(&t.m4.admin());
        }
        prop_assert!(self.all_up());
        if !v.receivables().is_empty() {
            v.settle_market_withdraw(&t.allocator, &M4);
        }
        for u in self.users.iter().chain(std::iter::once(&t.fee_to)) {
            let sh = v.balance(u);
            if v.preview_withdraw(&sh) > 0 {
                let r = v.try_withdraw(u, &sh, &0);
                prop_assert!(r.is_ok(), "a holder could not leave: {:?}", r);
            }
        }
        // What stays belongs to the virtual shares: gifts to an empty vault, plus rounding.
        let virt = v.preview_withdraw(&VIRTUAL_SHARES);
        prop_assert!(v.total_shares() <= 1_000_000 && v.total_assets() <= 2 * virt + 200, "{} left behind, virtual {}", v.total_assets(), virt);
        Ok(())
    }
}

fn run(ops: Vec<Op>) -> Result<(), TestCaseError> {
    let t = setup(0);
    add4626(&t, 300 * U, false);
    add_dfx(&t, 300 * U, false);
    t.v.set_supply_queue(&t.allocator, &svec![&t.env, MD, M4, 1u32, 2u32]);
    let users: Vec<Address> = (0..3).map(|_| Address::generate(&t.env)).collect();
    let s = Sim { t, users, gifts: Default::default() };
    for o in &ops {
        s.apply(o)?;
        s.check(o)?;
    }
    s.everyone_leaves()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: std::env::var("PROPTEST_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(48), failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn books_balance_under_random_use(ops in proptest::collection::vec(op(), 1..40)) {
        run(ops)?;
    }

    /// First depositor + donation of any size cannot take more than 0.1% from the next one.
    #[test]
    fn inflation_attack_never_pays(first in 1i128..10_000, gift in 0i128..1_000_000 * U, victim in 100_000i128..10_000 * U) {
        let t = setup(0);
        let (a, b) = (user(&t, first + gift), user(&t, victim));
        t.v.deposit(&a, &first, &0);
        t.token.transfer(&a, &t.v.address, &gift);
        if t.v.try_deposit(&b, &victim, &0).is_ok() {
            let attacker = t.v.assets_of(&a);
            prop_assert!(attacker <= first + gift, "attacker ends with {} of {}", attacker, first + gift);
        }
    }
}
