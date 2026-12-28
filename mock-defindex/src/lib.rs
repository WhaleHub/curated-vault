#![no_std]
//! Test double for a single-asset DeFindex vault (paltalabs/defindex `apps/contracts/vault`,
//! checked against source commit a0fcabf and the mainnet wasm ae3409a4…, 2026-11-07).
//! Our own code, not DeFindex's (theirs is GPL-3.0). Same function names, argument order,
//! return shapes and error codes as the real vault for everything the curated vault calls.
//!
//! Behaviour copied from DeFindex:
//! - the vault contract is also the share token (`balance`, `total_supply`, `transfer`);
//! - `deposit` pulls `asset.transfer(from -> vault)`; first deposit locks 1000 shares
//!   (MINIMUM_LIQUIDITY) in the vault itself; later shares = supply * amount / total (floor);
//! - `withdraw` pays total * shares / supply (floor), from idle first, then unwinds the
//!   strategy; it checks `min_amounts_out` against the computed amount, not what the strategy
//!   actually paid, and fails as a whole (#142) if the strategy cannot pay;
//! - totals are net of locked performance fees (fee_bps of strategy gains).
//! One "strategy" is modelled as a counter of tokens held here (`invested`).
//! Test knobs (admin): invest / unwind, gain / loss, fee, strategy cash limit, strategy
//! haircut (pays N units less, like Blend rounding), and making reads or writes fail.

use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, panic_with_error, token::TokenClient, vec,
    Address, Env, Vec,
};

const MINIMUM_LIQUIDITY: i128 = 1000;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum ContractError {
    AmountNotAllowed = 110,
    InsufficientBalance = 111,
    WrongAmountsLength = 112,
    InsufficientAmount = 117,
    NoOptimalAmounts = 118,
    AmountOverTotalSupply = 124,
    StrategyWithdrawError = 142,
    StrategyInvestError = 143,
    InsufficientOutputAmount = 160,
    Unauthorized = 130,
}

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
    pub idle_amount: i128,
    pub invested_amount: i128,
    pub strategy_allocations: Vec<StrategyAllocation>,
    pub total_amount: i128,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AssetInvestmentAllocation {
    pub asset: Address,
    pub strategy_allocations: Vec<Option<StrategyAllocation>>,
}

#[contracttype]
#[derive(Clone)]
enum Key {
    Asset,
    Admin,
    Supply,
    Balance(Address),
    Invested,
    LockedFee,
    FeeBps,
    StrategyCash,
    Haircut,
    FailReads,
    FailWrites,
    FailInvest,
}

#[contract]
pub struct MockDeFindex;

fn get<V: soroban_sdk::TryFromVal<Env, soroban_sdk::Val>>(env: &Env, k: &Key) -> Option<V> {
    env.storage().instance().get(k)
}
fn put<V: soroban_sdk::IntoVal<Env, soroban_sdk::Val>>(env: &Env, k: &Key, v: &V) {
    env.storage().instance().set(k, v);
}
fn err(env: &Env, e: ContractError) -> ! {
    panic_with_error!(env, e)
}
fn asset(env: &Env) -> Address {
    get(env, &Key::Asset).unwrap()
}
fn admin(env: &Env) -> Address {
    let a: Address = get(env, &Key::Admin).unwrap();
    a.require_auth();
    a
}
fn n(env: &Env, k: &Key) -> i128 {
    get(env, k).unwrap_or(0)
}
fn token(env: &Env) -> TokenClient<'_> {
    TokenClient::new(env, &asset(env))
}
fn idle(env: &Env) -> i128 {
    token(env).balance(&env.current_contract_address()) - n(env, &Key::Invested)
}
fn invested_net(env: &Env) -> i128 {
    n(env, &Key::Invested) - n(env, &Key::LockedFee)
}
fn total(env: &Env) -> i128 {
    idle(env) + invested_net(env)
}
fn bal(env: &Env, who: &Address) -> i128 {
    env.storage().persistent().get(&Key::Balance(who.clone())).unwrap_or(0)
}
fn set_bal(env: &Env, who: &Address, v: i128) {
    env.storage().persistent().set(&Key::Balance(who.clone()), &v);
}
fn mint(env: &Env, to: &Address, s: i128) {
    set_bal(env, to, bal(env, to) + s);
    put(env, &Key::Supply, &(n(env, &Key::Supply) + s));
}
fn burn(env: &Env, from: &Address, s: i128) {
    let have = bal(env, from);
    if s > have {
        err(env, ContractError::InsufficientBalance);
    }
    set_bal(env, from, have - s);
    put(env, &Key::Supply, &(n(env, &Key::Supply) - s));
}
fn flag(env: &Env, k: &Key) -> bool {
    get::<bool>(env, k).unwrap_or(false)
}
fn reads_ok(env: &Env) {
    if flag(env, &Key::FailReads) {
        err(env, ContractError::Unauthorized);
    }
}
fn writes_ok(env: &Env) {
    if flag(env, &Key::FailWrites) {
        err(env, ContractError::Unauthorized);
    }
}
fn funds(env: &Env) -> CurrentAssetInvestmentAllocation {
    let inv = invested_net(env);
    CurrentAssetInvestmentAllocation {
        asset: asset(env),
        idle_amount: idle(env),
        invested_amount: inv,
        strategy_allocations: vec![
            env,
            StrategyAllocation { amount: inv, paused: false, strategy_address: env.current_contract_address() },
        ],
        total_amount: idle(env) + inv,
    }
}

