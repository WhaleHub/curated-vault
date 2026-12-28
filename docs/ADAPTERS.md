# How the vault uses each adapter

Each adapter in `vault/src/` re-declares the part of a venue's public on-chain interface that the
WhaleHub curated vault calls. No third-party source code is included. Templar and DeFindex
are GPL-3.0; the adapters only call them.

## Where each call in the technical documentation lives

The SCF #46 technical documentation ("Market adapters" and "Templar integration in depth")
names the calls the vault makes. Each one is declared here. The vault entry points named
in its roles table (`submit_cap`, `freeze_market`, `reallocate`, `request_market_withdraw`,
`receivables` and the rest) are in `vault/src/lib.rs`.

| Technical documentation | Code |
| --- | --- |
| Templar deposit: `execute` deposit payload (tag 0) | `vault4626::deposit` |
| Templar queued request: `execute` request_withdraw (tag 1), `min_assets_out = preview_redeem(shares)` | `vault4626::request_withdraw` |
| Templar instant exit: `execute` atomic_withdraw / atomic_redeem (tags 6, 7) | `vault4626::atomic_withdraw`, `vault4626::atomic_redeem` |
| Templar reads: `preview_redeem`, `max_withdraw`, `asset` on the ERC-4626 proxy | `vault4626::Proxy4626` |
| Templar vault address and escrowed share balance | `vault4626::ShareToken` (`vault()`, `balance`) |
| DeFindex deposit: `deposit(…, invest = true)` | `defindex::DeFindexVault::deposit` |
| DeFindex value: `get_asset_amounts_per_shares`, net of locked fees | `defindex::DeFindexVault::get_asset_amounts_per_shares` |
| DeFindex idle cash read before pulling from a strategy | `defindex::DeFindexVault::fetch_total_managed_funds` (`idle_amount`) |
| DeFindex withdraw | `defindex::DeFindexVault::withdraw` |
| XOXNO: supply USDC to the hub, supplied balance, withdraw | `xoxno::Controller` (`supply`, `get_collateral_amount`, `withdraw`) |
| XOXNO: cash, rate and utilisation | `xoxno::Pool` |

## XOXNO Lending

One market is one asset (USDC) inside one XOXNO hub, an isolated lending pool
(`HubAssetKey { hub_id, asset }`). The vault holds one XOXNO account per market.

- **Supply:** `controller.supply(vault, account_id, spoke_id, [(hub_asset, amount)])`. An
  `account_id` of 0 opens a new account owned by the vault; the returned id is stored.
  `USDC.transfer(vault -> pool)` one level down is pre-authorized with
  `authorize_as_current_contract`.
- **Valuation:** `get_collateral_amount(account_id, hub_asset)`.
- **Withdraw:** `controller.withdraw(vault, account_id, [(hub_asset, amount)], to = vault)`.
  The adapter always names the exact amount and never sends 0: older XOXNO code read 0 as "the
  whole position", and the code on mainnet since late 2026 refuses it.
  An account that is emptied is closed by XOXNO; the vault opens a new one on the next supply.
- **Liquidity:** `pool.get_reserves(hub_asset)` (supplied minus borrowed) caps what can be
  taken out at once. `get_deposit_rate` and `get_utilisation` feed the allocator.
- **Keep-alive:** `renew_account` extends the account's storage TTL.

## Templar and other ERC-4626 vaults

**How the vault talks to a Templar vault (checked against mainnet, see below).** Reads go
through the ERC-4626 proxy (`preview_redeem`, `max_withdraw`, `asset`). Writes call the
Templar vault's own `execute(payload)` (the proxy is a thin wrapper around it; the vault
address comes from `share_token.vault()` when the market is added). Calling `execute`
directly makes the vault the direct invoker, so its `require_auth` passes with no signature,
and only the token move one level down needs `authorize_as_current_contract`:
USDC `transfer(vault -> templar_vault, amount)` on deposit, share `transfer(vault ->
templar_vault, shares)` on a withdraw request. Payloads are encoded in the vault
(`vault/src/vault4626.rs`) in the same byte format the proxy uses. Results are measured from token
balance changes, never from Templar receipts.

### Templar (ERC-4626) interface, verified on mainnet 2026-11-03 (1.1.0) and re-checked 2026-11-26 (1.3.0-rc.1, same interface)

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
that can pay part and refund the rest in shares. In 1.3.0-rc.1 a claim is paid in full or not at
all (checked on a mainnet fork on 2026-12-25).

## DeFindex

### Verified interface (source + mainnet)

Sources: paltalabs/defindex at commit `a0fcabf` (2026-07-01), files in `apps/contracts/vault/src/`: `lib.rs`,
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
