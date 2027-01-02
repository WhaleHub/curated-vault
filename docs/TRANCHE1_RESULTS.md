# Tranche 1 results

Three builds appear below. `21a10281…4927c7` is the build of 22 December 2026, live on mainnet.
`a9423a7b…b4e6` (27 December) added the automatic freeze after a failed payment. `782bea11…dae0` is the build in
this release, live on testnet; it adds the fixes of the internal review of 28 December. Unless a section says
otherwise, results are from the first build. The fork and launch runs were repeated on the other two.

Still running: the two-week unattended testnet run (D2) started on 28 December 2026 at 19:21 UTC and ends
on 11 January 2027. Its log will be published here.

## Test suite (D4)
- 78 unit tests and 4 property tests. They cover 95.8% of contract lines; CI fails below 90%.
- Property tests run random sequences of deposits, exits, interest, losses, borrowing, venue outages,
  reallocations, queued withdrawals, refunds, freezes, donations and fee changes. After every action the
  shares must add up, claims must not exceed assets, and booked cash must exist. At the end every holder
  must be able to leave.
- Two more check that nothing that adds risk happens before its timelock is over, and that the fee is only taken
  above the highest share price so far. With the old faults put back on purpose, the tests fail.
- The role matrix calls each role-guarded entry point as every role, as a stranger, and without a
  signature. A second test fails if a new guarded entry point is missing from the matrix.

## Defects found and fixed before mainnet
| Defect | Effect | Found by |
| --- | --- | --- |
| Full XOXNO exit sent amount 0 | XOXNO's current mainnet code refuses it, so a hub could not be emptied | mainnet fork |
| An elapsed market removal survived reopening the market | Curator could write off a market with no notice | review |
| A refunded Templar claim took the next claim's cash | The next claim stayed open | property test |
| A paused hub blocked withdrawals payable elsewhere | Withdrawals refused | review |
| An unreadable hub blocked the whole vault | Vault unusable | review |
| Fee rises skipped the timelock | No notice for depositors | review |
| A few units of room under a cap made deposits revert | Deposits refused | review |
| Strategy rounding blocked very small exits | Withdrawals refused | review |
| One rounding unit blocked an exit in the ledger of the deposit | Withdrawal refused | fork |
| Any user call could be charged the code's rent | About 100 XLM charged to one depositor | testnet upgrade |
| Deposits above the caps were accepted and left idle | Vault could hold more than its limit | launch rehearsal |

## Internal review of 28 December 2026
We read the contract against the design spec and a Soroban security checklist, checked every formula's units, and
extended the property tests. This was our own review, not an audit. Each finding had a failing test first.