#[contractimpl]
impl MockDeFindex {
    pub fn __constructor(env: Env, asset: Address, admin: Address) {
        put(&env, &Key::Asset, &asset);
        put(&env, &Key::Admin, &admin);
    }

    // ------------------------------------------------------------ DeFindex interface

    pub fn deposit(
        env: Env,
        amounts_desired: Vec<i128>,
        amounts_min: Vec<i128>,
        from: Address,
        invest: bool,
    ) -> (Vec<i128>, i128, Option<Vec<Option<AssetInvestmentAllocation>>>) {
        from.require_auth();
        writes_ok(&env);
        if amounts_desired.len() != 1 || amounts_min.len() != 1 {
            err(&env, ContractError::WrongAmountsLength);
        }
        let amount = amounts_desired.get(0).unwrap();
        if amount < 0 {
            err(&env, ContractError::AmountNotAllowed);
        }
        if amount < amounts_min.get(0).unwrap() {
            err(&env, ContractError::NoOptimalAmounts);
        }
        let supply = n(&env, &Key::Supply);
        let shares = if supply == 0 { amount } else { supply * amount / total(&env) };
        token(&env).transfer(&from, &env.current_contract_address(), &amount);
        if shares <= 0 {
            err(&env, ContractError::InsufficientAmount);
        }
        if supply == 0 {
            if shares <= MINIMUM_LIQUIDITY {
                err(&env, ContractError::InsufficientAmount);
            }
            mint(&env, &env.current_contract_address(), MINIMUM_LIQUIDITY);
            mint(&env, &from, shares - MINIMUM_LIQUIDITY);
        } else {
            mint(&env, &from, shares);
        }
        let inv = if invest {
            if flag(&env, &Key::FailInvest) {
                err(&env, ContractError::StrategyInvestError);
            }
            put(&env, &Key::Invested, &(n(&env, &Key::Invested) + amount));
            Some(vec![
                &env,
                Some(AssetInvestmentAllocation {
                    asset: asset(&env),
                    strategy_allocations: vec![
                        &env,
                        Some(StrategyAllocation {
                            amount,
                            paused: false,
                            strategy_address: env.current_contract_address(),
                        }),
                    ],
                }),
            ])
        } else {
            None
        };
        (vec![&env, amount], shares, inv)
    }

    pub fn withdraw(env: Env, withdraw_shares: i128, min_amounts_out: Vec<i128>, from: Address) -> Vec<i128> {
        from.require_auth();
        writes_ok(&env);
        if withdraw_shares <= 0 {
            err(&env, ContractError::AmountNotAllowed);
        }
        if min_amounts_out.len() != 1 {
            err(&env, ContractError::WrongAmountsLength);
        }
        let supply = n(&env, &Key::Supply);
        if withdraw_shares > supply {
            err(&env, ContractError::AmountOverTotalSupply);
        }
        let tot = total(&env);
        burn(&env, &from, withdraw_shares);
        let req = tot * withdraw_shares / supply;
        if req < min_amounts_out.get(0).unwrap() {
            err(&env, ContractError::InsufficientOutputAmount);
        }
        let me = env.current_contract_address();
        let i = idle(&env);
        if req >= 0 && i >= req {
            if req > 0 {
                token(&env).transfer(&me, &from, &req);
            }
        } else {
            if i > 0 {
                token(&env).transfer(&me, &from, &i);
            }
            let rest = req - i;
            let cash: Option<i128> = get(&env, &Key::StrategyCash);
            if rest > invested_net(&env) || cash.map_or(false, |c| rest > c) {
                err(&env, ContractError::StrategyWithdrawError);
            }
            if let Some(c) = cash {
                put(&env, &Key::StrategyCash, &(c - rest));
            }
            put(&env, &Key::Invested, &(n(&env, &Key::Invested) - rest));
            let paid = (rest - n(&env, &Key::Haircut)).max(0);
            // the haircut stays here as dust, like a strategy rounding down
            put(&env, &Key::Invested, &(n(&env, &Key::Invested) + (rest - paid)));
            token(&env).transfer(&me, &from, &paid);
        }
        vec![&env, req]
    }

