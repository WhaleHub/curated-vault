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
    PartPay(i128),
    Settle,
    M4Loss(i128),
    M4Down(bool, bool),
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
        1 => (1i128..10_000).prop_map(Op::PartPay),
        2 => Just(Op::Settle),
        1 => amount().prop_map(|a| Op::M4Loss(a / 10 + 1)),
        1 => (any::<bool>(), any::<bool>()).prop_map(|(r, w)| Op::M4Down(r, w)),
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
    /// Highest share price seen right after a sync, and the fee recipient's shares then.
    high: std::cell::Cell<i128>,
    fees: std::cell::Cell<i128>,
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
        // a fee is only taken above the old high (a deposit may lose 0.1% on entry afterwards)
        let (fees, price, high) = (v.balance(&self.t.fee_to), self.price(), self.high.get());
        if fees > self.fees.get() {
            prop_assert!(price >= high - high / 1000 - 1, "a fee at {} below the high {}", price, high);
        }
        self.fees.set(fees);
        if v.total_shares() == 0 {
            self.high.set(0);
        } else if matches!(after, Op::Sync) {
            self.high.set(high.max(price));
        }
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
                // A claim is a fixed amount. If the market lost money since, paying it in full costs
                // whoever stays there the difference, and no more than that.
                let over = t.m4.queue().get(0).map_or(0, |h| h.expected - t.m4.total_assets() * h.shares / t.m4.total_supply());
                if t.m4.try_execute_withdraw(&t.m4.admin()).is_ok() {
                    let up = v.total_assets() - before_a;
                    prop_assert!(up >= -DUST - over.max(0) && up <= DUST + (-over).max(0) + self.gifts.get(), "a payout was double counted or lost: {} -> {}", before_a, v.total_assets());
                }
            }
            Op::Abort => {
                let _ = t.m4.try_abort_head(&t.m4.admin());
            }
            Op::PartPay(bps) => {
                let _ = t.m4.try_part_pay_head(bps);
            }
            Op::Settle => {
                // Whatever the allocator does here, no money that is still owed may leave the books.
                if let Some(h) = v.market(&M4).pending.get(0) {
                    let back = t.m4.balance(&v.address) - v.market(&M4).shares;
                    let cash = t.token.balance(&v.address) - v.info().idle;
                    if v.try_settle_market_withdraw(&t.allocator, &M4).is_ok() {
                        let covered = cash + back.min(h.shares) * h.assets / h.shares;
                        prop_assert!(covered >= h.assets * 98 / 100, "a claim of {} was closed against {}", h.assets, covered);
                    }
                }
            }
            Op::M4Loss(a) => {
                let out = t.m4.total_assets() - t.m4.idle_assets();
                if out > a * 4 {
                    t.m4.set_external(&(out - a));
                }
            }
            Op::M4Down(r, w) => t.m4.set_fail(r, w),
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
        t.m4.set_fail(&false, &false);
        t.env.ledger().with_mut(|l| l.timestamp += 10_000_000);
        self.apply(&Op::M4Repay)?;
        while !t.m4.queue().is_empty() {
            // after a loss the market may not have the cash for an old claim: it bounces
            if t.m4.try_execute_withdraw(&t.m4.admin()).is_err() {
                t.m4.abort_head(&t.m4.admin());
            }
        }
        prop_assert!(self.all_up());
        while !v.receivables().is_empty() {
            if v.try_settle_market_withdraw(&t.allocator, &M4).is_err() {
                // On a claim of a few units one unit of rounding is more than 1%: the owner closes it.
                let owed = v.market(&M4).pending.get(0).unwrap().assets;
                prop_assert!(owed < 1_000, "the allocator could not close a settled claim of {}", owed);
                v.settle_market_withdraw(&t.owner, &M4);
            }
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
    let s = Sim { t, users, gifts: Default::default(), high: Default::default(), fees: Default::default() };
    for o in &ops {
        s.apply(o)?;
        s.check(o)?;
    }
    s.everyone_leaves()
}

/// Found by CI: a claim queued before a small loss at Templar is paid in full after it.
#[test]
fn a_claim_queued_before_a_loss_is_paid_in_full() {
    run(vec![Op::Deposit(0, 3_032_517_893), Op::Request(1), Op::M4Lend(32_517_893), Op::Wait(3_600), Op::M4Loss(11_893), Op::Deposit(0, 32_517), Op::Pay]).unwrap();
}

