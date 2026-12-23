#!/usr/bin/env python3
"""E2E на Linux: собранный бинарник против tools/mock_server.py в сессии пользователя.

Окно управляется через AT-SPI (дерево доступности WebKitGTK), трей — через D-Bus
(StatusNotifierItem + com.canonical.dbusmenu), сервер проверяется по /_mock/state.
Ссылки не открываются: в PATH подкладывается фиктивный xdg-open.

    tools/build-linux.sh && python3 tools/e2e_linux.py [--skip-discord]

Нужны: python3-gobject, at-spi2, графическая сессия (Wayland или X11), сеть для фолбэка на Discord.
Настройки и кэш программы — в изолированных XDG_CONFIG_HOME/XDG_CACHE_HOME/XDG_DATA_HOME под /tmp/spz-e2e;
~/.config/autostart общий (так его пишет плагин автозапуска): тест удаляет только созданные им файлы.
Каталог мока — только Linux-записи: игры, запущенные под Wine другими тестами на этой машине, не мешают.
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, Gio, GLib  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
BIN = Path(os.environ.get("SPOTEEZ_BIN", ROOT / "dist/linux/spoteez-presence"))
WORK = Path("/tmp/spz-e2e")
PORT = 8787
API = f"http://127.0.0.1:{PORT}"
HOME = Path.home()
XDG = {"XDG_CONFIG_HOME": WORK / "xdg/config", "XDG_CACHE_HOME": WORK / "xdg/cache",
       "XDG_DATA_HOME": WORK / "xdg/data"}
APP_DIRS = [d / "cc.spoteez.presence" for d in XDG.values()]
CONFIG = APP_DIRS[0] / "config.json"
CACHE = APP_DIRS[1]
AUTOSTART_DIR = HOME / ".config/autostart"
CHANNEL_URL = "https://t.me/spoteezy"
CS2, DOTA = "1158877933042143272", "356875988589740042"

procs = []  # всё, что запустил сам тест
results = []
bus = Gio.bus_get_sync(Gio.BusType.SESSION)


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


def step(name):
    def deco(fn):
        def run(*a, **kw):
            t = time.time()
            log(f"▶ {name}")
            fn(*a, **kw)
            results.append((name, round(time.time() - t, 1)))
            log(f"  ✓ {name}")
        return run
    return deco


# --- процессы ------------------------------------------------------------------------------

def app_env():
    e = dict(os.environ)
    rt = e.setdefault("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
    if not e.get("WAYLAND_DISPLAY") and not e.get("DISPLAY"):
        e["WAYLAND_DISPLAY"] = "wayland-0"
    e.setdefault("DBUS_SESSION_BUS_ADDRESS", f"unix:path={rt}/bus")
    e.update(SPOTEEZ_API_URL=API, SPOTEEZ_LANG="ru", PATH=f"{WORK}/bin:{e['PATH']}")
    e.update({k: str(v) for k, v in XDG.items()})
    return e


def start_app(*args):
    out = open(WORK / "app.log", "a")
    out.write(f"\n===== start {' '.join(args)} =====\n")
    out.flush()
    p = subprocess.Popen([str(BIN), *args], env=app_env(), stdout=out, stderr=subprocess.STDOUT)
    procs.append(p)
    return p


def start_mock(*extra):
    out = open(WORK / "mock.log", "a")
    p = subprocess.Popen([sys.executable, str(ROOT / "tools/mock_server.py"), "--port", str(PORT),
                          "--interval", "10", "--approve-after", "3", "--catalog-os", "linux", *extra],
                         stdout=out, stderr=subprocess.STDOUT)
    procs.append(p)
    wait(lambda: _ping(), 5, "mock is up", 0.1)
    return p


def _ping():
    try:
        urllib.request.urlopen(f"{API}/_mock/state", timeout=1).read()
        return True
    except OSError:
        return False


def start_game(name):
    exe = WORK / "games" / name
    exe.parent.mkdir(parents=True, exist_ok=True)
    if not exe.exists():
        shutil.copy("/bin/sleep", exe)
    p = subprocess.Popen([str(exe), "3600"])
    procs.append(p)
    return p


def proc_start_time(pid):
    with open(f"/proc/{pid}/stat") as f:
        ticks = int(f.read().rsplit(")", 1)[1].split()[19])
    btime = next(int(line.split()[1]) for line in open("/proc/stat") if line.startswith("btime"))
    return btime + ticks // os.sysconf("SC_CLK_TCK")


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


def mem(pid):
    rss = pss = 0
    for p in tree(pid):
        try:
            for line in open(f"/proc/{p}/smaps_rollup"):
                if line.startswith("Rss:"):
                    rss += int(line.split()[1])
                elif line.startswith("Pss:"):
                    pss += int(line.split()[1])
        except OSError:
            pass
    return rss // 1024, pss // 1024


def cpu_ticks(pid):
    total = 0
    for p in tree(pid):
        try:
            with open(f"/proc/{p}/stat") as f:
                v = f.read().rsplit(")", 1)[1].split()
            total += int(v[11]) + int(v[12])
        except OSError:
            pass
    return total


def measure(pid, seconds, label):
    t0, c0 = time.time(), cpu_ticks(pid)
    time.sleep(seconds)
    dt, dc = time.time() - t0, cpu_ticks(pid) - c0
    cpu = 100.0 * dc / os.sysconf("SC_CLK_TCK") / dt
    rss, pss = mem(pid)
    names = []
    for p in tree(pid):
        try:
            names.append(open(f"/proc/{p}/comm").read().strip())
        except OSError:
            pass
    m = {"label": label, "rss_mb": rss, "pss_mb": pss, "cpu_pct": round(cpu, 3), "seconds": round(dt),
         "processes": names}
    log(f"  {label}: RSS {rss} MB, PSS {pss} MB, CPU {cpu:.3f}% за {dt:.0f} с, процессы: {', '.join(names)}")
    return m


# --- мок ----------------------------------------------------------------------------------

def mock_state():
    return json.load(urllib.request.urlopen(f"{API}/_mock/state", timeout=3))


def mock_post(path, body=None):
    req = urllib.request.Request(f"{API}{path}", data=json.dumps(body or {}).encode(), method="POST",
                                 headers={"Content-Type": "application/json"})
    return json.load(urllib.request.urlopen(req, timeout=3))


def heartbeats():
    return mock_state()["heartbeats"]


def rejected():
    return mock_state()["rejected"]


def wait_heartbeat(since, pred, timeout, msg):
    def f():
        hb = heartbeats()[since:]
        return next((h for h in hb if pred(h)), None)
    return wait(f, timeout, msg)


def is_game(gid):
    return lambda h: h["game"] and h["game"]["id"] == gid


def is_null(h):
    return h["game"] is None


# --- окно (AT-SPI) ------------------------------------------------------------------------

def atspi_app(pid):
    """Окно живёт в дочернем процессе `--ui`: берём приложение из дерева процессов, у которого есть окна."""
    pids = set(tree(pid))
    d = Atspi.get_desktop(0)
    found = None
    for i in range(d.get_child_count()):
        a = d.get_child_at_index(i)
        try:
            if a is not None and a.get_process_id() in pids:
                Atspi.Accessible.clear_cache(a)
                if a.get_child_count() > 0:
                    return a
                found = a
        except GLib.Error:
            pass
    return found


def walk(n):
    stack = [n]
    while stack:
        x = stack.pop()
        if x is None:
            continue
        yield x
        try:
            stack.extend(x.get_child_at_index(i) for i in range(x.get_child_count() - 1, -1, -1))
        except GLib.Error:
            pass


CONTROL_ROLES = {"button", "push button", "check box", "toggle button", "switch"}


def window_open(pid):
    a = atspi_app(pid)
    if not a:
        return False
    try:
        return any(a.get_child_at_index(i).get_role_name() == "frame" for i in range(a.get_child_count()))
    except (GLib.Error, AttributeError):
        return False


def node(pid, name):
    a = atspi_app(pid)
    for n in walk(a) if a else []:
        try:
            if n.get_name() == name and n.get_role_name() in CONTROL_ROLES:
                return n
        except GLib.Error:
            pass
    return None


def click(pid, name):
    n = wait(lambda: node(pid, name), 10, f"control {name!r}")
    n.get_action_iface().do_action(0)


def checked(pid, name):
    s = node(pid, name).get_state_set()
    return s.contains(Atspi.StateType.CHECKED) or s.contains(Atspi.StateType.PRESSED)


def page_text(pid):
    a = atspi_app(pid)
    parts = []
    for n in walk(a) if a else []:
        try:
            if n.get_name():
                parts.append(n.get_name())
            t = n.get_text_iface()
            if t is not None:
                parts.append(Atspi.Text.get_text(t, 0, Atspi.Text.get_character_count(t)))
        except GLib.Error:
            pass
    return "\n".join(parts)


def wait_text(pid, text, timeout=10):
    return wait(lambda: text in page_text(pid), timeout, f"window shows {text!r}")


# --- трей (StatusNotifierItem + dbusmenu) -------------------------------------------------

def call(name, path, iface, method, args=None, reply=None):
    return bus.call_sync(name, path, iface, method, args, reply, Gio.DBusCallFlags.NONE, 3000, None).unpack()


def tray_item(pid):
    items = call("org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher", "org.freedesktop.DBus.Properties", "Get",
                 GLib.Variant("(ss)", ("org.kde.StatusNotifierWatcher", "RegisteredStatusNotifierItems")))[0]
    for it in items:
        name, _, path = it.partition("/")
        try:
            owner_pid = call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                             "GetConnectionUnixProcessID", GLib.Variant("(s)", (name,)))[0]
        except GLib.Error:
            continue
        if owner_pid == pid:
            return name, "/" + path
    return None


def tray_menu(pid):
    item = tray_item(pid)
    if not item:
        return []
    name, path = item
    menu = call(name, path, "org.freedesktop.DBus.Properties", "Get",
                GLib.Variant("(ss)", ("org.kde.StatusNotifierItem", "Menu")))[0]
    layout = call(name, menu, "com.canonical.dbusmenu", "GetLayout", GLib.Variant("(iias)", (0, -1, [])))[1]
    out = []

    def rec(entry):
        mid, props, kids = entry
        if "label" in props:
            out.append({"id": mid, "label": props["label"], "enabled": props.get("enabled", True)})
        for k in kids:
            rec(k)
    rec(layout)
    return out


def tray_status(pid):
    menu = tray_menu(pid)
    return menu[0]["label"] if menu else None


def wait_tray(pid, label, timeout=10):
    return wait(lambda: tray_status(pid) == label, timeout, f"tray status {label!r} (now {tray_status(pid)!r})")


def tray_click(pid, label):
    name, path = tray_item(pid)
    menu = call(name, path, "org.freedesktop.DBus.Properties", "Get",
                GLib.Variant("(ss)", ("org.kde.StatusNotifierItem", "Menu")))[0]
    item = next(i for i in tray_menu(pid) if i["label"] == label)
    call(name, menu, "com.canonical.dbusmenu", "Event",
         GLib.Variant("(isvu)", (item["id"], "clicked", GLib.Variant("i", 0), int(time.time()))))


# --- закрытие окна средствами KWin (только окно нашего процесса) --------------------------

def close_window(pid):
    script = WORK / "close.js"
    script.write_text(
        f"const pids = {json.dumps(tree(pid))};"
        "for (const w of workspace.windowList()) {"
        " if (pids.includes(w.pid) && w.caption === 'SpoTEEZ Presence') w.closeWindow(); }")
    plugin = f"spz-e2e-close-{pid}"
    sid = call("org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting", "loadScript",
               GLib.Variant("(ss)", (str(script), plugin)))[0]
    call("org.kde.KWin", f"/Scripting/Script{sid}", "org.kde.kwin.Script", "run")
    time.sleep(0.5)
    call("org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting", "unloadScript", GLib.Variant("(s)", (plugin,)))


# --- сценарий -----------------------------------------------------------------------------

def opened_urls():
    p = WORK / "opened.log"
    return p.read_text().splitlines() if p.exists() else []


def config():
    return json.loads(CONFIG.read_text()) if CONFIG.exists() else {}


def autostart_files():
    if not AUTOSTART_DIR.exists():
        return set()
    out = set()
    for p in AUTOSTART_DIR.glob("*.desktop"):
        try:
            if str(BIN) in p.read_text(errors="ignore"):
                out.add(p)
        except OSError:
            pass
    return out


def foreign_instances():
    """Запущенные не тестом экземпляры программы: single-instance отдал бы им наш запуск."""
    out = []
    for d in os.listdir("/proc"):
        if d.isdigit():
            try:
                if os.path.basename(os.readlink(f"/proc/{d}/exe")) == "spoteez-presence":
                    out.append(int(d))
            except OSError:
                pass
    return out


def quit_via_tray(app):
    tray_click(app.pid, "Выход")
    app.wait(10)


def pair(app, approve=True):
    n_urls = len(opened_urls())
    click(app.pid, "Подключить через Telegram")
    url = wait(lambda: opened_urls()[n_urls:], 10, "pairing link opened")[0]
    check("https://t.me/SpoTEEZbot?start=pc_" in url, f"unexpected url {url}")
    code = url.rsplit("pc_", 1)[1]
    wait_text(app.pid, f"{code[:4]} {code[4:]}")
    if approve:
        wait(lambda: config().get("token"), 15, "token saved after approval")
    return code


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--skip-discord", action="store_true", help="не проверять фолбэк на каталог Discord")
    args = ap.parse_args()

    check(BIN.exists(), f"нет бинарника {BIN}: tools/build-linux.sh")
    check(not _ping(), f"порт {PORT} занят — уже запущен мок или чужой e2e")
    check(not foreign_instances(), f"уже запущена программа (pid {foreign_instances()}) — закройте её")
    for d in APP_DIRS:
        shutil.rmtree(d, ignore_errors=True)
    for f in ("app.log", "mock.log", "opened.log"):
        (WORK / f).unlink(missing_ok=True)
    (WORK / "bin").mkdir(parents=True, exist_ok=True)
    shim = WORK / "bin/xdg-open"
    shim.write_text(f'#!/bin/sh\necho "$*" >> {WORK}/opened.log\n')
    shim.chmod(0o755)
    autostart_before = autostart_files()
    metrics = []
    mock = start_mock()
    app = None
    try:
        app = start_app()

        @step("первый запуск: окно привязки и трей «Не подключено»")
        def _():
            wait(lambda: window_open(app.pid), 15, "window")
            wait_text(app.pid, "Покажите друзьям, во что вы играете")
            wait_tray(app.pid, "Не подключено")
            check(not next(i for i in tray_menu(app.pid) if i["label"] == "Пауза")["enabled"],
                  "pause disabled when not paired")
        _()

        @step("привязка: ссылка, код в окне, подтверждение, токен 0600")
        def _():
            pair(app)
            mode = CONFIG.stat().st_mode & 0o777
            check(mode == 0o600, f"config mode {oct(mode)}")
            wait_text(app.pid, "@vasya")
            dev = mock_state()["devices"]["1"]
            check(dev["os"] == "linux" and dev["name"], f"device {dev}")
            wait_tray(app.pid, "Ничего не запущено", 20)
        _()

        cs2 = start_game("teez-cs2")

        @step("обнаружение игры: пульс сразу, started_at = время запуска процесса, окно и трей")
        def _():
            h = wait_heartbeat(0, is_game(CS2), 20, "CS2 heartbeat")
            check(h["game"]["icon_hash"] == "558f5a26ecb3b17c3dea3d15c1df537a", h)
            check(abs(h["started_at"] - proc_start_time(cs2.pid)) <= 1, f"started_at {h} vs {proc_start_time(cs2.pid)}")
            wait_text(app.pid, "Counter-Strike 2")
            wait_tray(app.pid, "Играет: Counter-Strike 2")
        _()

        @step("пульс каждые interval (10 с из ответа мока)")
        def _():
            n = len(heartbeats())
            wait(lambda: len(heartbeats()) >= n + 2, 30, "two more heartbeats")
            hb = heartbeats()
            gaps = [round(b["t"] - a["t"], 1) for a, b in zip(hb[n - 1:], hb[n:])]
            check(all(9 <= g <= 12 for g in gaps), f"gaps {gaps}")
            check(all(is_game(CS2)(h) for h in hb[n:]), "still CS2")
            log(f"  интервалы: {gaps}")
        _()

        dota = start_game("teez-dota2")

        @step("смена игры: запущенная последней — Dota 2")
        def _():
            n = len(heartbeats())
            wait_heartbeat(n, is_game(DOTA), 20, "Dota heartbeat")
            wait_tray(app.pid, "Играет: Dota 2")
        _()

        @step("закрытие Dota 2 → снова CS2 со старым started_at")
        def _():
            n = len(heartbeats())
            dota.kill()
            dota.wait()
            h = wait_heartbeat(n, is_game(CS2), 20, "back to CS2")
            check(abs(h["started_at"] - proc_start_time(cs2.pid)) <= 1, "old started_at")
        _()

        @step("закрытие игры → ровно один null")
        def _():
            n = len(heartbeats())
            cs2.kill()
            cs2.wait()
            wait_heartbeat(n, is_null, 20, "null heartbeat")
            wait_tray(app.pid, "Ничего не запущено")
            time.sleep(25)
            after = heartbeats()[n:]
            first_null = next(i for i, h in enumerate(after) if is_null(h))
            # до обнаружения закрытия (опрос раз в 15 с) мог уйти плановый пульс CS2
            check(all(is_game(CS2)(h) for h in after[:first_null]), f"before null: {after}")
            check(len(after) == first_null + 1, f"heartbeats after null: {after[first_null:]}")
        _()

        cs2 = start_game("teez-cs2")

        @step("пауза из окна → null и тишина; «Продолжить» из трея → снова игра")
        def _():
            wait_heartbeat(len(heartbeats()), is_game(CS2), 20, "CS2 again")
            n = len(heartbeats())
            click(app.pid, "Поставить на паузу")
            wait_heartbeat(n, is_null, 5, "null on pause")
            wait_tray(app.pid, "Пауза")
            check(any(i["label"] == "Продолжить" for i in tray_menu(app.pid)), "tray shows Продолжить")
            check(config()["paused"] is True, "paused saved")
            time.sleep(22)
            check(len(heartbeats()) == n + 1, f"silence while paused: {heartbeats()[n:]}")
            tray_click(app.pid, "Продолжить")
            wait_heartbeat(n + 1, is_game(CS2), 5, "CS2 after resume")
            wait_tray(app.pid, "Играет: Counter-Strike 2")
            wait(lambda: node(app.pid, "Поставить на паузу"), 5, "window button follows tray")
        _()

        @step("подписка: 403 → экран и трей, «Открыть канал», «Я подписался», повтор раз в минуту")
        def _():
            r0, n = len(rejected()), len(heartbeats())
            mock_post("/_mock/config", {"require_subscription": True})
            first = wait(lambda: rejected()[r0:], 15, "heartbeat rejected with 403")[0]
            check(is_game(CS2)(first), f"rejected pulse carries the game: {first}")
            wait_text(app.pid, "Подпишитесь на канал")
            wait_text(app.pid, "@spoteezy")
            wait_text(app.pid, "«Counter-Strike 2» запущена")
            wait_tray(app.pid, "Нужна подписка на канал")
            check(not mock_state()["sessions"], "session is closed on the server")
            n_urls = len(opened_urls())
            click(app.pid, "Открыть канал")
            url = wait(lambda: opened_urls()[n_urls:], 5, "channel link opened")[0]
            check(url == CHANNEL_URL, f"opened {url}")
            r1 = len(rejected())
            click(app.pid, "Я подписался")
            manual = wait(lambda: rejected()[r1:], 5, "immediate retry on the button")[0]
            wait_text(app.pid, "Подписка пока не найдена", 5)
            auto = wait(lambda: rejected()[r1 + 1:], 75, "automatic retry")[0]
            gap = auto["t"] - manual["t"]
            log(f"  автоповтор через {gap:.1f} с после кнопки")
            check(58 <= gap <= 66, f"retry gap {gap}")
            check(len(heartbeats()) == n, "nothing accepted while not subscribed")
            mock_post("/_mock/config", {"require_subscription": False})
            click(app.pid, "Я подписался")
            wait_heartbeat(n, is_game(CS2), 5, "CS2 accepted right after the button")
            wait_tray(app.pid, "Играет: Counter-Strike 2")
            wait_text(app.pid, "Поставить на паузу")
        _()

        @step("автозапуск: переключатель создаёт и удаляет ~/.config/autostart/*.desktop с --hidden")
        def _():
            click(app.pid, "Настройки")
            click(app.pid, "Запускать при входе в систему")
            new = wait(lambda: autostart_files() - autostart_before, 5, "desktop file")
            f = next(iter(new))
            text = f.read_text()
            log(f"  {f}:\n" + "\n".join("    " + line for line in text.splitlines()))
            check("--hidden" in text, "Exec has --hidden")
            wait(lambda: checked(app.pid, "Запускать при входе в систему"), 5, "switch on")
            click(app.pid, "Запускать при входе в систему")
            wait(lambda: not (autostart_files() - autostart_before), 5, "desktop file removed")
            click(app.pid, "Назад")
        _()

        @step("второй запуск: тот же экземпляр, окно на месте, новый процесс выходит")
        def _():
            second = start_app()
            check(second.wait(10) == 0, "second instance exits 0")
            check(app.poll() is None and window_open(app.pid), "first instance alive with window")
        _()

        @step("замер: окно открыто (экран «подключено», игра идёт)")
        def _():
            time.sleep(3)
            metrics.append(measure(app.pid, 30, "с окном (мини-каталог)"))
        _()

        @step("закрытие окна уничтожает webview, программа и пульсы живут")
        def _():
            close_window(app.pid)
            wait(lambda: not window_open(app.pid), 10, "window closed")
            wait(lambda: tree(app.pid) == [app.pid], 15, "window process and WebKit exited")
            check(app.poll() is None, "app still running")
            n = len(heartbeats())
            wait_heartbeat(n, is_game(CS2), 15, "heartbeats continue")
            metrics.append(measure(app.pid, 30, "после закрытия окна (мини-каталог)"))
            hidden = start_app("--hidden")
            check(hidden.wait(10) == 0, "hidden second instance exits")
            time.sleep(2)
            check(not window_open(app.pid), "--hidden does not open window")
        _()

        @step("401 → токен забыт, трей «Не подключено», окно снова на привязке")
        def _():
            mock_post("/_mock/revoke")
            wait(lambda: not config().get("token"), 20, "token removed")
            wait_tray(app.pid, "Не подключено")
            n = len(heartbeats())
            time.sleep(12)
            check(len(heartbeats()) == n, "no heartbeats after 401")
            start_app().wait(10)
            wait(lambda: window_open(app.pid), 10, "window reopened")
            wait_text(app.pid, "Подключить через Telegram")
        _()

        @step("отказ в Telegram → сообщение об отмене")
        def _():
            mock_post("/_mock/config", {"approve_after": -1})
            code = pair(app, approve=False)
            wait_tray(app.pid, "Ждём подтверждения в Telegram")
            mock_post(f"/_mock/reject?code={code}")
            wait_text(app.pid, "Подключение отменено в Telegram.")
            wait_tray(app.pid, "Не подключено")
        _()

        @step("нет сети при ожидании → предупреждение; сервер забыл код (410) → «Код истёк»")
        def _():
            nonlocal mock
            pair(app, approve=False)
            mock.terminate()
            mock.wait()
            wait_text(app.pid, "Нет связи с сервером, пробуем ещё", 10)
            mock = start_mock("--approve-after", "-1")
            wait_text(app.pid, "Код истёк. Нажмите кнопку, чтобы получить новый.", 10)
        _()

        @step("привязка заново и «Отвязать» с подтверждением → DELETE /device")
        def _():
            mock_post("/_mock/config", {"approve_after": 2})
            pair(app)
            wait_text(app.pid, "@vasya")
            click(app.pid, "Настройки")
            click(app.pid, "Отвязать компьютер")
            click(app.pid, "Отвязать")
            wait(lambda: mock_state()["devices"]["1"].get("unlinked"), 10, "device unlinked on server")
            wait(lambda: not config().get("token"), 5, "token removed")
            wait_text(app.pid, "Подключить через Telegram")
        _()

        @step("«Выход» из трея во время игры → последний null и завершение")
        def _():
            pair(app)
            wait_heartbeat(len(heartbeats()), is_game(CS2), 25, "CS2 after re-pair")
            n = len(heartbeats())
            quit_via_tray(app)
            hb = heartbeats()[n:]
            check(hb and is_null(hb[-1]), f"final null: {hb}")
        _()

        @step("каталог: устаревший кэш → If-None-Match → 304")
        def _():
            nonlocal app
            meta = CACHE / "games-v3.meta.json"
            m = json.loads(meta.read_text())
            check(m["etag"], "etag cached")
            m["fetched_at"] = 0
            meta.write_text(json.dumps(m))
            app = start_app("--hidden")
            wait(lambda: "games: 304" in (WORK / "mock.log").read_text(), 15, "304 from mock")
            wait_heartbeat(len(heartbeats()), is_game(CS2), 25, "detects from cached catalog")
            time.sleep(1)
            check(not window_open(app.pid), "--hidden: no window")
            quit_via_tray(app)
        _()

        @step("подписка без игры: subscribed=false из /me → проверочный пульс null → трей")
        def _():
            nonlocal app
            cs2.kill()
            cs2.wait()
            mock_post("/_mock/config", {"require_subscription": True})
            r0 = len(rejected())
            app = start_app("--hidden")
            probe = wait(lambda: rejected()[r0:], 20, "probe pulse after /me")[0]
            check(probe["game"] is None, f"idle probe is null: {probe}")
            wait_tray(app.pid, "Нужна подписка на канал")
            start_app().wait(10)
            wait(lambda: window_open(app.pid), 10, "window")
            wait_text(app.pid, "Подпишитесь на канал")
            mock_post("/_mock/config", {"require_subscription": False})
            n = len(heartbeats())
            click(app.pid, "Я подписался")
            wait_heartbeat(n, is_null, 5, "null accepted")
            wait_text(app.pid, "Ничего не запущено")
            wait_tray(app.pid, "Ничего не запущено")
            quit_via_tray(app)
        _()

        if not args.skip_discord:
            @step("каталог: наш эндпоинт 404 → каталог Discord, сжатый на клиенте; замеры в простое")
            def _():
                nonlocal app
                mock_post("/_mock/config", {"games": "404"})
                shutil.rmtree(CACHE)
                cs2.kill()
                app = start_app("--hidden")
                wait(lambda: "catalog: updated discord-" in (WORK / "app.log").read_text(), 180, "discord fallback")
                games = json.loads((CACHE / "games-v3.json").read_text())["games"]
                log(f"  каталог Discord: {len(games)} игр, {(CACHE / 'games-v3.json').stat().st_size // 1024} KiB на диске")
                check(len(games) > 5000, "full catalog")
                time.sleep(5)
                metrics.append(measure(app.pid, 60, "фон без окна (полный каталог Discord)"))
                start_app().wait(10)
                wait(lambda: window_open(app.pid), 10, "window")
                time.sleep(3)
                metrics.append(measure(app.pid, 30, "с окном (полный каталог Discord)"))
                close_window(app.pid)
                wait(lambda: not window_open(app.pid), 10, "window closed")
                time.sleep(5)
                metrics.append(measure(app.pid, 30, "после закрытия окна (полный каталог Discord)"))
                quit_via_tray(app)
            _()
    except Fail as e:
        log(f"✗ FAIL: {e}")
        log("--- app.log (tail) ---\n" + "\n".join((WORK / "app.log").read_text().splitlines()[-30:]))
        log("--- mock.log (tail) ---\n" + "\n".join((WORK / "mock.log").read_text().splitlines()[-20:]))
        return 1
    finally:
        for p in procs:
            if p.poll() is None:
                p.kill()
                p.wait()
        for f in autostart_files() - autostart_before:
            f.unlink()
        for d in APP_DIRS:
            shutil.rmtree(d, ignore_errors=True)
        (WORK / "metrics.json").write_text(json.dumps(metrics, ensure_ascii=False, indent=1))
    log(f"OK: {len(results)} шагов")
    for name, sec in results:
        print(f"  ✓ {name} ({sec} с)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
