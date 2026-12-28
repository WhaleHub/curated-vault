#!/usr/bin/env python3
"""A failed Templar payment on TESTNET, with real transactions on a fresh vault: the claim must close,
the market must freeze by itself, and the holder must be able to leave.

Templar's testnet copy cannot be made to bounce a payment (that needs the USDC issuer), so the refund is
played by hand: xv-admin sends Templar shares to the vault, as Templar does after a bounce.
Results go to docs/testnet-failed-payout.json.   python3 scripts/testnet_failed_payout.py
"""
import json

import testnet_e2e as e
from testnet_e2e import ADMIN, CTRL, TPROXY, TSHARE, U, USDC, USER, WASM, cli, log, step, tx, view

e.OUT = "docs/testnet-failed-payout.json"
X, T = 1, 2


def main():
    rc, h, err = cli("contract", "upload", "--wasm", str(WASM), "--network", "testnet", "--source-account", "xv-admin")
    step("code on testnet", rc == 0, hash=h)
    rc, V, err = cli("contract", "deploy", "--wasm-hash", h, "--network", "testnet", "--source-account", "xv-admin", "--",
                     "--asset", USDC, "--controller", CTRL, "--owner", ADMIN, "--curator", ADMIN, "--allocator", ADMIN,
                     "--guardian", ADMIN, "--fee_recipient", ADMIN, "--timelock", "0")
    step("deploy vault", rc == 0, vault=V, **({} if rc == 0 else {"err": err[-400:]}))
    log["vault"] = V
    total = lambda: int(view(V, "total_assets"))
    market = lambda i: next(m for m in view(V, "markets") if m["id"] == i)
    admin = lambda name, fn, *a, **k: tx(name, V, "xv-admin", fn, "--caller", ADMIN, *a, **k)
    dep = lambda name, a: tx(name, V, "xv-user1", "deposit", "--user", USER, "--assets", str(a * U), "--min_shares", "0")

    templar = {"Vault4626": {"proxy": TPROXY, "share_token": TSHARE}}
    admin("Templar, cap 100", "submit_cap", "--market_id", str(T), "--kind", json.dumps(templar), "--cap", str(100 * U))
    admin("XOXNO hub 1, cap 100", "submit_cap", "--market_id", str(X), "--kind", json.dumps({"Xoxno": {"hub_id": 1, "spoke_id": 1}}), "--cap", str(100 * U))
    dep("deposit 10, all into Templar", 10)
    shares = int(view(V, "market", "--market_id", str(T))["shares"])
    a0 = total()
    claim = int(admin("queue a Templar claim for half", "request_market_withdraw", "--market_id", str(T), "--shares", str(shares // 2)))
    step("market open, claim counted", int(market(T)["cap"]) == 100 * U and abs(total() - a0) <= 5, claim=claim)
    tx("xv-admin gets Templar shares", TPROXY, "xv-admin", "deposit", "--operator", ADMIN, "--assets", str(6 * U), "--receiver", ADMIN)
    tx("the shares come back instead of cash", TSHARE, "xv-admin", "transfer", "--from", ADMIN, "--to", V, "--amount", str(shares // 2))
    tx("anyone calls sync", V, "xv-user1", "sync")
    m, info = market(T), view(V, "info")
    step("claim closed, shares back, market frozen by the contract", m["pending_requests"] == 0 and int(m["cap"]) == 0 and T not in info["supply_queue"]
         and int(view(V, "market", "--market_id", str(T))["shares"]) == shares, cap=m["cap"], supply_queue=info["supply_queue"])
    step("total unchanged", abs(total() - a0) <= 20, before=a0, after=total())
    held = int(m["supplied"])
    dep("deposit 5 after the freeze", 5)
    step("Templar took nothing, XOXNO took it", int(market(T)["supplied"]) <= held + 20 and int(market(X)["supplied"]) >= 5 * U - 20)
    due = int(view(V, "assets_of", "--user", USER))
    got = int(tx("the holder leaves", V, "xv-user1", "withdraw", "--user", USER, "--shares", str(view(V, "balance", "--user", USER)), "--min_assets", "0"))
    step("paid in full", abs(got - due) <= 20, due=due, got=got, left=total())
    e.finish(0)


if __name__ == "__main__":
    main()
