//! The slice of a DeFindex vault (paltalabs/defindex, `apps/contracts/vault`) the vault calls.
//!
//! Checked on 2026-11-07 against the source (commit a0fcabf) and the mainnet wasm
//! `ae3409a4…468b` (`stellar contract info interface` of the Meru USDC vault CCA2ZJP5…F5HR).
//! DeFindex code is GPL-3.0; we only call it and re-declare the names and layouts we need.
//!
//! - The DeFindex vault contract is itself the SEP-41 share token (`balance`, `total_supply`).
//! - `deposit` checks `from.require_auth()` (we are the direct invoker: passes) and then calls
//!   `asset.transfer(from -> defindex, amount)` one level below us, so we pre-authorize that
//!   transfer with `authorize_as_current_contract`.
//! - `withdraw` is synchronous: it burns our shares and pays `total * shares / supply` (floor),
//!   from its idle balance first, then by unwinding its strategies (which pay `from` directly).
//!   If a strategy cannot pay, the whole call fails (`StrategyWithdrawError`, #142).
//! - All amounts are net of the vault's locked performance fees; there is no deposit or
//!   withdraw fee.

use soroban_sdk::{contractclient, contracttype, Address, Env, Val, Vec};

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StrategyAllocation {
    pub amount: i128,
    pub paused: bool,
    pub strategy_address: Address,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CurrentAssetInvestmentAllocation {
    pub asset: Address,
    /// Asset the DeFindex vault holds itself (paid first on a withdraw).
    pub idle_amount: i128,
    pub invested_amount: i128,
    pub strategy_allocations: Vec<StrategyAllocation>,
    /// idle + invested, net of locked fees.
    pub total_amount: i128,
}

#[contractclient(name = "DeFindexClient")]
pub trait DeFindexVault {
    /// Returns (amounts taken, shares minted, investments); we only read balances, so `Val`.
    fn deposit(env: Env, amounts_desired: Vec<i128>, amounts_min: Vec<i128>, from: Address, invest: bool) -> Val;
    /// Returns the computed amounts per asset (not what strategies actually paid).
    fn withdraw(env: Env, withdraw_shares: i128, min_amounts_out: Vec<i128>, from: Address) -> Vec<i128>;
    /// `total * shares / supply` per asset after locking new fees: what `withdraw` would pay.
    fn get_asset_amounts_per_shares(env: Env, vault_shares: i128) -> Vec<i128>;
    fn fetch_total_managed_funds(env: Env) -> Vec<CurrentAssetInvestmentAllocation>;
    fn balance(env: Env, id: Address) -> i128;
    fn total_supply(env: Env) -> i128;
}
