#!/usr/bin/env python3
"""Живая проверка на настоящей игре и замер ресурсов: бинарник с `--hidden` против мока с полным каталогом.

    python3 tools/live_linux.py --expect 1555078804370890823 [--bin dist/linux/spoteez-presence]
                                [--seconds 180] [--label after] [--discord-json /tmp/detectable.json]

Токен засевается в мок (/_mock/seed) и пишется в изолированный XDG_CONFIG_HOME, так что настоящие
~/.config и ~/.cache не трогаются. Ждёт пульс с игрой `--expect` (id приложения Discord), затем
меряет CPU и RSS/PSS дерева процессов программы. Останавливает только то, что запустил сам.
"""

import argparse
import json
import os
import signal
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def log(msg):
    print(time.strftime("%H:%M:%S"), msg, flush=True)


def children(pid):
    out = []
    for d in os.listdir("/proc"):
        if d.isdigit():
            try:
                with open(f"/proc/{d}/stat") as f:
                    if int(f.read().rsplit(")", 1)[1].split()[1]) == pid:
                        out.append(int(d))
            except OSError:
                pass
    return out


def tree(pid):
    out = [pid]
    for c in children(pid):
        out += tree(c)
    return out


def cpu_ticks(pids):
    total = 0
    for p in pids:
        try:
            with open(f"/proc/{p}/stat") as f:
                v = f.read().rsplit(")", 1)[1].split()
            total += int(v[11]) + int(v[12])
        except OSError:
            pass
    return total


def mem(pids):
    rss = pss = 0
    for p in pids:
        try:
            for line in open(f"/proc/{p}/smaps_rollup"):
                if line.startswith("Rss:"):
                    rss += int(line.split()[1])
                elif line.startswith("Pss:"):
                    pss += int(line.split()[1])
        except OSError:
            pass
    return round(rss / 1024, 1), round(pss / 1024, 1)


def proc_start_time(pid):
    with open(f"/proc/{pid}/stat") as f:
        ticks = int(f.read().rsplit(")", 1)[1].split()[19])
    btime = next(int(line.split()[1]) for line in open("/proc/stat") if line.startswith("btime"))
    return btime + ticks // os.sysconf("SC_CLK_TCK")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--bin", default=str(ROOT / "dist/linux/spoteez-presence"))
    ap.add_argument("--expect", required=True, help="id игры в каталоге Discord")
    ap.add_argument("--seconds", type=int, default=180, help="длительность замера CPU")
    ap.add_argument("--label", default="")
    ap.add_argument("--port", type=int, default=8797)
    ap.add_argument("--discord-json", default="/tmp/spz-linux/detectable.json")
    ap.add_argument("--work", default="/tmp/spz-live")
    args = ap.parse_args()

    work = Path(args.work)
    api = f"http://127.0.0.1:{args.port}"
    for sub in ("config", "cache", "data"):
        (work / sub).mkdir(parents=True, exist_ok=True)
    mock_cmd = [sys.executable, str(ROOT / "tools/mock_server.py"), "--port", str(args.port), "--games", "proxy",
                "--interval", "30"]
    if os.path.exists(args.discord_json):
        mock_cmd += ["--discord-json", args.discord_json]
    mock = subprocess.Popen(mock_cmd, stdout=open(work / "mock.log", "w"), stderr=subprocess.STDOUT)
    app = None
    try:
        for _ in range(50):
            try:
                urllib.request.urlopen(f"{api}/_mock/state", timeout=1)
                break
            except OSError:
                time.sleep(0.1)
        req = urllib.request.Request(f"{api}/_mock/seed", data=json.dumps({"name": os.uname().nodename}).encode(),
                                     method="POST")
        seed = json.load(urllib.request.urlopen(req, timeout=3))
        cfg_dir = work / "config/cc.spoteez.presence"
        cfg_dir.mkdir(parents=True, exist_ok=True)
        cfg = cfg_dir / "config.json"
        cfg.write_text(json.dumps({"token": seed["token"], "user": seed["user"], "paused": False}))
        cfg.chmod(0o600)

        env = dict(os.environ, SPOTEEZ_API_URL=api, SPOTEEZ_LOG="debug", XDG_CONFIG_HOME=str(work / "config"),
                   XDG_CACHE_HOME=str(work / "cache"), XDG_DATA_HOME=str(work / "data"))
        t0 = time.time()
        app = subprocess.Popen([args.bin, "--hidden"], env=env, stdout=open(work / "app.log", "w"),
                               stderr=subprocess.STDOUT)
        hb = None
        while time.time() - t0 < 180 and app.poll() is None:
            state = json.load(urllib.request.urlopen(f"{api}/_mock/state", timeout=3))
            hb = next((h for h in state["heartbeats"] if h["game"] and h["game"]["id"] == args.expect), None)
            if hb:
                break
            time.sleep(1)
        if not hb:
            log("FAIL: нет пульса с игрой " + args.expect)
            log((work / "app.log").read_text()[-3000:])
            return 1
        log(f"пульс через {time.time() - t0:.0f} с: {hb['game']['name']} (id {hb['game']['id']}), "
            f"started_at {hb['started_at']}")
        time.sleep(20)
        pids = tree(app.pid)
        c0, w0 = cpu_ticks(pids), time.time()
        time.sleep(args.seconds)
        pids = tree(app.pid)
        dt = time.time() - w0
        cpu = 100.0 * (cpu_ticks(pids) - c0) / os.sysconf("SC_CLK_TCK") / dt
        rss, pss = mem(pids)
        nprocs = sum(1 for d in os.listdir("/proc") if d.isdigit())
        res = {"label": args.label, "game": hb["game"]["name"], "started_at": hb["started_at"],
               "cpu_pct": round(cpu, 3), "rss_mb": rss, "pss_mb": pss, "seconds": round(dt), "system_procs": nprocs,
               "app_procs": len(pids)}
        log(json.dumps(res, ensure_ascii=False))
        scans = [line for line in (work / "app.log").read_text().splitlines() if "scan:" in line]
        if scans:
            log("последние опросы: " + " | ".join(s.split("scan:", 1)[1].strip() for s in scans[-3:]))
        with open(work / "results.jsonl", "a") as f:
            f.write(json.dumps(res, ensure_ascii=False) + "\n")
        return 0
    finally:
        if app and app.poll() is None:
            for p in reversed(tree(app.pid)):
                try:
                    os.kill(p, signal.SIGTERM)
                except OSError:
                    pass
            app.wait(10)
        mock.terminate()
        mock.wait()


if __name__ == "__main__":
    sys.exit(main())
