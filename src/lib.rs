#![no_std]
#![allow(deprecated)]
#![allow(unused)] // public draft: bodies are todo!() // env.events().publish is fine for our event volume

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
//!
//! DRAFT: this file publishes the vault's types, storage layout, errors and full public
//! interface. Function bodies are `todo!()` in this public draft; the implementation is
//! released here as tagged deliverables (see the README).

mod defindex;
mod vault4626;
mod xoxno;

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
// A 4626 / DeFindex deposit must return shares worth at least 99.9% of what went in,
// and a DeFindex exit must pay at least 99.9% of what it was asked for.
const MAX_ENTRY_LOSS_BPS: i128 = 10;
// A pending request closes by itself once 99% of its claim has come back.
const SETTLE_MIN_BPS: i128 = 9_900;

const DAY_LEDGERS: u32 = 17_280;
const TTL_THRESHOLD: u32 = 30 * DAY_LEDGERS;
const TTL_EXTEND: u32 = 120 * DAY_LEDGERS;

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
    /// 4626 / DeFindex: last value of `shares` seen; used if the market cannot be read.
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
    LastTotalAssets,
    PendingCap(u32),
    PendingTimelock,
    PendingUpgrade,
    Shares(Address),
    /// Asset the vault holds and has booked (unbooked arrivals are not in here).
    Idle,
    /// Market removal (write-off) allowed from this time.
    PendingRemoval(u32),
}

#[contract]
pub struct CuratedVault;

