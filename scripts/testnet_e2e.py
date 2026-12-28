#!/usr/bin/env python3
"""Deploy the current vault wasm to TESTNET and run the Tranche 1 flows against it.

Uses the CLI test identities only (xv-admin, xv-ms, xv-user1). Never touches mainnet.
Every transaction hash and check goes to docs/testnet-run.json.

  python3 scripts/testnet_e2e.py            deploy a fresh vault, then run
  python3 scripts/testnet_e2e.py C...       run against an existing vault
"""
import json, re, subprocess, sys, time, pathlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
WASM = ROOT / "dist/whalehub_curated_vault.wasm"  # scripts/build.sh
USDC = "CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA"
CTRL = "CCXRWJ6SIU2WPFEGLFGJVITPL57QAYIMIO6OAM2NBGNDQSSCK2FFV3F3"
# Templar 1.3.0-rc.1, the wasm that is live on mainnet (checked 2026-12-25)
TM = 13
TPROXY = "CA7UNFMSKKROFIZLY3TNGXDMXH6OKJLCRFBWD2OKRQNAWWP6KE2TJPUG"
TSHARE = "CB3664OWA2QGMO4KQPTHA4XJZR4UXU23BSZDY372URL7H34FQK2GCRQD"
STRATEGY = "CDFLOE4HGKNV3JJQGIS3Y7BT2K2DTT4SBF2NKARMBVB4RBJZ5YJLDMQN"
DFX = "CCGRG4EXK2PM6BZPSOBL2TVYNAZTY6PD4HSGWF5MBSRTHLNBAFVBBEZM"
U = 10_000_000
log = {"started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "steps": []}


def cli(*a):
    for wait in (2, 5, 10, 0):
        p = subprocess.run(["stellar", *a], capture_output=True, text=True, timeout=240)
        # the RPC was too busy to simulate: nothing was sent, so asking again is safe
        if p.returncode == 0 or "retry later" not in p.stderr:
            break
        time.sleep(wait)
    return p.returncode, p.stdout.strip(), p.stderr


def addr(k):
    return cli("keys", "address", k)[1]


ADMIN, OWNER, USER = addr("xv-admin"), addr("xv-ms"), addr("xv-user1")


def step(name, ok=True, **kw):
    log["steps"].append({"step": name, "ok": ok, **kw})
    print(("ok   " if ok else "FAIL ") + name, json.dumps(kw)[:220], flush=True)
    if not ok:
        finish(1)


OUT = "docs/testnet-run.json"


def finish(code):
    (ROOT / OUT).write_text(json.dumps(log, indent=1) + "\n")
    sys.exit(code)


def tx(name, cid, src, *a, fails=None):
    rc, out, err = cli("contract", "invoke", "--id", cid, "--network", "testnet", "--source-account", src, "--instruction-leeway", "5000000", "--send", "yes", "--", *a)
    if fails:
        return step(name, rc != 0 and f"#{fails}" in err, refused_with=fails)
    h = re.search(r"[Tt]ransaction hash is ([0-9a-f]{64})|/tx/([0-9a-f]{64})", err)
    step(name, rc == 0, tx=(h.group(1) or h.group(2)) if h else None, out=out[:200], **({} if rc == 0 else {"err": err[-700:]}))
    return json.loads(out) if out and out != "null" else None


def view(cid, *a):
    rc, out, err = cli("contract", "invoke", "--id", cid, "--network", "testnet", "--source-account", "xv-admin", "--send", "no", "--", *a)
    if rc:
        raise SystemExit(err[-800:])
    return json.loads(out)


def main():
    if len(sys.argv) > 1:
        V = sys.argv[1]
        m = view(V, "pending_cap", "--market_id", "3")
        if m:
            tx("third XOXNO hub accepted after the timelock", V, "xv-user1", "accept_cap", "--market_id", "3")
    else:
        rc, h, err = cli("contract", "upload", "--wasm", str(WASM), "--network", "testnet", "--source-account", "xv-admin")
        step("upload wasm", rc == 0, hash=h, **({} if rc == 0 else {"err": err[-400:]}))
        rc, V, err = cli("contract", "deploy", "--wasm-hash", h, "--network", "testnet", "--source-account", "xv-admin", "--",
                         "--asset", USDC, "--controller", CTRL, "--owner", ADMIN, "--curator", ADMIN, "--allocator", ADMIN,
                         "--guardian", ADMIN, "--fee_recipient", ADMIN, "--timelock", "0")
        step("deploy vault", rc == 0, vault=V, **({} if rc == 0 else {"err": err[-400:]}))
        log["vault"] = V
        for mid, hub, spoke, cap in ((1, 1, 1, 1000), (2, 2, 3, 400), (3, 4, 6, 500)):
            tx(f"add XOXNO hub {hub} as market {mid}, cap {cap}", V, "xv-admin", "submit_cap", "--caller", ADMIN, "--market_id", str(mid),
               "--kind", json.dumps({"Xoxno": {"hub_id": hub, "spoke_id": spoke}}), "--cap", str(cap * U))
        tx("add Templar (mainnet code) as market 13, cap 300", V, "xv-admin", "submit_cap", "--caller", ADMIN, "--market_id", str(TM),
           "--kind", json.dumps({"Vault4626": {"proxy": TPROXY, "share_token": TSHARE}}), "--cap", str(300 * U))
        tx("add DeFindex (mainnet code) as market 12, cap 300", V, "xv-admin", "submit_cap", "--caller", ADMIN, "--market_id", "12",
           "--kind", json.dumps({"DeFindex": {"vault": DFX}}), "--cap", str(300 * U))
        tx("fee 10% while the timelock is 0", V, "xv-admin", "set_fee", "--caller", ADMIN, "--fee_bps", "1000")
        tx("timelock 60 s", V, "xv-admin", "submit_timelock", "--caller", ADMIN, "--seconds", "60")
        tx("propose the test multisig as owner", V, "xv-admin", "propose_owner", "--caller", ADMIN, "--who", OWNER)
        tx("multisig accepts ownership", V, "xv-ms", "accept_owner", "--who", OWNER)
    timelock = int(view(V, "info")["timelock"])
    log["vault"] = V
    total = lambda: int(view(V, "total_assets"))
    held = lambda: {m["id"]: int(m["supplied"]) / U for m in view(V, "markets")}
    tx("supply queue 1,2,3,13,12", V, "xv-admin", "set_supply_queue", "--caller", ADMIN, "--q", json.dumps([1, 2, 3, TM, 12]))
    t0 = total()
    tx("user deposits 90", V, "xv-user1", "deposit", "--user", USER, "--assets", str(90 * U), "--min_shares", "0")
    step("deposit is in total assets", abs(total() - t0 - 90 * U) < 100, total=total() / U)
    # D3: one vault across three XOXNO hubs, then every kind of market
    # two calls: RPC simulation refuses a move that touches too many venues at once (docs/TRANCHE1_RESULTS.md)
    tx("reallocate: hub 1 -> Templar, DeFindex", V, "xv-admin", "reallocate", "--caller", ADMIN,
       "--withdrawals", json.dumps([[1, str(35 * U)]]), "--supplies", json.dumps([[TM, str(15 * U)], [12, str(20 * U)]]))
    for mid in (2, 3):
        tx(f"reallocate: hub 1 -> market {mid}", V, "xv-admin", "reallocate", "--caller", ADMIN,
           "--withdrawals", json.dumps([[1, str(20 * U)]]), "--supplies", json.dumps([[mid, str(20 * U)]]))
    h = held()
    step("money sits in all five markets", all(h[i] > 14 for i in (1, 2, 3, TM, 12)), held=h)
    # D1: atomic exit, then a queued claim
    tx("withdraw queue: Templar first", V, "xv-admin", "set_withdraw_queue", "--caller", ADMIN, "--q", json.dumps([TM, 12, 3, 2, 1] + [m["id"] for m in view(V, "markets") if m["id"] not in (1, 2, 3, TM, 12)]))
    sh = int(view(V, "preview_deposit", "--assets", str(5 * U)))
    got = tx("user withdraws 5 (Templar pays at once)", V, "xv-user1", "withdraw", "--user", USER, "--shares", str(sh), "--min_assets", "0")
    step("quoted amount paid", abs(int(got) - 5 * U) <= 2, got=got)
    tpl = next(m for m in view(V, "markets") if m["id"] == TM)
    a0 = total()
    claim = int(tx("queue all remaining Templar shares", V, "xv-admin", "request_market_withdraw", "--caller", ADMIN, "--market_id", str(TM), "--shares", str(tpl["shares"])))
    step("claim still counted", abs(total() - a0) < 50, claim=claim / U, receivables=view(V, "receivables"))
    # a DeFindex strategy that cannot pay: only DeFindex's own cash is taken, the rest stays counted
    tx("DeFindex pulls 10 out of its strategy", DFX, "xv-admin", "rebalance", "--caller", ADMIN, "--instructions", json.dumps([{"Unwind": [STRATEGY, str(10 * U)]}]))
    tx("DeFindex pauses its strategy", DFX, "xv-admin", "pause_strategy", "--strategy_address", STRATEGY, "--caller", ADMIN)
    try:
        others = [m["id"] for m in view(V, "markets") if m["id"] not in (12, 1)]
        tx("withdraw queue: DeFindex first", V, "xv-admin", "set_withdraw_queue", "--caller", ADMIN, "--q", json.dumps([12, 1] + others))
        h, i0 = held(), int(view(V, "info")["idle"]) / U
        want = i0 + 12
        sh = int(view(V, "preview_deposit", "--assets", str(int(want * U))))
        got = tx("user withdraws all idle cash + 12 while the strategy is paused", V, "xv-user1", "withdraw", "--user", USER, "--shares", str(sh), "--min_assets", "0")
        now = held()
        step("paid in full", abs(int(got) - want * U) <= 10, got=int(got) / U, from_defindex=round(h[12] - now[12], 7), from_xoxno=round(h[1] - now[1], 7))
    finally:
        tx("DeFindex resumes its strategy", DFX, "xv-admin", "unpause_strategy", "--strategy_address", STRATEGY, "--caller", ADMIN)
    # D2/D3: empty a DeFindex position and a hub completely, then reopen the hub
    h = held()
    tx("full exit of hub 4 (XOXNO closes the account)", V, "xv-admin", "reallocate", "--caller", ADMIN, "--withdrawals", json.dumps([[3, str(int(h[3] * U) + 100 * U)]]), "--supplies", "[]")
    step("hub 4 is empty", held()[3] == 0, account=view(V, "market", "--market_id", "3")["account_id"])
    tx("hub 4 is reopened", V, "xv-admin", "reallocate", "--caller", ADMIN, "--withdrawals", "[]", "--supplies", json.dumps([[3, str(10 * U)]]))
    # timelock and role rules
    tx("raising a cap has to wait", V, "xv-admin", "submit_cap", "--caller", ADMIN, "--market_id", "2", "--kind", json.dumps({"Xoxno": {"hub_id": 2, "spoke_id": 3}}), "--cap", str(500 * U))
    tx("accepting it early is refused", V, "xv-admin", "accept_cap", "--market_id", "2", fails=11)
    tx("raising the fee has to wait", V, "xv-ms", "set_fee", "--caller", OWNER, "--fee_bps", "1200")
    step("fee is unchanged", view(V, "info")["fee_bps"] == 1000, pending=view(V, "pending_fee"))
    tx("guardian vetoes the fee rise", V, "xv-admin", "revoke_fee", "--caller", ADMIN)
    tx("a user cannot reallocate", V, "xv-user1", "reallocate", "--caller", USER, "--withdrawals", "[]", "--supplies", "[]", fails=1)
    spare = next((m["id"] for m in view(V, "markets") if m["id"] == 11), 12)  # 11: the older Templar copy
    tx(f"guardian freezes market {spare}", V, "xv-admin", "freeze_market", "--caller", ADMIN, "--market_id", str(spare))
    if timelock <= 60:
        time.sleep(62)
        tx("the cap rise is accepted after the timelock", V, "xv-user1", "accept_cap", "--market_id", "2")
    # Templar pays the queue; the vault books it
    rc, _, err = cli("contract", "invoke", "--id", TPROXY, "--network", "testnet", "--source-account", "xv-admin", "--send", "yes", "--", "execute_withdraw", "--operator", ADMIN)
    log["steps"].append({"step": "Templar pays the queued claim", "ok": rc == 0, "note": "" if rc == 0 else err[-300:]})
    print("Templar payout rc", rc, "" if rc == 0 else err[-300:])
    tx("sync", V, "xv-admin", "sync")
    log["receivables_after"] = view(V, "receivables")
    log["info"] = view(V, "info")
    log["held"] = held()
    s = sum(held().values()) + int(log["info"]["idle"]) / U
    step("books: idle + markets = total", abs(s - int(log["info"]["total_assets"]) / U) < 0.0001, total=s, receivables=log["receivables_after"])
    finish(0)


if __name__ == "__main__":
    main()
