#![no_std]
#![allow(deprecated)] // env.events().publish is fine for our event volume

//! WhaleHub curated vault (v2), built the MetaMorpho way.
//!
//! In plain words:
//! - People deposit one asset (USDC) and get vault shares back.
//! - The vault puts that asset into markets. A market is either an XOXNO Lending hub
//!   (an isolated money market), another ERC-4626 style vault (a Templar-framework
//!   curated vault on Stellar) or a DeFindex vault: a "vault of vaults".
//! - A curator decides which markets are allowed and the most each may hold (its cap).
//!   Raising a cap or adding a market waits for a timelock, so depositors can leave
//!   first. Lowering a cap is instant.
//! - An allocator moves money between allowed markets and can queue withdrawals from a
//!   4626 market ahead of time.
//! - A guardian can cancel anything waiting in the timelock, pause deposits and freeze
//!   a market.
//! - Withdrawals are never paused. Shares grow as interest comes in; an optional
//!   performance fee takes a cut of that interest only.
//!
//! See docs/ARCHITECTURE.md for how pending 4626 withdraw requests are counted.

mod defindex;
mod vault4626;
mod xoxno;
#[cfg(test)]
mod prop;
#[cfg(test)]
mod test;

use soroban_sdk::{
    auth::{ContractContext, InvokerContractAuthEntry, SubContractInvocation},
    contract, contracterror, contractimpl, contracttype, panic_with_error, symbol_short,
    token::TokenClient,
    vec, Address, BytesN, Env, IntoVal, Map, Vec, I256,
};
pub use defindex::{CurrentAssetInvestmentAllocation, DeFindexClient, StrategyAllocation};
pub use vault4626::{InnerVaultClient, ProxyClient, ShareClient};
pub use xoxno::{ControllerClient, HubAssetKey, PoolClient};

const MAX_MARKETS: u32 = 10;
const MAX_PENDING: u32 = 8; // open withdraw requests per 4626 market
const MAX_FEE_BPS: u32 = 2_500; // 25% of interest, never of principal
const MAX_TIMELOCK: u64 = 14 * 24 * 3600;
const BPS: i128 = 10_000;
// Virtual shares/assets stop the "first depositor inflation" attack.
const VIRTUAL_SHARES: i128 = 1_000_000;
const VIRTUAL_ASSETS: i128 = 1;
// Share prices are kept as asset units per share, times this.
const PRICE_ONE: i128 = 1_000_000_000_000_000_000_000_000;
// A 4626 / DeFindex deposit must return shares worth at least 99.9% of what went in,
// and a DeFindex exit must pay at least 99.9% of what it was asked for.
const MAX_ENTRY_LOSS_BPS: i128 = 10;
// ... but never less than this many units, so rounding on dust is not read as a loss.
const DUST: i128 = 10;
// A market with less room than this (0.001 USDC) is treated as full by deposits.
const MIN_SUPPLY: i128 = 10_000;
// A pending request closes by itself once 99% of its claim has come back.
const SETTLE_MIN_BPS: i128 = 9_900;

