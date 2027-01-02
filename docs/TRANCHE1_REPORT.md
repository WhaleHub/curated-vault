# SCF #46, Tranche 1 (MVP): report

Project: WhaleHub Curated Vaults. Deliverables D1 to D4, $16,000. State on 28 December 2026, D2 updated on 2 January 2027.

| Deliverable | Status | Release |
| --- | --- | --- |
| D1 Templar ERC-4626 integration | Complete | [`d1`](https://github.com/WhaleHub/curated-vault/releases/tag/d1) |
| D2 DeFindex integration | Built and simulated. Two-week testnet run in progress, ends 11 January 2027 | Pre-release [`d2-rc1`](https://github.com/WhaleHub/curated-vault/releases/tag/d2-rc1); `d2` after the run |
| D3 XOXNO multi-market support | Complete | [`d3`](https://github.com/WhaleHub/curated-vault/releases/tag/d3) |
| D4 Vault core hardening | Complete | [`d4`](https://github.com/WhaleHub/curated-vault/releases/tag/d4) |

Transaction links open a Stellar testnet explorer. Full results: [TRANCHE1_RESULTS.md](TRANCHE1_RESULTS.md).

## D1. Templar ERC-4626 integration

> Success: every payout path tested end to end, owed amounts reconcile to the cent.

Code: [`vault/src/vault4626.rs`](../vault/src/vault4626.rs) and `v4626_*`, `synced`,
`request_market_withdraw`, `settle_market_withdraw` in [`vault/src/lib.rs`](../vault/src/lib.rs).

| Payout path | Where it ran | Evidence |
| --- | --- | --- |
| Paid at once | Testnet, Templar's mainnet code | [`8e9a9242…`](https://stellar.expert/explorer/testnet/tx/8e9a92425aaea559149ff97b00fca17b54681988afbd5de30fe76ca523f4cd8c) |
| Queued, then paid | Testnet, Templar's mainnet code | Queued [`b5dd1391…`](https://stellar.expert/explorer/testnet/tx/b5dd1391bf605039afc2021b756b585fbc3be7719ef82bd598901c35cfce86e0) and [`1bdf0982…`](https://stellar.expert/explorer/testnet/tx/1bdf0982419eb1637ee92d009b6c4dc03b5582265f1f44b26fb88ea57c17f1fe), paid [`4e0760ad…`](https://stellar.expert/explorer/testnet/tx/4e0760adb4514ecd68d9b224156ec1a043647836ba8198bba829a911cd7ea436) and [`b8fa8765…`](https://stellar.expert/explorer/testnet/tx/b8fa8765acbdc81cd7d20a9c8d5185a47e8fc53594b2129d89b12408ee5c9b47), booked [`7e5c0f0f…`](https://stellar.expert/explorer/testnet/tx/7e5c0f0fa348436d7d2b6c805c6fb2d25937bc24e7472cab5a8cc6b772934715) |
| Payment fails, shares come back, market freezes | Mainnet fork with Templar's live code; testnet with the refund played by hand | Claim [`74b189fc…`](https://stellar.expert/explorer/testnet/tx/74b189fcf397c83a2c4ff3246a70fb7cb0b914991203168c88cb43992128ee4d), refund [`9b5b8dbb…`](https://stellar.expert/explorer/testnet/tx/9b5b8dbb210f0f9bb7a501fee29960e55f1d151cbdb2ce4681694d72c359faf4), freeze [`588a71d8…`](https://stellar.expert/explorer/testnet/tx/588a71d819772eb19ac6b55bd03d915194ff5e163904f72ba6608cf76af5f972) |
| Partly paid, partly refunded | Mainnet fork, transfers played by hand | [fork-run.jsonl](fork-run.jsonl), last `templar` entry |
| Templar loses money, then the payment fails | Mainnet fork | Same entry |

Amounts reconcile: queuing or paying a claim moved total assets by less than 0.00001 USDC, apart from
interest earned meanwhile.

Limits: Templar 1.3.0-rc.1 never part-pays, and only the USDC issuer can make a real testnet payment
bounce, so those transfers were played by hand with Templar's real share token.

## D2. DeFindex integration (in progress)

> Success: every candidate mainnet DeFindex USDC vault simulated end to end, and the testnet vault
> running unattended for two weeks.

Code: [`vault/src/defindex.rs`](../vault/src/defindex.rs) and `dfx_*` in `vault/src/lib.rs`.

- **Simulation: done.** Meru, Hana and Rozo passed deposit, strategy unwind and full exit on live mainnet
  state, with their real Blend strategy. Most value lost to rounding: 0.0000001 USDC. A full exit takes
  about 17M instructions. Meru also has an empty strategy listed last. Raw data: [fork-run.jsonl](fork-run.jsonl).
- **Meru Earn USDC: simulated on 2 January 2027, and live on mainnet** with a 2,000 USDC cap. It passed the same checks
  on live state: [results](TRANCHE1_RESULTS.md#meru-earn-usdc-2-january-2027).
- **Idle-only retry: done on testnet**, with the strategy paused:
  [`51babb13…`](https://stellar.expert/explorer/testnet/tx/51babb133830286a24532c41b962e036d661fab30198b46a5a0ecd77f33cfe2c).
- **Two-week run: in progress.** Started 28 December 2026, 19:21 UTC, on the build in this release. Ends
  11 January 2027. An earlier run, started on 27 December, was stopped to release the fixes of the internal
  review. The log will be published here with release `d2`.

## D3. XOXNO multi-market support

> Success: allocation across 3 XOXNO hubs verified on testnet.

Code: [`vault/src/xoxno.rs`](../vault/src/xoxno.rs) and `xoxno_*` in `vault/src/lib.rs`.

| Step | Transaction |
| --- | --- |
| Deposit 90 USDC into hub 1 | [`77b0f3e2…`](https://stellar.expert/explorer/testnet/tx/77b0f3e2e3a7138fe42377defbb2f0b2dfc4f159f5a7249428dab17cc65e07c3) |
| Move 20 to the second hub | [`bcf83a51…`](https://stellar.expert/explorer/testnet/tx/bcf83a5127aedf17e0ebbabb6dea7a77f4ffd24510d72f0bb9dc7b0b0675ed71) |
| Move 20 to the third hub | [`67f8cecc…`](https://stellar.expert/explorer/testnet/tx/67f8cecc807ccc639e23472f3f71bbcded7115a1ec2f75737b09f2927f9fd48f) |
| Empty the third hub, XOXNO closes the account | [`0c193f26…`](https://stellar.expert/explorer/testnet/tx/0c193f260fa0d7605c8582bd1938da82bde4ce4733bdbf9baf3c8b36a4fc11b1) |
| Reopen it | [`0f0f4e3c…`](https://stellar.expert/explorer/testnet/tx/0f0f4e3c008879b9459b2ebb988fc8ebddf9dbfe8a9a291f2eb64a1fa5280d14) |

Balances after each step: [testnet-run.json](testnet-run.json).

## D4. Vault core hardening

> Success: suites green in CI, the design spec published, and test results shared with SCF reviewers.

- **CI:** [workflow runs](https://github.com/WhaleHub/curated-vault/actions). 78 unit tests, 4 property tests,
  a 90% coverage gate and the wasm build.
- **Design spec:** [ARCHITECTURE.md](ARCHITECTURE.md).
- **Test results:** [TRANCHE1_RESULTS.md](TRANCHE1_RESULTS.md), including the defects found and fixed and the
  internal review of 28 December.
- **Property tests:** [`vault/src/prop.rs`](../vault/src/prop.rs). Shares always match total assets, no path
  creates or destroys value, the inflation attack takes at most 0.1%, nothing that adds risk happens before its
  timelock is over, and the fee is only taken above the highest share price so far.

## How to check it

```sh
git clone https://github.com/WhaleHub/curated-vault && cd curated-vault
cargo +1.91.1 test --locked        # the test suite
scripts/build.sh                   # on Linux x86-64: the same SHA-256 as the release
cargo +stable run --manifest-path fork/Cargo.toml -- templar templar    # D1 on live mainnet state
cargo +stable run --manifest-path fork/Cargo.toml -- meru CCA2ZJP5BVRXYTQH4FAGHCAUMRYCXVC4CRYC2NXHWMR7TIVX36U7F5HR
```

Release build SHA-256: `782bea118b39b7c22d41f7d9692af6c1a62a9ca5607eac7dc09192792585dae0`.
