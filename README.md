# WhaleHub Curated Vault: market adapters

The WhaleHub curated vault is a USDC vault on Stellar (Soroban) in the style of Morpho
Vaults. A curator approves yield venues ("markets") and sets a cap on each, and an allocator
moves deposits between them within those caps.

This repository publishes:

- **the market adapters**: the code the vault uses to talk to each venue. These are complete.
- **the vault contract as a draft interface** ([`src/lib.rs`](src/lib.rs)): its types, storage
  layout, errors, roles and every public function with its documentation. Function bodies are
  `todo!()`; the implementation is released here with each grant deliverable.

| Venue | Adapter | What it declares |
| --- | --- | --- |
| Templar and other ERC-4626 vaults | [`src/vault4626.rs`](src/vault4626.rs) | Proxy reads (`preview_redeem`, `max_withdraw`, `asset`), share token, and the byte payloads for Templar's `execute`: deposit (tag 0), withdraw request (1), atomic withdraw (6), atomic redeem (7) |
| DeFindex vaults | [`src/defindex.rs`](src/defindex.rs) | `deposit`, `withdraw`, `get_asset_amounts_per_shares`, `fetch_total_managed_funds`, and the share balance |
| XOXNO Lending | [`src/xoxno.rs`](src/xoxno.rs) | Controller `supply` / `withdraw` / account calls, and pool reserves, rate and utilisation |

Each adapter re-declares only the part of the venue's public on-chain interface that the
vault calls. No third-party source code is included.

[docs/ADAPTERS.md](docs/ADAPTERS.md) explains how the vault uses each adapter:
- the call it makes for supply, valuation and withdrawal;
- the authorization tree seen in simulation;
- the mainnet interface each adapter was checked against, with dates.

## Build

You need Rust stable 1.88 or newer with the `wasm32v1-none` target.

```sh
cargo +stable build --release --target wasm32v1-none
```

The draft compiles but cannot be deployed until the function bodies are released.

## Verified against real code

The WhaleHub testnet vault runs these adapters against:
- the real XOXNO testnet deployment;
- copies of the Templar and DeFindex **mainnet** wasm deployed on testnet.

Templar was re-checked after its mainnet upgrade to 1.3.0-rc.1 on 26 Nov 2026.
[docs/TESTNET.md](docs/TESTNET.md) lists every step with its transaction hash.

## Public development commitment (SCF #46)

Every deliverable funded by the SCF #46 grant ships in this repository, or in another public
repository in the WhaleHub GitHub organisation, under Apache-2.0:

- **Tagged releases:** each deliverable (D1 to D14) is released as a tag here with its tests,
  and the tag is linked in that tranche's report.
- **Adapters first:** the production Templar (D1) and DeFindex (D2) adapters and the XOXNO
  multi-market support (D3) are published here as they are built.
- **Audited code goes public:** the vault contract is published here before mainnet launch
  (D13), together with the scope and report of the SCF Audit Bank audit.
- **Launch minimum:** mainnet does not launch until the vault holds at least $3,000 in deposits
  from at least 10 distinct addresses.
- **Templar held at cap 0:** the Templar market stays at cap 0 until the switch-on criteria in
  [Templar cap: when and how it is switched on](#templar-cap-when-and-how-it-is-switched-on) are met and published.
- **Checkable deployment:** the mainnet vault is built from a tagged release, and its wasm hash
  is published so anyone can check it against the deployed contract.

## Status

- **Testnet:** live.
- **Mainnet:** not deployed. It launches with XOXNO only; Templar starts at cap 0.
  Mainnet launch requires at least $3,000 in deposits from at least 10 distinct addresses.
  The Templar cap stays at 0 until the switch-on criteria below are met and published.
- **Audit:** not audited.

## Templar cap: when and how it is switched on

At mainnet launch the Templar market (kind `Vault4626`) is added with cap 0. No deposits are
routed to it while its cap is 0.

**Switch-on criteria:** the Templar route must meet all of the following before any cap above
0 is submitted:

- **Control:** multisig control of the curator, admin and adapter admin roles.
- **Upgrades:** time-locked upgrades, with adapters subject to the 24 hour timelock.
- **Queued payouts:** queued withdrawals paid within 24 hours, measured over 30 days.

Caps rise with the market's TVL and liquidity. Custodial route risk is covered by the threat
model in the SCF #46 technical documentation.

**How the cap is raised (as specified in [`src/lib.rs`](src/lib.rs)):**
1. The curator calls `submit_cap` with the Templar market id and a cap above 0. Raising a cap
   waits for the vault's timelock.
2. Once the timelock has passed, anyone calls `accept_cap` to apply the new cap.
3. Only then does the supply queue include the Templar market, so new deposits can reach it.

**Records:** each switch-on is recorded here with the date, the new cap, the `submit_cap` and
`accept_cap` transaction hashes, and the criteria check it relied on.

**How it is switched off:** the guardian calls `freeze_market`, which sets the cap to 0
immediately. Lowering a cap is instant; the funds already in the market stay until moved or
removed.

## Licence

Apache License 2.0, see [LICENSE](LICENSE).
