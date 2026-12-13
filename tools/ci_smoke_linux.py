#!/usr/bin/env python3
"""Смоук-тест Linux-сборки без GUI-автоматизации (CI): программа с `--hidden` против мока.

    xvfb-run -a dbus-run-session -- python3 tools/ci_smoke_linux.py --bin path/to/spoteez-presence
    xvfb-run -a dbus-run-session -- python3 tools/ci_smoke_linux.py --bin SpoTEEZ-Presence.AppImage

Проверяется по /_mock/state, файлам и дереву процессов:
  трей без хоста StatusNotifierItem → окно открывается само; фиктивная игра → пульс со временем запуска
  процесса; Steam: RunningAppID из фиктивного ~/.steam/registry.vdf (при запущенном «steam»), reaper
  `SteamLaunch AppId=` важнее; закрытие → один null; 403 subscription_required → повтор раз в минуту,
  после подписки пульс проходит; 401 → токен удалён.

HOME, XDG_* — временные: настоящие настройки и автозапуск не трогаются.
"""

import argparse
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CS2, HADES = "1158877933042143272", "1402418342127472751"
REGISTRY = """"Registry"
{
\t"HKCU"
\t{
\t\t"Software"
\t\t{
\t\t\t"Valve"
\t\t\t{
\t\t\t\t"Steam"
\t\t\t\t{
\t\t\t\t\t"language"\t\t"english"
\t\t\t\t\t"RunningAppID"\t\t"%s"
\t\t\t\t}
\t\t\t}
\t\t}
\t}
}
"""

procs = []
results = []


def log(msg):
    print(time.strftime("%H:%M:%S"), msg, flush=True)


class Fail(Exception):
    pass


def check(cond, msg):
    if not cond:
        raise Fail(msg)


def wait(cond, timeout, msg, every=0.5):
    end = time.time() + timeout
    while time.time() < end:
        v = cond()
        if v:
            return v
        time.sleep(every)
    raise Fail(f"timeout {timeout}s: {msg}")


def tree(pid):
    kids = {}
    for d in os.listdir("/proc"):
        if d.isdigit():
            try:
                with open(f"/proc/{d}/stat") as f:
                    kids.setdefault(int(f.read().rsplit(")", 1)[1].split()[1]), []).append(int(d))
            except OSError:
                pass
    out, stack = [], [pid]
    while stack:
        p = stack.pop()
        out.append(p)
        stack.extend(kids.get(p, []))
    return out


def cmdline(pid):
    try:
        return open(f"/proc/{pid}/cmdline", "rb").read().split(b"\0")
    except OSError:
        return []


def proc_start_time(pid):
    with open(f"/proc/{pid}/stat") as f:
        ticks = int(f.read().rsplit(")", 1)[1].split()[19])
    btime = next(int(line.split()[1]) for line in open("/proc/stat") if line.startswith("btime"))
    return btime + ticks // os.sysconf("SC_CLK_TCK")


class Mock:
    def __init__(self, port, work):
        self.api = f"http://127.0.0.1:{port}"
        p = subprocess.Popen([sys.executable, str(ROOT / "tools/mock_server.py"), "--port", str(port), "--interval", "10",
                              "--catalog-os", "linux"], stdout=open(work / "mock.log", "w"), stderr=subprocess.STDOUT)
        procs.append(p)
        wait(self.up, 10, "mock is up", 0.1)

    def up(self):
        try:
            self.state()
            return True
        except OSError:
            return False

    def state(self):
        return json.load(urllib.request.urlopen(f"{self.api}/_mock/state", timeout=3))

    def post(self, path, body=None):
        req = urllib.request.Request(f"{self.api}{path}", data=json.dumps(body or {}).encode(), method="POST",
                                     headers={"Content-Type": "application/json"})
        return json.load(urllib.request.urlopen(req, timeout=3))

    def heartbeats(self):
        return self.state()["heartbeats"]

    def rejected(self):
        return self.state()["rejected"]

    def wait_heartbeat(self, since, pred, timeout, msg):
        return wait(lambda: next((h for h in self.heartbeats()[since:] if pred(h)), None), timeout, msg)


