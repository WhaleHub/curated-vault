//! The small slice of XOXNO Lending the vault calls.
//!
//! Re-declares the public on-chain interface of XOXNO Lending (controller and pool
//! entry points, and the types they take) so the vault can call it. Only names and
//! field layouts matter on the wire. No XOXNO source code is included in this repo.

use soroban_sdk::{contractclient, contracttype, Address, Env, Vec};

/// One market = one asset inside one XOXNO hub (an isolated liquidity pool).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HubAssetKey {
    pub hub_id: u32,
    pub asset: Address,
}

#[contractclient(name = "ControllerClient")]
pub trait Controller {
    /// `account_id` 0 opens a new account owned by `caller`; returns the id.
    fn supply(
        env: Env,
        caller: Address,
        account_id: u64,
        spoke_id: u32,
        assets: Vec<(HubAssetKey, i128)>,
    ) -> u64;

    /// DANGER: never send 0. Older code reads it as the WHOLE position, newer code refuses it.
    fn withdraw(
        env: Env,
        caller: Address,
        account_id: u64,
        withdrawals: Vec<(HubAssetKey, i128)>,
        to: Option<Address>,
    ) -> Vec<i128>;

    fn renew_account(env: Env, caller: Address, account_id: u64);
    fn account_exists(env: Env, account_id: u64) -> bool;
    fn get_collateral_amount(env: Env, account_id: u64, hub_asset: HubAssetKey) -> i128;
    fn get_pool_address(env: Env) -> Address;
}

#[contractclient(name = "PoolClient")]
pub trait Pool {
    /// Cash the pool holds right now (supplied minus borrowed).
    fn get_reserves(env: Env, hub_asset: HubAssetKey) -> i128;
    /// Supply APR as a RAY (1e27 = 100%).
    fn get_deposit_rate(env: Env, hub_asset: HubAssetKey) -> i128;
    /// Borrowed / supplied as a RAY.
    fn get_utilisation(env: Env, hub_asset: HubAssetKey) -> i128;
}
