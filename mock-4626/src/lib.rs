#![no_std]
//! Test double for an ERC-4626 style vault on Stellar, shaped like the Templar framework
//! (checked against mainnet tBizUSDC-CORE, 2026-11-03). One contract plays all three
//! Templar parts: the ERC-4626 proxy (same function names and argument order), the share
//! token (`balance`, `transfer`, `vault`) and the vault itself (`execute(payload)` with the
//! same byte format). Our own code, not Templar's (theirs is GPL-3.0).
//!
//! Behaviour copied from Templar:
//! - deposit pulls the asset from the operator (`transfer(operator -> vault)`);
//! - atomic withdraw/redeem pays only from idle cash (the asset balance held here);
//! - `request_withdraw` escrows shares and fixes the claim at `convert_to_assets` now;
//!   `execute_withdraw` (allocator only) pays the oldest request in full after the
//!   cooldown, or fails; `abort_head` refunds the escrowed shares;
//! - virtual shares 1e6 / virtual assets 1.
//! Test knobs (admin): NAV up/down (`set_external`), lend idle out / repay, whitelist,
//! cooldown, and making reads or writes fail.

use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, panic_with_error, token::TokenClient,
    Address, Bytes, Env, Vec,
};

const VS: i128 = 1_000_000;
const VA: i128 = 1;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum MockError {
    InvalidInput = 3,
    VaultError = 4,
    InsufficientIdle = 12,
    NotAllowed = 1,
    Slippage = 5,
    NotReady = 6,
    Empty = 7,
    Broken = 8,
    BadPayload = 9,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Request {
    pub id: u64,
    pub owner: Address,
    pub receiver: Address,
    pub shares: i128,
    pub expected: i128,
    pub at: u64,
}

#[contracttype]
#[derive(Clone)]
enum Key {
    Asset,
    Admin,
    Cooldown,
    External,
    Total,
    Shares(Address),
    Queue,
    NextId,
    Whitelist,
    FailReads,
    FailWrites,
}

#[contract]
pub struct MockVault4626;

fn inst<V: soroban_sdk::TryFromVal<Env, soroban_sdk::Val>>(env: &Env, k: &Key) -> Option<V> {
    env.storage().instance().get(k)
}
fn put<V: soroban_sdk::IntoVal<Env, soroban_sdk::Val>>(env: &Env, k: &Key, v: &V) {
    env.storage().instance().set(k, v);
}
fn err(env: &Env, e: MockError) -> ! {
    panic_with_error!(env, e)
}
fn asset(env: &Env) -> Address {
    inst(env, &Key::Asset).unwrap()
}
fn admin(env: &Env) -> Address {
    inst(env, &Key::Admin).unwrap()
}
fn idle(env: &Env) -> i128 {
    TokenClient::new(env, &asset(env)).balance(&env.current_contract_address())
}
fn external(env: &Env) -> i128 {
    inst(env, &Key::External).unwrap_or(0)
}
fn total_assets(env: &Env) -> i128 {
    idle(env) + external(env)
}
fn total_shares(env: &Env) -> i128 {
    inst(env, &Key::Total).unwrap_or(0)
}
fn shares_of(env: &Env, who: &Address) -> i128 {
    env.storage().persistent().get(&Key::Shares(who.clone())).unwrap_or(0)
}
fn set_shares(env: &Env, who: &Address, v: i128) {
    env.storage().persistent().set(&Key::Shares(who.clone()), &v);
}
fn mint(env: &Env, to: &Address, s: i128) {
    set_shares(env, to, shares_of(env, to) + s);
    put(env, &Key::Total, &(total_shares(env) + s));
}
fn burn(env: &Env, from: &Address, s: i128) {
    let have = shares_of(env, from);
    if s > have {
        err(env, MockError::InvalidInput);
    }
    set_shares(env, from, have - s);
    put(env, &Key::Total, &(total_shares(env) - s));
}
fn move_shares(env: &Env, from: &Address, to: &Address, s: i128) {
    let have = shares_of(env, from);
    if s < 0 || s > have {
        err(env, MockError::InvalidInput);
    }
    set_shares(env, from, have - s);
    set_shares(env, to, shares_of(env, to) + s);
}
fn to_assets(env: &Env, s: i128) -> i128 {
    s * (total_assets(env) + VA) / (total_shares(env) + VS)
}
fn to_shares(env: &Env, a: i128) -> i128 {
    a * (total_shares(env) + VS) / (total_assets(env) + VA)
}
fn to_shares_up(env: &Env, a: i128) -> i128 {
    let n = a * (total_shares(env) + VS);
    let d = total_assets(env) + VA;
    (n + d - 1) / d
}
fn reads_ok(env: &Env) {
    if inst::<bool>(env, &Key::FailReads).unwrap_or(false) {
        err(env, MockError::Broken);
    }
}
fn writes_ok(env: &Env) {
    if inst::<bool>(env, &Key::FailWrites).unwrap_or(false) {
        err(env, MockError::Broken);
    }
}
fn allowed(env: &Env, who: &Address) -> bool {
    match inst::<Vec<Address>>(env, &Key::Whitelist) {
        None => true,
        Some(list) => list.contains(who),
    }
}
fn queue(env: &Env) -> Vec<Request> {
    inst(env, &Key::Queue).unwrap_or(Vec::new(env))
}

// ---- core ops (auth already checked)

fn do_deposit(env: &Env, owner: &Address, receiver: &Address, assets: i128, min: i128) -> i128 {
    writes_ok(env);
    if assets <= 0 {
        err(env, MockError::InvalidInput);
    }
    if !allowed(env, owner) || !allowed(env, receiver) {
        err(env, MockError::NotAllowed);
    }
    let s = to_shares(env, assets);
    if s <= 0 || s < min {
        err(env, MockError::Slippage);
    }
    TokenClient::new(env, &asset(env)).transfer(owner, &env.current_contract_address(), &assets);
    mint(env, receiver, s);
    s
}

fn do_atomic_withdraw(env: &Env, owner: &Address, receiver: &Address, assets: i128, max_burn: i128) -> i128 {
    writes_ok(env);
    let s = to_shares_up(env, assets);
    if assets <= 0 || s > max_burn {
        err(env, MockError::Slippage);
    }
    if assets > idle(env) {
        err(env, MockError::InsufficientIdle);
    }
    burn(env, owner, s);
    TokenClient::new(env, &asset(env)).transfer(&env.current_contract_address(), receiver, &assets);
    s
}

fn do_atomic_redeem(env: &Env, owner: &Address, receiver: &Address, shares: i128, min: i128) -> i128 {
    writes_ok(env);
    let a = to_assets(env, shares);
    if shares <= 0 || a < min {
        err(env, MockError::Slippage);
    }
    if a > idle(env) {
        err(env, MockError::InsufficientIdle);
    }
    burn(env, owner, shares);
    TokenClient::new(env, &asset(env)).transfer(&env.current_contract_address(), receiver, &a);
    a
}

fn do_request(env: &Env, owner: &Address, receiver: &Address, shares: i128, min: i128) -> u64 {
    writes_ok(env);
    let expected = to_assets(env, shares);
    if shares <= 0 || expected < min || expected <= 0 {
        err(env, MockError::Slippage);
    }
    move_shares(env, owner, &env.current_contract_address(), shares); // escrow
    let id: u64 = inst(env, &Key::NextId).unwrap_or(1);
    put(env, &Key::NextId, &(id + 1));
    let mut q = queue(env);
    q.push_back(Request {
        id,
        owner: owner.clone(),
        receiver: receiver.clone(),
        shares,
        expected,
        at: env.ledger().timestamp(),
    });
    put(env, &Key::Queue, &q);
    id
}

// ---- payload parsing (Templar wire format)

struct Rd {
    b: Bytes,
    i: u32,
}
impl Rd {
    fn take(&mut self, env: &Env, n: u32) -> Bytes {
        if self.i + n > self.b.len() {
            err(env, MockError::BadPayload);
        }
        let s = self.b.slice(self.i..self.i + n);
        self.i += n;
        s
    }
    fn u8(&mut self, env: &Env) -> u8 {
        self.take(env, 1).get(0).unwrap()
    }
    fn u32(&mut self, env: &Env) -> u32 {
        let mut a = [0u8; 4];
        self.take(env, 4).copy_into_slice(&mut a);
        u32::from_le_bytes(a)
    }
    fn i128(&mut self, env: &Env) -> i128 {
        let mut a = [0u8; 16];
        self.take(env, 16).copy_into_slice(&mut a);
        i128::from_le_bytes(a)
    }
    fn addr(&mut self, env: &Env) -> Address {
        let n = self.u32(env);
        Address::from_string_bytes(&self.take(env, n))
    }
}

#[contractimpl]
impl MockVault4626 {
    pub fn __constructor(env: Env, asset: Address, admin: Address, cooldown_secs: u64) {
        put(&env, &Key::Asset, &asset);
        put(&env, &Key::Admin, &admin);
        put(&env, &Key::Cooldown, &cooldown_secs);
    }

    // ---- Templar vault entry: what the proxy calls
    pub fn execute(env: Env, payload: Bytes) -> Bytes {
        let mut r = Rd { b: payload, i: 0 };
        match r.u8(&env) {
            0 => {
                let (o, rc, a, m) = (r.addr(&env), r.addr(&env), r.i128(&env), r.i128(&env));
                o.require_auth();
                do_deposit(&env, &o, &rc, a, m);
            }
            1 => {
                let (o, rc, s, m) = (r.addr(&env), r.addr(&env), r.i128(&env), r.i128(&env));
                o.require_auth();
                do_request(&env, &o, &rc, s, m);
            }
            6 => {
                let (o, rc, op) = (r.addr(&env), r.addr(&env), r.addr(&env));
                let (a, m) = (r.i128(&env), r.i128(&env));
                op.require_auth();
                if op != o {
                    err(&env, MockError::NotAllowed);
                }
                do_atomic_withdraw(&env, &o, &rc, a, m);
            }
            7 => {
                let (o, rc, op) = (r.addr(&env), r.addr(&env), r.addr(&env));
                let (s, m) = (r.i128(&env), r.i128(&env));
                op.require_auth();
                if op != o {
                    err(&env, MockError::NotAllowed);
                }
                do_atomic_redeem(&env, &o, &rc, s, m);
            }
            _ => err(&env, MockError::BadPayload),
        }
        Bytes::new(&env)
    }

    // ---- ERC-4626 proxy surface (same names / argument order as Templar's proxy)
    pub fn deposit(env: Env, operator: Address, assets: i128, receiver: Address) -> i128 {
        operator.require_auth();
        do_deposit(&env, &operator, &receiver, assets, 0)
    }
    pub fn atomic_withdraw(env: Env, operator: Address, assets: i128, receiver: Address, owner: Address, max_shares_burned: i128) -> i128 {
        operator.require_auth();
        if operator != owner {
            err(&env, MockError::NotAllowed);
        }
        do_atomic_withdraw(&env, &owner, &receiver, assets, max_shares_burned)
    }
    pub fn atomic_redeem(env: Env, operator: Address, shares: i128, receiver: Address, owner: Address, min_assets_out: i128) -> i128 {
        operator.require_auth();
        if operator != owner {
            err(&env, MockError::NotAllowed);
        }
        do_atomic_redeem(&env, &owner, &receiver, shares, min_assets_out)
    }
    pub fn request_withdraw(env: Env, owner: Address, receiver: Address, shares: i128, min_assets_out: i128) -> u64 {
        owner.require_auth();
        do_request(&env, &owner, &receiver, shares, min_assets_out)
    }
    /// Allocator only: pay the oldest request in full (pushed to its receiver) once it
    /// cooled down and idle covers it. No partial payout.
    pub fn execute_withdraw(env: Env, operator: Address) {
        operator.require_auth();
        if operator != admin(&env) {
            err(&env, MockError::NotAllowed);
        }
        let mut q = queue(&env);
        let h = q.get(0).unwrap_or_else(|| err(&env, MockError::Empty));
        let cd: u64 = inst(&env, &Key::Cooldown).unwrap_or(0);
        if env.ledger().timestamp() < h.at + cd {
            err(&env, MockError::NotReady);
        }
        if idle(&env) < h.expected {
            err(&env, MockError::InsufficientIdle);
        }
        burn(&env, &env.current_contract_address(), h.shares);
        TokenClient::new(&env, &asset(&env)).transfer(&env.current_contract_address(), &h.receiver, &h.expected);
        q.remove(0);
        put(&env, &Key::Queue, &q);
    }
    /// Allocator: drop the oldest request and give the escrowed shares back.
    /// Test only: pays `bps` of the oldest claim in cash and gives the other shares back.
    pub fn part_pay_head(env: Env, bps: i128) {
        let mut q = queue(&env);
        let h = q.get(0).unwrap_or_else(|| err(&env, MockError::Empty));
        let (me, sold) = (env.current_contract_address(), h.shares * bps / 10_000);
        burn(&env, &me, sold);
        move_shares(&env, &me, &h.owner, h.shares - sold);
        TokenClient::new(&env, &asset(&env)).transfer(&me, &h.receiver, &(h.expected * bps / 10_000));
        q.remove(0);
        put(&env, &Key::Queue, &q);
    }
    pub fn abort_head(env: Env, operator: Address) {
        operator.require_auth();
        if operator != admin(&env) {
            err(&env, MockError::NotAllowed);
        }
        let mut q = queue(&env);
        let h = q.get(0).unwrap_or_else(|| err(&env, MockError::Empty));
        move_shares(&env, &env.current_contract_address(), &h.owner, h.shares);
        q.remove(0);
        put(&env, &Key::Queue, &q);
    }

    pub fn asset(env: Env) -> Address {
        asset(&env)
    }
    pub fn total_assets(env: Env) -> i128 {
        total_assets(&env)
    }
    pub fn total_supply(env: Env) -> i128 {
        total_shares(&env)
    }
    pub fn balance_of(env: Env, owner: Address) -> i128 {
        shares_of(&env, &owner)
    }
    pub fn convert_to_shares(env: Env, assets: i128) -> i128 {
        reads_ok(&env);
        to_shares(&env, assets)
    }
    pub fn convert_to_assets(env: Env, shares: i128) -> i128 {
        reads_ok(&env);
        to_assets(&env, shares)
    }
    pub fn preview_deposit(env: Env, assets: i128) -> i128 {
        reads_ok(&env);
        to_shares(&env, assets)
    }
    pub fn preview_withdraw(env: Env, assets: i128) -> i128 {
        reads_ok(&env);
        to_shares_up(&env, assets)
    }
    pub fn preview_redeem(env: Env, shares: i128) -> i128 {
        reads_ok(&env);
        to_assets(&env, shares)
    }
    pub fn max_deposit(env: Env, receiver: Address) -> i128 {
        if allowed(&env, &receiver) { i128::MAX / 2 } else { 0 }
    }
    pub fn max_withdraw(env: Env, owner: Address) -> i128 {
        reads_ok(&env);
        to_assets(&env, shares_of(&env, &owner)).min(idle(&env))
    }
    pub fn max_redeem(env: Env, owner: Address) -> i128 {
        reads_ok(&env);
        shares_of(&env, &owner).min(to_shares(&env, idle(&env)))
    }
    pub fn decimals(_env: Env) -> u32 {
        7
    }

    // ---- share token surface
    pub fn balance(env: Env, id: Address) -> i128 {
        shares_of(&env, &id)
    }
    pub fn transfer(env: Env, from: Address, to: Address, amount: i128) {
        from.require_auth();
        if !allowed(&env, &from) || !allowed(&env, &to) {
            err(&env, MockError::NotAllowed);
        }
        move_shares(&env, &from, &to, amount);
    }
    /// The vault behind the share token: this contract.
    pub fn vault(env: Env) -> Address {
        env.current_contract_address()
    }

    // ---- views for tests
    pub fn queue(env: Env) -> Vec<Request> {
        queue(&env)
    }
    pub fn admin(env: Env) -> Address {
        admin(&env)
    }
    pub fn idle_assets(env: Env) -> i128 {
        idle(&env)
    }

    // ---- test knobs (admin)
    /// Assets deployed elsewhere (not liquid). Raising it = interest, lowering it = loss.
    pub fn set_external(env: Env, amount: i128) {
        admin(&env).require_auth();
        put(&env, &Key::External, &amount);
    }
    /// Move idle cash out to the admin (as if lent to a market); NAV unchanged.
    pub fn lend(env: Env, amount: i128) {
        let a = admin(&env);
        a.require_auth();
        TokenClient::new(&env, &asset(&env)).transfer(&env.current_contract_address(), &a, &amount);
        put(&env, &Key::External, &(external(&env) + amount));
    }
    /// Bring cash back from the admin; NAV unchanged.
    pub fn repay(env: Env, amount: i128) {
        let a = admin(&env);
        a.require_auth();
        TokenClient::new(&env, &asset(&env)).transfer(&a, &env.current_contract_address(), &amount);
        put(&env, &Key::External, &(external(&env) - amount));
    }
    /// None = open; Some(list) = only these addresses may deposit / hold transfers.
    pub fn set_whitelist(env: Env, list: Option<Vec<Address>>) {
        admin(&env).require_auth();
        match list {
            Some(l) => put(&env, &Key::Whitelist, &l),
            None => env.storage().instance().remove(&Key::Whitelist),
        }
    }
    pub fn set_cooldown(env: Env, secs: u64) {
        admin(&env).require_auth();
        put(&env, &Key::Cooldown, &secs);
    }
    pub fn set_fail(env: Env, reads: bool, writes: bool) {
        admin(&env).require_auth();
        put(&env, &Key::FailReads, &reads);
        put(&env, &Key::FailWrites, &writes);
    }
}