| Finding | Effect | Fix |
| --- | --- | --- |
| The allocator could close a claim of any size once 1 unit of USDC had arrived | Share price fell until the real payout, and new depositors shared in it | Cash and returned shares must cover 99% of the claim; only the owner may accept less |
| One venue could be listed under two ids, after the timelock | A 4626 position was counted twice | `AlreadyListed` (#26) |
| A failed payment kept a waiting cap raise if the cap was already 0 | The market could reopen without fresh notice | The failure itself drops the raise |
| 15 role actions left no event | Harder to monitor | Events added |

The first three need a Templar market or a second listing; the mainnet vault has neither.

Known limit: if a claim under about 0.0001 USDC is part-paid, one unit of rounding is over 1% and only the owner can
close it.

One rule changed: the performance fee now applies only above the highest share price so far. Before, winning back
a loss was charged too.

The upgrade itself was rehearsed on a copy of the live testnet vault: total assets, shares and fee shares stayed the
same, and the first sync on the new code charged nothing twice.

## DeFindex and XOXNO on the mainnet fork
`fork/` runs the release wasm against live mainnet state read over RPC. Nothing is signed or sent.
Raw results: `docs/fork-run.jsonl` (ledger 66133170 for Meru; the others within the same minute).

| Venue | Smallest deposit supplied | Most value lost to rounding | Deposit | Full exit |
| --- | --- | --- | --- | --- |
| DeFindex Meru | 0.001 USDC | 1 unit | 20M instructions | 17M |
| DeFindex Hana | 0.001 USDC | 1 unit | 20M | 17M |
| DeFindex Rozo | 0.001 USDC | 1 unit | 20M | 17M |
| XOXNO hub 1 | 0.001 USDC | 1 unit | 16M | 16M |

One unit is 0.0000001 USDC. All three DeFindex vaults held no idle cash, so every exit above is the
expensive path that unwinds the Blend strategy.

Limits of this evidence:
- All three DeFindex vaults use the same Blend strategy (`CDB2WMKQ…VZSAP`). Listing more than one adds no
  diversification.
- The fork mocks signatures. Authorization with real signatures is shown by the testnet transactions below.
- The harness does not check the network's per-transaction limits.

## Launch rehearsal
`cargo +stable run --manifest-path fork/Cargo.toml -- launch launch` runs the steps
of the launch on the fork: seed, handover to the multisig, the old owner losing its rights, a
cap rise waiting for the timelock, filling the caps, a refused deposit above them, and a full exit with
DeFindex frozen.

## Testnet
- The older testnet vault was upgraded in place three times through its timelock. Total assets and shares
  did not change across the first upgrade. It then ran the first build (accept tx `c70370d5…4e83c7`). An early
  accept was refused.
- The third XOXNO hub was added on testnet (tx `cd78566e…7f2bc2`).
- On 22 December the money flows could not be sent (they were on 25 December, see below). Testnet quoted about 58,000 XLM for any
  call that touches DeFindex, because rent there costs about 184 times mainnet's and that code is due for renewal.
- The same flows ran on a copy of the live testnet state instead (`FORK=testnet … live live-testnet`):
  deposit, allocation across three XOXNO hubs, Templar and DeFindex, a hub emptied and reopened, and two
  queued Templar claims paid by Templar's mainnet code. Total assets did not move when claims were queued or paid.

## Meru Earn USDC (2 January 2027)
DeFindex vault `CB2THYH3SMWJQJUIDTZ6IJU5GJHIIBVBI4SI5NCNBG6BPQJL6UJSWGKE`. The adapter needed no change. Run on
live mainnet state at ledger 66320373, after Blend's Fixed v2.1 pool, which holds nearly all of its money, had stopped
new loans (status 2, 83% of its USDC borrowed). Nothing was signed or sent.

| Check | Result, same on `21a10281…` (mainnet) and `782bea11…` (this release) |
| --- | --- |
| Deposits from 0.0001 to 10,000 USDC | all accepted |
| Exits of 1%, half and everything | paid exactly what was quoted |
| Seven simulated days | value up 0.083%, from borrower interest only |
| Most instructions in one call | 48.7M of 400M allowed |

Below 0.001 USDC a deposit waits as idle cash, as with the other markets. Not tested: a loss in its Gami or Sentora
strategies, or that Blend pool running out of cash. Raw data: [fork-run.jsonl](fork-run.jsonl), label `meru-earn`.

The first mainnet deposit into it, 0.3 USDC on 2 January 2027:
[`26dcfb5d…`](https://stellar.expert/explorer/public/tx/26dcfb5d409b9e3dd81afef3d83e0a806509721699c5a31a58188cb6c752f3f5).

## Templar
### On the mainnet fork (2026-12-25)
`cargo +stable run --manifest-path fork/Cargo.toml -- templar templar` puts XOXNO, DeFindex Meru and
Templar's tBizUSDC-CORE (1.3.0-rc.1, `5b666c75…`) into one vault on live mainnet state. Templar's own roles are
played with mocked signatures.

| Case | Result |
| --- | --- |
| Deposit, at-once exit, one move across all three venues | Total assets move by at most 1 unit |
| Templar has lent its cash out | A user is paid from the other venues |
| Queued claim, no cash at Templar | Payout refused, claim stays on the books |
| Templar recalls cash from Blend and pays | Claim closed in full |
| Payout bounces | Templar returns the shares, the claim closes, total unchanged |
| Templar's price is older than 24 h | It refuses deposits; ours go to the next venue |
| Templar paused | Users are paid elsewhere; new claims are refused until it resumes |
| Templar whitelists others only | **Our money there is stuck until that is lifted.** Users are paid elsewhere |
| Freeze and full exit | Everything comes home |

Largest call: 51M of 400M instructions, 12 of 40 MB memory, 104 of 400 footprint entries.
A loss before a bounced payout and a part-paid claim were added on 27 December, see below.

### Real testnet transactions
Rent on testnet is back to normal (about 2 XLM a call at most), so the flows held up on 22 December were sent.
- `docs/testnet-lineup.json`: one XOXNO hub, DeFindex and Templar as a fresh vault (`scripts/testnet_lineup.py`).
- `docs/testnet-run.json`: the older vault with three XOXNO hubs, Templar and DeFindex (`scripts/testnet_e2e.py`).

### Limits found
- RPC simulation refuses a move that touches too many venues at once (seen: one hub to two others in a vault with
  six markets), although the call would use 60M instructions and 15 MB. Three listed markets are fine. An
  allocator with more must split its moves.
- Simulation can declare slightly too few instructions when somebody used the same XOXNO hub seconds before.
  The network then refuses the transaction (`ResourceLimitExceeded`, 0.02% short). Callers must add headroom:
  the app and the scripts now do.

## A failed payment freezes the market (2026-12-27)
Reading the code against the text of D1 showed a gap: after a bounced payout the claim closed, but the market
stayed open for new deposits until someone froze it. The contract now does it by itself: if more than 1% of a
claim comes back as shares, the cap goes to 0, the market leaves the supply queue and a waiting cap raise is
dropped. The 1% margin stops outsiders from freezing a market by sending us a few shares.

Every D1 payout path was then run on the mainnet fork against Templar's live code (ledger in `docs/fork-run.jsonl`):

| Case | Claim closed | Frozen | Books |
| --- | --- | --- | --- |
| Paid at once, and queued then paid | yes | no | match, plus interest accrued meanwhile |
| Payout bounces | yes, by `sync` | yes | within 1 unit |
| Templar loses money, then the payout bounces | yes, by the allocator | yes | total equals the sum of its parts |
| 60% cash, 40% shares back | yes, by `sync` | yes | within 1 unit |

Limit: Templar 1.3.0-rc.1 never part-pays, so in the last case we played the two transfers ourselves, with
Templar's real share token and price. All DeFindex, XOXNO and launch runs were repeated on this build and passed.
This build is not on mainnet yet; Templar is not listed there.

## One official build (2026-12-27)
The mainnet wasm `21a10281…` was built on a Mac and contains its folder names, so other machines get another
hash. `scripts/build.sh` removes the folder names, and from now on only the file GitHub Actions builds with it
is deployed (Linux x86-64). A Mac build of the same source still differs by a few bytes, so compare on Linux.

### A failed payment on testnet
`scripts/testnet_failed_payout.py` ran the freeze with real transactions on a fresh vault
(`docs/testnet-failed-payout.json`): claim closed, market frozen by the contract, total unchanged, the next
deposit went to XOXNO, the holder left in full. The refund was played by hand with real Templar shares, because
only the USDC issuer can make a real payment bounce.
