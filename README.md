# WhaleHub Curated Vault

The WhaleHub curated vault is a USDC vault on Stellar (Soroban) in the style of Morpho
Vaults. A curator approves yield venues ("markets") and sets a cap on each, and an allocator
moves deposits between them within those caps.

This repository holds the full vault contract, its three market adapters, the test suite, the
design spec and the test results.

| Market kind | Venue | Adapter |
| --- | --- | --- |
| `Vault4626` | Templar and other ERC-4626 vaults | [`vault/src/vault4626.rs`](vault/src/vault4626.rs) |
| `DeFindex` | Single-asset DeFindex vaults | [`vault/src/defindex.rs`](vault/src/defindex.rs) |
| `Xoxno` | XOXNO Lending isolated hub markets | [`vault/src/xoxno.rs`](vault/src/xoxno.rs) |

Each adapter re-declares only the part of the venue's public on-chain interface that the
vault calls. No third-party source code is included.

## Tranche 1 (SCF #46)

**[Tranche 1 report](docs/TRANCHE1_REPORT.md)**: each deliverable with its success criterion, evidence and release.

| Deliverable | Status |
| --- | --- |
| D1 Templar ERC-4626 integration | Complete, release [`d1`](https://github.com/WhaleHub/curated-vault/releases/tag/d1) |
| D2 DeFindex integration | Built and simulated; two-week testnet run ends 11 January 2027. Pre-release [`d2-rc1`](https://github.com/WhaleHub/curated-vault/releases/tag/d2-rc1) |
| D3 XOXNO multi-market support | Complete, release [`d3`](https://github.com/WhaleHub/curated-vault/releases/tag/d3) |
| D4 Vault core hardening | Complete, release [`d4`](https://github.com/WhaleHub/curated-vault/releases/tag/d4) |

## Roles and safety rules

- **Owner**: sets roles, fee and timelock. Ownership changes in two steps.
- **Curator**: adds markets and sets caps. Adding a market or raising a cap waits for the
  timelock; lowering a cap is instant.
- **Allocator**: moves money between allowed markets within their caps, and queues
  withdrawals from ERC-4626 markets ahead of time.
- **Guardian**: cancels anything pending in the timelock, pauses deposits and freezes a market.
- Withdrawals are never paused. The performance fee only applies above the highest share price so far and is
  capped at 25%.
- Upgrades wait for the timelock.
- A failed Templar payment freezes that market by itself.

## Layout

```
vault/            the vault contract, its three adapters, unit and property tests
mock-xoxno/       test double for the XOXNO controller and pool
mock-4626/        test double for an ERC-4626 / Templar vault
mock-defindex/    test double for a DeFindex vault and strategy
fork/             runs the vault against copies of live mainnet or testnet state
scripts/          the reproducible build and the testnet runs
docs/             design spec, adapter notes and test results
```

## Build and test

You need `rustup`; the build also needs the `stellar` CLI 27.0.0.

```sh
cargo +1.91.1 test --locked   # 78 unit tests and 4 property tests
scripts/build.sh              # dist/whalehub_curated_vault.wasm and its SHA-256
```

The official wasm is the one GitHub Actions builds with `scripts/build.sh`. To check its hash,
run the script on Linux x86-64. A Mac build works but differs by a few bytes.

After a build, `fork/` runs that wasm on live mainnet state. It signs and sends nothing:

```sh
cargo +stable run --manifest-path fork/Cargo.toml -- templar templar
```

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

- **Testnet:** live, running the build of the code in this repository.
- **Mainnet:** a capped early deployment has been live since 22 December 2026. It holds at most
  10,000 USDC: up to 8,000 on XOXNO Lending and, since 2 January 2027, up to 2,000 in the DeFindex vault
  "Meru Earn USDC" ([cap accepted](https://stellar.expert/explorer/public/tx/e048ea199be0cf88b2b8da70faea6957d91ac768239ac65d7f305615c4daaa01) after the
  24 hour timelock). New deposits [go to Meru Earn first](https://stellar.expert/explorer/public/tx/0c3be9fe66516a7fac228b2a9f101866e1ecf374ec8bfe08ff3e1e5443abbb70).
  The Blend pool it mostly lends in stopped new loans on 1 January 2027; withdrawals worked when
  [tested on 2 January](docs/TRANCHE1_RESULTS.md#meru-earn-usdc-2-january-2027). The older DeFindex vault, Meru USDC, stays at
  cap 0 and Templar is not listed.
  It runs an earlier build (SHA-256 `21a10281d488faddd3d02f1923c499e4f5eb4bd9df75b7a2bf0d373d8e4927c7`),
  which does not yet have the automatic freeze after a failed Templar payment or the fixes of the
  [28 December review](docs/TRANCHE1_RESULTS.md#internal-review-of-28-december-2026).
- **Early deployment and the commitments above:** it went live before the vault code was published here,
  without an audit, from an untagged build, and without the launch minimum of $3,000 from 10 addresses.
  The mainnet launch (D13) has not happened yet, and the commitments for it stand.
- **Audit:** not audited. Do not deposit funds you cannot afford to lose.

## Templar cap: when and how it is switched on

The Templar market (kind `Vault4626`) is added with cap 0. No deposits are routed to it while
its cap is 0.

**Switch-on criteria:** the Templar route must meet all of the following before any cap above
0 is submitted:

- **Control:** multisig control of the curator, admin and adapter admin roles.
- **Upgrades:** time-locked upgrades, with adapters subject to the 24 hour timelock.
- **Queued payouts:** queued withdrawals paid within 24 hours, measured over 30 days.

Caps rise with the market's TVL and liquidity. Custodial route risk is covered by the threat
model in the SCF #46 technical documentation.

**How the cap is raised (as specified in [`vault/src/lib.rs`](vault/src/lib.rs)):**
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
