//! The mainnet Templar USDC vault (tBizUSDC-CORE) with its live code and state, next to XOXNO and
//! DeFindex in one curated vault. Templar's own roles are played through mocked signatures.
use super::*;
use soroban_sdk::{contractclient, vec, Bytes, Vec as SVec};

const PROXY: &str = "CB6XEPVIX4GGQC7M7WU3JI4VCJEDH43SCIWZY6265S3LMZQGOXDUTGX5";
const SHARE: &str = "CCZF6EUIP2ZYSDX6SXMJCIYDQBXKJWMFJ6OJCYBGFZVT4RSK67JIQ2GW";
const INNER: &str = "CBH7TKSKKYF2AXSMRUCM5RATSB22PVZPBVWN6ZDCHCH37TKR3DKE4XAA";
const MERU: &str = "CCA2ZJP5BVRXYTQH4FAGHCAUMRYCXVC4CRYC2NXHWMR7TIVX36U7F5HR";
const X: u32 = 1;
const D: u32 = 2;
const T: u32 = 3;

type Addrs = (Address, Address, Address, Address);
type State = (Addrs, (i128, i128, bool), (i128, i128, i128, i128), (i128, u64, i128, i128, i128));
type View = (State, (SVec<u32>, SVec<(SString, i128, i128)>), (i128, i128, i128, i128, i128, i128, i128, i128));

#[contractclient(name = "InnerClient")]
#[allow(dead_code)]
pub trait Inner {
    fn execute(env: Env, payload: Bytes) -> Bytes;
    fn execute_governance(env: Env, caller: Address, payload: Bytes);
    fn proxy_view(env: Env, owner: Address, assets: i128, shares: i128) -> View;
}
#[contractclient(name = "Proxy")]
#[allow(dead_code)]
pub trait ProxyT {
    fn deposit(env: Env, operator: Address, assets: i128, receiver: Address) -> i128;
    fn max_withdraw(env: Env, owner: Address) -> i128;
}

#[contractclient(name = "GovClient")]
#[allow(dead_code)]
pub trait Gov {
    fn sentinel(env: Env) -> Option<Address>;
}

/// Templar's custodian adapters: the custodian reports how much its position is worth.
#[contractclient(name = "Custody")]
#[allow(dead_code)]
pub trait CustodyT {
    fn total_assets(env: Env, asset: Address) -> i128;
    fn report_nonce(env: Env, asset: Address) -> u64;
    fn custodian(env: Env) -> Address;
    fn set_reported_assets(env: Env, caller: Address, asset: Address, expected_current: i128, amount: i128, report_nonce: u64);
}
const CUSTODY: [&str; 5] = [
    "CAVFJ5AETBAC52ZNUGIWJSLOHPT43S2HPP4OAFWNBPYINOK4IOTFWR7K",
    "CBGZL4EHE77GJ23VD47WDRC4XBXTNFQPG3PSXTQJBGPVTK4WYPRWFVDP",
    "CC2WFNZPXZHKTPFCPWLFXGDLEV2YD344MEN72XGUUMXUHY7PDDTCA5TV",
    "CCWURNFYN4OHUYDKQGLOCBZ4ABX2ILMVFGT6V4UJ2SGF3FY7ZNPO7IWH",
    "CDWB5P44ESHPS47F4USHICZ4O2IPKCBCRTDDWFXVZZDP7H43MTBQQQZO",
];

fn s(b: &mut Vec<u8>, a: &Address) {
    let t = a.to_string().to_string();
    b.extend((t.len() as u32).to_le_bytes());
    b.extend(t.as_bytes());
}
/// ExecuteWithdraw { caller }
fn pay(a: &Address) -> Vec<u8> {
    let mut b = std::vec![2u8];
    s(&mut b, a);
    b
}
/// Allocate { caller, market, amount, supply }
fn allocate(a: &Address, market: u32, amount: i128, supply: bool) -> Vec<u8> {
    let mut b = std::vec![3u8];
    s(&mut b, a);
    b.extend(market.to_le_bytes());
    b.extend(amount.to_le_bytes());
    b.push(supply as u8);
    b
}
/// RefreshMarkets { caller, markets }
fn refresh(a: &Address, markets: &[u32]) -> Vec<u8> {
    let mut b = std::vec![4u8];
    s(&mut b, a);
    b.extend((markets.len() as u32).to_le_bytes());
    for m in markets {
        b.extend(m.to_le_bytes());
    }
    b
}
/// SetGovernancePolicy { kind: PAUSED, mode } with every other field empty
fn paused(on: bool) -> Vec<u8> {
    let mut b = std::vec![0x81u8];
    b.extend(5u32.to_le_bytes());
    b.push(0); // target_ids
    b.push(1); // mode
    b.extend((on as u32).to_le_bytes());
    b.extend([0u8; 6]); // accounts, market_id, cap_group_id, value, value_b, value_c
    b
}

