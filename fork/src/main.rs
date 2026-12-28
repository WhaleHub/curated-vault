//! Runs the release wasm of the vault against live MAINNET state, read over RPC on demand.
//! Nothing is signed or sent: every write stays in this process.
//!
//!   cargo +stable run --manifest-path fork/Cargo.toml -- <label> <defindex vault>     one DeFindex candidate
//!   cargo +stable run --manifest-path fork/Cargo.toml -- <label> xoxno:<hub>:<spoke>  an XOXNO hub
//!   cargo +stable run --manifest-path fork/Cargo.toml -- templar templar              Templar, with XOXNO and DeFindex
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Value};
use soroban_sdk::{
    testutils::{Address as _, HostError, Ledger, LedgerInfo, SnapshotSource, SnapshotSourceInput},
    token::{StellarAssetClient, TokenClient},
    xdr::{LedgerEntry, LedgerEntryData, LedgerEntryExt, LedgerKey, Limits, ReadXdr, WriteXdr},
    Address, Env, String as SString,
};
use std::{cell::RefCell, collections::HashMap, panic, process::Command, rc::Rc};

mod templar_mainnet;
mod vault {
    soroban_sdk::contractimport!(file = "../dist/whalehub_curated_vault.wasm");
}
use vault::{Client as CuratedVaultClient, DeFindexMarket, MarketKind, XoxnoMarket};
mod xox {
    use soroban_sdk::{contractclient, contracttype, Address, Env, Vec};
    #[contracttype]
    #[derive(Clone)]
    pub struct HubAssetKey {
        pub hub_id: u32,
        pub asset: Address,
    }
    #[contractclient(name = "ControllerClient")]
    #[allow(dead_code)]
    pub trait Controller {
        fn get_collateral_amount(env: Env, account_id: u64, hub_asset: HubAssetKey) -> i128;
        fn withdraw(env: Env, caller: Address, account_id: u64, withdrawals: Vec<(HubAssetKey, i128)>, to: Option<Address>) -> Vec<i128>;
    }
}
mod dfx {
    use soroban_sdk::{contractclient, contracttype, Address, Env, Vec};
    #[contracttype]
    #[derive(Clone, Debug)]
    pub struct StrategyAllocation {
        pub amount: i128,
        pub paused: bool,
        pub strategy_address: Address,
    }
    #[contracttype]
    #[derive(Clone, Debug)]
    pub struct CurrentAssetInvestmentAllocation {
        pub asset: Address,
        pub idle_amount: i128,
        pub invested_amount: i128,
        pub strategy_allocations: Vec<StrategyAllocation>,
        pub total_amount: i128,
    }
    #[contractclient(name = "DeFindexClient")]
    #[allow(dead_code)]
    pub trait DeFindexVault {
        fn fetch_total_managed_funds(env: Env) -> Vec<CurrentAssetInvestmentAllocation>;
    }
}
use dfx::DeFindexClient;

const TESTNET_USDC: &str = "CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA";
const TESTNET_XOXNO: &str = "CCXRWJ6SIU2WPFEGLFGJVITPL57QAYIMIO6OAM2NBGNDQSSCK2FFV3F3";
const USDC: &str = "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75";
const XOXNO: &str = "CAUCMIN5KSXEVZ7NMXR3LZATGD5EFIEUI5XWTFLYRO2R5OTXI22WE5JX";
const U: i128 = 10_000_000;
/// sha256("Public Global Stellar Network ; September 2015")
const NETWORK: [u8; 32] = [
    0x7a, 0xc3, 0x39, 0x97, 0x54, 0x4e, 0x31, 0x75, 0xd2, 0x66, 0xbd, 0x02, 0x24, 0x39, 0xb2, 0x2c, 0xdb, 0x16, 0x50,
    0x8c, 0x01, 0x16, 0x3f, 0x26, 0xe5, 0xcb, 0x2a, 0x3e, 0x10, 0x45, 0xa9, 0x79,
];

/// FORK=testnet reads testnet instead.
fn testnet() -> bool {
    std::env::var("FORK").ok().as_deref() == Some("testnet")
}