/// Found by CI: a part-paid claim of 0.000003 USDC, where rounding alone is more than 1%.
#[test]
fn the_owner_can_close_a_claim_lost_to_rounding() {
    run(vec![Op::Deposit(0, 94), Op::Move(1, 10, 33), Op::Request(91), Op::PartPay(11)]).unwrap();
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

    /// The fee is a tenth of what lies above the highest share price so far, and nothing below it,
    /// however gains, losses, deposits and exits are mixed.
    #[test]
    fn the_fee_is_only_taken_above_the_high(ops in proptest::collection::vec((0u8..6, 1i128..300), 1..40)) {
        const ONE: i128 = 1_000_000_000_000_000; // shares to price: 100 USDC worth at the start
        let t = setup(0);
        let v = &t.v;
        add4626(&t, 1_000_000_000 * U, true);
        v.set_fee(&t.owner, &1000);
        let who = Address::generate(&t.env);
        t.mint.mint(&who, &(1000 * U));
        v.deposit(&who, &(1000 * U), &0);
        let mut high = v.preview_withdraw(&ONE);
        for (what, n) in ops {
            let nav = t.m4.total_assets();
            match what {
                0 | 1 => t.m4.set_external(&(nav - t.m4.idle_assets() + nav * n / 1000)), // up to +30%
                2 | 3 => { // up to -30%, as far as it was lent out
                    let _ = t.m4.try_lend(&t.m4.idle_assets());
                    let out = t.m4.total_assets() - t.m4.idle_assets();
                    t.m4.set_external(&(out - out * n / 1000));
                }
                4 => {
                    t.mint.mint(&who, &(n * U));
                    let _ = v.try_deposit(&who, &(n * U), &0);
                }
                _ => {
                    let _ = v.try_withdraw(&who, &(v.balance(&who) * n / 1000), &0);
                }
            }
            // any fee from here on comes from this sync alone
            let (gross, shares, had) = (v.total_assets(), v.total_shares(), v.balance(&t.fee_to));
            v.sync();
            let fee = v.preview_withdraw(&(v.balance(&t.fee_to) - had));
            let above = gross - high * shares / ONE;
            let tol = gross / 100_000 + 10;
            prop_assert!(fee <= above.max(0) / 10 + tol, "fee {} but only {} above the high", fee, above);
            prop_assert!(fee + tol >= above / 10, "fee {} too low, {} above the high", fee, above);
            high = high.max(v.preview_withdraw(&ONE));
        }
    }

    /// Nothing that adds risk happens before its notice is over: caps, new markets, fee rises, a
    /// shorter timelock and removals, in any order of proposals, vetoes and waiting.
    #[test]
    fn nothing_risky_happens_without_notice(ops in proptest::collection::vec((0u8..13, 0i128..2_000, 0u64..200_000), 1..60)) {
        const DAY: u64 = 86_400;
        let t = setup(DAY);
        let v = &t.v;
        let clock = || t.env.ledger().timestamp();
        // when each waiting change was announced, and the notice that applied then
        let mut caps: std::collections::BTreeMap<u32, (i128, u64)> = Default::default();
        let (mut fee, mut tl): (Option<(u32, u64)>, Option<(u64, u64)>) = (None, None);
        for (what, n, secs) in ops {
            let id = 1 + (n % 3) as u32; // 3 is not listed at the start
            let kind = super::MarketKind::Xoxno(super::XoxnoMarket { hub_id: id, spoke_id: 1 });
            let cap_of = |i: u32| v.markets().iter().find(|m| m.id == i).map(|m| m.cap);
            let (c0, f0, t0) = (cap_of(id), v.info().fee_bps, v.info().timelock);
            match what {
                0 | 1 => {
                    v.submit_cap(&t.curator, &id, &kind, &(n * U));
                    if c0.is_some_and(|c| n * U <= c) {
                        prop_assert_eq!(cap_of(id), Some(n * U));
                        caps.remove(&id);
                    } else if t0 == 0 {
                        prop_assert_eq!(cap_of(id), Some(n * U));
                    } else {
                        prop_assert_eq!(cap_of(id), c0, "a raise took effect at once");
                        caps.insert(id, (n * U, clock() + t0));
                    }
                }
                2 | 3 => {
                    let ok = v.try_accept_cap(&id).is_ok();
                    let due = caps.get(&id).filter(|c| c.1 <= clock()).copied();
                    prop_assert_eq!(ok, due.is_some(), "accept_cap {}", id);
                    if let Some(c) = due {
                        prop_assert_eq!(cap_of(id), Some(c.0));
                        caps.remove(&id);
                    }
                }
                4 => {
                    v.revoke_cap(&t.guardian, &id);
                    caps.remove(&id);
                }
                5 => if c0.is_some() {
                    v.freeze_market(&t.guardian, &id);
                    caps.remove(&id);
                    prop_assert_eq!(cap_of(id), Some(0));
                },
                6 => {
                    let f = n as u32;
                    v.set_fee(&t.owner, &f);
                    if f > f0 && t0 > 0 {
                        prop_assert_eq!(v.info().fee_bps, f0, "a fee rise took effect at once");
                        fee = Some((f, clock() + t0));
                    } else {
                        fee = None;
                    }
                }
                7 => {
                    let due = fee.filter(|f| f.1 <= clock());
                    prop_assert_eq!(v.try_accept_fee().is_ok(), due.is_some());
                    if let Some(f) = due {
                        prop_assert_eq!(v.info().fee_bps, f.0);
                        fee = None;
                    }
                }
                8 => {
                    v.submit_timelock(&t.owner, &secs);
                    if secs < t0 {
                        prop_assert_eq!(v.info().timelock, t0, "the timelock was shortened at once");
                        tl = Some((secs, clock() + t0));
                    } else {
                        tl = None;
                    }
                }
                9 => {
                    let due = tl.filter(|x| x.1 <= clock());
                    prop_assert_eq!(v.try_accept_timelock().is_ok(), due.is_some());
                    if let Some(x) = due {
                        prop_assert_eq!(v.info().timelock, x.0);
                        tl = None;
                    }
                }
                _ => t.env.ledger().with_mut(|l| l.timestamp += secs),
            }
        }
    }
}