// ---------------------------------------------------------------- contract (draft)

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
        todo!()
    }

    // ------------------------------------------------------------ users

    /// Deposit `assets`; get shares. Reverts if fewer than `min_shares`.
    pub fn deposit(env: Env, user: Address, assets: i128, min_shares: i128) -> i128 {
        todo!()
    }

    /// Burn `shares`; get the asset back. Reverts if less than `min_assets`, or with
    /// NotEnoughLiquidity if idle + what markets can pay right now is short. Never paused.
    pub fn withdraw(env: Env, user: Address, shares: i128, min_assets: i128) -> i128 {
        todo!()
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
        todo!()
    }

    /// Queue a withdrawal of `shares` in a 4626 market (Templar `request_withdraw`).
    /// The shares are escrowed there; the fixed claim keeps counting in total_assets
    /// until it is paid (or refunded) and picked up by `sync`. Returns the claim.
    pub fn request_market_withdraw(env: Env, caller: Address, market_id: u32, shares: i128) -> i128 {
        todo!()
    }

    /// Close the oldest request of a 4626 market with whatever came back (USDC not yet
    /// booked, shares refunded), for outcomes `sync` does not close by itself (e.g. a
    /// refund after the market's share price fell more than 1%). Something must have arrived.
    pub fn settle_market_withdraw(env: Env, caller: Address, market_id: u32) {
        todo!()
    }

    /// Book what has arrived (paid or refunded 4626 requests, donations) and take the
    /// fee. Anyone may call; every deposit/withdraw/reallocate does it too.
    pub fn sync(env: Env) {
        todo!()
    }

    /// Order deposits fill markets in. Only markets with a cap above 0.
    pub fn set_supply_queue(env: Env, caller: Address, q: Vec<u32>) {
        todo!()
    }

    /// Order withdrawals drain markets in. Must list every market once.
    pub fn set_withdraw_queue(env: Env, caller: Address, q: Vec<u32>) {
        todo!()
    }

    // ------------------------------------------------------------ curator

    /// Set a market's cap. Lowering is instant. Raising, or adding a new market
    /// (`kind` says what it is), waits for the timelock and then needs `accept_cap`.
    pub fn submit_cap(env: Env, caller: Address, market_id: u32, kind: MarketKind, cap: i128) {
        todo!()
    }

    /// Anyone can apply a pending cap once its timelock is over.
    pub fn accept_cap(env: Env, market_id: u32) {
        todo!()
    }

    pub fn revoke_cap(env: Env, caller: Address, market_id: u32) {
        todo!()
    }

    /// Guardian brake: cap 0 now, out of the supply queue, pending cap raise dropped.
    /// Money already in the market stays (and keeps counting) until moved or removed.
    pub fn freeze_market(env: Env, caller: Address, market_id: u32) {
        todo!()
    }

    /// Start the timelock for removing a cap-0 market that still holds funds.
    pub fn submit_market_removal(env: Env, caller: Address, market_id: u32) {
        todo!()
    }

    pub fn revoke_market_removal(env: Env, caller: Address, market_id: u32) {
        todo!()
    }

    /// Drop a cap-0 market. If it still holds anything (incl. pending claims) this needs
    /// an elapsed `submit_market_removal`, and what it holds is written off.
    pub fn remove_market(env: Env, caller: Address, market_id: u32) {
        todo!()
    }

    // ------------------------------------------------------------ guardian

    /// Pause or resume deposits. Withdrawals stay open either way.
    pub fn set_paused(env: Env, caller: Address, paused: bool) {
        todo!()
    }

    // ------------------------------------------------------------ owner

    /// Performance fee in basis points of interest (max 2500 = 25%).
    pub fn set_fee(env: Env, caller: Address, fee_bps: u32) {
        todo!()
    }

    pub fn set_fee_recipient(env: Env, caller: Address, to: Address) {
        todo!()
    }

    pub fn set_curator(env: Env, caller: Address, who: Address) {
        todo!()
    }

    pub fn set_allocator(env: Env, caller: Address, who: Address) {
        todo!()
    }

    pub fn set_guardian(env: Env, caller: Address, who: Address) {
        todo!()
    }

    /// Two-step owner change: the new owner must call `accept_owner`.
    pub fn propose_owner(env: Env, caller: Address, who: Address) {
        todo!()
    }

    pub fn accept_owner(env: Env, who: Address) {
        todo!()
    }

    /// Longer timelock = instant. Shorter = waits for the current timelock.
    pub fn submit_timelock(env: Env, caller: Address, seconds: u64) {
        todo!()
    }

    pub fn accept_timelock(env: Env) {
        todo!()
    }

    pub fn revoke_timelock(env: Env, caller: Address) {
        todo!()
    }

    /// Code upgrades also wait for the timelock, so depositors can leave first.
    pub fn submit_upgrade(env: Env, caller: Address, wasm_hash: BytesN<32>) {
        todo!()
    }

    pub fn accept_upgrade(env: Env, caller: Address) {
        todo!()
    }

    pub fn revoke_upgrade(env: Env, caller: Address) {
        todo!()
    }

    // ------------------------------------------------------------ upkeep

    /// Keeps the vault and its XOXNO accounts alive (storage rent). Anyone may call.
    pub fn renew(env: Env) {
        todo!()
    }

    // ------------------------------------------------------------ views

    pub fn total_assets(env: Env) -> i128 {
        todo!()
    }

    pub fn total_shares(env: Env) -> i128 {
        todo!()
    }

    pub fn balance(env: Env, user: Address) -> i128 {
        todo!()
    }

    /// What `user`'s shares are worth in the asset right now.
    pub fn assets_of(env: Env, user: Address) -> i128 {
        todo!()
    }

    pub fn preview_deposit(env: Env, assets: i128) -> i128 {
        todo!()
    }

    pub fn preview_withdraw(env: Env, shares: i128) -> i128 {
        todo!()
    }

    /// Most that could be paid out right now: idle + what each market can return now.
    pub fn liquidity(env: Env) -> i128 {
        todo!()
    }

    pub fn info(env: Env) -> VaultInfo {
        todo!()
    }

    pub fn markets(env: Env) -> Vec<MarketView> {
        todo!()
    }

    pub fn market(env: Env, market_id: u32) -> Market {
        todo!()
    }

    /// Open 4626 withdraw requests per market: amount owed and how long it has waited.
    /// This part of total_assets is illiquid until the market pays.
    pub fn receivables(env: Env) -> Vec<ReceivableView> {
        todo!()
    }

    /// Total owed by open 4626 withdraw requests (illiquid part of total_assets).
    pub fn pending_receivable(env: Env) -> i128 {
        todo!()
    }

    pub fn pending_cap(env: Env, market_id: u32) -> Option<PendingCap> {
        todo!()
    }

    pub fn pending_removal(env: Env, market_id: u32) -> Option<u64> {
        todo!()
    }

    pub fn pending_timelock(env: Env) -> Option<PendingTimelock> {
        todo!()
    }

    pub fn pending_upgrade(env: Env) -> Option<PendingUpgrade> {
        todo!()
    }
}