fn rpc(method: &str, params: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
    for wait in [0, 1, 3, 6] {
        std::thread::sleep(std::time::Duration::from_secs(wait));
        let out = Command::new("curl").args(["-s", "--compressed", "-m", "20", "-H", "content-type: application/json", "-d", &body, if testnet() { "https://soroban-testnet.stellar.org" } else { "https://soroban-rpc.mainnet.stellar.gateway.fm" }]).output().unwrap();
        if let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) {
            if !v["result"].is_null() {
                return v["result"].clone();
            }
        }
    }
    panic!("RPC did not answer {method}");
}

type Entry = Option<(Rc<LedgerEntry>, Option<u32>)>;
#[derive(Default)]
struct Mainnet(RefCell<HashMap<Vec<u8>, Entry>>);

impl SnapshotSource for Mainnet {
    fn get(&self, key: &Rc<LedgerKey>) -> Result<Entry, HostError> {
        let k = key.to_xdr(Limits::none()).unwrap();
        if let Some(e) = self.0.borrow().get(&k) {
            return Ok(e.clone());
        }
        let r = rpc("getLedgerEntries", json!({"keys": [B64.encode(&k)]}));
        let e = r["entries"].as_array().and_then(|a| a.first()).map(|e| {
            let data = LedgerEntryData::from_xdr(B64.decode(e["xdr"].as_str().unwrap()).unwrap(), Limits::none()).unwrap();
            let seq = e["lastModifiedLedgerSeq"].as_u64().unwrap_or(0) as u32;
            (Rc::new(LedgerEntry { last_modified_ledger_seq: seq, data, ext: LedgerEntryExt::V0 }), e["liveUntilLedgerSeq"].as_u64().map(|x| x as u32))
        });
        self.0.borrow_mut().insert(k, e.clone());
        Ok(e)
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (label, target) = (a[1].clone(), a[2].clone());
    let jump: u64 = a.get(3).map_or(7 * 86_400, |x| x.parse().unwrap());
    let seq = rpc("getLatestLedger", json!({}))["sequence"].as_u64().unwrap() as u32;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let env = Env::from_ledger_snapshot(SnapshotSourceInput {
        source: Rc::new(Mainnet::default()),
        ledger_info: Some(LedgerInfo {
            protocol_version: 30,
            sequence_number: seq,
            timestamp: now,
            network_id: NETWORK,
            base_reserve: 5_000_000,
            min_temp_entry_ttl: 17_280,
            min_persistent_entry_ttl: 2_073_600,
            max_entry_ttl: 3_110_400,
        }),
        snapshot: None,
    });
    env.mock_all_auths();
    env.cost_estimate().budget().reset_unlimited();
    let at = |s: &str| Address::from_string(&SString::from_str(&env, s));
    if target == "limits" {
        return limits(&env);
    }
    if target == "upgrade" {
        return upgrade(&env, seq);
    }
    if target == "live-testnet" {
        return live_testnet(&env, seq);
    }
    if target == "templar" {
        let clock = |secs: u64| {
            env.ledger().with_mut(|l| {
                l.timestamp += secs;
                l.sequence_number += (secs / 5) as u32;
            })
        };
        return templar_mainnet::run(&env, seq, clock);
    }
    if target == "launch" {
        return launch(&env, seq);
    }
    let (usdc, me, user) = (at(if testnet() { TESTNET_USDC } else { USDC }), Address::generate(&env), Address::generate(&env));
    let id = env.register(vault::WASM, (usdc.clone(), at(if testnet() { TESTNET_XOXNO } else { XOXNO }), me.clone(), me.clone(), me.clone(), me.clone(), me.clone(), 0u64));
    let v = CuratedVaultClient::new(&env, &id);
    let token = TokenClient::new(&env, &usdc);
    let mut log: Vec<Value> = vec![];
    let used = |env: &Env| {
        let r = env.cost_estimate().resources();
        json!({"instructions": r.instructions, "mem_bytes": r.mem_bytes, "disk_read_entries": r.disk_read_entries, "memory_read_entries": r.memory_read_entries, "write_entries": r.write_entries, "write_bytes": r.write_bytes})
    };
    let kind = match target.strip_prefix("xoxno:") {
        Some(h) => {
            let p: Vec<u32> = h.split(':').map(|x| x.parse().unwrap()).collect();
            MarketKind::Xoxno(XoxnoMarket { hub_id: p[0], spoke_id: p[1] })
        }
        None => MarketKind::DeFindex(DeFindexMarket { vault: at(&target) }),
    };
    if let MarketKind::DeFindex(m) = &kind {
        for f in DeFindexClient::new(&env, &m.vault).fetch_total_managed_funds().iter() {
            log.push(json!({"venue": {"usdc": f.asset == usdc, "idle": f.idle_amount, "invested": f.invested_amount,
                "strategies": f.strategy_allocations.iter().map(|s| format!("{s:?}")).collect::<Vec<_>>()}}));
        }
    }
    StellarAssetClient::new(&env, &usdc).mint(&user, &(50_000 * U));
    let r = v.try_submit_cap(&me, &1, &kind, &(1_000_000 * U));
    log.push(json!({"step": "add market", "ok": r.is_ok(), "err": r.as_ref().err().map(|e| format!("{e:?}"))}));
    if r.is_ok() {
        // smallest deposits first: where does the venue's rounding stop them?
        for amount in [1_000i128, 10_000, 100_000, U, 100 * U, 10_000 * U] {
            let before = v.total_assets();
            let r = v.try_deposit(&user, &amount, &0);
            let res = used(&env);
            log.push(json!({"step": "deposit", "amount": amount, "ok": r.is_ok(), "err": r.as_ref().err().map(|e| format!("{e:?}")),
                "assets_up": v.total_assets() - before, "in_market": v.markets().get(0).unwrap().supplied, "used": res}));
        }
        let mut out = |name: &str, shares: i128, log: &mut Vec<Value>| {
            let (due, w) = (v.preview_withdraw(&shares), token.balance(&user));
            let r = v.try_withdraw(&user, &shares, &0);
            let res = used(&env);
            log.push(json!({"step": name, "ok": r.is_ok(), "err": r.as_ref().err().map(|e| format!("{e:?}")), "quoted": due, "paid": token.balance(&user) - w, "used": res}));
        };
        out("withdraw 1%", v.balance(&user) / 100, &mut log);
        out("withdraw half", v.balance(&user) / 2, &mut log);
        let before = v.total_assets();
        env.ledger().with_mut(|l| {
            l.timestamp += jump;
            l.sequence_number += (jump / 5) as u32;
        });
        let grown = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            v.sync();
            v.total_assets()
        }));
        log.push(json!({"step": "later", "seconds": jump, "ok": grown.is_ok(), "before": before, "after": grown.ok()}));
        if let MarketKind::Xoxno(m) = &kind {
            // what the venue itself says when the vault cannot get its money out
            let acct = v.markets().get(0).unwrap().account_id;
            let key = xox::HubAssetKey { hub_id: m.hub_id, asset: usdc.clone() };
            let c = xox::ControllerClient::new(&env, &at(if testnet() { TESTNET_XOXNO } else { XOXNO }));
            let held = c.get_collateral_amount(&acct, &key);
            for (name, amount) in [("held + 1", held + 1), ("0 = all", 0), ("held", held), ("held - 1", held - 1), ("half", held / 2)] {
                if std::env::var("PROBE").ok().as_deref() == Some(name) {
                    let r = c.try_withdraw(&id, &acct, &soroban_sdk::vec![&env, (key.clone(), amount)], &Some(id.clone()));
                    log.push(json!({"step": "direct venue withdraw", "what": name, "amount": amount, "held": held, "ok": r.is_ok(), "err": r.err().map(|e| format!("{e:?}"))}));
                    if std::env::var("DIAG").is_ok() { eprintln!("{:?}", env.host().get_diagnostic_events().map(|e| e.0.iter().rev().take(6).map(|x| format!("{:?}", x.event.body)).collect::<Vec<_>>())); }
                }
            }
        }
        out("withdraw everything", v.balance(&user), &mut log);
        // a venue that was emptied must take money again
        let m = v.markets().get(0).unwrap();
        let r = v.try_deposit(&user, &(100 * U), &0);
        log.push(json!({"step": "deposit again", "ok": r.is_ok(), "account_after_exit": m.account_id, "in_market": v.markets().get(0).unwrap().supplied}));
        out("withdraw everything again", v.balance(&user), &mut log);
        log.push(json!({"left_in_vault": v.total_assets(), "shares_left": v.total_shares()}));
    }
    // FUZZ=n: n full round trips of odd amounts at odd times; count the exits that are refused
    if let Some(n) = std::env::var("FUZZ").ok().and_then(|x| x.parse::<i128>().ok()) {
        let (mut refused, mut worst, mut first) = (0, 0i128, Value::Null);
        for i in 0..n {
            let amount = 10_000 + (i * 7_919_333_331) % (4_000 * U);
            v.deposit(&user, &amount, &0);
            env.ledger().with_mut(|l| {
                l.timestamp += if i % 2 == 0 { 0 } else { 5 + (i as u64 * 977) % 50_000 };
                l.sequence_number += 1;
            });
            let sh = v.balance(&user);
            let due = v.preview_withdraw(&sh);
            match v.try_withdraw(&user, &sh, &0) {
                Ok(Ok(got)) => worst = worst.max(due - got),
                e => {
                    refused += 1;
                    if first.is_null() {
                        first = json!({"amount": amount, "due": due, "err": format!("{e:?}")});
                    }
                    let _ = v.try_withdraw(&user, &(sh / 2), &0);
                }
            }
        }
        log.push(json!({"step": "fuzz", "trips": n, "refused": refused, "worst_short": worst, "first": first}));
    }
    println!("RESULT {}", json!({"label": label, "target": target, "ledger": seq, "log": log}));
}

