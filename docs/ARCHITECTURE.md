# Architecture

The WhaleHub curated vault is a single-asset (USDC) vault on Soroban that allocates deposits
across several yield venues ("markets"), in the style of MetaMorpho. Three market kinds are
implemented, each behind a small adapter:

| Kind | Venue | Adapter |
| --- | --- | --- |
| `Xoxno` | XOXNO Lending (isolated hub markets) | `vault/src/xoxno.rs` |
| `Vault4626` | Any ERC-4626 vault on Stellar, e.g. Templar | `vault/src/vault4626.rs` |
| `DeFindex` | Single-asset DeFindex vaults | `vault/src/defindex.rs` |

Adapters are re-declared clients of each venue's public on-chain interface. No third-party
source code is vendored.

## Design (short)

**Markets are id-keyed and typed.** `Market { id, kind, cap, .. }` with
`MarketKind::Xoxno(XoxnoMarket { hub_id, spoke_id })`,
`MarketKind::Vault4626(Vault4626Market { proxy, share_token })` or
`MarketKind::DeFindex(DeFindexMarket { vault })`. The id is chosen by the
curator (u32). Caps, the timelock, supply/withdraw queues, guardian revoke and the 25% fee
cap work as in v1. Adding a market is `submit_cap(id, kind, cap)` then `accept_cap(id)` after
the timelock. The kind of an existing id can never change (`KindMismatch`). A venue
can be listed under one id only (`AlreadyListed`, #26).

**How the vault talks to a Templar vault (checked against mainnet, see below).** Reads go
through the ERC-4626 proxy (`preview_redeem`, `max_withdraw`, `asset`). Writes call the
Templar vault's own `execute(payload)` (the proxy is a thin wrapper around it; the vault
address comes from `share_token.vault()` when the market is added). Calling `execute`
directly makes the vault the direct invoker, so its `require_auth` passes with no signature,
and only the token move one level down needs `authorize_as_current_contract`:
USDC `transfer(vault -> templar_vault, amount)` on deposit, share `transfer(vault ->
templar_vault, shares)` on a withdraw request. Payloads are encoded in the vault
(`vault4626.rs`) in the same byte format the proxy uses. Results are measured from token
balance changes, never from Templar receipts.