const DAY_LEDGERS: u32 = 17_280;
const TTL_THRESHOLD: u32 = 30 * DAY_LEDGERS;
const TTL_EXTEND: u32 = 120 * DAY_LEDGERS;
const CODE_TTL_THRESHOLD: u32 = 60 * DAY_LEDGERS;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    NotAllowed = 1,
    InvalidAmount = 2,
    Paused = 3,
    Slippage = 4,
    NotEnoughShares = 5,
    NotEnoughLiquidity = 6,
    UnknownMarket = 7,
    TooManyMarkets = 8,
    CapExceeded = 9,
    NothingPending = 10,
    TimelockNotOver = 11,
    MarketNotEmpty = 12,
    BadQueue = 13,
    FeeTooHigh = 14,
    TimelockTooLong = 15,
    /// The id already holds a market of another kind / hub / spoke / proxy.
    KindMismatch = 16,
    NotEnoughIdle = 17,
    FeeRecipientMissing = 18,
    /// A 4626 market returned less than it should (entry loss, short exit, odd burn).
    MarketLoss = 19,
    WrongAsset = 20,
    CapNotZero = 21,
    NotA4626Market = 22,
    NothingArrived = 23,
    TooManyRequests = 24,
    /// Another 4626 market still has an open withdraw request. Payouts arrive as
    /// plain USDC with no market attached, so only one market may wait at a time.
    RequestOpenElsewhere = 25,
    /// This venue is already listed under another id.
    AlreadyListed = 26,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct XoxnoMarket {
    pub hub_id: u32,
    /// XOXNO spoke the vault's account in this hub is opened in.
    pub spoke_id: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Vault4626Market {
    /// ERC-4626 proxy used for reads (preview_redeem, max_withdraw, asset).
    pub proxy: Address,
    /// SEP-41 share token; its `vault()` is the contract that takes our writes.
    pub share_token: Address,
}

/// A single-asset DeFindex vault (paltalabs). The vault contract is also its share token.
/// Deposits use `invest = true`, so DeFindex puts them into its strategies right away.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeFindexMarket {
    pub vault: Address,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MarketKind {
    Xoxno(XoxnoMarket),
    Vault4626(Vault4626Market),
    DeFindex(DeFindexMarket),
}

/// A withdraw request queued in a 4626 market: `shares` escrowed there, `assets` owed to us.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WithdrawRequest {
    pub shares: i128,
    pub assets: i128,
    pub requested_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Market {
    pub id: u32,
    pub kind: MarketKind,
    /// Most this market may hold (value + pending claims), in asset units.
    pub cap: i128,
    /// XOXNO: the vault's account in this hub; 0 = none open yet.
    pub account_id: u64,
    /// 4626: the contract behind the share token (takes `execute`).
    pub inner: Option<Address>,
    /// 4626 / DeFindex: shares the vault holds and counts (escrowed ones are not in here).
    pub shares: i128,
    /// 4626: open withdraw requests, oldest first.
    pub pending: Vec<WithdrawRequest>,
    /// Last value seen (without pending claims); used if the market cannot be read.
    pub last_value: i128,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingCap {
    pub kind: MarketKind,
    pub cap: i128,
    pub valid_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingTimelock {
    pub seconds: u64,
    pub valid_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingFee {
    pub fee_bps: u32,
    pub valid_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingUpgrade {
    pub wasm_hash: BytesN<32>,
    pub valid_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Roles {
    pub owner: Address,
    pub curator: Address,
    pub allocator: Address,
    pub guardian: Address,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub asset: Address,
    pub controller: Address,
    pub pool: Address,
}

/// Everything the UI needs about the vault in one call.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VaultInfo {
    pub asset: Address,
    pub controller: Address,
    pub pool: Address,
    pub roles: Roles,
    pub fee_bps: u32,
    pub fee_recipient: Address,
    pub timelock: u64,
    pub paused: bool,
    pub total_assets: i128,
    pub total_shares: i128,
    pub idle: i128,
    pub supply_queue: Vec<u32>,
    pub withdraw_queue: Vec<u32>,
}

/// One market as the UI shows it.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarketView {
    pub id: u32,
    pub kind: MarketKind,
    pub cap: i128,
    pub account_id: u64,
    /// What the vault has in this market: principal + interest (+ pending claims for 4626).
    pub supplied: i128,
    /// What the market can pay out to the vault right now.
    pub liquidity: i128,
    /// XOXNO supply APR, RAY (1e27 = 100%); 0 for 4626.
    pub supply_apr_ray: i128,
    /// XOXNO borrowed / supplied, RAY; 0 for 4626.
    pub utilisation_ray: i128,
    /// 4626 / DeFindex shares held.
    pub shares: i128,
    /// 4626 assets owed by open withdraw requests.
    pub pending_assets: i128,
    pub pending_requests: u32,
}

/// Assets a 4626 market owes the vault for open withdraw requests (a receivable: counted
/// in total_assets, but not liquid until the market pays).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReceivableView {
    pub market_id: u32,
    pub pending_assets: i128,
    pub pending_shares: i128,
    pub requests: u32,
    /// When the oldest open request was made (ledger time, seconds).
    pub oldest_requested_at: u64,
    /// Age of the oldest open request in seconds.
    pub oldest_age_secs: u64,
}

#[contracttype]
#[derive(Clone)]
enum DataKey {
    Config,
    Roles,
    PendingOwner,
    FeeBps,
    FeeRecipient,
    Timelock,
    Paused,
    Markets,
    SupplyQueue,
    WithdrawQueue,
    TotalShares,
    /// Written by code from before the fee mark; now only read once, to start the mark.
    LastTotalAssets,
    PendingCap(u32),
    PendingTimelock,
    PendingUpgrade,
    Shares(Address),
    /// Asset the vault holds and has booked (unbooked arrivals are not in here).
    Idle,
    /// Market removal (write-off) allowed from this time.
    PendingRemoval(u32),
    PendingFee,
    /// Highest share price the fee was settled at (see PRICE_ONE).
    HighPrice,
}

#[contract]
pub struct CuratedVault;

// ---------------------------------------------------------------- helpers

/// Keeps the vault's data alive. The code is left to `renew`: its rent is large (about 100 XLM
/// per 120 days on mainnet) and must not land on whichever depositor comes next.
fn bump(env: &Env) {
    let me = env.current_contract_address();
    env.deployer().extend_ttl_for_contract_instance(me, TTL_THRESHOLD, TTL_EXTEND);
}

fn get<V: soroban_sdk::TryFromVal<Env, soroban_sdk::Val>>(env: &Env, k: &DataKey) -> Option<V> {
    env.storage().instance().get(k)
}

fn set<V: soroban_sdk::IntoVal<Env, soroban_sdk::Val>>(env: &Env, k: &DataKey, v: &V) {
    env.storage().instance().set(k, v);
}

fn fail(env: &Env, e: Error) -> ! {
    panic_with_error!(env, e)
}

fn config(env: &Env) -> Config {
    get(env, &DataKey::Config).unwrap()
}

fn roles(env: &Env) -> Roles {
    get(env, &DataKey::Roles).unwrap()
}

fn markets(env: &Env) -> Map<u32, Market> {
    get(env, &DataKey::Markets).unwrap_or(Map::new(env))
}

fn save_market(env: &Env, m: &Market) {
    let mut all = markets(env);
    all.set(m.id, m.clone());
    set(env, &DataKey::Markets, &all);
}

fn market(env: &Env, id: u32) -> Market {
    markets(env).get(id).unwrap_or_else(|| fail(env, Error::UnknownMarket))
}

fn queue(env: &Env, k: &DataKey) -> Vec<u32> {
    get(env, k).unwrap_or(Vec::new(env))
}

fn now(env: &Env) -> u64 {
    env.ledger().timestamp()
}

fn timelock(env: &Env) -> u64 {
    get(env, &DataKey::Timelock).unwrap_or(0)
}

#[derive(Clone, Copy)]
enum Role {
    Owner,
    Curator,
    Allocator,
    Guardian,
}

/// `who` must sign AND hold one of `allowed`.
fn only(env: &Env, who: &Address, allowed: &[Role]) {
    who.require_auth();
    let r = roles(env);
    let ok = allowed.iter().any(|role| match role {
        Role::Owner => *who == r.owner,
        Role::Curator => *who == r.curator,
        Role::Allocator => *who == r.allocator,
        Role::Guardian => *who == r.guardian,
    });
    if !ok {
        fail(env, Error::NotAllowed);
    }
}

const MANAGERS: [Role; 3] = [Role::Allocator, Role::Curator, Role::Owner];

fn mul_div(env: &Env, a: i128, b: i128, c: i128) -> i128 {
    // floor(a*b/c) without overflow
    let r = I256::from_i128(env, a)
        .mul(&I256::from_i128(env, b))
        .div(&I256::from_i128(env, c));
    r.to_i128().unwrap_or_else(|| fail(env, Error::InvalidAmount))
}

fn to_shares(env: &Env, assets: i128, total_assets: i128, total_shares: i128) -> i128 {
    mul_div(env, assets, total_shares + VIRTUAL_SHARES, total_assets + VIRTUAL_ASSETS)
}

fn to_assets(env: &Env, shares: i128, total_assets: i128, total_shares: i128) -> i128 {
    mul_div(env, shares, total_assets + VIRTUAL_ASSETS, total_shares + VIRTUAL_SHARES)
}

fn share_price(env: &Env, total_assets: i128, total_shares: i128) -> i128 {
    mul_div(env, total_assets + VIRTUAL_ASSETS, PRICE_ONE, total_shares + VIRTUAL_SHARES)
}

fn shares_of(env: &Env, who: &Address) -> i128 {
    let k = DataKey::Shares(who.clone());
    let s: i128 = env.storage().persistent().get(&k).unwrap_or(0);
    if s > 0 {
        env.storage().persistent().extend_ttl(&k, TTL_THRESHOLD, TTL_EXTEND);
    }
    s
}

fn set_shares(env: &Env, who: &Address, amount: i128) {
    let k = DataKey::Shares(who.clone());
    if amount == 0 {
        env.storage().persistent().remove(&k);
    } else {
        env.storage().persistent().set(&k, &amount);
        env.storage().persistent().extend_ttl(&k, TTL_THRESHOLD, TTL_EXTEND);
    }
}

fn total_shares(env: &Env) -> i128 {
    get(env, &DataKey::TotalShares).unwrap_or(0)
}

fn mint(env: &Env, to: &Address, shares: i128) {
    set_shares(env, to, shares_of(env, to) + shares);
    set(env, &DataKey::TotalShares, &(total_shares(env) + shares));
}

fn burn(env: &Env, from: &Address, shares: i128) {
    let have = shares_of(env, from);
    if shares > have {
        fail(env, Error::NotEnoughShares);
    }
    set_shares(env, from, have - shares);
    set(env, &DataKey::TotalShares, &(total_shares(env) - shares));
}

// ---- idle (booked)

fn balance(env: &Env, cfg: &Config) -> i128 {
    TokenClient::new(env, &cfg.asset).balance(&env.current_contract_address())
}

fn idle(env: &Env) -> i128 {
    get(env, &DataKey::Idle).unwrap_or(0)
}

fn add_idle(env: &Env, delta: i128) {
    set(env, &DataKey::Idle, &(idle(env) + delta));
}

/// Let `to` pull `amount` of `token` from this contract one call below our direct call.
fn authorize_transfer(env: &Env, token: &Address, to: &Address, amount: i128) {
    env.authorize_as_current_contract(vec![
        env,
        InvokerContractAuthEntry::Contract(SubContractInvocation {
            context: ContractContext {
                contract: token.clone(),
                fn_name: symbol_short!("transfer"),
                args: (env.current_contract_address(), to.clone(), amount).into_val(env),
            },
            sub_invocations: Vec::new(env),
        }),
    ]);
}

/// True if `got` is below `asked` by more than rounding (0.1%, or DUST units on tiny amounts).
fn too_short(asked: i128, got: i128) -> bool {
    got + DUST < asked && got * BPS < asked * (BPS - MAX_ENTRY_LOSS_BPS)
}

// ---- XOXNO markets

fn xoxno_of(env: &Env, m: &Market) -> XoxnoMarket {
    match &m.kind {
        MarketKind::Xoxno(x) => x.clone(),
        _ => fail(env, Error::KindMismatch),
    }
}

fn key(cfg: &Config, hub_id: u32) -> HubAssetKey {
    HubAssetKey { hub_id, asset: cfg.asset.clone() }
}

/// The vault's live balance in one XOXNO market (0 if the account is gone, None if XOXNO
/// cannot be read).
fn xoxno_live(env: &Env, cfg: &Config, m: &Market, x: &XoxnoMarket) -> Option<i128> {
    if m.account_id == 0 {
        return Some(0);
    }
    let c = ControllerClient::new(env, &cfg.controller);
    match c.try_account_exists(&m.account_id) {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => return Some(0),
        _ => return None,
    }
    match c.try_get_collateral_amount(&m.account_id, &key(cfg, x.hub_id)) {
        Ok(Ok(v)) if v >= 0 => Some(v),
        _ => None,
    }
}

/// As `xoxno_live`, falling back to the last value seen.
fn xoxno_supplied(env: &Env, cfg: &Config, m: &Market, x: &XoxnoMarket) -> i128 {
    xoxno_live(env, cfg, m, x).unwrap_or(m.last_value)
}

/// Cash in the hub's pool; 0 if it cannot be read.
fn xoxno_cash(env: &Env, cfg: &Config, x: &XoxnoMarket) -> i128 {
    match PoolClient::new(env, &cfg.pool).try_get_reserves(&key(cfg, x.hub_id)) {
        Ok(Ok(v)) if v > 0 => v,
        _ => 0,
    }
}

fn xoxno_supply(env: &Env, cfg: &Config, m: &mut Market, amount: i128, strict: bool) -> bool {
    let x = xoxno_of(env, m);
    let c = ControllerClient::new(env, &cfg.controller);
    let held = match xoxno_live(env, cfg, m, &x) {
        Some(v) => v,
        None if strict => fail(env, Error::NotEnoughLiquidity),
        None => return false,
    };
    if m.account_id != 0 && held == 0 && !c.account_exists(&m.account_id) {
        m.account_id = 0; // XOXNO removes an account after a full exit
    }
    authorize_transfer(env, &cfg.asset, &cfg.pool, amount);
    let me = env.current_contract_address();
    let assets = vec![env, (key(cfg, x.hub_id), amount)];
    let id = if strict {
        c.supply(&me, &m.account_id, &x.spoke_id, &assets)
    } else {
        match c.try_supply(&me, &m.account_id, &x.spoke_id, &assets) {
            Ok(Ok(id)) => id,
            _ => return false,
        }
    };
    m.account_id = id;
    m.last_value = held + amount;
    save_market(env, m);
    add_idle(env, -amount);
    true
}

/// Pull up to `want` from one XOXNO market back to idle. Returns what arrived.
/// Non-strict: a hub that is paused or broken is skipped (0) instead of failing the call.
fn xoxno_withdraw(env: &Env, cfg: &Config, m: &mut Market, want: i128, strict: bool) -> i128 {
    let x = xoxno_of(env, m);
    let have = match xoxno_live(env, cfg, m, &x) {
        Some(v) => v,
        None if strict => fail(env, Error::NotEnoughLiquidity),
        None => return 0,
    };
    let take = want.min(have).min(xoxno_cash(env, cfg, &x));
    if take <= 0 {
        return 0;
    }
    // Always name the amount. 0 meant "everything" in older XOXNO code and is refused by the
    // code live on mainnet since late 2026; the exact balance closes the account in both.
    let whole = take >= have;
    let before = balance(env, cfg);
    let c = ControllerClient::new(env, &cfg.controller);
    let me = env.current_contract_address();
    let what = vec![env, (key(cfg, x.hub_id), take)];
    if strict {
        c.withdraw(&me, &m.account_id, &what, &None);
    } else if !matches!(c.try_withdraw(&me, &m.account_id, &what, &None), Ok(Ok(_))) {
        return 0;
    }
    if whole && !c.account_exists(&m.account_id) {
        m.account_id = 0;
    }
    m.last_value = if whole { 0 } else { have - take };
    save_market(env, m);
    let got = balance(env, cfg) - before;
    add_idle(env, got);
    got
}

// ---- 4626 markets

fn v4626_of(env: &Env, m: &Market) -> (Vault4626Market, Address) {
    match &m.kind {
        MarketKind::Vault4626(v) => (v.clone(), m.inner.clone().unwrap()),
        _ => fail(env, Error::NotA4626Market),
    }
}

fn pending_assets(m: &Market) -> i128 {
    let mut t = 0;
    for r in m.pending.iter() {
        t += r.assets;
    }
    t
}

/// Value of the shares we hold; last seen value if the market cannot be read.
fn shares_value(env: &Env, v: &Vault4626Market, m: &Market) -> i128 {
    if m.shares <= 0 {
        return 0;
    }
    match ProxyClient::new(env, &v.proxy).try_preview_redeem(&m.shares) {
        Ok(Ok(x)) if x >= 0 => x,
        _ => m.last_value,
    }
}

fn share_balance(env: &Env, v: &Vault4626Market, fallback: i128) -> i128 {
    match ShareClient::new(env, &v.share_token).try_balance(&env.current_contract_address()) {
        Ok(Ok(x)) => x,
        _ => fallback,
    }
}

fn v4626_supply(env: &Env, cfg: &Config, m: &mut Market, amount: i128, strict: bool) -> bool {
    let (v, inner) = v4626_of(env, m);
    let me = env.current_contract_address();
    let share = ShareClient::new(env, &v.share_token);
    let before = share.balance(&me);
    authorize_transfer(env, &cfg.asset, &inner, amount);
    let payload = vault4626::deposit(env, &me, amount, 1);
    let c = InnerVaultClient::new(env, &inner);
    if strict {
        c.execute(&payload);
    } else if !matches!(c.try_execute(&payload), Ok(Ok(_))) {
        return false;
    }
    let minted = share.balance(&me) - before;
    let worth = if minted > 0 {
        ProxyClient::new(env, &v.proxy).preview_redeem(&minted)
    } else {
        0
    };
    if minted <= 0 || too_short(amount, worth) {
        fail(env, Error::MarketLoss);
    }
    m.shares += minted;
    m.last_value += worth;
    save_market(env, m);
    add_idle(env, -amount);
    true
}

/// Take up to `want` out of a 4626 market atomically (only what it can pay now).
fn v4626_withdraw(env: &Env, cfg: &Config, m: &mut Market, want: i128, strict: bool) -> i128 {
    if want <= 0 || m.shares <= 0 {
        return 0;
    }
    let (v, inner) = v4626_of(env, m);
    let me = env.current_contract_address();
    let p = ProxyClient::new(env, &v.proxy);
    let (max, value) = match (p.try_max_withdraw(&me), p.try_preview_redeem(&m.shares)) {
        (Ok(Ok(a)), Ok(Ok(b))) => (a, b),
        _ if strict => fail(env, Error::NotEnoughLiquidity),
        _ => return 0,
    };
    let take = want.min(max).min(value);
    if take <= 0 {
        return 0;
    }
    let whole = take >= value;
    let payload = if whole {
        vault4626::atomic_redeem(env, &me, m.shares, value)
    } else {
        vault4626::atomic_withdraw(env, &me, take, m.shares)
    };
    let token = TokenClient::new(env, &cfg.asset);
    let share = ShareClient::new(env, &v.share_token);
    let (before_a, before_s) = (token.balance(&me), share.balance(&me));
    let c = InnerVaultClient::new(env, &inner);
    if strict {
        c.execute(&payload);
    } else if !matches!(c.try_execute(&payload), Ok(Ok(_))) {
        return 0;
    }
    let got = token.balance(&me) - before_a;
    let burned = before_s - share.balance(&me);
    if got < take || burned < 0 || burned > m.shares {
        fail(env, Error::MarketLoss);
    }
    m.shares -= burned;
    m.last_value = if m.shares > 0 { value - got } else { 0 };
    save_market(env, m);
    add_idle(env, got);
    got
}

// ---- DeFindex markets

fn dfx_of(env: &Env, m: &Market) -> Address {
    match &m.kind {
        MarketKind::DeFindex(d) => d.vault.clone(),
        _ => fail(env, Error::KindMismatch),
    }
}

/// What DeFindex would pay for `shares` now (its own withdraw formula, fees locked).
fn dfx_quote(env: &Env, vault: &Address, shares: i128) -> Option<i128> {
    match DeFindexClient::new(env, vault).try_get_asset_amounts_per_shares(&shares) {
        Ok(Ok(v)) => match v.get(0) {
            Some(x) if x >= 0 => Some(x),
            _ => None,
        },
        _ => None,
    }
}

/// Value of the DeFindex shares we hold; last seen value if the market cannot be read.
fn dfx_value(env: &Env, m: &Market) -> i128 {
    if m.shares <= 0 {
        return 0;
    }
    dfx_quote(env, &dfx_of(env, m), m.shares).unwrap_or(m.last_value)
}

fn dfx_supply(env: &Env, cfg: &Config, m: &mut Market, amount: i128, strict: bool) -> bool {
    let vault = dfx_of(env, m);
    let me = env.current_contract_address();
    let c = DeFindexClient::new(env, &vault);
    let before = c.balance(&me);
    authorize_transfer(env, &cfg.asset, &vault, amount);
    let amounts = vec![env, amount];
    if strict {
        c.deposit(&amounts, &amounts, &me, &true);
    } else if !matches!(c.try_deposit(&amounts, &amounts, &me, &true), Ok(Ok(_))) {
        return false;
    }
    let minted = c.balance(&me) - before;
    let worth = if minted > 0 { dfx_quote(env, &vault, minted).unwrap_or(0) } else { 0 };
    if minted <= 0 || too_short(amount, worth) {
        fail(env, Error::MarketLoss);
    }
    m.shares += minted;
    m.last_value += worth;
    save_market(env, m);
    add_idle(env, -amount);
    true
}

/// Burn `burn` DeFindex shares, asking for at least `min_out`. Returns (asset in, shares out),
/// or None if DeFindex refused (non-strict only).
fn dfx_exit(env: &Env, cfg: &Config, vault: &Address, burn: i128, min_out: i128, strict: bool) -> Option<(i128, i128)> {
    let me = env.current_contract_address();
    let c = DeFindexClient::new(env, vault);
    let token = TokenClient::new(env, &cfg.asset);
    let (a0, s0) = (token.balance(&me), c.balance(&me));
    let mins = vec![env, min_out];
    if strict {
        c.withdraw(&burn, &mins, &me);
    } else if !matches!(c.try_withdraw(&burn, &mins, &me), Ok(Ok(_))) {
        return None;
    }
    Some((token.balance(&me) - a0, s0 - c.balance(&me)))
}

/// Take up to `want` out of a DeFindex market. DeFindex pays from its idle cash first and
/// unwinds strategies for the rest; if the unwind fails (e.g. the Blend pool is short), a
/// non-strict call retries with only what DeFindex holds idle. Returns what arrived.
fn dfx_withdraw(env: &Env, cfg: &Config, m: &mut Market, want: i128, strict: bool) -> i128 {
    if want <= 0 || m.shares <= 0 {
        return 0;
    }
    let vault = dfx_of(env, m);
    // Also locks DeFindex's pending fees, so the numbers below are the ones withdraw uses.
    let value = match dfx_quote(env, &vault, m.shares) {
        Some(v) => v,
        None if strict => fail(env, Error::NotEnoughLiquidity),
        None => return 0,
    };
    let take = want.min(value);
    if take <= 0 {
        return 0;
    }
    // ceil(take * shares / value) shares pay at least `take` (DeFindex rounds down).
    let burn = if take >= value {
        m.shares
    } else {
        (mul_div(env, take, m.shares, value) + 1).min(m.shares)
    };
    let mut asked = take;
    let mut res = dfx_exit(env, cfg, &vault, burn, take, strict);
    if res.is_none() {
        // Retry with DeFindex's idle cash only: no strategy is touched.
        let c = DeFindexClient::new(env, &vault);
        if let (Ok(Ok(f)), Ok(Ok(supply))) = (c.try_fetch_total_managed_funds(), c.try_total_supply()) {
            if let Some(a) = f.get(0) {
                if a.total_amount > 0 && supply > 0 {
                    let b = mul_div(env, take.min(a.idle_amount), supply, a.total_amount).min(m.shares);
                    let out = mul_div(env, b, a.total_amount, supply);
                    if b > 0 && out > 0 {
                        asked = out;
                        res = dfx_exit(env, cfg, &vault, b, out, false);
                    }
                }
            }
        }
    }
    let (got, burned) = match res {
        Some(r) => r,
        None => return 0,
    };
    // Strategies may pay a few units under the computed amount (Blend rounds down).
    if burned <= 0 || burned > m.shares || too_short(asked, got) {
        fail(env, Error::MarketLoss);
    }
    m.shares -= burned;
    m.last_value = if m.shares > 0 { (value - got).max(0) } else { 0 };
    save_market(env, m);
    add_idle(env, got);
    got
}

// ---- any market

fn value_of(env: &Env, cfg: &Config, m: &Market) -> i128 {
    match &m.kind {
        MarketKind::Xoxno(x) => xoxno_supplied(env, cfg, m, x),
        MarketKind::Vault4626(v) => shares_value(env, v, m) + pending_assets(m),
        MarketKind::DeFindex(_) => dfx_value(env, m),
    }
}

fn supply_market(env: &Env, cfg: &Config, m: &mut Market, amount: i128, strict: bool) -> bool {
    match m.kind {
        MarketKind::Xoxno(_) => xoxno_supply(env, cfg, m, amount, strict),
        MarketKind::Vault4626(_) => v4626_supply(env, cfg, m, amount, strict),
        MarketKind::DeFindex(_) => dfx_supply(env, cfg, m, amount, strict),
    }
}

fn withdraw_market(env: &Env, cfg: &Config, m: &mut Market, want: i128, strict: bool) -> i128 {
    match m.kind {
        MarketKind::Xoxno(_) => xoxno_withdraw(env, cfg, m, want, strict),
        MarketKind::Vault4626(_) => v4626_withdraw(env, cfg, m, want, strict),
        MarketKind::DeFindex(_) => dfx_withdraw(env, cfg, m, want, strict),
    }
}

/// Cash that belongs to claim `h` once `back` of its shares, worth `worth`, have come back. A
/// refunded claim takes none, so it cannot swallow the payout of the next one.
fn cash_for_claim(h: &WithdrawRequest, back: i128, worth: i128, unbooked: i128) -> i128 {
    if back >= h.shares || worth * BPS >= h.assets * SETTLE_MIN_BPS {
        0
    } else {
        unbooked.max(0).min(h.assets - worth)
    }
}

/// A claim whose payment failed: more than 1% of it came back as shares instead of cash. The
/// margin stops anyone from freezing a market by sending us a few shares.
fn payment_failed(h: &WithdrawRequest, worth: i128) -> bool {
    worth * BPS > h.assets * (BPS - SETTLE_MIN_BPS)
}

/// What cap 0 means besides the number: no pending raise, no place in the supply queue.
fn after_freeze(env: &Env, id: u32) {
    env.storage().instance().remove(&DataKey::PendingCap(id));
    remove_from(env, &DataKey::SupplyQueue, id);
    env.events().publish((symbol_short!("cap"), id), 0i128);
    env.events().publish((symbol_short!("freeze"), id), ());
}

/// Booked idle and markets after closing 4626 requests whose money (or shares) came back.
/// Pure: nothing is written. See docs/ARCHITECTURE.md.
fn synced(env: &Env, cfg: &Config) -> (i128, Map<u32, Market>) {
    let (idle_now, all, _) = synced_with_failures(env, cfg);
    (idle_now, all)
}

/// As `synced`, plus the markets where a payment failed.
fn synced_with_failures(env: &Env, cfg: &Config) -> (i128, Map<u32, Market>, Vec<u32>) {
    let mut failed = Vec::new(env);
    let mut all = markets(env);
    let bal = balance(env, cfg);
    let mut idle_now = idle(env).min(bal);
    let mut unbooked = bal - idle_now;
    let mut open = false;
    for (id, mut m) in all.iter() {
        let v = match &m.kind {
            MarketKind::Vault4626(v) => v.clone(),
            _ => continue,
        };
        let sb = share_balance(env, &v, m.shares);
        if sb < m.shares {
            m.shares = sb; // shares left without us (should not happen); follow reality
        }
        let mut extra = sb - m.shares;
        let mut changed = false;
        while let Some(h) = m.pending.get(0) {
            let use_s = extra.min(h.shares);
            let worth = if use_s > 0 {
                match ProxyClient::new(env, &v.proxy).try_preview_redeem(&use_s) {
                    Ok(Ok(x)) => x,
                    _ => 0,
                }
            } else {
                0
            };
            let use_a = cash_for_claim(&h, use_s, worth, unbooked);
            if (use_a + worth) * BPS < h.assets * SETTLE_MIN_BPS {
                break;
            }
            if payment_failed(&h, worth) {
                m.cap = 0;
                if !failed.contains(id) {
                    failed.push_back(id);
                }
            }
            m.shares += use_s;
            extra -= use_s;
            idle_now += use_a;
            unbooked -= use_a;
            m.pending.remove(0);
            changed = true;
        }
        if m.pending.is_empty() {
            if extra > 0 {
                m.shares += extra; // shares sent to us with nothing pending
                changed = true;
            }
        } else {
            open = true;
        }
        if changed {
            all.set(id, m);
        }
    }
    if !open {
        idle_now += unbooked; // donations / dust, swept in once no claim is open
    }
    (idle_now, all, failed)
}

fn total_of(env: &Env, cfg: &Config, idle_now: i128, all: &Map<u32, Market>) -> i128 {
    let mut total = idle_now;
    for (_, m) in all.iter() {
        total += value_of(env, cfg, &m);
    }
    total
}

fn total_assets_now(env: &Env, cfg: &Config) -> i128 {
    let (i, all) = synced(env, cfg);
    total_of(env, cfg, i, &all)
}

/// Sync booked state, then take the performance fee, paid as newly minted shares to the fee
/// recipient. The fee applies only to what lies above the highest share price so far, so winning
/// back a loss is free. Returns (total_assets, total_shares).
fn accrue(env: &Env, cfg: &Config) -> (i128, i128) {
    let (idle_now, mut all, failed) = synced_with_failures(env, cfg);
    let mut assets = idle_now;
    for (id, mut m) in all.iter() {
        if failed.contains(id) {
            after_freeze(env, id);
        }
        let sv = match &m.kind {
            MarketKind::Vault4626(v) => shares_value(env, v, &m),
            MarketKind::DeFindex(_) => dfx_value(env, &m),
            MarketKind::Xoxno(x) => xoxno_supplied(env, cfg, &m, x),
        };
        assets += sv + pending_assets(&m);
        if sv != m.last_value {
            m.last_value = sv;
            all.set(id, m);
        }
    }
    set(env, &DataKey::Markets, &all);
    set(env, &DataKey::Idle, &idle_now);
    let mut shares = total_shares(env);
    let high = if shares == 0 {
        0 // nobody is invested: start afresh from here
    } else {
        get(env, &DataKey::HighPrice).unwrap_or_else(|| {
            share_price(env, get(env, &DataKey::LastTotalAssets).unwrap_or(0), shares)
        })
    };
    let fee_bps: u32 = get(env, &DataKey::FeeBps).unwrap_or(0);
    if fee_bps > 0 && shares > 0 && share_price(env, assets, shares) > high {
        // what all shares were worth at the high, rounded up
        let at_high = mul_div(env, high, shares + VIRTUAL_SHARES, PRICE_ONE) + 1 - VIRTUAL_ASSETS;
        let fee_assets = (assets - at_high).max(0) * fee_bps as i128 / BPS;
        if fee_assets > 0 {
            let fee_shares = mul_div(
                env,
                fee_assets,
                shares + VIRTUAL_SHARES,
                assets - fee_assets + VIRTUAL_ASSETS,
            );
            if fee_shares > 0 {
                let to: Address = get(env, &DataKey::FeeRecipient).unwrap();
                mint(env, &to, fee_shares);
                shares += fee_shares;
                env.events()
                    .publish((symbol_short!("fee"),), (to, fee_assets, fee_shares));
            }
        }
    }
    set(env, &DataKey::HighPrice, &share_price(env, assets, shares).max(high));
    (assets, shares)
}

/// Spread `amount` of idle funds over the supply queue, respecting caps.
/// Whatever does not fit stays idle (still counted, still withdrawable).
fn supply_by_queue(env: &Env, cfg: &Config, amount: i128) {
    let mut left = amount;
    for id in queue(env, &DataKey::SupplyQueue).iter() {
        if left <= 0 {
            break;
        }
        let mut m = market(env, id);
        let room = m.cap - value_of(env, cfg, &m);
        let amt = left.min(room);
        if amt >= MIN_SUPPLY && supply_market(env, cfg, &mut m, amt, false) {
            left -= amt;
        }
    }
}

/// The most the vault may hold: what its markets' caps add up to.
fn total_cap(env: &Env) -> i128 {
    markets(env).iter().fold(0i128, |t, (_, m)| t.saturating_add(m.cap))
}

/// Brings `need` to idle, pulling from the withdraw queue in order, and returns what can be paid: `need`, or up to DUST units less when
/// a venue rounded down, so that a rounding unit never blocks an exit.
fn ensure_idle(env: &Env, cfg: &Config, need: i128) -> i128 {
    let mut have = idle(env);
    if have >= need {
        return need;
    }
    for id in queue(env, &DataKey::WithdrawQueue).iter() {
        let mut m = market(env, id);
        // +1 covers XOXNO rounding a partial withdrawal down by a unit; DeFindex strategies
        // (Blend) can pay a few units under the computed amount.
        let pad = match m.kind {
            MarketKind::Xoxno(_) => 1,
            MarketKind::DeFindex(_) => 5,
            MarketKind::Vault4626(_) => 0,
        };
        have += withdraw_market(env, cfg, &mut m, need - have + pad, false);
        if have >= need {
            return need;
        }
    }
    if have > 0 && have + DUST >= need {
        return have;
    }
    fail(env, Error::NotEnoughLiquidity);
}

fn remove_from(env: &Env, k: &DataKey, id: u32) {
    let q = queue(env, k);
    let mut out = Vec::new(env);
    for h in q.iter() {
        if h != id {
            out.push_back(h);
        }
    }
    set(env, k, &out);
}

/// One venue, one id. A 4626 share token under two ids would have its balance counted twice, and
/// any venue under two ids would get two caps.
fn only_once(env: &Env, kind: &MarketKind) {
    for (_, m) in markets(env).iter() {
        let same = match (&m.kind, kind) {
            (MarketKind::Vault4626(a), MarketKind::Vault4626(b)) => a.share_token == b.share_token,
            (a, b) => a == b,
        };
        if same {
            fail(env, Error::AlreadyListed);
        }
    }
}

fn apply_cap(env: &Env, cfg: &Config, id: u32, kind: MarketKind, cap: i128) {
    let mut all = markets(env);
    match all.get(id) {
        Some(mut m) => {
            m.cap = cap;
            all.set(id, m);
            set(env, &DataKey::Markets, &all);
            if cap == 0 {
                remove_from(env, &DataKey::SupplyQueue, id);
            } else {
                // Back in use: an old removal must not be usable without a new notice.
                env.storage().instance().remove(&DataKey::PendingRemoval(id));
            }
        }
        None => {
            if all.len() >= MAX_MARKETS {
                fail(env, Error::TooManyMarkets);
            }
            only_once(env, &kind);
            let inner = match &kind {
                MarketKind::Xoxno(x) => {
                    // Reverts if XOXNO has no such market.
                    PoolClient::new(env, &cfg.pool).get_reserves(&key(cfg, x.hub_id));
                    None
                }
                MarketKind::Vault4626(v) => {
                    if ProxyClient::new(env, &v.proxy).asset() != cfg.asset {
                        fail(env, Error::WrongAsset);
                    }
                    Some(ShareClient::new(env, &v.share_token).vault())
                }
                MarketKind::DeFindex(d) => {
                    // Single-asset DeFindex vaults of our asset only.
                    let f = DeFindexClient::new(env, &d.vault).fetch_total_managed_funds();
                    if f.len() != 1 || f.get(0).unwrap().asset != cfg.asset {
                        fail(env, Error::WrongAsset);
                    }
                    None
                }
            };
            all.set(
                id,
                Market {
                    id,
                    kind,
                    cap,
                    account_id: 0,
                    inner,
                    shares: 0,
                    pending: Vec::new(env),
                    last_value: 0,
                },
            );
            set(env, &DataKey::Markets, &all);
            let mut wq = queue(env, &DataKey::WithdrawQueue);
            wq.push_back(id);
            set(env, &DataKey::WithdrawQueue, &wq);
            if cap > 0 {
                let mut sq = queue(env, &DataKey::SupplyQueue);
                sq.push_back(id);
                set(env, &DataKey::SupplyQueue, &sq);
            }
        }
    }
    env.events().publish((symbol_short!("cap"), id), cap);
}

fn apply_fee(env: &Env, fee_bps: u32) {
    accrue(env, &config(env)); // the old fee applies to interest so far
    set(env, &DataKey::FeeBps, &fee_bps);
    env.storage().instance().remove(&DataKey::PendingFee);
    env.events().publish((symbol_short!("fee_set"),), fee_bps);
}

fn check_queue(env: &Env, q: &Vec<u32>) {
    if q.len() > MAX_MARKETS {
        fail(env, Error::BadQueue);
    }
    let all = markets(env);
    let mut seen = Map::<u32, bool>::new(env);
    for h in q.iter() {
        if all.get(h).is_none() || seen.contains_key(h) {
            fail(env, Error::BadQueue);
        }
        seen.set(h, true);
    }
}

// ---------------------------------------------------------------- contract

#[contractimpl]
impl CuratedVault {
    /// `timelock` in seconds. The XOXNO pool address is read from the controller.
    pub fn __constructor(
        env: Env,
        asset: Address,
        controller: Address,
        owner: Address,
        curator: Address,
        allocator: Address,
        guardian: Address,
        fee_recipient: Address,
        timelock: u64,
    ) {
        if timelock > MAX_TIMELOCK {
            fail(&env, Error::TimelockTooLong);
        }
        let pool = ControllerClient::new(&env, &controller).get_pool_address();
        set(&env, &DataKey::Config, &Config { asset, controller, pool });
        set(&env, &DataKey::Roles, &Roles { owner, curator, allocator, guardian });
        set(&env, &DataKey::FeeRecipient, &fee_recipient);
        set(&env, &DataKey::FeeBps, &0u32);
        set(&env, &DataKey::Timelock, &timelock);
        set(&env, &DataKey::Paused, &false);
        set(&env, &DataKey::Idle, &0i128);
        bump(&env);
    }

    // ------------------------------------------------------------ users

    /// Deposit `assets`; get shares. Reverts if fewer than `min_shares`, or with CapExceeded if
    /// the vault would hold more than its market caps add up to (see `max_deposit`).
    pub fn deposit(env: Env, user: Address, assets: i128, min_shares: i128) -> i128 {
        user.require_auth();
        bump(&env);
        if get::<bool>(&env, &DataKey::Paused).unwrap_or(false) {
            fail(&env, Error::Paused);
        }
        if assets <= 0 {
            fail(&env, Error::InvalidAmount);
        }
        let cfg = config(&env);
        let (total_assets, total_shares) = accrue(&env, &cfg);
        if total_assets + assets > total_cap(&env) {
            fail(&env, Error::CapExceeded);
        }
        let shares = to_shares(&env, assets, total_assets, total_shares);
        if shares <= 0 || shares < min_shares {
            fail(&env, Error::Slippage);
        }
        TokenClient::new(&env, &cfg.asset).transfer(&user, &env.current_contract_address(), &assets);
        add_idle(&env, assets);
        mint(&env, &user, shares);
        supply_by_queue(&env, &cfg, assets);
        env.events().publish((symbol_short!("deposit"), user), (assets, shares));
        shares
    }

    /// Burn `shares`; get the asset back. Reverts if less than `min_assets`, or with
    /// NotEnoughLiquidity if idle + what markets can pay right now is short. Never paused.
    pub fn withdraw(env: Env, user: Address, shares: i128, min_assets: i128) -> i128 {
        user.require_auth();
        bump(&env);
        if shares <= 0 {
            fail(&env, Error::InvalidAmount);
        }
        let cfg = config(&env);
        let (total_assets, total_shares) = accrue(&env, &cfg);
        let assets = to_assets(&env, shares, total_assets, total_shares);
        if assets <= 0 || assets < min_assets {
            fail(&env, Error::Slippage);
        }
        burn(&env, &user, shares);
        let paid = ensure_idle(&env, &cfg, assets);
        if paid < min_assets {
            fail(&env, Error::Slippage);
        }
        TokenClient::new(&env, &cfg.asset).transfer(&env.current_contract_address(), &user, &paid);
        add_idle(&env, -paid);
        env.events().publish((symbol_short!("withdraw"), user), (paid, shares));
        paid
    }

    // ------------------------------------------------------------ allocator

    /// Move money between markets: first pull `withdrawals` (market id, amount) to
    /// idle, then put `supplies` (market id, amount) from idle. Caps always apply.
    /// A 4626 market only gives back what it can pay atomically.
    pub fn reallocate(
        env: Env,
        caller: Address,
        withdrawals: Vec<(u32, i128)>,
        supplies: Vec<(u32, i128)>,
    ) {
        only(&env, &caller, &MANAGERS);
        bump(&env);
        let cfg = config(&env);
        accrue(&env, &cfg);
        for (id, amount) in withdrawals.iter() {
            if amount <= 0 {
                fail(&env, Error::InvalidAmount);
            }
            let mut m = market(&env, id);
            withdraw_market(&env, &cfg, &mut m, amount, true);
        }
        for (id, amount) in supplies.iter() {
            if amount <= 0 {
                fail(&env, Error::InvalidAmount);
            }
            let mut m = market(&env, id);
            if value_of(&env, &cfg, &m) + amount > m.cap {
                fail(&env, Error::CapExceeded);
            }
            if idle(&env) < amount {
                fail(&env, Error::NotEnoughIdle);
            }
            supply_market(&env, &cfg, &mut m, amount, true);
        }
        env.events().publish((symbol_short!("realloc"),), (withdrawals, supplies));
    }

    /// Queue a withdrawal of `shares` in a 4626 market (Templar `request_withdraw`).
    /// The shares are escrowed there; the fixed claim keeps counting in total_assets
    /// until it is paid (or refunded) and picked up by `sync`. Returns the claim.
    pub fn request_market_withdraw(env: Env, caller: Address, market_id: u32, shares: i128) -> i128 {
        only(&env, &caller, &MANAGERS);
        bump(&env);
        let cfg = config(&env);
        accrue(&env, &cfg);
        let mut m = market(&env, market_id);
        let (v, inner) = v4626_of(&env, &m);
        if shares <= 0 {
            fail(&env, Error::InvalidAmount);
        }
        if shares > m.shares {
            fail(&env, Error::NotEnoughShares);
        }
        if m.pending.len() >= MAX_PENDING {
            fail(&env, Error::TooManyRequests);
        }
        // Payouts are pushed to us as plain USDC and booked against open requests in
        // `synced`. With requests open on two markets, one market's payout could close
        // the other's claim, so only one 4626 market may have requests open at a time.
        for (id, other) in markets(&env).iter() {
            if id != market_id && !other.pending.is_empty() {
                fail(&env, Error::RequestOpenElsewhere);
            }
        }
        let assets = ProxyClient::new(&env, &v.proxy).preview_redeem(&shares);
        if assets <= 0 {
            fail(&env, Error::InvalidAmount);
        }
        let me = env.current_contract_address();
        let share = ShareClient::new(&env, &v.share_token);
        let before = share.balance(&me);
        authorize_transfer(&env, &v.share_token, &inner, shares);
        // min_assets_out = our number, so Templar's fixed claim is never below what we book.
        InnerVaultClient::new(&env, &inner)
            .execute(&vault4626::request_withdraw(&env, &me, shares, assets));
        if before - share.balance(&me) != shares {
            fail(&env, Error::MarketLoss);
        }
        m.shares -= shares;
        m.last_value = shares_value(&env, &v, &m);
        m.pending.push_back(WithdrawRequest { shares, assets, requested_at: now(&env) });
        save_market(&env, &m);
        env.events()
            .publish((symbol_short!("req_wd"), market_id), (shares, assets));
        assets
    }

    /// Close the oldest request of a 4626 market with whatever came back (USDC not yet
    /// booked, shares refunded), for outcomes `sync` does not close by itself (e.g. a
    /// refund after the market's share price fell more than 1%). All of the claim's shares must be
    /// accounted for, as cash or as shares; only the owner may close a claim that is still short.
    pub fn settle_market_withdraw(env: Env, caller: Address, market_id: u32) {
        only(&env, &caller, &MANAGERS);
        bump(&env);
        let cfg = config(&env);
        accrue(&env, &cfg);
        let mut m = market(&env, market_id);
        let (v, _) = v4626_of(&env, &m);
        let h = m.pending.get(0).unwrap_or_else(|| fail(&env, Error::NothingPending));
        let unbooked = balance(&env, &cfg) - idle(&env);
        let extra = share_balance(&env, &v, m.shares) - m.shares;
        let use_s = extra.max(0).min(h.shares);
        let worth = if use_s > 0 {
            ProxyClient::new(&env, &v.proxy).preview_redeem(&use_s)
        } else {
            0
        };
        let use_a = cash_for_claim(&h, use_s, worth, unbooked);
        // Cash and shares together must cover the claim. Otherwise the rest is still owed, and
        // only the owner may give it up: closing early drops the share price until it is paid.
        let covered = use_a + mul_div(&env, use_s, h.assets, h.shares);
        let short = covered * BPS < h.assets * SETTLE_MIN_BPS;
        if (use_a == 0 && use_s == 0) || (short && caller != roles(&env).owner) {
            fail(&env, Error::NothingArrived);
        }
        m.shares += use_s;
        m.pending.remove(0);
        if payment_failed(&h, worth) {
            m.cap = 0;
            after_freeze(&env, market_id);
        }
        save_market(&env, &m);
        add_idle(&env, use_a);
        env.events()
            .publish((symbol_short!("settle"), market_id), (use_a, use_s, h.assets));
    }

    /// Book what has arrived (paid or refunded 4626 requests, donations) and take the
    /// fee. Anyone may call; every deposit/withdraw/reallocate does it too.
    pub fn sync(env: Env) {
        bump(&env);
        accrue(&env, &config(&env));
    }

    /// Order deposits fill markets in. Only markets with a cap above 0.
    pub fn set_supply_queue(env: Env, caller: Address, q: Vec<u32>) {
        only(&env, &caller, &MANAGERS);
        check_queue(&env, &q);
        let all = markets(&env);
        for h in q.iter() {
            if all.get(h).unwrap().cap == 0 {
                fail(&env, Error::BadQueue);
            }
        }
        set(&env, &DataKey::SupplyQueue, &q);
        env.events().publish((symbol_short!("supply_q"),), q);
    }

    /// Order withdrawals drain markets in. Must list every market once.
    pub fn set_withdraw_queue(env: Env, caller: Address, q: Vec<u32>) {
        only(&env, &caller, &MANAGERS);
        check_queue(&env, &q);
        if q.len() != markets(&env).len() {
            fail(&env, Error::BadQueue);
        }
        set(&env, &DataKey::WithdrawQueue, &q);
        env.events().publish((symbol_short!("wd_queue"),), q);
    }

    // ------------------------------------------------------------ curator

    /// Set a market's cap. Lowering is instant. Raising, or adding a new market
    /// (`kind` says what it is), waits for the timelock and then needs `accept_cap`.
    pub fn submit_cap(env: Env, caller: Address, market_id: u32, kind: MarketKind, cap: i128) {
        only(&env, &caller, &[Role::Curator, Role::Owner]);
        bump(&env);
        if cap < 0 {
            fail(&env, Error::InvalidAmount);
        }
        let cfg = config(&env);
        if let Some(m) = markets(&env).get(market_id) {
            if m.kind != kind {
                fail(&env, Error::KindMismatch);
            }
            if cap <= m.cap {
                env.storage().instance().remove(&DataKey::PendingCap(market_id));
                apply_cap(&env, &cfg, market_id, kind, cap);
                return;
            }
        } else {
            only_once(&env, &kind);
        }
        let tl = timelock(&env);
        if tl == 0 {
            apply_cap(&env, &cfg, market_id, kind, cap);
            return;
        }
        let p = PendingCap { kind, cap, valid_at: now(&env) + tl };
        set(&env, &DataKey::PendingCap(market_id), &p);
        env.events().publish((symbol_short!("pend_cap"), market_id), p);
    }

    /// Anyone can apply a pending cap once its timelock is over.
    pub fn accept_cap(env: Env, market_id: u32) {
        bump(&env);
        let k = DataKey::PendingCap(market_id);
        let p: PendingCap = get(&env, &k).unwrap_or_else(|| fail(&env, Error::NothingPending));
        if now(&env) < p.valid_at {
            fail(&env, Error::TimelockNotOver);
        }
        env.storage().instance().remove(&k);
        apply_cap(&env, &config(&env), market_id, p.kind, p.cap);
    }

    pub fn revoke_cap(env: Env, caller: Address, market_id: u32) {
        only(&env, &caller, &[Role::Guardian, Role::Curator, Role::Owner]);
        env.storage().instance().remove(&DataKey::PendingCap(market_id));
        env.events().publish((symbol_short!("rev_cap"), market_id), ());
    }

    /// Guardian brake: cap 0 now, out of the supply queue, pending cap raise dropped.
    /// Money already in the market stays (and keeps counting) until moved or removed.
    pub fn freeze_market(env: Env, caller: Address, market_id: u32) {
        only(&env, &caller, &[Role::Guardian, Role::Curator, Role::Owner]);
        let m = market(&env, market_id);
        env.storage().instance().remove(&DataKey::PendingCap(market_id));
        apply_cap(&env, &config(&env), market_id, m.kind, 0);
        env.events().publish((symbol_short!("freeze"), market_id), ());
    }

    /// Start the timelock for removing a cap-0 market that still holds funds.
    pub fn submit_market_removal(env: Env, caller: Address, market_id: u32) {
        only(&env, &caller, &[Role::Curator, Role::Owner]);
        if market(&env, market_id).cap != 0 {
            fail(&env, Error::CapNotZero);
        }
        let at = now(&env) + timelock(&env);
        set(&env, &DataKey::PendingRemoval(market_id), &at);
        env.events().publish((symbol_short!("pend_rm"), market_id), at);
    }

    pub fn revoke_market_removal(env: Env, caller: Address, market_id: u32) {
        only(&env, &caller, &[Role::Guardian, Role::Curator, Role::Owner]);
        env.storage().instance().remove(&DataKey::PendingRemoval(market_id));
        env.events().publish((symbol_short!("rev_rm"), market_id), ());
    }

    /// Drop a cap-0 market. If it still holds anything (incl. pending claims) this needs
    /// an elapsed `submit_market_removal`, and what it holds is written off.
    pub fn remove_market(env: Env, caller: Address, market_id: u32) {
        only(&env, &caller, &[Role::Curator, Role::Owner]);
        let cfg = config(&env);
        accrue(&env, &cfg);
        let m = market(&env, market_id);
        if m.cap != 0 {
            fail(&env, Error::MarketNotEmpty);
        }
        let held = value_of(&env, &cfg, &m);
        let rk = DataKey::PendingRemoval(market_id);
        if held != 0 || !m.pending.is_empty() {
            let at: u64 = get(&env, &rk).unwrap_or_else(|| fail(&env, Error::MarketNotEmpty));
            if now(&env) < at {
                fail(&env, Error::TimelockNotOver);
            }
        }
        env.storage().instance().remove(&rk);
        let mut all = markets(&env);
        all.remove(market_id);
        set(&env, &DataKey::Markets, &all);
        remove_from(&env, &DataKey::SupplyQueue, market_id);
        remove_from(&env, &DataKey::WithdrawQueue, market_id);
        env.events().publish((symbol_short!("rm_mkt"), market_id), held);
    }

    // ------------------------------------------------------------ guardian

    /// Pause or resume deposits. Withdrawals stay open either way.
    pub fn set_paused(env: Env, caller: Address, paused: bool) {
        only(&env, &caller, &[Role::Guardian, Role::Owner]);
        set(&env, &DataKey::Paused, &paused);
        env.events().publish((symbol_short!("paused"),), paused);
    }

    // ------------------------------------------------------------ owner

    /// Performance fee in basis points of interest (max 2500 = 25%). Lowering is instant;
    /// raising waits for the timelock and then needs `accept_fee`.
    pub fn set_fee(env: Env, caller: Address, fee_bps: u32) {
        only(&env, &caller, &[Role::Owner]);
        if fee_bps > MAX_FEE_BPS {
            fail(&env, Error::FeeTooHigh);
        }
        let tl = timelock(&env);
        if tl > 0 && fee_bps > get(&env, &DataKey::FeeBps).unwrap_or(0) {
            let p = PendingFee { fee_bps, valid_at: now(&env) + tl };
            set(&env, &DataKey::PendingFee, &p);
            env.events().publish((symbol_short!("pend_fee"),), p);
            return;
        }
        apply_fee(&env, fee_bps);
    }

    /// Anyone can apply a pending fee rise once its timelock is over.
    pub fn accept_fee(env: Env) {
        bump(&env);
        let p: PendingFee = get(&env, &DataKey::PendingFee)
            .unwrap_or_else(|| fail(&env, Error::NothingPending));
        if now(&env) < p.valid_at {
            fail(&env, Error::TimelockNotOver);
        }
        apply_fee(&env, p.fee_bps);
    }

    pub fn revoke_fee(env: Env, caller: Address) {
        only(&env, &caller, &[Role::Guardian, Role::Owner]);
        env.storage().instance().remove(&DataKey::PendingFee);
        env.events().publish((symbol_short!("rev_fee"),), ());
    }

    pub fn set_fee_recipient(env: Env, caller: Address, to: Address) {
        only(&env, &caller, &[Role::Owner]);
        accrue(&env, &config(&env));
        set(&env, &DataKey::FeeRecipient, &to);
        env.events().publish((symbol_short!("fee_to"),), to);
    }

    pub fn set_curator(env: Env, caller: Address, who: Address) {
        only(&env, &caller, &[Role::Owner]);
        let mut r = roles(&env);
        r.curator = who.clone();
        set(&env, &DataKey::Roles, &r);
        env.events().publish((symbol_short!("curator"),), who);
    }

    pub fn set_allocator(env: Env, caller: Address, who: Address) {
        only(&env, &caller, &[Role::Owner]);
        let mut r = roles(&env);
        r.allocator = who.clone();
        set(&env, &DataKey::Roles, &r);
        env.events().publish((symbol_short!("allocator"),), who);
    }

    pub fn set_guardian(env: Env, caller: Address, who: Address) {
        only(&env, &caller, &[Role::Owner]);
        let mut r = roles(&env);
        r.guardian = who.clone();
        set(&env, &DataKey::Roles, &r);
        env.events().publish((symbol_short!("guardian"),), who);
    }

    /// Two-step owner change: the new owner must call `accept_owner`.
    pub fn propose_owner(env: Env, caller: Address, who: Address) {
        only(&env, &caller, &[Role::Owner]);
        set(&env, &DataKey::PendingOwner, &who);
        env.events().publish((symbol_short!("pend_own"),), who);
    }

    pub fn accept_owner(env: Env, who: Address) {
        who.require_auth();
        let p: Address = get(&env, &DataKey::PendingOwner)
            .unwrap_or_else(|| fail(&env, Error::NothingPending));
        if p != who {
            fail(&env, Error::NotAllowed);
        }
        let mut r = roles(&env);
        r.owner = who.clone();
        set(&env, &DataKey::Roles, &r);
        env.storage().instance().remove(&DataKey::PendingOwner);
        env.events().publish((symbol_short!("owner"),), who);
    }

    /// Longer timelock = instant. Shorter = waits for the current timelock.
    pub fn submit_timelock(env: Env, caller: Address, seconds: u64) {
        only(&env, &caller, &[Role::Owner]);
        if seconds > MAX_TIMELOCK {
            fail(&env, Error::TimelockTooLong);
        }
        let cur = timelock(&env);
        if seconds >= cur {
            set(&env, &DataKey::Timelock, &seconds);
            env.storage().instance().remove(&DataKey::PendingTimelock);
            env.events().publish((symbol_short!("timelock"),), seconds);
            return;
        }
        let p = PendingTimelock { seconds, valid_at: now(&env) + cur };
        set(&env, &DataKey::PendingTimelock, &p);
        env.events().publish((symbol_short!("pend_tl"),), p);
    }

    pub fn accept_timelock(env: Env) {
        let p: PendingTimelock = get(&env, &DataKey::PendingTimelock)
            .unwrap_or_else(|| fail(&env, Error::NothingPending));
        if now(&env) < p.valid_at {
            fail(&env, Error::TimelockNotOver);
        }
        set(&env, &DataKey::Timelock, &p.seconds);
        env.storage().instance().remove(&DataKey::PendingTimelock);
        env.events().publish((symbol_short!("timelock"),), p.seconds);
    }

    pub fn revoke_timelock(env: Env, caller: Address) {
        only(&env, &caller, &[Role::Guardian, Role::Owner]);
        env.storage().instance().remove(&DataKey::PendingTimelock);
        env.events().publish((symbol_short!("rev_tl"),), ());
    }

    /// Code upgrades also wait for the timelock, so depositors can leave first.
    pub fn submit_upgrade(env: Env, caller: Address, wasm_hash: BytesN<32>) {
        only(&env, &caller, &[Role::Owner]);
        let p = PendingUpgrade { wasm_hash, valid_at: now(&env) + timelock(&env) };
        set(&env, &DataKey::PendingUpgrade, &p);
        env.events().publish((symbol_short!("pend_upg"),), p);
    }

    pub fn accept_upgrade(env: Env, caller: Address) {
        only(&env, &caller, &[Role::Owner]);
        let p: PendingUpgrade = get(&env, &DataKey::PendingUpgrade)
            .unwrap_or_else(|| fail(&env, Error::NothingPending));
        if now(&env) < p.valid_at {
            fail(&env, Error::TimelockNotOver);
        }
        env.storage().instance().remove(&DataKey::PendingUpgrade);
        env.events().publish((symbol_short!("upgrade"),), p.wasm_hash.clone());
        env.deployer().update_current_contract_wasm(p.wasm_hash);
    }

    pub fn revoke_upgrade(env: Env, caller: Address) {
        only(&env, &caller, &[Role::Guardian, Role::Owner]);
        env.storage().instance().remove(&DataKey::PendingUpgrade);
        env.events().publish((symbol_short!("rev_upg"),), ());
    }

    // ------------------------------------------------------------ upkeep

    /// Keeps the vault and its XOXNO accounts alive (storage rent). Anyone may call.
    /// Also pays the code's rent once it has less than CODE_TTL_THRESHOLD left.
    pub fn renew(env: Env) {
        bump(&env);
        let cfg = config(&env);
        let c = ControllerClient::new(&env, &cfg.controller);
        let me = env.current_contract_address();
        env.deployer().extend_ttl_for_code(me.clone(), CODE_TTL_THRESHOLD, TTL_EXTEND);
        for (_, m) in markets(&env).iter() {
            if matches!(m.kind, MarketKind::Xoxno(_)) && m.account_id != 0 && c.account_exists(&m.account_id) {
                c.renew_account(&me, &m.account_id);
            }
        }
    }

    // ------------------------------------------------------------ views

    pub fn total_assets(env: Env) -> i128 {
        total_assets_now(&env, &config(&env))
    }

    pub fn total_shares(env: Env) -> i128 {
        total_shares(&env)
    }

    pub fn balance(env: Env, user: Address) -> i128 {
        shares_of(&env, &user)
    }

    /// What `user`'s shares are worth in the asset right now.
    pub fn assets_of(env: Env, user: Address) -> i128 {
        let cfg = config(&env);
        to_assets(&env, shares_of(&env, &user), total_assets_now(&env, &cfg), total_shares(&env))
    }

    pub fn preview_deposit(env: Env, assets: i128) -> i128 {
        let cfg = config(&env);
        to_shares(&env, assets, total_assets_now(&env, &cfg), total_shares(&env))
    }

    pub fn preview_withdraw(env: Env, shares: i128) -> i128 {
        let cfg = config(&env);
        to_assets(&env, shares, total_assets_now(&env, &cfg), total_shares(&env))
    }

    /// The largest deposit accepted right now; 0 while deposits are paused.
    pub fn max_deposit(env: Env) -> i128 {
        if get::<bool>(&env, &DataKey::Paused).unwrap_or(false) {
            return 0;
        }
        (total_cap(&env) - total_assets_now(&env, &config(&env))).max(0)
    }

    /// Most that could be paid out right now: idle + what each market can return now.
    pub fn liquidity(env: Env) -> i128 {
        let cfg = config(&env);
        let (mut total, all) = synced(&env, &cfg);
        for (_, m) in all.iter() {
            total += market_liquidity(&env, &cfg, &m);
        }
        total
    }

    pub fn info(env: Env) -> VaultInfo {
        let cfg = config(&env);
        let (idle_now, all) = synced(&env, &cfg);
        VaultInfo {
            asset: cfg.asset.clone(),
            controller: cfg.controller.clone(),
            pool: cfg.pool.clone(),
            roles: roles(&env),
            fee_bps: get(&env, &DataKey::FeeBps).unwrap_or(0),
            fee_recipient: get(&env, &DataKey::FeeRecipient).unwrap(),
            timelock: timelock(&env),
            paused: get(&env, &DataKey::Paused).unwrap_or(false),
            total_assets: total_of(&env, &cfg, idle_now, &all),
            total_shares: total_shares(&env),
            idle: idle_now,
            supply_queue: queue(&env, &DataKey::SupplyQueue),
            withdraw_queue: queue(&env, &DataKey::WithdrawQueue),
        }
    }

    pub fn markets(env: Env) -> Vec<MarketView> {
        let cfg = config(&env);
        let (_, all) = synced(&env, &cfg);
        let pool = PoolClient::new(&env, &cfg.pool);
        let mut out = Vec::new(&env);
        for id in queue(&env, &DataKey::WithdrawQueue).iter() {
            let m = all.get(id).unwrap();
            let (apr, util) = match &m.kind {
                MarketKind::Xoxno(x) => {
                    let k = key(&cfg, x.hub_id);
                    (
                        pool.try_get_deposit_rate(&k).unwrap_or(Ok(0)).unwrap_or(0),
                        pool.try_get_utilisation(&k).unwrap_or(Ok(0)).unwrap_or(0),
                    )
                }
                _ => (0, 0),
            };
            out.push_back(MarketView {
                id,
                kind: m.kind.clone(),
                cap: m.cap,
                account_id: m.account_id,
                supplied: value_of(&env, &cfg, &m),
                liquidity: market_liquidity(&env, &cfg, &m),
                supply_apr_ray: apr,
                utilisation_ray: util,
                shares: m.shares,
                pending_assets: pending_assets(&m),
                pending_requests: m.pending.len(),
            });
        }
        out
    }

    pub fn market(env: Env, market_id: u32) -> Market {
        let cfg = config(&env);
        let (_, all) = synced(&env, &cfg);
        all.get(market_id).unwrap_or_else(|| fail(&env, Error::UnknownMarket))
    }

    /// Open 4626 withdraw requests per market: amount owed and how long it has waited.
    /// This part of total_assets is illiquid until the market pays.
    pub fn receivables(env: Env) -> Vec<ReceivableView> {
        let cfg = config(&env);
        let (_, all) = synced(&env, &cfg);
        let t = now(&env);
        let mut out = Vec::new(&env);
        for (id, m) in all.iter() {
            if let Some(first) = m.pending.get(0) {
                let mut s = 0;
                for r in m.pending.iter() {
                    s += r.shares;
                }
                out.push_back(ReceivableView {
                    market_id: id,
                    pending_assets: pending_assets(&m),
                    pending_shares: s,
                    requests: m.pending.len(),
                    oldest_requested_at: first.requested_at,
                    oldest_age_secs: t.saturating_sub(first.requested_at),
                });
            }
        }
        out
    }

    /// Total owed by open 4626 withdraw requests (illiquid part of total_assets).
    pub fn pending_receivable(env: Env) -> i128 {
        let cfg = config(&env);
        let (_, all) = synced(&env, &cfg);
        let mut t = 0;
        for (_, m) in all.iter() {
            t += pending_assets(&m);
        }
        t
    }

    pub fn pending_cap(env: Env, market_id: u32) -> Option<PendingCap> {
        get(&env, &DataKey::PendingCap(market_id))
    }

    pub fn pending_removal(env: Env, market_id: u32) -> Option<u64> {
        get(&env, &DataKey::PendingRemoval(market_id))
    }

    pub fn pending_fee(env: Env) -> Option<PendingFee> {
        get(&env, &DataKey::PendingFee)
    }

    pub fn pending_timelock(env: Env) -> Option<PendingTimelock> {
        get(&env, &DataKey::PendingTimelock)
    }

    pub fn pending_upgrade(env: Env) -> Option<PendingUpgrade> {
        get(&env, &DataKey::PendingUpgrade)
    }
}

/// What one market can pay the vault right now.
fn market_liquidity(env: &Env, cfg: &Config, m: &Market) -> i128 {
    match &m.kind {
        MarketKind::Xoxno(x) => xoxno_supplied(env, cfg, m, x).min(xoxno_cash(env, cfg, x)),
        MarketKind::Vault4626(v) => {
            match ProxyClient::new(env, &v.proxy).try_max_withdraw(&env.current_contract_address()) {
                Ok(Ok(x)) => x.min(shares_value(env, v, m)).max(0),
                _ => 0,
            }
        }
        // DeFindex has no max_withdraw. Its idle cash is certain; the rest depends on its
        // strategies being able to unwind (for Blend: the pool's free cash). Shown as the
        // full value (upper bound); exits that fail are skipped, see dfx_withdraw.
        MarketKind::DeFindex(_) => dfx_value(env, m),
    }
}
