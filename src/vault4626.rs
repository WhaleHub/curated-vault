//! The slice of an ERC-4626 style vault (Templar framework on Stellar) the vault calls.
//!
//! Signatures checked against mainnet tBizUSDC-CORE (proxy CB6XEPVI…, vault CBH7TKSK…,
//! share token CCZF6EUI…) with `stellar contract info interface` on 2026-11-03.
//! Templar code is GPL-3.0; we only call it and re-declare what we need here.
//!
//! Reads go to the proxy. Writes go to the Templar vault's `execute(payload)`, which is what
//! the proxy itself calls. Calling it directly makes this contract the direct invoker, so
//! Templar's `require_auth()` on us passes without a signature.

use soroban_sdk::{contractclient, Address, Bytes, Env};

#[contractclient(name = "ProxyClient")]
pub trait Proxy4626 {
    fn asset(env: Env) -> Address;
    /// Assets `shares` would redeem for now (rounded down, after any exit fee).
    fn preview_redeem(env: Env, shares: i128) -> i128;
    /// What `owner` can take out atomically now (Templar: limited by its idle cash).
    fn max_withdraw(env: Env, owner: Address) -> i128;
}

#[contractclient(name = "ShareClient")]
pub trait ShareToken {
    fn balance(env: Env, id: Address) -> i128;
    /// The vault contract that mints/burns this share and holds the assets.
    fn vault(env: Env) -> Address;
}

#[contractclient(name = "InnerVaultClient")]
pub trait InnerVault {
    fn execute(env: Env, payload: Bytes) -> Bytes;
}

// Command tags of the Templar wire format (shared-types `VaultCommand::encode`).
const TAG_DEPOSIT: u8 = 0;
const TAG_REQUEST_WITHDRAW: u8 = 1;
const TAG_ATOMIC_WITHDRAW: u8 = 6;
const TAG_ATOMIC_REDEEM: u8 = 7;

fn push_addr(env: &Env, out: &mut Bytes, a: &Address) {
    // strkey text, u32 little-endian length first
    let s = a.to_string().to_bytes();
    out.extend_from_array(&s.len().to_le_bytes());
    out.append(&s);
    let _ = env;
}

fn push_i128(out: &mut Bytes, v: i128) {
    out.extend_from_array(&v.to_le_bytes());
}

fn start(env: &Env, tag: u8) -> Bytes {
    let mut b = Bytes::new(env);
    b.push_back(tag);
    b
}

/// DepositWithMin { owner, receiver, assets, min_shares_out }
pub fn deposit(env: &Env, me: &Address, assets: i128, min_shares_out: i128) -> Bytes {
    let mut b = start(env, TAG_DEPOSIT);
    push_addr(env, &mut b, me);
    push_addr(env, &mut b, me);
    push_i128(&mut b, assets);
    push_i128(&mut b, min_shares_out);
    b
}

/// RequestWithdraw { owner, receiver, shares, min_assets_out }
pub fn request_withdraw(env: &Env, me: &Address, shares: i128, min_assets_out: i128) -> Bytes {
    let mut b = start(env, TAG_REQUEST_WITHDRAW);
    push_addr(env, &mut b, me);
    push_addr(env, &mut b, me);
    push_i128(&mut b, shares);
    push_i128(&mut b, min_assets_out);
    b
}

/// AtomicWithdraw { owner, receiver, operator, assets, max_shares_burned }
pub fn atomic_withdraw(env: &Env, me: &Address, assets: i128, max_shares_burned: i128) -> Bytes {
    let mut b = start(env, TAG_ATOMIC_WITHDRAW);
    push_addr(env, &mut b, me);
    push_addr(env, &mut b, me);
    push_addr(env, &mut b, me);
    push_i128(&mut b, assets);
    push_i128(&mut b, max_shares_burned);
    b
}

/// AtomicRedeem { owner, receiver, operator, shares, min_assets_out }
pub fn atomic_redeem(env: &Env, me: &Address, shares: i128, min_assets_out: i128) -> Bytes {
    let mut b = start(env, TAG_ATOMIC_REDEEM);
    push_addr(env, &mut b, me);
    push_addr(env, &mut b, me);
    push_addr(env, &mut b, me);
    push_i128(&mut b, shares);
    push_i128(&mut b, min_assets_out);
    b
}