    pub fn get_asset_amounts_per_shares(env: Env, vault_shares: i128) -> Vec<i128> {
        reads_ok(&env);
        let supply = n(&env, &Key::Supply);
        if supply == 0 || vault_shares > supply {
            err(&env, ContractError::AmountOverTotalSupply);
        }
        vec![&env, total(&env) * vault_shares / supply]
    }

    pub fn fetch_total_managed_funds(env: Env) -> Vec<CurrentAssetInvestmentAllocation> {
        reads_ok(&env);
        vec![&env, funds(&env)]
    }

    pub fn get_fees(env: Env) -> (u32, u32) {
        (get(&env, &Key::FeeBps).unwrap_or(0u32), 2000)
    }

    // SEP-41 share token (the parts used here)
    pub fn balance(env: Env, id: Address) -> i128 {
        bal(&env, &id)
    }

    pub fn total_supply(env: Env) -> i128 {
        n(&env, &Key::Supply)
    }

    pub fn transfer(env: Env, from: Address, to: Address, amount: i128) {
        from.require_auth();
        burn(&env, &from, amount);
        mint(&env, &to, amount);
    }

    // ------------------------------------------------------------ test knobs (admin)

    /// Rebalance: move idle into the strategy.
    pub fn invest(env: Env, amount: i128) {
        admin(&env);
        if amount > idle(&env) {
            err(&env, ContractError::InsufficientBalance);
        }
        put(&env, &Key::Invested, &(n(&env, &Key::Invested) + amount));
    }

    /// Rebalance: move strategy funds back to idle.
    pub fn unwind(env: Env, amount: i128) {
        admin(&env);
        put(&env, &Key::Invested, &(n(&env, &Key::Invested) - amount));
    }

    /// Strategy earned `amount` (tokens must already have been sent here); fee_bps of it is locked.
    pub fn gain(env: Env, amount: i128) {
        admin(&env);
        put(&env, &Key::Invested, &(n(&env, &Key::Invested) + amount));
        let fee = amount * get::<u32>(&env, &Key::FeeBps).unwrap_or(0) as i128 / 10_000;
        put(&env, &Key::LockedFee, &(n(&env, &Key::LockedFee) + fee));
    }

    /// Strategy lost `amount` (the tokens are burned).
    pub fn loss(env: Env, amount: i128) {
        admin(&env);
        put(&env, &Key::Invested, &(n(&env, &Key::Invested) - amount));
        token(&env).burn(&env.current_contract_address(), &amount);
    }

    pub fn set_fee(env: Env, bps: u32) {
        admin(&env);
        put(&env, &Key::FeeBps, &bps);
    }

    /// Most the strategy can unwind from now on (None = no limit).
    pub fn set_strategy_cash(env: Env, cash: Option<i128>) {
        admin(&env);
        match cash {
            Some(c) => put(&env, &Key::StrategyCash, &c),
            None => env.storage().instance().remove(&Key::StrategyCash),
        }
    }

    /// The strategy pays this many units less than asked on every unwind.
    pub fn set_haircut(env: Env, units: i128) {
        admin(&env);
        put(&env, &Key::Haircut, &units);
    }

    pub fn set_fail(env: Env, reads: bool, writes: bool, invest: bool) {
        admin(&env);
        put(&env, &Key::FailReads, &reads);
        put(&env, &Key::FailWrites, &writes);
        put(&env, &Key::FailInvest, &invest);
    }

    pub fn idle_amount(env: Env) -> i128 {
        idle(&env)
    }

    pub fn locked_fee(env: Env) -> i128 {
        n(&env, &Key::LockedFee)
    }
}
