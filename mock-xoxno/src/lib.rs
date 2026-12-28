#![no_std]
//! Test double for XOXNO Lending: controller + pool in one contract.
//! Copies the behaviours the vault depends on:
//! - `supply` with account 0 opens an account owned by the caller;
//! - the pool pulls tokens with `transfer(caller -> pool)` under caller auth;
//! - `withdraw` refuses amount 0 and cuts too much to the position, and an emptied account is deleted;
//! - withdrawals fail when the market's cash (supplied - borrowed) is short.

use soroban_sdk::{
    contract, contractimpl, contracttype, panic_with_error, contracterror, token::TokenClient,
    Address, Env, Vec,
};

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HubAssetKey {
    pub hub_id: u32,
    pub asset: Address,
}

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum MockError {
    NoMarket = 1,
    NotOwner = 2,
    NoAccount = 3,
    TooMuch = 4,
    NoCash = 5,
    SupplyCap = 6,
    Down = 7,
}

#[contracttype]
#[derive(Clone)]
enum Key {
    NextId,
    Owner(u64),
    ShortBy,
    Collateral(u64, u32),
    Supplied(u32),
    Borrowed(u32),
    Market(u32),
    Rate(u32),
    Cap(u32),
    Renewals(u64),
    FailReads(u32),
    FailWrites(u32),
}

#[contract]
pub struct MockXoxno;

fn get_i(env: &Env, k: &Key) -> i128 {
    env.storage().persistent().get(k).unwrap_or(0)
}
fn set_i(env: &Env, k: &Key, v: i128) {
    env.storage().persistent().set(k, &v);
}
fn need_market(env: &Env, hub: u32) {
    if !env.storage().persistent().has(&Key::Market(hub)) {
        panic_with_error!(env, MockError::NoMarket);
    }
}
fn up(env: &Env, k: &Key) {
    if env.storage().persistent().get(k).unwrap_or(false) {
        panic_with_error!(env, MockError::Down);
    }
}
fn need_owner(env: &Env, id: u64, caller: &Address) {
    let o: Option<Address> = env.storage().persistent().get(&Key::Owner(id));
    match o {
        None => panic_with_error!(env, MockError::NoAccount),
        Some(o) if o != *caller => panic_with_error!(env, MockError::NotOwner),
        _ => {}
    }
}

#[contractimpl]
impl MockXoxno {
    // ---- test helpers
    pub fn add_market(env: Env, hub_id: u32) {
        env.storage().persistent().set(&Key::Market(hub_id), &true);
    }
    /// Pretend `amount` is borrowed out (reduces cash).
    pub fn set_borrowed(env: Env, hub_id: u32, amount: i128) {
        set_i(&env, &Key::Borrowed(hub_id), amount);
    }
    /// Interest: grows one account's position. The test mints matching tokens.
    pub fn add_interest(env: Env, account_id: u64, hub_id: u32, amount: i128) {
        let k = Key::Collateral(account_id, hub_id);
        set_i(&env, &k, get_i(&env, &k) + amount);
        set_i(&env, &Key::Supplied(hub_id), get_i(&env, &Key::Supplied(hub_id)) + amount);
    }
    /// Pretend XOXNO broke or paused this hub: position reads and/or supply+withdraw revert.
    pub fn set_fail(env: Env, hub_id: u32, reads: bool, writes: bool) {
        env.storage().persistent().set(&Key::FailReads(hub_id), &reads);
        env.storage().persistent().set(&Key::FailWrites(hub_id), &writes);
    }
    pub fn set_rate(env: Env, hub_id: u32, rate: i128) {
        set_i(&env, &Key::Rate(hub_id), rate);
    }
    /// XOXNO-side supply cap (0 = none).
    pub fn set_cap(env: Env, hub_id: u32, cap: i128) {
        set_i(&env, &Key::Cap(hub_id), cap);
    }
    pub fn renewals(env: Env, account_id: u64) -> u32 {
        env.storage().persistent().get(&Key::Renewals(account_id)).unwrap_or(0)
    }

