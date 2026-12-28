#!/usr/bin/env python3
"""The line-up planned for mainnet (one XOXNO hub, DeFindex, Templar) as a fresh TESTNET vault.

DeFindex and Templar run the code that is live on mainnet. Real transactions, test identities only.
Results go to docs/testnet-lineup.json.   python3 scripts/testnet_lineup.py
"""
import json
import time
import testnet_e2e as e
from testnet_e2e import ADMIN, CTRL, DFX, STRATEGY, TPROXY, TSHARE, U, USDC, USER, WASM, cli, log, step, tx, view

e.OUT = "docs/testnet-lineup.json"
X, D, T = 1, 2, 3


def main():
    rc, h, err = cli("contract", "upload", "--wasm", str(WASM), "--network", "testnet", "--source-account", "xv-admin")
    step("code on testnet", rc == 0, hash=h)
    rc, V, err = cli("contract", "deploy", "--wasm-hash", h, "--network", "testnet", "--source-account", "xv-admin", "--",
                     "--asset", USDC, "--controller", CTRL, "--owner", ADMIN, "--curator", ADMIN, "--allocator", ADMIN,
                     "--guardian", ADMIN, "--fee_recipient", ADMIN, "--timelock", "0")
    step("deploy vault", rc == 0, vault=V, **({} if rc == 0 else {"err": err[-400:]}))
    log["vault"] = V
    total = lambda: int(view(V, "total_assets"))
    held = lambda: {m["id"]: int(m["supplied"]) for m in view(V, "markets")}
    admin = lambda name, fn, *a, **k: tx(name, V, "xv-admin", fn, "--caller", ADMIN, *a, **k)
    cap = lambda name, i, kind, c: admin(name, "submit_cap", "--market_id", str(i), "--kind", json.dumps(kind), "--cap", str(c * U))
    dep = lambda name, a: tx(name, V, "xv-user1", "deposit", "--user", USER, "--assets", str(a * U), "--min_shares", "0")
    out = lambda name, sh: int(tx(name, V, "xv-user1", "withdraw", "--user", USER, "--shares", str(sh), "--min_assets", "0"))
    mine = lambda: int(view(V, "balance", "--user", USER))
    near = lambda a, b, n=20: abs(a - b) <= n

    cap("XOXNO hub 1, cap 20", X, {"Xoxno": {"hub_id": 1, "spoke_id": 1}}, 20)
    cap("DeFindex, cap 20", D, {"DeFindex": {"vault": DFX}}, 20)
    cap("Templar, cap 100", T, {"Vault4626": {"proxy": TPROXY, "share_token": TSHARE}}, 100)
    dep("one deposit of 60 fills all three venues", 60)
    h = held()
    step("20 in each", all(near(h[i], 20 * U) for i in (X, D, T)), held=h)
    got = out("one withdrawal empties all three venues", mine())
    step("paid in full", near(got, 60 * U), got=got, left=total())
    dep("the emptied vault takes 60 again", 60)
    admin("reallocate across all three", "reallocate", "--withdrawals", json.dumps([[X, str(5 * U)], [D, str(5 * U)]]), "--supplies", json.dumps([[T, str(9 * U)]]))
    # two queued claims while deposits and withdrawals go on
    sh = int(view(V, "market", "--market_id", str(T))["shares"])
    a0 = total()
    claims = [int(admin(f"queue Templar claim {n}", "request_market_withdraw", "--market_id", str(T), "--shares", str(sh // 3))) for n in (1, 2)]
    step("both claims still counted", near(total(), a0), claims=claims, owed=view(V, "receivables"))
    dep("deposit during open claims", 5)
    got = out("withdraw during open claims", mine() // 10)
    age = int(view(V, "receivables")[0]["oldest_age_secs"])
    time.sleep(max(0, 135 - age))  # this Templar copy waits 120 s before it pays
    a0 = total()
    cash = lambda: int(json.loads(cli("contract", "invoke", "--id", USDC, "--network", "testnet", "--source-account", "xv-admin", "--send", "no", "--", "balance", "--id", V)[1]))
    c0 = cash()
    for n in range(1, 8):  # Templar pays in order of arrival; other vaults' claims may come first
        tx(f"Templar pays, turn {n}", TPROXY, "xv-admin", "execute_withdraw", "--operator", ADMIN)
        if cash() - c0 >= sum(claims):
            break
    step("payouts did not move the total", near(total(), a0))
    tx("sync books both", V, "xv-user1", "sync")
    step("nothing owed any more", view(V, "receivables") == [] and near(total(), a0), idle=view(V, "info")["idle"])
    # DeFindex with a paused strategy and 3 USDC of its own cash
    tx("DeFindex pulls 3 out of its strategy", DFX, "xv-admin", "rebalance", "--caller", ADMIN, "--instructions", json.dumps([{"Unwind": [STRATEGY, str(3 * U)]}]))
    tx("DeFindex pauses its strategy", DFX, "xv-admin", "pause_strategy", "--strategy_address", STRATEGY, "--caller", ADMIN)
    try:
        admin("withdraw queue: DeFindex first", "set_withdraw_queue", "--q", json.dumps([D, X, T]))
        h, idle = held(), int(view(V, "info")["idle"])
        want = idle + 12 * U
        got = out("withdraw idle cash + 12 while the strategy is paused", int(view(V, "preview_deposit", "--assets", str(want))))
        n = held()
        step("paid in full", near(got, want), got=got, from_defindex=h[D] - n[D], from_xoxno=h[X] - n[X], from_templar=h[T] - n[T])
    finally:
        tx("DeFindex resumes its strategy", DFX, "xv-admin", "unpause_strategy", "--strategy_address", STRATEGY, "--caller", ADMIN)
    # guardian brake, then the last holder leaves
    admin("guardian freezes Templar", "freeze_market", "--market_id", str(T))
    h = held()
    dep("deposit 5 after the freeze", 5)
    step("Templar took nothing", held()[T] <= h[T] + 20, before=h[T], after=held()[T])
    due = int(view(V, "assets_of", "--user", USER))
    got = out("the last holder leaves", mine())
    step("paid in full", near(got, due), due=due, got=got, left=total(), shares=view(V, "total_shares"))
    e.finish(0)


if __name__ == "__main__":
    main()