/// The steps of a mainnet launch, with the real manager and multisig addresses.
fn launch(env: &Env, seq: u32) {
    let at = |s: &str| Address::from_string(&SString::from_str(env, s));
    let manager = at("GDERSSCKJQPPXUQOZIOXGRVAGNLVPVZCJ2MAX7RCMVMWGRPVAEG7XGTK");
    let multisig = at("GALE4XON37AQ4KFTJKB3W32BUQGXFE46TQLKUIGBSIHSOEHTDBMKEI3M");
    let (usdc, user) = (at(USDC), Address::generate(env));
    let id = env.register(vault::WASM, (usdc.clone(), at(XOXNO), manager.clone(), manager.clone(), manager.clone(), manager.clone(), multisig.clone(), 0u64));
    let v = CuratedVaultClient::new(env, &id);
    v.submit_cap(&manager, &1, &MarketKind::Xoxno(XoxnoMarket { hub_id: 1, spoke_id: 1 }), &(8_000 * U));
    v.submit_cap(&manager, &2, &MarketKind::DeFindex(DeFindexMarket { vault: at("CCA2ZJP5BVRXYTQH4FAGHCAUMRYCXVC4CRYC2NXHWMR7TIVX36U7F5HR") }), &(2_000 * U));
    v.set_fee(&manager, &1000);
    v.set_curator(&manager, &multisig);
    v.submit_timelock(&manager, &86_400);
    v.propose_owner(&manager, &multisig);
    let mint = StellarAssetClient::new(env, &usdc);
    mint.mint(&user, &(20_000 * U));
    let mut log: Vec<Value> = Vec::new();
    v.deposit(&user, &(100 * U), &0);
    log.push(json!({"step": "seed 100", "assets": v.total_assets()}));
    v.accept_owner(&multisig);
    let i = v.info();
    log.push(json!({"step": "handover", "owner_is_multisig": i.roles.owner == multisig, "curator_is_multisig": i.roles.curator == multisig,
        "allocator_is_manager": i.roles.allocator == manager, "guardian_is_manager": i.roles.guardian == manager, "timelock": i.timelock, "fee_bps": i.fee_bps}));
    log.push(json!({"step": "manager is no longer owner", "ok": v.try_set_fee(&manager, &0).is_err() && v.try_submit_timelock(&manager, &0).is_err()}));
    log.push(json!({"step": "multisig raises a cap", "waits": v.try_submit_cap(&multisig, &1, &v.market(&1).kind, &(9_000 * U)).is_ok() && v.market(&1).cap == 8_000 * U && v.try_accept_cap(&1).is_err()}));
    v.reallocate(&manager, &soroban_sdk::vec![env, (1, 40 * U)], &soroban_sdk::vec![env, (2, 40 * U)]);
    log.push(json!({"step": "manager reallocates 40 to DeFindex", "held": v.markets().iter().map(|m| (m.id, m.supplied)).collect::<Vec<_>>()}));
    v.deposit(&user, &(9_800 * U), &0);
    log.push(json!({"step": "deposit 9,800", "held": v.markets().iter().map(|m| (m.id, m.supplied, m.cap)).collect::<Vec<_>>(), "idle": v.info().idle}));
    let over = v.try_deposit(&user, &(1_000 * U), &0).is_ok();
    log.push(json!({"step": "deposit 1,000 above the caps", "ok": !over, "max_deposit": v.max_deposit(), "idle": v.info().idle, "total": v.total_assets()}));
    v.freeze_market(&manager, &2);
    let got = v.withdraw(&user, &v.balance(&user), &0);
    log.push(json!({"step": "everyone leaves, DeFindex frozen", "paid": got, "left": v.total_assets()}));
    println!("RESULT {}", json!({"label": "launch", "target": "launch", "ledger": seq, "log": log}));
}

