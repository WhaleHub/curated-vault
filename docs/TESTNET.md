# Testnet deployments and end-to-end runs

All transactions are on Stellar testnet and can be checked on any testnet explorer.

## Vault v2 (live, 2026-11-03/04)
| What | Address |
| --- | --- |
| mock-4626 (proxy = share token = vault, USDC, cooldown 60 s, admin a test admin key) | `CB33CQOJMUQE6HNGSNLIH4J3PL5PA45PFF545Z4PSLWS6MCTJ2FK4VKP` |
| Templar replica: the REAL mainnet wasms (fetched from tBizUSDC-CORE) deployed on testnet: vault | `CAJUI43AG2ZW3FA3BREA3KH4OHAUFUAUOYVYKQKHVEJJU4C665HZZDQP` |
| … share token | `CDUEF2Q5SVSWVDPPY2VXKZMLWAT5USRX6HPRNPO6WTPUS5A6NORSPB7D` |
| … ERC-4626 proxy | `CDLE5JTGTW2OL2KX4JTUMZMKADLPBNDAVI4DJJAYYX6MCMWOJKNZNOEO` |
| USDC (testnet) | `CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA` |
| XOXNO controller | `CCXRWJ6SIU2WPFEGLFGJVITPL57QAYIMIO6OAM2NBGNDQSSCK2FFV3F3` |

Roles: owner a test owner key, curator/allocator/guardian/fee recipient a test admin key, fee 10%, timelock
600 s. Templar replica: curator a test admin key, governance = its proxy, virtual shares 1e6 / assets 1,
withdrawal cooldown 120 s (initialize_with_config).
Markets: 1 = XOXNO hub 1/spoke 1 (cap 1,000), 2 = XOXNO hub 2/spoke 3 (cap 400),
10 = mock-4626 (cap 500), 11 = Templar replica (cap 300).