def is_game(gid):
    return lambda h: h["game"] and h["game"]["id"] == gid


def is_null(h):
    return h["game"] is None


def spawn(argv, **kw):
    p = subprocess.Popen(argv, **kw)
    procs.append(p)
    return p


def fake_process(path):
    """Копия /bin/sleep под нужным именем: `comm` и путь как у настоящего процесса."""
    path.parent.mkdir(parents=True, exist_ok=True)
    if not path.exists():
        shutil.copy("/bin/sleep", path)
    return spawn([str(path), "3600"])


def step(name, fn):
    t = time.time()
    log(f"▶ {name}")
    fn()
    results.append((name, round(time.time() - t, 1)))
    log(f"  ✓ {name}")


def kill_tree(p):
    for pid in reversed(tree(p.pid)):
        try:
            os.kill(pid, signal.SIGKILL)
        except OSError:
            pass
    p.wait()


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--bin", required=True)
    ap.add_argument("--port", type=int, default=8787)
    ap.add_argument("--quick", action="store_true", help="без проверки подписки (минутные ожидания)")
    ap.add_argument("--keep", action="store_true", help="не удалять рабочий каталог")
    args = ap.parse_args()

    work = Path(tempfile.mkdtemp(prefix="spz-smoke-"))
    home = work / "home"
    xdg = {"XDG_CONFIG_HOME": home / ".config", "XDG_CACHE_HOME": home / ".cache", "XDG_DATA_HOME": home / ".local/share"}
    for d in xdg.values():
        d.mkdir(parents=True)
    config = xdg["XDG_CONFIG_HOME"] / "cc.spoteez.presence/config.json"
    registry = home / ".steam/registry.vdf"
    binary = str(Path(args.bin).resolve())
    log(f"work dir {work}, binary {binary}")

    mock = Mock(args.port, work)
    app = None
    try:
        seed = mock.post("/_mock/seed", {"name": "ci"})
        config.parent.mkdir(parents=True)
        config.write_text(json.dumps({"token": seed["token"], "user": seed["user"], "paused": False}))
        config.chmod(0o600)
        env = dict(os.environ, HOME=str(home), SPOTEEZ_API_URL=mock.api, SPOTEEZ_LANG="ru", SPOTEEZ_LOG="debug",
                   APPIMAGE_EXTRACT_AND_RUN="1", **{k: str(v) for k, v in xdg.items()})
        app_log = work / "app.log"
        app = spawn([binary, "--hidden"], env=env, stdout=open(app_log, "w"), stderr=subprocess.STDOUT)

        def no_tray_window():
            ui = wait(lambda: [p for p in tree(app.pid) if b"--ui" in cmdline(p)], 40, "window process (--ui)")
            log(f"  окно открылось само: pid {ui[0]}")
            check("no StatusNotifierItem host" in app_log.read_text(), "log explains the missing tray")
            time.sleep(3)
            check(app.poll() is None, "app alive")
        step("нет трея (нет хоста StatusNotifierItem) → при --hidden окно открывается само", no_tray_window)

        cs2 = None

        def game():
            nonlocal cs2
            n = len(mock.heartbeats())
            cs2 = fake_process(work / "games/teez-cs2")
            h = mock.wait_heartbeat(n, is_game(CS2), 30, "CS2 heartbeat")
            check(abs(h["started_at"] - proc_start_time(cs2.pid)) <= 1, f"started_at {h['started_at']}")
            check(mock.state()["devices"]["1"]["name"] == "ci", "seeded device")
        step("фиктивная игра → пульс со временем запуска процесса", game)

        steam = None

        def steam_registry():
            nonlocal steam
            n = len(mock.heartbeats())
            cs2.kill()
            cs2.wait()
            mock.wait_heartbeat(n, is_null, 30, "null after the game exits")
            registry.parent.mkdir(parents=True, exist_ok=True)
            registry.write_text(REGISTRY % "1145360")
            time.sleep(16)
            check(not any(is_game(HADES)(h) for h in mock.heartbeats()[n:]), "Steam is not running: registry ignored")
            n = len(mock.heartbeats())
            t0 = int(time.time())
            steam = fake_process(work / "steam/ubuntu12_32/steam")
            h = mock.wait_heartbeat(n, is_game(HADES), 30, "Hades from RunningAppID")
            check(t0 - 1 <= h["started_at"] <= int(time.time()), f"first-seen start time {h['started_at']} vs {t0}")
        step("Steam: RunningAppID из registry.vdf при запущенном клиенте, время «впервые увидели»", steam_registry)

        def reaper():
            n = len(mock.heartbeats())
            r = spawn([sys.executable, "-c", "import time; time.sleep(3600)", "SteamLaunch", "AppId=730", "--", "/g/cs2"])
            time.sleep(3)
            registry.write_text(REGISTRY % "730")
            started = proc_start_time(r.pid)
            h = mock.wait_heartbeat(n, lambda h: is_game(CS2)(h) and abs(h["started_at"] - started) <= 1, 30,
                                    "CS2 from reaper SteamLaunch AppId=730 with the reaper's start time")
            time.sleep(16)
            late = [x for x in mock.heartbeats()[n:] if is_game(CS2)(x) and x["started_at"] != h["started_at"]]
            check(not late, f"RunningAppID=730 does not replace the reaper start time: {late}")
            n = len(mock.heartbeats())
            r.kill()
            r.wait()
            registry.write_text(REGISTRY % "0")
            mock.wait_heartbeat(n, is_null, 30, "null after Steam game exits")
            time.sleep(16)
            after = mock.heartbeats()[n:]
            first_null = next(i for i, x in enumerate(after) if is_null(x))
            # до очередного опроса (раз в 15 с) мог уйти плановый пульс игры
            check(all(is_game(CS2)(x) for x in after[:first_null]), f"before null: {after}")
            check(len(after) == first_null + 1, f"exactly one null: {after}")
        step("Steam: reaper SteamLaunch AppId важнее реестра; закрытие → один null", reaper)

        if not args.quick:
            def subscription():
                n = len(mock.heartbeats())
                g = fake_process(work / "games/teez-cs2")
                mock.wait_heartbeat(n, is_game(CS2), 30, "CS2 again")
                r0 = len(mock.rejected())
                mock.post("/_mock/config", {"require_subscription": True})
                first = wait(lambda: mock.rejected()[r0:], 20, "403 subscription_required")[0]
                check("subscription required" in app_log.read_text(), "logged")
                check(not mock.state()["sessions"], "session closed")
                second = wait(lambda: mock.rejected()[r0 + 1:], 75, "retry after a minute")[0]
                gap = second["t"] - first["t"]
                log(f"  повтор через {gap:.1f} с")
                check(58 <= gap <= 66, f"retry gap {gap}")
                n = len(mock.heartbeats())
                mock.post("/_mock/config", {"require_subscription": False})
                mock.wait_heartbeat(n, is_game(CS2), 70, "accepted after subscribing")
                g.kill()
                g.wait()
            step("403 subscription_required → повтор раз в минуту, после подписки пульс проходит", subscription)

        def revoked():
            mock.post("/_mock/revoke")
            fake_process(work / "games/teez-dota2")
            wait(lambda: not json.loads(config.read_text()).get("token"), 40, "token removed after 401")
            check(app.poll() is None, "app keeps running unpaired")
        step("401 → токен удалён, программа работает дальше", revoked)
    except Fail as e:
        log(f"✗ FAIL: {e}")
        for name in ("app.log", "mock.log"):
            p = work / name
            if p.exists():
                log(f"--- {name} (tail) ---\n" + "\n".join(p.read_text(errors="replace").splitlines()[-40:]))
        return 1
    finally:
        if app and app.poll() is None:
            kill_tree(app)
        for p in procs:
            if p.poll() is None:
                p.kill()
                p.wait()
        if not args.keep:
            shutil.rmtree(work, ignore_errors=True)
    log(f"OK: {len(results)} шагов")
    for name, sec in results:
        print(f"  ✓ {name} ({sec} с)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