mod templar {
    use soroban_sdk::{contractclient, Address, Env};
    #[contractclient(name = "ProxyClient")]
    #[allow(dead_code)]
    pub trait Proxy {
        fn execute_withdraw(env: Env, operator: Address);
    }
}

/// The vault that is live on testnet, with the state it has there: every market, then a queued
/// Templar claim paid by Templar's mainnet code. Run with FORK=testnet and TESTNET_VAULT=C...
fn live_testnet(env: &Env, seq: u32) {
    assert!(testnet());
    let at = |s: &str| Address::from_string(&SString::from_str(env, s));
    let admin = at("GCH2FE6EA4MYV5BVP3SXVWESOUKCNSTBMZZES7CFH72WJEQXGDFDCJXB");
    let v = CuratedVaultClient::new(env, &at(&std::env::var("TESTNET_VAULT").expect("TESTNET_VAULT = the vault's address")));
    let templar = templar::ProxyClient::new(env, &at("CDLE5JTGTW2OL2KX4JTUMZMKADLPBNDAVI4DJJAYYX6MCMWOJKNZNOEO"));
    let user = Address::generate(env);
    StellarAssetClient::new(env, &at(TESTNET_USDC)).mint(&user, &(1_000 * U));
    let held = || v.markets().iter().map(|m| (m.id, m.supplied as f64 / 1e7)).collect::<Vec<_>>();
    let mut log: Vec<Value> = Vec::new();
    log.push(json!({"step": "start", "total": v.total_assets(), "held": held()}));
    let i = v.info();
    // this build instead of the one that is live, and Templar reopened if a failed payment froze it
    v.submit_upgrade(&i.roles.owner, &env.deployer().upload_contract_wasm(vault::WASM));
    let m = v.market(&11);
    if m.cap == 0 {
        v.submit_cap(&i.roles.curator, &11, &m.kind, &(300 * U));
    }
    env.ledger().with_mut(|l| l.timestamp += i.timelock);
    v.accept_upgrade(&i.roles.owner);
    if m.cap == 0 {
        v.accept_cap(&11);
    }
    v.set_supply_queue(&admin, &soroban_sdk::vec![env, 1, 2, 3, 11, 12]);
    let t0 = v.total_assets();
    v.deposit(&user, &(90 * U), &0);
    log.push(json!({"step": "deposit 90", "ok": (v.total_assets() - t0 - 90 * U).abs() < 100}));
    v.reallocate(&admin, &soroban_sdk::vec![env, (1, 75 * U)], &soroban_sdk::vec![env, (2, 20 * U), (3, 20 * U), (11, 15 * U), (12, 20 * U)]);
    log.push(json!({"step": "one vault, three XOXNO hubs, Templar and DeFindex", "ok": held().iter().filter(|h| h.1 > 14.0).count() >= 5, "held": held()}));
    v.reallocate(&admin, &soroban_sdk::vec![env, (3, 1_000 * U)], &soroban_sdk::vec![env]);
    let gone = v.market(&3);
    v.reallocate(&admin, &soroban_sdk::vec![env], &soroban_sdk::vec![env, (3, 10 * U)]);
    log.push(json!({"step": "hub emptied, account closed, then reopened", "ok": gone.account_id == 0 && v.market(&3).account_id != 0}));
    // two queued claims, paid one after the other
    let shares = v.market(&11).shares;
    let before = v.total_assets();
    let a = v.request_market_withdraw(&admin, &11, &(shares / 3));
    let b = v.request_market_withdraw(&admin, &11, &(shares / 3));
    log.push(json!({"step": "two Templar claims queued", "claims": [a, b], "moved_total_by": v.total_assets() - before}));
    env.ledger().with_mut(|l| {
        l.timestamp += 600;
        l.sequence_number += 120;
    });
    for n in 1..=2 {
        let t = v.total_assets();
        let paid = templar.try_execute_withdraw(&admin).is_ok();
        v.sync();
        log.push(json!({"step": format!("Templar pays claim {n}"), "ok": paid, "moved_total_by": v.total_assets() - t, "claims_open": v.receivables().iter().map(|r| r.requests).sum::<u32>()}));
    }
    let due = v.preview_withdraw(&v.balance(&user));
    let got = v.withdraw(&user, &v.balance(&user), &0);
    log.push(json!({"step": "user leaves", "due": due, "paid": got, "deposited": 90 * U}));
    println!("RESULT {}", json!({"label": "live-testnet", "target": "live-testnet", "ledger": seq, "log": log}));
}