    // ---- controller
    pub fn supply(
        env: Env,
        caller: Address,
        account_id: u64,
        _spoke_id: u32,
        assets: Vec<(HubAssetKey, i128)>,
    ) -> u64 {
        caller.require_auth();
        let id = if account_id == 0 {
            let id: u64 = env.storage().persistent().get(&Key::NextId).unwrap_or(1);
            env.storage().persistent().set(&Key::NextId, &(id + 1));
            env.storage().persistent().set(&Key::Owner(id), &caller);
            id
        } else {
            need_owner(&env, account_id, &caller);
            account_id
        };
        let me = env.current_contract_address();
        for (k, amt) in assets.iter() {
            need_market(&env, k.hub_id);
            up(&env, &Key::FailWrites(k.hub_id));
            let cap = get_i(&env, &Key::Cap(k.hub_id));
            let supplied = get_i(&env, &Key::Supplied(k.hub_id));
            if cap > 0 && supplied + amt > cap {
                panic_with_error!(&env, MockError::SupplyCap);
            }
            TokenClient::new(&env, &k.asset).transfer(&caller, &me, &amt);
            let ck = Key::Collateral(id, k.hub_id);
            set_i(&env, &ck, get_i(&env, &ck) + amt);
            set_i(&env, &Key::Supplied(k.hub_id), supplied + amt);
        }
        id
    }

    /// Pays every withdrawal this many units short (rounding in the venue).
    pub fn set_short_by(env: Env, units: i128) {
        set_i(&env, &Key::ShortBy, units);
    }

    pub fn withdraw(
        env: Env,
        caller: Address,
        account_id: u64,
        withdrawals: Vec<(HubAssetKey, i128)>,
        to: Option<Address>,
    ) -> Vec<i128> {
        caller.require_auth();
        need_owner(&env, account_id, &caller);
        let dest = to.unwrap_or(caller.clone());
        let mut out = Vec::new(&env);
        let mut emptied = true;
        for (k, amt) in withdrawals.iter() {
            up(&env, &Key::FailWrites(k.hub_id));
            let ck = Key::Collateral(account_id, k.hub_id);
            let have = get_i(&env, &ck);
            // As the mainnet code does since late 2026: 0 is refused, too much is cut to the position.
            if amt <= 0 {
                panic_with_error!(&env, MockError::TooMuch);
            }
            let amt = amt.min(have);
            let supplied = get_i(&env, &Key::Supplied(k.hub_id));
            if amt > supplied - get_i(&env, &Key::Borrowed(k.hub_id)) {
                panic_with_error!(&env, MockError::NoCash);
            }
            let pay = amt - get_i(&env, &Key::ShortBy).min(amt);
            TokenClient::new(&env, &k.asset).transfer(&env.current_contract_address(), &dest, &pay);
            set_i(&env, &ck, have - amt);
            set_i(&env, &Key::Supplied(k.hub_id), supplied - amt);
            if have - amt > 0 {
                emptied = false;
            }
            out.push_back(amt);
        }
        if emptied {
            env.storage().persistent().remove(&Key::Owner(account_id));
        }
        out
    }

    pub fn renew_account(env: Env, caller: Address, account_id: u64) {
        caller.require_auth();
        need_owner(&env, account_id, &caller);
        let n = Self::renewals(env.clone(), account_id);
        env.storage().persistent().set(&Key::Renewals(account_id), &(n + 1));
    }

    pub fn account_exists(env: Env, account_id: u64) -> bool {
        env.storage().persistent().has(&Key::Owner(account_id))
    }

    pub fn get_collateral_amount(env: Env, account_id: u64, hub_asset: HubAssetKey) -> i128 {
        up(&env, &Key::FailReads(hub_asset.hub_id));
        get_i(&env, &Key::Collateral(account_id, hub_asset.hub_id))
    }

    pub fn get_pool_address(env: Env) -> Address {
        env.current_contract_address()
    }

    // ---- pool
    pub fn get_reserves(env: Env, hub_asset: HubAssetKey) -> i128 {
        need_market(&env, hub_asset.hub_id);
        up(&env, &Key::FailReads(hub_asset.hub_id));
        get_i(&env, &Key::Supplied(hub_asset.hub_id)) - get_i(&env, &Key::Borrowed(hub_asset.hub_id))
    }

    pub fn get_deposit_rate(env: Env, hub_asset: HubAssetKey) -> i128 {
        get_i(&env, &Key::Rate(hub_asset.hub_id))
    }

    pub fn get_utilisation(env: Env, hub_asset: HubAssetKey) -> i128 {
        let s = get_i(&env, &Key::Supplied(hub_asset.hub_id));
        if s == 0 {
            return 0;
        }
        get_i(&env, &Key::Borrowed(hub_asset.hub_id)) * 1_000_000_000_000_000_000_000_000_000 / s
    }
}