/// SetGovernancePolicy { kind: RESTRICTIONS, mode, accounts: [] }; mode 0 none, 2 whitelist
fn restrict(mode: u32) -> Vec<u8> {
    let mut b = std::vec![0x81u8];
    b.extend(3u32.to_le_bytes());
    b.push(0); // target_ids
    b.push(1);
    b.extend(mode.to_le_bytes());
    b.push(1); // accounts: an empty list
    b.extend(0u32.to_le_bytes());
    b.extend([0u8; 5]); // market_id, cap_group_id, value, value_b, value_c
    b
}

pub fn run(env: &Env, seq: u32, clock: impl Fn(u64)) {
    let at = |x: &str| Address::from_string(&SString::from_str(env, x));
    let (usdc, proxy, inner) = (at(USDC), Proxy::new(env, &at(PROXY)), InnerClient::new(env, &at(INNER)));
    let (me, user) = (Address::generate(env), Address::generate(env));
    let id = env.register(vault::WASM, (usdc.clone(), at(XOXNO), me.clone(), me.clone(), me.clone(), me.clone(), me.clone(), 0u64));
    let v = CuratedVaultClient::new(env, &id);
    let sac = StellarAssetClient::new(env, &usdc);
    let token = TokenClient::new(env, &usdc);
    sac.mint(&user, &(100_000 * U));
    let mut log: Vec<Value> = std::vec![];
    macro_rules! note { ($($t:tt)*) => {{ let x = json!({$($t)*}); eprintln!("{x}"); log.push(x); }} }
    let used = || {
        let r = env.cost_estimate().resources();
        json!({"instructions": r.instructions, "mem": r.mem_bytes, "footprint": r.disk_read_entries + r.memory_read_entries + r.write_entries, "write_bytes": r.write_bytes})
    };
    let raw = |p: Vec<u8>| Bytes::from_slice(env, &p);
    let view = || inner.proxy_view(&id, &0, &0);
    let st = || {
        let x = view().0 .2;
        json!({"idle": x.1, "external": x.2, "total": x.3})
    };
    let (curator, gov) = (view().0 .0 .0, view().0 .0 .1);
    let sentinel = GovClient::new(env, &gov).sentinel().unwrap();
    note!("step": "Templar at start", "used": used(), "state": st(), "curator": curator.to_string().to_string(), "paused": view().0 .1 .2,
        "markets": view().1 .0.iter().collect::<Vec<_>>());

    v.submit_cap(&me, &T, &MarketKind::Vault4626(vault::Vault4626Market { proxy: at(PROXY), share_token: at(SHARE) }), &(5_000 * U));
    let assets = || v.total_assets();
    let held = |m: u32| v.markets().iter().find(|x| x.id == m).map_or(0, |x| x.supplied);

    // 1. deposits exactly as the chain is now, then after a price refresh
    let r = v.try_deposit(&user, &(10 * U), &0);
    note!("step": "deposit 10 with Templar as it is", "deposit_ok": r.is_ok(), "in_templar": held(T), "idle": v.info().idle);
    let markets: Vec<u32> = view().1 .0.iter().collect();
    for m in &markets {
        let r = inner.try_execute(&raw(refresh(&curator, &[*m])));
        note!("step": format!("Templar refreshes market {m}"), "used": used(), "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")));
    }
    let r = inner.try_execute(&raw(refresh(&curator, &markets)));
    note!("step": "Templar refreshes all markets", "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")), "state": st());
    let idle = v.info().idle;
    if idle > 0 {
        let r = v.try_reallocate(&me, &vec![env], &vec![env, (T, idle)]);
        note!("step": "allocator moves idle money into Templar", "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")));
    }
    for a in [1_000i128, 10_000, U, 1_000 * U] {
        let (t, h) = (assets(), held(T));
        let r = v.try_deposit(&user, &a, &0);
        note!("step": "deposit", "used": used(), "amount": a, "ok": r.is_ok(), "assets_up": assets() - t, "templar_up": held(T) - h);
    }
    // 2. at-once exits while Templar has cash
    let w = v.balance(&user);
    let (due, b) = (v.preview_withdraw(&(w / 10)), token.balance(&user));
    let r = v.try_withdraw(&user, &(w / 10), &0);
    note!("step": "user takes 10% at once", "used": used(), "ok": r.is_ok(), "due": due, "paid": token.balance(&user) - b);

    // 3. the other two venues join
    v.submit_cap(&me, &X, &MarketKind::Xoxno(XoxnoMarket { hub_id: 1, spoke_id: 1 }), &(5_000 * U));
    v.submit_cap(&me, &D, &MarketKind::DeFindex(DeFindexMarket { vault: at(MERU) }), &(5_000 * U));
    v.set_supply_queue(&me, &vec![env, X, D, T]);
    v.set_withdraw_queue(&me, &vec![env, T, D, X]);
    let t = assets();
    v.reallocate(&me, &vec![env, (T, 400 * U)], &vec![env, (X, 200 * U), (D, 200 * U)]);
    note!("step": "one reallocate: Templar -400, XOXNO +200, DeFindex +200", "used": used(), "moved_total_by": assets() - t, "held": [held(X), held(D), held(T)]);

    // 4. Templar lends its cash out: at-once exits stop, others still pay
    let mut lent = Value::Null;
    let mut used_market = 0;
    for m in &markets {
        let cash = view().0 .2 .1;
        let r = inner.try_execute(&raw(allocate(&curator, *m, cash - U / 100, true)));
        if r.is_ok() {
            used_market = *m;
            lent = json!({"market": m, "amount": cash - U / 100});
            break;
        }
        note!("step": format!("Templar lends to market {m}"), "used": used(), "ok": false, "err": r.err().map(|e| format!("{e:?}")));
    }
    note!("step": "Templar lends its cash out", "ok": !lent.is_null(), "lent": lent.clone(), "state": st(), "at_once_for_us": proxy.max_withdraw(&id));
    let sh = v.preview_deposit(&(50 * U));
    let b = token.balance(&user);
    let r = v.try_withdraw(&user, &sh, &0);
    note!("step": "user takes 50 while Templar has no cash", "ok": r.is_ok(), "paid": token.balance(&user) - b, "held": [held(X), held(D), held(T)]);

    // 5. a queued claim: refused while there is no cash, paid after a recall
    let shares = v.market(&T).shares;
    let t = assets();
    let claim = v.request_market_withdraw(&me, &T, &(shares / 2));
    note!("step": "queue a claim for half", "used": used(), "claim": claim, "moved_total_by": assets() - t);
    let cooldown = 8 * 86_400;
    let r = inner.try_execute(&raw(pay(&curator)));
    note!("step": "Templar pays at once", "used": used(), "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")));
    clock(cooldown);
    let r = inner.try_execute(&raw(pay(&curator)));
    v.sync();
    note!("step": "Templar pays 8 days later without cash", "paid": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")), "claims_open": v.receivables().len(), "owed": v.pending_receivable());
    // deposits must survive a stale Templar price
    let h = held(T);
    v.set_supply_queue(&me, &vec![env, T, X, D]);
    let r = v.try_deposit(&user, &(20 * U), &0);
    note!("step": "deposit 20 with an 8 day old Templar price", "ok": r.is_ok(), "templar_took": held(T) - h, "held": [held(X), held(D), held(T)]);
    let need = claim + U;
    let r = inner.try_execute(&raw(allocate(&curator, used_market, need, false)));
    note!("step": "Templar recalls cash", "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")), "state": st());
    // others may be ahead of us in Templar's queue: pay until ours arrives
    let t = assets();
    let mut turns = 0;
    let before = token.balance(&id);
    while token.balance(&id) == before && turns < 20 {
        turns += 1;
        if inner.try_execute(&raw(pay(&curator))).is_err() {
            break;
        }
    }
    let arrived = token.balance(&id) - before;
    v.sync();
    note!("step": "Templar pays our claim", "ok": arrived >= claim, "turns": turns, "arrived": arrived, "claim": claim, "moved_total_by": assets() - t, "claims_open": v.receivables().len());

    // 6. a payout that bounces: Templar must give the shares back
    let shares = v.market(&T).shares;
    let claim = v.request_market_withdraw(&me, &T, &(shares / 2));
    let _ = inner.try_execute(&raw(allocate(&curator, used_market, claim + U, false)));
    clock(cooldown);
    let t = assets();
    sac.set_authorized(&id, &false);
    let r = inner.try_execute(&raw(pay(&curator)));
    sac.set_authorized(&id, &true);
    v.sync();
    note!("step": "payout bounces, shares come back", "templar_ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")), "claims_open": v.receivables().len(),
        "shares_back": v.market(&T).shares == shares, "moved_total_by": assets() - t, "frozen": v.market(&T).cap == 0);
    let kind = v.market(&T).kind;
    let reopen = || {
        v.submit_cap(&me, &T, &kind, &(5_000 * U));
        v.set_supply_queue(&me, &vec![env, T, X, D]);
    };
    reopen();

    // 6b. Templar loses money while a claim waits, then the payout bounces: we get shares back
    // that are worth more than 1% less than the claim.
    let shares = v.market(&T).shares;
    let claim = v.request_market_withdraw(&me, &T, &(shares / 2));
    let _ = inner.try_execute(&raw(allocate(&curator, used_market, claim + U, false)));
    let mut lost = 0;
    'found: for m in markets.iter().filter(|m| **m != used_market) {
        let was: Vec<i128> = CUSTODY.iter().map(|a| Custody::new(env, &at(a)).try_total_assets(&usdc).map_or(0, |x| x.unwrap_or(0))).collect();
        let put = (view().0 .2 .1 - claim - U).min(80 * U); // keep cash for our claim and later exits
        if inner.try_execute(&raw(allocate(&curator, *m, put, true))).is_err() {
            continue;
        }
        for (a, was) in CUSTODY.iter().zip(&was) {
            let c = Custody::new(env, &at(a));
            let now = c.try_total_assets(&usdc).map_or(0, |x| x.unwrap_or(0));
            if now <= *was {
                continue;
            }
            let n = c.report_nonce(&usdc);
            for nonce in [n + 1, n] {
                let r = c.try_set_reported_assets(&c.custodian(), &usdc, &now, &(now / 10), &nonce);
                if r.is_ok() {
                    lost = now - now / 10;
                    break 'found;
                }
                note!("step": "custodian report", "nonce": nonce, "err": format!("{r:?}"));
            }
        }
    }
    let r = inner.try_execute(&raw(refresh(&curator, &markets)));
    note!("step": "Templar's custodian reports a loss", "lost": lost, "refresh_ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")), "state": st());
    clock(cooldown);
    let cash = token.balance(&id);
    sac.set_authorized(&id, &false);
    let r = inner.try_execute(&raw(pay(&curator)));
    sac.set_authorized(&id, &true);
    v.sync();
    note!("step": "payout bounces after the loss", "templar_ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")), "claims_open_after_sync": v.receivables().len(), "cash_moved": token.balance(&id) - cash);
    if !v.receivables().is_empty() {
        let r = v.try_settle_market_withdraw(&me, &T);
        note!("step": "allocator settles the loss", "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")));
    }
    let m = v.market(&T);
    let sum = v.info().idle + held(X) + held(D) + held(T);
    note!("step": "books after the loss", "claims_open": v.receivables().len(), "shares_back": m.shares == shares, "frozen": m.cap == 0, "claim": claim, "now_worth": held(T) / 2, "total_minus_parts": assets() - sum);
    reopen();
    let r = inner.try_execute(&raw(refresh(&curator, &markets)));
    note!("step": "price refreshed after the loss", "ok": r.is_ok());

    // 7. Templar's sentinel can pause and whitelist at once, with no notice
    for (what, on, off) in [("pause", paused(true), paused(false)), ("whitelist without us", restrict(2), restrict(0))] {
        // give Templar cash first, so that only the switch can stop an exit
        let short = held(T) + U - proxy.max_withdraw(&id);
        if short > 0 {
            let _ = inner.try_execute(&raw(allocate(&curator, used_market, short, false)));
        }
        let t = assets();
        let r = inner.try_execute_governance(&sentinel, &raw(on));
        note!("step": format!("Templar switches on: {what}"), "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")), "moved_total_by": assets() - t);
        let (b, h) = (token.balance(&user), held(T));
        let r = v.try_withdraw(&user, &v.preview_deposit(&(30 * U)), &0);
        note!("step": format!("user takes 30 during {what}"), "ok": r.is_ok(), "paid": token.balance(&user) - b, "from_templar": h - held(T));
        let h = held(T);
        let r = v.try_deposit(&user, &(5 * U), &0);
        note!("step": format!("user deposits 5 during {what}"), "ok": r.is_ok(), "templar_took": held(T) - h);
        let r = v.try_reallocate(&me, &vec![env, (T, 10 * U)], &vec![env]);
        note!("step": format!("allocator pulls 10 from Templar during {what}"), "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")));
        let r = v.try_request_market_withdraw(&me, &T, &(v.market(&T).shares / 10));
        note!("step": format!("allocator queues a claim during {what}"), "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")));
        let r = inner.try_execute_governance(&gov, &raw(off));
        note!("step": format!("Templar switches off: {what}"), "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")));
        if !v.receivables().is_empty() {
            clock(cooldown);
            let r = inner.try_execute(&raw(pay(&curator)));
            v.sync();
            note!("step": "that claim is paid", "ok": r.is_ok() && v.receivables().is_empty());
        }
        let r = inner.try_execute(&raw(refresh(&curator, &markets)));
        note!("step": "price refreshed", "ok": r.is_ok());
    }

    // 8. freeze, bring everything home, everyone leaves
    v.freeze_market(&me, &T);
    let rest = held(T);
    if proxy.max_withdraw(&id) < rest {
        let _ = inner.try_execute(&raw(allocate(&curator, used_market, rest + U, false)));
    }
    let r = v.try_reallocate(&me, &vec![env, (T, rest)], &vec![env]);
    note!("step": "frozen Templar position comes home", "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")), "left_in_templar": held(T), "idle": v.info().idle);
    let due = v.preview_withdraw(&v.balance(&user));
    let b = token.balance(&user);
    let r = v.try_withdraw(&user, &v.balance(&user), &0);
    note!("step": "user leaves", "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}")), "due": due, "paid": token.balance(&user) - b, "left": assets());
    // 9. a claim paid 60% in cash and 40% in shares. 1.3.0-rc.1 never does this, so the two
    // transfers are played by hand with Templar's real share token and price.
    reopen();
    v.set_supply_queue(&me, &vec![env, T]);
    let _ = inner.try_execute(&raw(refresh(&curator, &markets)));
    let r = v.try_deposit(&user, &(100 * U), &0);
    let shares = v.market(&T).shares;
    if r.is_ok() && shares > 0 {
        let claim = v.request_market_withdraw(&me, &T, &shares);
        let t = assets();
        let sold = shares * 6 / 10;
        let (cash, idle) = (claim * 6 / 10, v.info().idle);
        TokenClient::new(env, &at(SHARE)).transfer(&at(INNER), &id, &(shares - sold));
        sac.mint(&id, &cash); // from outside, or Templar's price would fall for shares it never burned
        v.sync();
        let m = v.market(&T);
        note!("step": "claim part paid, part refunded", "claim": claim, "cash_booked": v.info().idle - idle, "cash_sent": cash, "shares_back": m.shares == shares - sold,
            "claims_open": v.receivables().len(), "moved_total_by": assets() - t, "frozen": m.cap == 0);
    } else {
        note!("step": "claim part paid, part refunded", "ok": false, "deposit": format!("{r:?}"));
    }
    println!("RESULT {}", json!({"label": "templar", "target": "templar", "ledger": seq, "log": log}));
}