**total_assets** = booked idle + XOXNO positions + 4626 shares we hold valued with
`preview_redeem` + fixed claims of pending Templar withdraw requests.
- `preview_redeem` over `convert_to_assets`: by ERC-4626 rules preview_redeem includes exit
  fees and rounds down, so it is never more than what a redeem pays; convert_to_assets is the
  fee-free ideal. For pricing our own shares the lower one is the safe one. (On Templar both
  are the same number today: the proxy's `preview_redeem` returns `convert_to_assets`.)
- If a 4626 read fails, the last value seen is used, so a paused or broken market cannot block
  deposits/withdrawals of the whole vault and cannot drop the share price to 0 for a moment.

**Idle is booked, not read.** The vault keeps its own `idle` number and moves it on every
flow it makes (deposit, withdraw, supply, exit). USDC that shows up without a booking (a
Templar payout, a donation) is "unbooked". This is what lets pending requests be counted
without double counting.

**Pending Templar requests.** `request_market_withdraw(id, shares)` (allocator) escrows shares
with `min_assets_out = preview_redeem(shares)` so Templar's fixed claim is at least what we
record. The request `{shares, assets}` is queued on the market and its `assets` count in
total_assets. Escrowed shares leave our balance; without this the share price would drop.
Resolution happens on every state change (`sync`, also inside deposit/withdraw/reallocate):
for the oldest request, take unbooked USDC (up to `assets`) plus shares that came back (up to
`shares`, valued now); if together they are worth at least 99% of the claim the request is
closed and the USDC/shares are booked. That covers a full payout (Templar pays exactly the
claim), an aborted/failed payout (Templar refunds the escrowed shares) and a partial payout
(part USDC + part shares). A donation cannot fake it cheaply: closing a claim needs 99% of its
value to arrive. Anything that does not reach 99% (e.g. Templar's NAV fell more than 1% before
a refund) is closed by the allocator with `settle_market_withdraw(id)`, which needs all of the
claim's shares accounted for, as cash or as returned shares (99%). Only the owner may close a claim that is
still short. While any request is open, unbooked USDC stays out of total_assets
(conservative); once none are open it is swept in (donations count, as in v1).

**Pending claims are a receivable, and illiquid.** A Templar queued withdrawal is paid
whenever Templar's allocator gets round to it; on mainnet tBizUSDC-CORE requests have taken
38 and 52 days. So `pending_assets` is valued in total_assets at its fixed claim (it is
money owed to the vault), but it is NOT cash: it cannot fund a user withdrawal until it
arrives, and it carries the 4626 market's credit risk until then. Two views expose it:
`receivables()` (per market: amount owed, escrowed shares, number of requests, oldest
request time and age in seconds) and `pending_receivable()` (total). The UI/monitoring should
show the receivable and its age next to "liquidity", and alert when the oldest age grows.

**One market waits at a time.** Payouts arrive as plain USDC with no market attached, so
`request_market_withdraw` refuses (`RequestOpenElsewhere`, #25) while another 4626 market still
has a request open. Otherwise one market's payout could be booked against another's claim.

**User withdrawals** use booked idle, then the withdraw queue, taking only what is liquid now:
XOXNO pool cash, and for a 4626 market `max_withdraw(vault)` (Templar: its idle cash only),
via atomic withdraw/redeem. If that is not enough the call reverts with `NotEnoughLiquidity`
(#6). There is no user-side async queue in v2; the allocator raises idle ahead of time with
`request_market_withdraw`. A market whose exit call fails is skipped, not fatal.

**Guards.**
- Inflation/donation: virtual shares/assets (1e6/1) as v1; donations only raise everyone's
  share price; unbooked USDC is ignored while requests are open.
- Rounding: our shares round down on deposit and our assets round down on withdraw. 4626
  entries check that the shares received are worth at least 99.9% of what was paid
  (`MarketLoss`, #19), so a broken or manipulated market cannot silently eat a deposit.
- Reentrancy: Soroban forbids re-entering a contract that is already on the call stack, so a
  market cannot call back into the vault during deposit/withdraw.
- Inflated NAV from a 4626 market: the cap limits what can go in (cap counts value plus
  pending claims). The guardian (or curator/owner) can `freeze_market(id)`: cap 0, out of the
  supply queue, any pending cap raise dropped, instantly. The curator can then
  `submit_market_removal(id)`; after the timelock `remove_market(id)` drops the market even if
  it still holds funds (written off, as in MetaMorpho). The guardian can `revoke_market_removal`.
- A market that blocks withdrawals: exits from it are skipped, others still pay; the guardian
  can freeze it and the curator can remove it, as above.

## Rules added before mainnet (December 2026)

- **Deposits stop at the caps.** The vault takes no more than its market caps add up to
  (`CapExceeded`, #9); `max_deposit()` shows the room left. A market with less than 0.001 USDC of room
  counts as full, so a few units under a cap never make a deposit revert.
- **Fee rises wait for the timelock** (`set_fee`, then `accept_fee`); the guardian can cancel one
  with `revoke_fee`. Lowering the fee is instant.
- **A failed Templar payment freezes the market.** If more than 1% of a claim comes back as shares
  instead of cash, the contract sets the cap to 0, takes the market out of the supply queue and drops
  a waiting cap raise. The 1% margin stops outsiders from freezing a market by sending a few shares.
- **A refunded claim takes no cash**, so it cannot use up the payout of the next claim.
- **Reopening a market cancels an old removal**, so a write-off always needs fresh notice.
- **A venue that cannot be read or refuses a call is skipped**; its last value seen is used and
  other venues still pay. Allocator calls that name such a venue fail instead.
- **XOXNO exits always name the exact amount.** XOXNO's current mainnet code refuses amount 0.
- **Rounding never blocks an exit.** If venues pay up to 10 units (0.000001 USDC) short, the user gets
  what arrived, as long as it meets their own `min_assets`.
- **Storage rent for the code is paid by `renew`**, which anyone may call, never by a depositor. It must
  be called well inside 120 days.

## Templar (ERC-4626) interface, verified on mainnet 2026-11-03 (1.1.0) and re-checked 2026-11-26 (1.3.0-rc.1, same interface)

tBizUSDC-CORE: vault `CBH7TKSK…E4XAA` (version 1.1.0 / 63), share token `CCZF6EUI…IQ2GW`,
ERC-4626 proxy `CB6XEPVI…UTGX5`, asset USDC SAC `CCW67TSZ…JMI75`.

Proxy (exact):
```
deposit(operator: Address, assets: i128, receiver: Address) -> Result<i128>          // operator pays + signs
deposit_with_min(operator, assets, receiver, min_shares_out: i128) -> Result<i128>
mint(operator, shares, receiver) -> Result<i128>
atomic_withdraw(operator, assets, receiver, owner, max_shares_burned: i128) -> Result<i128>
atomic_redeem(operator, shares, receiver, owner, min_assets_out: i128) -> Result<i128>
withdraw(operator, assets, receiver, owner) -> Result<u64>      // ASYNC: a queued request, returns request id
redeem(operator, shares, receiver, owner) -> Result<u64>        // ASYNC
request_withdraw(owner, receiver, shares: i128, min_assets_out: i128) -> Result<u64>
execute_withdraw(operator) -> Result<()>                         // Templar allocator/curator only
asset, total_assets, total_supply, balance_of(owner), convert_to_shares, convert_to_assets,
preview_deposit/mint/withdraw/redeem, max_deposit/mint(receiver), max_withdraw/redeem(owner),
decimals, name, symbol, initialize(vault, asset, share), extend_ttl
```
Templar vault: `execute(payload: Bytes) -> Bytes` (the proxy calls this), `proxy_view(owner,
assets, shares)`, `execute_governance`, `version`, `upgrade`, `migrate`.
Share token (SEP-41 + `vault()`, `admin()`, `set_restrictions(caller, mode, accounts)`,
`paused()`); mint/burn are vault-only; transfers check restrictions.

Auth trees seen in simulation (mainnet and a testnet copy of the same wasm):
- deposit: `proxy.deposit` -> `vault.execute(tag 0)` -> `USDC.transfer(op -> vault)`
- request_withdraw: `proxy.request_withdraw` -> `vault.execute(tag 1)` -> `share.transfer(owner -> vault)` (escrow)
- atomic_redeem/withdraw: `proxy.*` -> `vault.execute(tag 7/6)`; shares are burned by the vault, no transfer
- payout: Templar's allocator calls `execute_withdraw`; the vault **pushes** USDC to the
  receiver. If that transfer fails the escrowed shares are refunded. An allocator can also
  abort the active withdrawal, which refunds the shares.

Contract depositors: a simulated mainnet `deposit` with a contract address as operator and
receiver (the XOXNO pool contract, 10 USDC) succeeded and minted shares. Restrictions mode is
"None" per Bizantine's docs; the share token enforces restrictions on transfers only, not on
mint; `max_deposit(contract)` = huge. So a contract vault can deposit today, but Templar
governance/sentinel can switch on a whitelist later (that would block our escrow transfer
for requests and our deposits; atomic exits do not transfer shares).

There is no getter for a pending request. Templar's claim is `convert_to_assets(shares)` at
request time and is paid in full from idle (`idle >= expected`), or via a market recall
that can pay part and refund the rest in shares.

**1.3.0-rc.1 behaviour checked on the mainnet fork, 2026-12-25** (`fork/src/templar_mainnet.rs`):
- a queued claim is paid in full or not at all; the part-paid path above is gone;
- a payout whose transfer fails refunds the shares; our `sync` closes the claim and freezes the market
  (cap 0, out of the supply queue, pending raise dropped) when more than 1% of it came back as shares;
- pausing or adding a whitelist takes effect at once and needs one key (the sentinel). Resuming needs
  governance. While paused, new claims are refused. While we are off a whitelist, neither at-once exits nor
  queued claims work, so our money there is stuck until governance lifts it;
- it refuses deposits when its price is older than 24 h; our supply queue moves on to the next market;
- claims are paid strictly in order of arrival, after a one-hour wait on mainnet.

State on 2026-11-03: total_assets 3,927 USDC, idle 503.9 USDC, external 3,423 USDC,
performance fee 15%, management fee 0, growth-rate cap 10%/yr, paused false.

## DeFindex markets (added 2026-11-07)

`MarketKind::DeFindex(DeFindexMarket { vault })`: a single-asset DeFindex vault
(paltalabs/defindex, `apps/contracts/vault`). Storage change: one new enum variant, the
`Market` struct is reused (`shares` = DeFindex shares held, `last_value`, `inner = None`,
`pending` always empty). Code: `vault/src/defindex.rs` (re-declared client) and the
`dfx_*` functions in `lib.rs`. ABI: only the new variant; no new functions.

### Verified interface (source + mainnet)

Sources: paltalabs/defindex at commit `a0fcabf` (2026-07-01), files `vault/src/lib.rs`,
`deposit.rs`, `funds.rs`, `strategies.rs`, `utils.rs`, `token/`; and `stellar contract info
interface` + simulation of the mainnet Meru USDC vault `CCA2ZJP5…F5HR`, wasm
`ae3409a4090bc087b86b4e9b444d2b8017ccd97b90b069d44d005ab9f8e1468b` (= `defindex_vault` in the
repo's `public/mainnet.contracts.json`; every mainnet USDC vault checked runs it). SDK 22.0.6.

```
deposit(amounts_desired: Vec<i128>, amounts_min: Vec<i128>, from: Address, invest: bool)
    -> Result<(Vec<i128>, i128 /*shares minted*/, Option<Vec<Option<AssetInvestmentAllocation>>>), ContractError>
withdraw(withdraw_shares: i128, min_amounts_out: Vec<i128>, from: Address) -> Result<Vec<i128>, ContractError>
get_asset_amounts_per_shares(vault_shares: i128) -> Result<Vec<i128>, ContractError>
fetch_total_managed_funds() -> Result<Vec<CurrentAssetInvestmentAllocation{asset, idle_amount,
    invested_amount, strategy_allocations: Vec<StrategyAllocation{amount, paused, strategy_address}>,
    total_amount}>, ContractError>
get_assets, get_fees() -> (vault_fee_bps, protocol_rate_bps), report, rescue, pause_strategy,
unpause_strategy, rebalance(caller, Vec<Instruction>), lock_fees, release_fees,
distribute_fees, upgrade(new_wasm_hash), get/set_manager, *_emergency_manager,
*_rebalance_manager, *_fee_receiver
SEP-41 on the same contract: balance, transfer, transfer_from, approve, allowance, burn,
burn_from, total_supply, decimals (7), name ("DeFindex-Vault-…"), symbol
```
The vault address IS the share token. One asset per vault for our use (we refuse a vault
whose `fetch_total_managed_funds` is not exactly one entry of our asset: `WrongAsset`).

Maths (single asset): first deposit mints `amount` shares, 1000 of them (MINIMUM_LIQUIDITY)
locked in the DeFindex vault itself; afterwards `shares = supply * amount / total` (floor).
Withdraw pays `total * shares / supply` (floor). `total = idle + Σ strategy balances − locked
fees`. `get_asset_amounts_per_shares` uses the same formula after locking new fees, so it is
exactly what a withdraw would pay in that ledger.

Fees: no deposit or withdraw fee. A performance fee (`vault_fee` bps of strategy gains, of
which DeFindex takes `protocol_rate`, 20%) is locked on every report and excluded from
`total`, so share prices are already net of it. On Meru the fee is driven by a fee-manager
contract (`CBXBQ7SI…`, config: target APY 5%, fee bounds 1.5%–80% of gains); it read 12.43%
and 12.24% minutes apart on 2026-11-07.

### Auth tree

- deposit: WhaleHub vault (user `deposit` via the supply queue, or `reallocate`) → `defindex.deposit` (`from.require_auth()`, we are the
  direct invoker, passes) → `USDC.transfer(whalehub → defindex, amount)` (needs our auth one
  level down: `authorize_as_current_contract`, same helper as XOXNO/Templar) → with
  `invest = true`, DeFindex invests per its current strategy ratios with its own auth
  (`invest_in_strategy` authorizes `USDC.transfer(defindex → strategy)` itself).
- withdraw: `defindex.withdraw` (`from.require_auth()`, direct, passes) → burns our shares
  (no auth) → `USDC.transfer(defindex → us)` for the idle part and/or
  `strategy.withdraw(amount, defindex, to = us)`: strategies pay us directly. No extra auth.
- Contract depositors work: simulated mainnet `deposit` into Meru with `from` = a contract
  (the Blend pool `CAJJZ…`, 10 USDC, invest = true) minted 9.1975881 shares and invested into
  the Blend strategy. On testnet the same mainnet wasm accepted our vault's deposits and
  withdrawals (txs in [TESTNET.md](TESTNET.md)). DeFindex has no whitelist and no deposit cap.

### How the vault uses it

- **Supply**: `deposit([amount], [amount], me, invest = true)`; minted = share balance delta;
  the 99.9% `MarketLoss` entry check uses `get_asset_amounts_per_shares(minted)`. A failing
  DeFindex deposit (paused strategy, strategy error) is skipped in the supply queue and is an
  error in `reallocate` (strict), as for the other kinds.
- **Valuation** = `get_asset_amounts_per_shares(our shares)[0]`, i.e. what a withdraw would pay
  now, net of DeFindex's locked fees, rounded down. Chosen over
  `fetch_total_managed_funds` (`lock_fees = false`), which can include gains whose fee is not
  locked yet and so be slightly higher than what we could actually take out. If the read
  fails, the last value seen is used (as for 4626).
- **Withdraw** (user queue or allocator): asks for `take = min(want, value)`, burning
  `ceil(take * shares / value)` shares (all shares when `take = value`), with
  `min_amounts_out = [take]`. DeFindex pays from idle first and unwinds strategies for the
  rest. If that call fails (a strategy cannot pay, e.g. Blend pool short of cash) a
  non-strict exit retries once with only DeFindex's idle cash
  (`burn = floor(min(take, idle) * supply / total)`), so nothing touches a strategy. Still
  failing → the market is skipped. What arrived is measured from balances; DeFindex checks
  `min_amounts_out` against its computed amount, not what strategies paid, and the Blend
  strategy rounds down by a few units, so we accept ≥ 99.9% of what we asked (`MarketLoss`
  below that) and `ensure_idle` asks DeFindex for 5 units extra.
- **Liquidity** (`markets().liquidity`, `liquidity()`): DeFindex has no `max_withdraw`. We show
  the full value as an upper bound. The certain part is DeFindex's idle cash; the rest
  depends on its strategies (for Blend, the pool's free cash; Blend Fixed had ~12.05M USDC
  cash on 2026-11-07). The fallback above is what makes this safe in practice.
- **No async path**: DeFindex withdrawals are synchronous; `request_market_withdraw` refuses a
  DeFindex market (`NotA4626Market`). Caps, freeze, timelocked removal and write-off work as
  for the other kinds.