/// The live testnet vault moves to this build through its own timelock: nothing may change but the
/// code, and the vault must go on working. Run with FORK=testnet and TESTNET_VAULT=C...
fn upgrade(env: &Env, seq: u32) {
    assert!(testnet());
    let at = |s: &str| Address::from_string(&SString::from_str(env, s));
    let v = CuratedVaultClient::new(env, &at(&std::env::var("TESTNET_VAULT").expect("TESTNET_VAULT = the vault's address")));
    let i = v.info();
    let state = || (v.total_assets(), v.total_shares(), v.balance(&i.fee_recipient), v.info().fee_bps, v.markets().len());
    let mut log: Vec<Value> = Vec::new();
    let hash = env.deployer().upload_contract_wasm(vault::WASM);
    v.submit_upgrade(&i.roles.owner, &hash);
    let early = v.try_accept_upgrade(&i.roles.owner).is_err();
    env.ledger().with_mut(|l| l.timestamp += i.timelock);
    v.sync(); // the old code settles its fee up to now
    let before = state();
    v.accept_upgrade(&i.roles.owner);
    log.push(json!({"step": "upgrade", "ok": early && state() == before, "assets_shares_fee_shares_fee_bps_markets": format!("{before:?}")}));
    v.sync();
    let after = state();
    log.push(json!({"step": "first sync on the new code charges nothing twice", "ok": after == before, "after": format!("{after:?}")}));
    let user = Address::generate(env);
    StellarAssetClient::new(env, &at(TESTNET_USDC)).mint(&user, &(50 * U));
    v.deposit(&user, &(50 * U), &0);
    let got = v.withdraw(&user, &v.balance(&user), &0);
    log.push(json!({"step": "deposit 50 and leave", "ok": (50 * U - got).abs() < U / 20, "paid": got}));
    println!("RESULT {}", json!({"label": "upgrade", "target": "upgrade", "ledger": seq, "log": log}));
}