End-to-end with a test user (amounts in USDC):
| Step | Tx |
| --- | --- |
| deploy mock-4626 | `0eaaf389480bc5d8a2dfe24472c73599833b21b397fc7d7b6d6e797578a9bcc7` |
| deploy vault v2 | `000038c92c5663dfaf981b6ec43c4b66c50835f637895aa49a7fc2e5525e5ed3` |
| cap m1 / m2 / m10 / m11 | `f0cf9586…66f60d`, `1d81df3a…bb9044`, `d22ce814…a548af`, `4cabdc73…df15e3f` |
| set_fee 10% / timelock 600 s | `8573ab09…6a167c24` / `0e68fc3e…49d1142` |
| deposit 60 (all into hub 1, queue order) | `18ebe13344c2238feb6fd938635fb762565f8382fe316b4790e74392e8666128` |
| reallocate hub1 -40 -> hub2 +10, mock +15, Templar +15 | `3ce41eeff91154ea04a7ee11b8a02444978994396f85c1ea6e7e0aa52074e83b` |
| withdraw queue [11,10,1,2] | `7afd296dbe7a43d5dc47f6b95b68727ce1039ca211dcd1c73dfca30224f9f7af` |
| withdraw 10 (Templar `atomic_withdraw`) | `6f54ee672577b89e2603f5def92e02b1827bd3ead4f7ad22d4a06514d3a440e5` |
| withdraw 8 (Templar `atomic_redeem` of the rest 5 + mock 3) | `7f0365088067fffc1b94d6e6b04450069cca9ec9755c0d07b9ece9175d5f4506` |
| reallocate hub1 -10 -> Templar +10 | `9707a2394400023cbeedc8a0a6636bd84f95998a4f28b9ac5a57bedf1626e61b` |
| request_market_withdraw Templar (claim 5) | `4cc4f615cbb8d0f450395bca087b9efde5992938ffcdaca658cf7a6ede2a7941` |
| request_market_withdraw mock (claim 6) | `38bb6ddd13e23712a231eac47eb696c3adf6a90da0e14c59af711438589dbb2e` |
| mock `execute_withdraw` (pays 6 to the vault) | `244042e958047daf5426bbe2cd7d9760904536a55cd78b001ad69c14a25c88db` |
| Templar proxy `execute_withdraw` (pays 5 to the vault) | `5d497721912d07532437f54ad8b7da62d3e01c387fd554b51d09b879909f37c0` |
| `sync` closes both requests (total_assets unchanged across payout and sync: 42.0000009 -> 42.0000010) | `734e7f3a8d09d0cf98a6fac2b16266c6c881d08248222b701874125d786ecdfc` |
| mock NAV +2 (simulated interest) | `2395a09c36b2f10b7a4a082f5188223f0cee25c49565aa5e1cc69ab86f8fbf2c` |
| `sync` -> fee 0.2 to fee recipient (10% of 2) | `f96ad876835760b20a54c682ac3e8d069aae6d0d5b62e44a4ee519bd1046823f` |
| renew | `6adef635610c607e9147cb9da8621b1dc8c0a35d97c2454859f08c2bc874bdda` |
| withdraw 38 (idle + XOXNO + 4626) | `73327144fbd55e2b9a504a217c2034da7fb39f427518df1d9b5723e742b737e7` |
A full withdraw before the last step was refused in simulation with `#6 NotEnoughLiquidity`
(2 USDC of the mock's NAV was the simulated interest, not cash) - the intended behaviour.

The Templar replica run is the important one: it proves that the vault's direct
`execute(payload)` call + `authorize_as_current_contract` for the USDC/share transfers is
accepted by the real Templar wasm, for deposit, atomic withdraw, atomic redeem and
request_withdraw, and that Templar's payout is pushed to the vault and booked by `sync`.

## Vault v2.1: + DeFindex market (live, 2026-11-07)
Fresh vault (wasm `debf18c7…67a1`), same roles as v2 (owner a test owner key, everything else
a test admin key, fee 10%, timelock 600 s).

| What | Address |
| --- | --- |
| DeFindex vault: the REAL mainnet wasm `ae3409a4…468b` (already installed on testnet), deployed by us. Roles (manager, emergency, rebalance, fee receiver) a test admin key, vault fee 10%, protocol rate 20% to a test admin key, `upgradable = false`, name "DeFindex-Vault-WhaleHub Test USDC" / `WHTUSDC` | `CCGRG4EXK2PM6BZPSOBL2TVYNAZTY6PD4HSGWF5MBSRTHLNBAFVBBEZM` |
| … its strategy: existing DeFindex "Hodl USDC" strategy for this USDC (wasm `5144e214…`, used by other testnet DeFindex vaults, e.g. Kumbara `CAT76PQ…`) | `CDFLOE4HGKNV3JJQGIS3Y7BT2K2DTT4SBF2NKARMBVB4RBJZ5YJLDMQN` |
| Templar replica (same as v2) proxy / share | `CDLE5JTG…NOEO` / `CDUEF2Q5…PB7D` |

Markets: 1 = XOXNO hub 1/spoke 1 (cap 1,000), 2 = XOXNO hub 2/spoke 3 (cap 400),
11 = Templar replica (cap 300), 12 = DeFindex (cap 300). Supply queue [12, 11, 2, 1],
withdraw queue [12, 11, 1, 2]. No mock-4626 market in v2.1.
DeFindex's own testnet factory (`CDSCWE4…`, 29 vaults on this USDC) runs a testnet-only wasm
(`f345228d…`), so we did not use one of its vaults.

End-to-end (user a test user, amounts in USDC):
| Step | Tx |
| --- | --- |
| deploy DeFindex vault | `162c1112408665064fc60cc205181c8dbe490aee3be9b20cf72f3702ca06d1ad` |
| seed: a test admin key deposits 20 into DeFindex (so we are not its first depositor) | `0787ca492175bdbf1fed2aa608dfe785d128ed62653e774559d929ee06859503` |
| DeFindex `rebalance` Invest 15 into the hodl strategy | `3886afcedc516d02380592edc93da22ce987d2df8b5ce361248b5b79b5adafbc` |
| upload vault wasm / deploy vault v2.1 | `5ad0874f…1a34ad9` / `9de6d7200300d3c6f6395811d1eec8faccfa258f704f01be176dde217695dc66` |
| cap m1 / m2 / m11, fee 10%, timelock 600 s | `9cca11d0…42fc09`, `3351b0c5…367329`, `2a6dcb78…7b4edf`, `edc879b9…49fb0d`, `5f748201…b21719` |
| `submit_cap` m12 `{"DeFindex":{"vault":"CCGRG4…BEZM"}}` cap 300 (early `accept_cap` refused `#11` in simulation) | `c2534e1ae86023580d825ed306a4f4c1e0dfd50e0b146a51c9227a635e470972` |
| `accept_cap` m12 after 600 s | `b524396cae2e4d1adf3fdfae855ab3576e50c74573abea484ad2138d9ecac599` |
| supply queue [12,11,2,1] / withdraw queue [12,11,1,2] | `31f41a70…58f7a4` / `39c46bf7…c86152` |
| deposit 100: auto-supplied to DeFindex, which invested it in the hodl strategy | `fa924e1ba6780154ee82828ce2e6299a2fa039b1974f8f5108e4486c9756bd3a` |
| reallocate DeFindex −70 (DeFindex idle 5 + hodl unwind 65, paid straight to the vault) → hub1 +25, hub2 +15, Templar +25 | `1f88138ac41bfe154320ffd092b9cdcc587022e9070cce646c043c800378bb49` |
| reallocate hub1 −5 → DeFindex +5 | `db404cadfb4135c1055ddcec9b74b1ae6daa19f785c69e9e68cde2889d87095a` |
| user withdraw 15 (vault idle 5 + DeFindex 10, via the withdraw queue) | `fc97114b5e7886acec7163296d8874f73eb1849a1dff2e29f033d261efb81054` |
| allocator withdraw 5 from DeFindex to idle | `4a9859326047829b893ec1c70516976d92d774ece77a41c027dc18a649d062e0` |
| "yield": 3 USDC sent to the DeFindex vault (its idle counts in its NAV). Our total_assets 85.0000008 → 86.5000009 (we own half of DeFindex) | `a6e7c8a5abbb08578eb5030caff9966cfccb36dbcd4fe7bbe23251ed93dd48fd` |
| `sync`: fee 0.15 (10% of 1.5) to the fee recipient | `a843120653a700c8a988d62d050e25379510455bfae79affb5da29c71c890ff6` |
| Templar `request_market_withdraw` (claim 5; `receivables()` shows it) | `a2f6a9b9fc6861fd75577c3926be6ff3dcdfa90e26baa350dca1694125c57df4` |
| guardian `freeze_market` 12 | `ab34dfcda74d53b82f649627a7955b4920716993d33af6bc934837cd28fa0408` |
| allocator exits DeFindex fully (all shares, 21.4999993) | `9c32c640e0ffa76d01895695902bccc4424da8263218102b8f05b6aaba92bc38` |
| `submit_market_removal` 12 | `71481ae328d82730b5469d625e83d1e1a0adf47e99e9db156e557e4559edc0e8` |
| Templar proxy `execute_withdraw` pays 5 (total_assets unchanged 86.5000018 across the payout) | `7949268730decbaccbb23327e9923cbefae96a7a75656240d2760a86d4e79363` |
| `sync` closes the Templar request (`receivables()` empty) | `200ef81a2c3ff7fe7f9a67dd28d5a6c76f34becbf876070420e1972af663770b` |
| `remove_market` 12 after 600 s | `c914206841a9220f89ef1965dcb85b9b2421da42eee343c42e242dc4e629bf64` |
| re-add 12: `submit_cap` / `accept_cap` after 600 s / supply queue | `9daa5a07…448811` / `bb8a1c01…ac44c23` / `171a0526…c58f7a4` |
| reallocate idle 25 → DeFindex | `b62fd66148021a1783c25ca73599702f88443fb70807fc2b8ce861efbfab2de0` |
| deposit 15 (auto-supplied to DeFindex) | `2c09fae34805e3a0baa1360256c96aa8a4ac34e8fc86c231d12c54ef8a4f2335` |
| Templar request 2 (left OPEN on purpose, so the UI shows a receivable) | `14e41734dccff83ba270fce09709fefd6a27a68e0c14318697c40fe1b100c417` |
| withdraw queue [12,11,1,2] again | `d7dfaccc97f55ebac8181a6071f7b9e5d6bf89a517174b544c8136868fbf926f` |

State after the run: total 101.50 = DeFindex 40.00, Templar 20.00 (18 shares' worth + 2 owed),
hub 1 20.00, hub 2 15.00, idle 6.50.
What this proves with the real DeFindex wasm: our `authorize_as_current_contract` entry for
`USDC.transfer(vault → DeFindex)` is accepted by `deposit` (with `invest = true` reaching the
strategy), partial and whole-share `withdraw`s pay the vault directly (also out of the
strategy), the value read (`get_asset_amounts_per_shares`) tracks DeFindex's NAV, and caps /
freeze / timelocked removal / re-adding an id work for the new kind. Not covered on testnet:
the Blend strategy (no Blend pool for this USDC), its rounding, and the idle-only retry when a
strategy cannot pay (both covered later, see [TRANCHE1_RESULTS.md](TRANCHE1_RESULTS.md)).

## Templar 1.3.0-rc.1 re-check (2026-11-26)

On 2026-11-26 the mainnet tBizUSDC-CORE Templar vault (`CBH7TKSK…E4XAA`) reported version
`1.3.0-rc.1`; it was `1.1.0` when we first integrated. The vault wasm changed (`5b666c75…`),
while the ERC-4626 proxy (`dffabfbc…`) and share token (`c725485a…`) are unchanged. Its public
interface (functions, types, events, error codes) is identical to 1.1.0.

We deployed that exact mainnet wasm on testnet and added it to vault v2.1 as market 13:

| What | Address |
| --- | --- |
| Templar vault, mainnet wasm `5b666c75…a286` (1.3.0-rc.1) | `CDTAPDLM7QFLG45MFXS7ZWBYH3VG5FZOI2HNCG5OXPKWZDPX5E7T4ZSU` |
| … ERC-4626 proxy (same wasm as mainnet) | `CA7UNFMSKKROFIZLY3TNGXDMXH6OKJLCRFBWD2OKRQNAWWP6KE2TJPUG` |
| … share token (same wasm as mainnet) | `CB3664OWA2QGMO4KQPTHA4XJZR4UXU23BSZDY372URL7H34FQK2GCRQD` |

| Step | Tx |
| --- | --- |
| `accept_cap` market 13 after the 600 s timelock | `dbf6a4944cfce2b9765785de9170e919297e2d1362984c93701c3577ce6b3cb8` |
| reallocate hub 1 −10, idle −5 → Templar 1.3 +15 (`execute` tag 0, deposit) | `91f2542499c754ab23b9f908f12a51a5e4ba7fe3e2762e90d63274d968d2dc21` |
| user withdraw 3: idle 1.5 + Templar 1.3 `atomic_withdraw` 1.5 (tag 6) | `2627dfba0ed9a7095e4807b286e86c96557c1d3b49fc14771944f4e82b2701a3` |
| allocator exits Templar 1.3 fully, 13.5 (`atomic_redeem`, tag 7) | `cb7f686ec9b64f3cb73620d810c62558fe680d6bfb77dc370d165d7d0b001eab` |
| reallocate idle 10 → Templar 1.3 | `82eabafce98e33f98b2660d4e5235425d72819780693f36b1915eeacc4e59b11` |
| `request_market_withdraw` 40% of the shares, claim 4 (`request_withdraw`, tag 1, shares escrowed) | `8c47aeb31f9fe0f79c99b69915ed23b3b5a2350080fae8f28f1e6ee8404d8e17` |
| Templar 1.3 proxy `execute_withdraw`: pays 4 USDC to the vault, burns the escrow | `3cc283279d1db2d7f9d742b307a7e9cdb250b9f0fcb24bf56c84fdbaf090913d` |
| `sync` | `fcddcd70dd079cf1c1846671f349755ab9879cbe665c1e11a00d459915830082` |
| allocator exits the rest (atomic redeem) | `253495427d48e0659897e95e1d422b0124d60e549e3e016922900d9e7be1fa9a` |
| old Templar copy (market 11) pays its open request from 2026-11-07 | `7a933efac4ac5bb00ab2a34f938aa40545f040b7e93940711852f9a65a5f60fc` |
| `sync`: no receivables left, total_assets 98.5073 USDC across the whole run | `88fa9219c260f16f3e5451cef58d92d1ba1479e8ab2e6760a19819ad493a8819` |

Result: every call the vault makes into Templar works unchanged on 1.3.0-rc.1, and every
amount reconciled to the stroop.

The run also surfaced a bookkeeping flaw in vault v2.1, unrelated to Templar's upgrade. With
open requests on two 4626 markets at once (11 and 13), market 13's payout was booked
against market 11's older claim, because payouts arrive as plain USDC with no market
attached. Totals stayed right; the receivable sat on the wrong market until market 11 paid
too. The current code fixes this: `request_market_withdraw` refuses with
`RequestOpenElsewhere` (#25) while another market has a request open (test
`requests_stay_on_one_4626_market_at_a_time`). Vault v2.1 ran the code from before
the fix at that time and has since been upgraded.

## Later runs (25 and 27 December 2026)
Every step with its transaction hash:
- [testnet-lineup.json](testnet-lineup.json): a fresh vault with one XOXNO hub, DeFindex and Templar.
- [testnet-run.json](testnet-run.json): the older vault with three XOXNO hubs, Templar and DeFindex.
- [testnet-failed-payout.json](testnet-failed-payout.json): a failed Templar payment freezes the market.

The first two ran build `21a10281…4927c7`, the third build `a9423a7b…b4e6`. The build in this
release (`782bea11…dae0`) came after them.
Summary and limits: [TRANCHE1_RESULTS.md](TRANCHE1_RESULTS.md).