/// CPU and memory of the biggest moves on the live testnet vault, one per process so each starts
/// from the same state. CASE picks the move. Run with FORK=testnet.
fn limits(env: &Env) {
    assert!(testnet());
    let at = |s: &str| Address::from_string(&SString::from_str(env, s));
    let admin = at("GCH2FE6EA4MYV5BVP3SXVWESOUKCNSTBMZZES7CFH72WJEQXGDFDCJXB");
    let v = CuratedVaultClient::new(env, &at(&std::env::var("TESTNET_VAULT").expect("TESTNET_VAULT = the vault's address")));
    let case = std::env::var("CASE").unwrap();
    let mut to = soroban_sdk::Vec::new(env);
    for id in case.split('+').filter(|x| *x != "none") {
        to.push_back((id.parse::<u32>().unwrap(), 15 * U));
    }
    let r = v.try_reallocate(&admin, &soroban_sdk::vec![env, (1, 75 * U)], &to);
    let b = env.host().budget_cloned();
    println!("{case}: ok {} cpu {:.1}M mem {:.1}MB shadow cpu {:.0}M shadow mem {:.1}MB", r.is_ok(), b.get_cpu_insns_consumed().unwrap() as f64 / 1e6,
        b.get_mem_bytes_consumed().unwrap() as f64 / 1048576., b.get_shadow_cpu_insns_consumed().unwrap() as f64 / 1e6, b.get_shadow_mem_bytes_consumed().unwrap() as f64 / 1048576.);
}
