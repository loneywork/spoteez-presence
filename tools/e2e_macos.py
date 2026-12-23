#!/usr/bin/env python3
"""E2E на macOS: собранный .app против tools/mock_server.py (только stdlib).

    python3 tools/e2e_macos.py --app "src-tauri/target/.../SpoTEEZ Presence.app" [--out dir] [--skip-discord]

Программа запускается с подменёнными HOME и CFFIXED_USER_HOME во временном каталоге: настройки,
кэш, LaunchAgents и Steam (`registry.vdf`) — там же. Окно и меню строки меню управляются через
Accessibility (System Events из osascript), значок в строке меню нажимается настоящим кликом (CGEvent).
На раннерах GitHub эти права у агента есть; на своём Mac выдайте Terminal доступ
«Универсальный доступ» и «Запись экрана». Ссылку привязки система открывает в браузере;
в CI Safari после этого закрывается.

Результаты в --out: results.json, metrics.json, app.log, mock.log, screenshots/*.png.
"""

import argparse
import ctypes
import json
import os
import plistlib
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PORT = 8787
API = f"http://127.0.0.1:{PORT}"
CS2, DOTA, HADES = "1158877933042143272", "356875988589740042", "1402418342127472751"
CI = bool(os.environ.get("CI"))

# Каталог мока + записи darwin (как в каталоге Discord: бандл или путь к бандлу) и игра только со Steam AppId.
MOCK = r"""
import sys
sys.path.insert(0, sys.argv[1])
import mock_server as m
games = {g["id"]: g for g in m.MINI_CATALOG["games"]}
games["%(cs2)s"]["executables"].append({"os": "darwin", "name": "teez cs2.app"})
games["%(dota)s"]["executables"].append({"os": "darwin", "name": "osx64/teez-dota2.app"})
if "%(hades)s" not in games:
    m.MINI_CATALOG["games"].append({"id": "%(hades)s", "name": "Hades", "icon_hash": "88f408a5a858b71d27091722deedb256",
                                    "executables": [], "steam": "1145360"})
sys.argv = ["mock_server.py"] + sys.argv[2:]
m.main()
""" % {"cs2": CS2, "dota": DOTA, "hades": HADES}

procs = []
results = []
args = None
WORK = HOME = OUT = BIN = APP = None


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
        t = time.time()
        log(f"▶ {name}")
        fn()
        results.append({"step": name, "seconds": round(time.time() - t, 1)})
        log(f"  ✓ {name}")
    return deco


# --- процессы ------------------------------------------------------------------------------

def app_env():
    e = dict(os.environ)
    e.update(HOME=str(HOME), CFFIXED_USER_HOME=str(HOME), SPOTEEZ_API_URL=API, SPOTEEZ_LANG="ru",
             SPOTEEZ_LOG="info")
    return e


def start_app(*a, arch=None):
    out = open(OUT / "app.log", "a")
    out.write(f"\n===== start {' '.join(a)} =====\n")
    out.flush()
    cmd = (["arch", f"-{arch}"] if arch else []) + [str(BIN), *a]
    p = subprocess.Popen(cmd, env=app_env(), stdout=out, stderr=subprocess.STDOUT)
    procs.append(p)
    return p


def start_mock(*extra):
    out = open(OUT / "mock.log", "a")
    p = subprocess.Popen([sys.executable, "-c", MOCK, str(ROOT / "tools"), "--port", str(PORT), "--interval", "10",
                          "--approve-after", "3", *extra], stdout=out, stderr=subprocess.STDOUT)
    procs.append(p)
    wait(ping, 10, "mock is up", 0.2)
    return p


def ping():
    try:
        urllib.request.urlopen(f"{API}/_mock/state", timeout=1).read()
        return True
    except OSError:
        return False


def fake_exe(rel, name):
    """Копия /bin/sleep под нужным путём: `Teez CS2.app/Contents/MacOS/teez-cs2` и т. п."""
    exe = WORK / rel / name
    exe.parent.mkdir(parents=True, exist_ok=True)
    if not exe.exists():
        shutil.copy("/bin/sleep", exe)
    return exe


def start_proc(exe):
    p = subprocess.Popen([str(exe), "3600"])
    procs.append(p)
    return p


def stop(p):
    if p.poll() is None:
        p.kill()
        p.wait()


def ps():
    out = subprocess.run(["ps", "-axo", "pid=,ppid=,rss=,command="], capture_output=True, text=True).stdout
    rows = []
    for line in out.splitlines():
        f = line.split(None, 3)
        if len(f) == 4:
            rows.append({"pid": int(f[0]), "ppid": int(f[1]), "rss": int(f[2]), "cmd": f[3]})
    return rows


def ui_pid(core):
    return next((r["pid"] for r in ps() if r["ppid"] == core and "--ui" in r["cmd"]), None)


_resp = None


def _responsible_fn():
    for lib in (None, "/usr/lib/libSystem.B.dylib", "/usr/lib/system/libquarantine.dylib",
                "/usr/lib/system/libsystem_secinit.dylib", "/usr/lib/system/libsystem_kernel.dylib"):
        try:
            f = ctypes.CDLL(lib).responsibility_get_pid_responsible_for_pid
        except (OSError, AttributeError):
            continue
        f.argtypes, f.restype = [ctypes.c_int], ctypes.c_int
        log(f"  responsibility_get_pid_responsible_for_pid: {lib or 'RTLD_DEFAULT'}")
        return f
    log("  responsibility_get_pid_responsible_for_pid нет — launchctl procinfo")
    return False


def responsible(pid):
    """Процесс, «ответственный» за pid (для XPC-процессов WebKit — приложение с WKWebView)."""
    global _resp
    if _resp is None:
        _resp = _responsible_fn()
    if _resp:
        return _resp(pid)
    out = subprocess.run((["sudo", "-n"] if CI else []) + ["launchctl", "procinfo", str(pid)],
                         capture_output=True, text=True).stdout
    for line in out.splitlines():
        k, _, v = line.partition("=")
        if k.strip() == "responsible pid" and v.strip().isdigit():
            return int(v)
    return None


def webkit_of(pid):
    """XPC-процессы WebKit окна. Запущенная не через LaunchServices программа не «отвечает» сама за себя:
    тогда у WebKit тот же ответственный, что и у процесса окна, и они запущены после него."""
    owners = {pid, responsible(pid)} - {None}
    return [r for r in ps() if "com.apple.WebKit" in r["cmd"] and r["pid"] > pid and responsible(r["pid"]) in owners]


def footprint_mb(pid):
    try:
        out = subprocess.run((["sudo", "-n"] if CI else []) + ["vmmap", "--summary", str(pid)],
                             capture_output=True, text=True, timeout=30).stdout
    except (OSError, subprocess.TimeoutExpired):
        return None
    for line in out.splitlines():
        if line.startswith("Physical footprint:"):
            v = line.split(":", 1)[1].strip()
            mult = {"K": 1 / 1024, "M": 1, "G": 1024}.get(v[-1:], None)
            try:
                return round(float(v[:-1]) * mult, 1) if mult else None
            except ValueError:
                return None
    return None


def cpu_seconds(pids):
    total = 0.0
    out = subprocess.run(["ps", "-o", "time=", "-p", ",".join(map(str, pids))], capture_output=True, text=True).stdout
    for t in out.split():
        parts = t.replace("-", ":").split(":")
        secs = 0.0
        for p in parts:
            secs = secs * 60 + float(p)
        total += secs
    return total


def measure(core, seconds, label):
    def group():
        pids = [core]
        u = ui_pid(core)
        if u:
            pids.append(u)
            pids += [r["pid"] for r in webkit_of(u)]
        return pids
    pids = group()
    t0, c0 = time.time(), cpu_seconds(pids)
    time.sleep(seconds)
    pids = group()
    dt, dc = time.time() - t0, cpu_seconds(pids) - c0
    rows = {r["pid"]: r for r in ps()}
    detail = []
    for p in pids:
        if p in rows:
            name = Path(rows[p]["cmd"].split(" --")[0]).name
            detail.append({"pid": p, "name": name, "rss_mb": round(rows[p]["rss"] / 1024, 1),
                           "footprint_mb": footprint_mb(p)})
    m = {"label": label, "rss_mb": round(sum(d["rss_mb"] for d in detail), 1),
         "footprint_mb": round(sum(d["footprint_mb"] or 0 for d in detail), 1),
         "cpu_pct": round(100 * max(dc, 0) / dt, 3), "seconds": round(dt), "processes": detail}
    log(f"  {label}: RSS {m['rss_mb']} MB, footprint {m['footprint_mb']} MB, CPU {m['cpu_pct']}% за {dt:.0f} с; "
        + ", ".join(f"{d['name']} {d['rss_mb']}/{d['footprint_mb']}" for d in detail))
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


def wait_heartbeat(since, pred, timeout, msg):
    return wait(lambda: next((h for h in heartbeats()[since:] if pred(h)), None), timeout, msg)


def is_game(gid):
    return lambda h: h["game"] and h["game"]["id"] == gid


def is_null(h):
    return h["game"] is None


def config_path():
    return HOME / "Library/Application Support/cc.spoteez.presence/config.json"


def config():
    p = config_path()
    return json.loads(p.read_text()) if p.exists() else {}


# --- Accessibility: AX API по pid (ctypes) ------------------------------------------------
# System Events адресует процессы по имени, а у ядра и процесса окна оно одно и то же.

class AX:
    def __init__(self):
        c = ctypes
        self.AS = AS = c.CDLL("/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices")
        self.CF = CF = c.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")
        AS.AXUIElementCreateApplication.restype = c.c_void_p
        AS.AXUIElementCreateApplication.argtypes = [c.c_int]
        AS.AXUIElementCopyAttributeValue.restype = c.c_int32
        AS.AXUIElementCopyAttributeValue.argtypes = [c.c_void_p, c.c_void_p, c.POINTER(c.c_void_p)]
        AS.AXUIElementPerformAction.restype = c.c_int32
        AS.AXUIElementPerformAction.argtypes = [c.c_void_p, c.c_void_p]
        AS.AXUIElementSetMessagingTimeout.argtypes = [c.c_void_p, c.c_float]
        AS.AXValueGetType.restype = c.c_uint32
        AS.AXValueGetType.argtypes = [c.c_void_p]
        AS.AXValueGetValue.restype = c.c_bool
        AS.AXValueGetValue.argtypes = [c.c_void_p, c.c_uint32, c.c_void_p]
        for f in (AS.AXUIElementGetTypeID, AS.AXValueGetTypeID, CF.CFStringGetTypeID, CF.CFArrayGetTypeID,
                  CF.CFNumberGetTypeID, CF.CFBooleanGetTypeID):
            f.restype = c.c_ulong
        CF.CFGetTypeID.restype = c.c_ulong
        CF.CFGetTypeID.argtypes = [c.c_void_p]
        CF.CFStringCreateWithCString.restype = c.c_void_p
        CF.CFStringCreateWithCString.argtypes = [c.c_void_p, c.c_char_p, c.c_uint32]
        CF.CFStringGetLength.restype = c.c_long
        CF.CFStringGetLength.argtypes = [c.c_void_p]
        CF.CFStringGetCString.restype = c.c_bool
        CF.CFStringGetCString.argtypes = [c.c_void_p, c.c_char_p, c.c_long, c.c_uint32]
        CF.CFArrayGetCount.restype = c.c_long
        CF.CFArrayGetCount.argtypes = [c.c_void_p]
        CF.CFArrayGetValueAtIndex.restype = c.c_void_p
        CF.CFArrayGetValueAtIndex.argtypes = [c.c_void_p, c.c_long]
        CF.CFNumberGetValue.restype = c.c_bool
        CF.CFNumberGetValue.argtypes = [c.c_void_p, c.c_int, c.c_void_p]
        CF.CFBooleanGetValue.restype = c.c_bool
        CF.CFBooleanGetValue.argtypes = [c.c_void_p]
        self.T = {"el": AS.AXUIElementGetTypeID(), "val": AS.AXValueGetTypeID(), "str": CF.CFStringGetTypeID(),
                  "arr": CF.CFArrayGetTypeID(), "num": CF.CFNumberGetTypeID(), "bool": CF.CFBooleanGetTypeID()}
        self._strs = {}

    def cfstr(self, s):
        if s not in self._strs:
            self._strs[s] = self.CF.CFStringCreateWithCString(None, s.encode(), 0x08000100)
        return self._strs[s]

    def app(self, pid):
        el = self.AS.AXUIElementCreateApplication(pid)
        self.AS.AXUIElementSetMessagingTimeout(el, 5.0)
        return el

    def conv(self, v):
        c, CF, t = ctypes, self.CF, self.CF.CFGetTypeID(v)
        if t == self.T["str"]:
            n = CF.CFStringGetLength(v) * 4 + 1
            buf = c.create_string_buffer(n)
            return buf.value.decode() if CF.CFStringGetCString(v, buf, n, 0x08000100) else ""
        if t == self.T["bool"]:
            return bool(CF.CFBooleanGetValue(v))
        if t == self.T["num"]:
            d = c.c_double()
            CF.CFNumberGetValue(v, 13, c.byref(d))
            return d.value
        if t == self.T["arr"]:
            return [self.conv(CF.CFArrayGetValueAtIndex(v, i)) for i in range(CF.CFArrayGetCount(v))]
        if t == self.T["val"]:
            kind = self.AS.AXValueGetType(v)
            if kind in (1, 2):  # CGPoint, CGSize
                pair = (c.c_double * 2)()
                self.AS.AXValueGetValue(v, kind, pair)
                return (pair[0], pair[1])
            return None
        if t == self.T["el"]:
            return Element(self, v)
        return None

    def get(self, el, name):
        out = ctypes.c_void_p()
        if self.AS.AXUIElementCopyAttributeValue(el, self.cfstr(name), ctypes.byref(out)) != 0 or not out.value:
            return None
        return self.conv(out.value)  # без CFRelease: процесс теста короткий

    def act(self, el, action="AXPress"):
        return self.AS.AXUIElementPerformAction(el, self.cfstr(action)) == 0


class Element:
    def __init__(self, ax_, ref):
        self.ax, self.ref = ax_, ref

    def __getitem__(self, name):
        return self.ax.get(self.ref, name)

    def press(self, action="AXPress"):
        return self.ax.act(self.ref, action)

    def rect(self):
        p, s = self["AXPosition"], self["AXSize"]
        return [p[0], p[1], s[0], s[1]] if p and s else None

    def text(self):
        parts = [self[k] for k in ("AXTitle", "AXDescription", "AXValue", "AXHelp")]
        return " | ".join(str(x) for x in parts if isinstance(x, str) and x)

    def walk(self, limit=3000):
        stack, n = [self], 0
        while stack and n < limit:
            e = stack.pop()
            n += 1
            yield e
            kids = e["AXChildren"] or []
            stack.extend(reversed([k for k in kids if isinstance(k, Element)]))


_ax = None


def axapi():
    global _ax
    if _ax is None:
        _ax = AX()
    return _ax


def app_el(pid):
    return Element(axapi(), axapi().app(pid))


def first_window(pid):
    wins = app_el(pid)["AXWindows"] or []
    return wins[0] if wins else None


def status_item(pid):
    bar = app_el(pid)["AXExtrasMenuBar"]
    items = (bar["AXChildren"] or []) if bar else []
    return items[0] if items else None


def status_menu(pid):
    s = status_item(pid)
    menus = [m for m in (s["AXChildren"] or []) if m["AXRole"] == "AXMenu"] if s else []
    return menus[0] if menus else None


def find(pid, label, roles):
    w = first_window(pid)
    if not w:
        return None, None
    fallback = None
    for e in w.walk():
        role = e["AXRole"]
        t = e.text()
        if role in roles and label not in t:
            title = e["AXTitleUIElement"]  # подпись <label for=…> — отдельный элемент
            if isinstance(title, Element):
                t += " | " + " | ".join(x.text() for x in title.walk(50))
        if label in t:
            if role in roles:
                return e, None
            fallback = fallback or e
    return None, fallback


JXA_APP = r"""
ObjC.import('AppKit');
const r = $.NSRunningApplication.runningApplicationWithProcessIdentifier(%d);
JSON.stringify(r.isNil() ? null : {policy: Number(r.activationPolicy), active: !!r.active});
"""


def ax(op, pid, label=None, roles=()):
    try:
        if op == "app":
            r = subprocess.run(["osascript", "-l", "JavaScript", "-e", JXA_APP % pid], capture_output=True,
                               text=True, timeout=30)
            return json.loads(r.stdout) if r.returncode == 0 and r.stdout.strip() else None
        if op == "window":
            w = first_window(pid)
            return {"title": w["AXTitle"], "rect": w.rect(), "frontmost": bool(app_el(pid)["AXFrontmost"])} if w else None
        if op == "texts":
            w = first_window(pid)
            return [e.text() for e in w.walk() if e.text()] if w else []
        if op == "controls":
            w = first_window(pid)
            return [f"{e['AXRole']}: {e.text()}" for e in w.walk() if e["AXRole"] in ("AXButton", "AXCheckBox")] if w else []
        if op == "press":
            e, fb = find(pid, label, roles)
            if e:
                return {"pressed": True} if e.press() else {"pressed": False, "rect": e.rect(), "error": "AXPress failed"}
            return {"pressed": False, "rect": fb.rect(), "error": f"no control, text {fb['AXRole']}"} if fb else None
        if op == "value":
            e, _ = find(pid, label, roles)
            v = e["AXValue"] if e else None
            return None if v is None else str(int(v)) if isinstance(v, (int, float, bool)) else str(v)
        if op == "close":
            w = first_window(pid)
            b = w["AXCloseButton"] if w else None
            return bool(b and b.press())
        if op == "status":
            s = status_item(pid)
            return {"rect": s.rect(), "help": s["AXHelp"] or "", "title": s["AXTitle"] or ""} if s else None
        if op == "menu":
            m = status_menu(pid)
            items = (m["AXChildren"] or []) if m else []
            return [{"name": i["AXTitle"] or "", "enabled": bool(i["AXEnabled"])} for i in items] or None
        if op == "menuClick":
            m = status_menu(pid)
            item = next((i for i in (m["AXChildren"] or []) if i["AXTitle"] == label), None) if m else None
            return bool(item and item.press())
    except Exception as e:  # noqa: BLE001 — AX-запросы к закрывающемуся процессу
        log(f"  ax {op}: {e!r}")
    return None


def window(pid):
    return ax("window", pid) if pid else None


def wait_window(core, timeout=20):
    def f():
        u = ui_pid(core)
        w = window(u)
        return (u, w) if w and w.get("title") == "SpoTEEZ Presence" else None
    return wait(f, timeout, "window of the --ui process")


def texts(pid):
    return "\n".join(ax("texts", pid=pid) or [])


def wait_text(pid, text, timeout=15):
    return wait(lambda: text in texts(pid), timeout, f"window shows {text!r}", 1)


def press(pid, label, roles=("AXButton", "AXCheckBox")):
    r = wait(lambda: ax("press", pid=pid, label=label, roles=list(roles)), 15, f"control {label!r}", 1)
    if not r.get("pressed"):
        x, y, w, h = r["rect"]
        log(f"  AXPress не сработал ({r.get('error')}), кликаю мышью")
        click(x + w / 2, y + h / 2)


def click(x, y):
    """Настоящий клик (CGEvent): значок строки меню на AXPress не открывает меню."""
    cg = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
    cf = ctypes.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")

    class Point(ctypes.Structure):
        _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double)]
    cg.CGEventCreateMouseEvent.restype = ctypes.c_void_p
    cg.CGEventCreateMouseEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint32, Point, ctypes.c_uint32]
    cg.CGEventPost.argtypes = [ctypes.c_uint32, ctypes.c_void_p]
    cf.CFRelease.argtypes = [ctypes.c_void_p]
    for kind in (5, 1, 2):  # moved, left down, left up
        e = cg.CGEventCreateMouseEvent(None, kind, Point(x, y), 0)
        cg.CGEventPost(0, e)
        cf.CFRelease(e)
        time.sleep(0.08)


def open_tray_menu(core):
    s = wait(lambda: ax("status", pid=core), 15, "status item in the menu bar")
    x, y, w, h = s["rect"]
    for _ in range(3):
        click(x + w / 2, y + h / 2)
        menu = wait_or_none(lambda: ax("menu", pid=core), 4)
        if menu:
            return menu
    raise Fail("tray menu did not open on click")


def wait_or_none(cond, timeout):
    try:
        return wait(cond, timeout, "", 0.5)
    except Fail:
        return None


def tray_click(core, label):
    open_tray_menu(core)
    check(ax("menuClick", pid=core, label=label), f"tray item {label!r}")


def tray_tooltip(core):
    s = ax("status", pid=core) or {}
    return s.get("help") or ""


def wait_tooltip(core, text, timeout=20):
    """Подсказка значка (AXHelp) — если система её отдаёт; статус в меню проверяется отдельно."""
    if not tray_tooltip(core):
        log("  AXHelp значка пуст — подсказка не проверяется")
        return
    wait(lambda: text in tray_tooltip(core), timeout, f"tooltip {text!r} (now {tray_tooltip(core)!r})", 1)


def screenshot(name, rect=None):
    d = OUT / "screenshots"
    d.mkdir(exist_ok=True)
    cmd = ["screencapture", "-x"]
    if rect:
        cmd.append("-R" + ",".join(str(int(v)) for v in rect))
    r = subprocess.run(cmd + [str(d / f"{name}.png")], capture_output=True, text=True)
    if r.returncode != 0:
        log(f"  screencapture {name}: {r.stderr.strip()}")


def shot_window(pid, name):
    w = window(pid)
    if w:
        x, y, ww, hh = w["rect"]
        screenshot(name, (x - 20, y - 20, ww + 40, hh + 40))


def close_browser():
    if CI:
        subprocess.run(["pkill", "-x", "Safari"], capture_output=True)


def close_window(core):
    u = ui_pid(core)
    check(u, "window process exists")
    wk = [r["pid"] for r in webkit_of(u)]
    check(ax("close", pid=u), "close button")
    wait(lambda: ui_pid(core) is None, 10, "window process exited")
    alive = lambda: [p for p in wk if any(r["pid"] == p for r in ps())]  # noqa: E731
    wait(lambda: not alive(), 15, f"WebKit processes {wk} exited")
    return wk


def write_registry(app_id):
    reg = HOME / "Library/Application Support/Steam/registry.vdf"
    reg.parent.mkdir(parents=True, exist_ok=True)
    reg.write_text('"Registry"\n{\n\t"HKCU"\n\t{\n\t\t"Software"\n\t\t{\n\t\t\t"Valve"\n\t\t\t{\n\t\t\t\t"Steam"\n'
                   '\t\t\t\t{\n\t\t\t\t\t"language"\t\t"russian"\n'
                   f'\t\t\t\t\t"RunningAppID"\t\t"{app_id}"\n'
                   '\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n}\n')
    return int(reg.stat().st_mtime)


def launch_agents():
    d = HOME / "Library/LaunchAgents"
    return sorted(d.glob("*.plist")) if d.exists() else []


# --- сценарий -----------------------------------------------------------------------------

def scenario(metrics):
    core = start_app("--hidden")

    @step("--hidden без привязки: нет окна, нет Dock (Accessory), значок в строке меню")
    def _():
        s = wait(lambda: ax("status", pid=core.pid), 20, "status item")
        log(f"  status item: {s}")
        a = wait(lambda: ax("app", pid=core.pid), 5, "NSRunningApplication of core")
        check(a["policy"] == 1, f"core activation policy {a} (1 = accessory)")
        time.sleep(2)
        check(ui_pid(core.pid) is None, "no window process with --hidden")
        screenshot("menubar", (s["rect"][0] - 400, 0, 600, 40))
        metrics.append(measure(core.pid, 15, "фон без окна, не подключено (каталог не грузится)"))

    @step("второй запуск: тот же экземпляр, окно поверх, Dock-иконка только у процесса окна")
    def _():
        second = start_app()
        check(second.wait(15) == 0, "second instance exits 0")
        u, w = wait_window(core.pid)
        a = ax("app", pid=u)
        log(f"  окно: {w}; процесс окна: {a}")
        check(a and a["policy"] == 0, f"window process is a regular app while open: {a}")
        check(ax("app", pid=core.pid)["policy"] == 1, "core stays accessory")
        wait(lambda: (window(u) or {}).get("frontmost"), 10, "window process is frontmost")
        wait_text(u, "Покажите друзьям, во что вы играете")
        log("  элементы: " + "; ".join(ax("controls", pid=u) or []))
        shot_window(u, "welcome")

    @step("закрытие окна: процесс окна и его WebKit завершаются, программа живёт")
    def _():
        all_wk = [(r["pid"], Path(r["cmd"].split()[0]).name, responsible(r["pid"])) for r in ps()
                  if "com.apple.WebKit" in r["cmd"]]
        log(f"  все WebKit (pid, имя, responsible): {all_wk}; процесс окна {ui_pid(core.pid)}")
        wk = close_window(core.pid)
        log(f"  WebKit окна: {wk}")
        check(wk, "WebKit processes of the window are found")
        check(core.poll() is None, "core alive")

    @step("повторное открытие .app (LaunchServices: reopen или второй экземпляр) показывает окно")
    def _():
        subprocess.run(["open", str(APP)], check=True)
        u, _w = wait_window(core.pid)
        wait(lambda: (window(u) or {}).get("frontmost"), 10, "window is frontmost after open")
        cores = lambda: [r["pid"] for r in ps() if r["cmd"].startswith(str(BIN)) and "--ui" not in r["cmd"]]  # noqa: E731
        wait(lambda: cores() == [core.pid], 10, f"one core process (now {cores()})")

    @step("привязка: кнопка, подтверждение в моке, токен 0600, os=macos")
    def _():
        u = ui_pid(core.pid)
        press(u, "Подключить через Telegram", ("AXButton",))
        wait(lambda: config().get("token"), 20, "token saved after approval")
        close_browser()
        mode = config_path().stat().st_mode & 0o777
        check(mode == 0o600, f"config mode {oct(mode)}")
        dev = mock_state()["devices"]["1"]
        check(dev["os"] == "macos" and dev["name"], f"device {dev}")
        wait_text(u, "@vasya")
        wait_tooltip(core.pid, "Ничего не запущено")
        shot_window(u, "connected")

    cs2_exe = fake_exe("Games/Teez CS2.app/Contents/MacOS", "teez-cs2")
    t0 = int(time.time())
    cs2 = start_proc(cs2_exe)

    @step("игра из бандла …/Teez CS2.app/Contents/MacOS/…: пульс, started_at, окно, подсказка значка")
    def _():
        h = wait_heartbeat(0, is_game(CS2), 25, "CS2 heartbeat")
        check(t0 - 1 <= h["started_at"] <= t0 + 2, f"started_at {h['started_at']} vs launch {t0}")
        u = ui_pid(core.pid)
        wait_text(u, "Counter-Strike 2")
        wait_tooltip(core.pid, "Играет: Counter-Strike 2")
        shot_window(u, "playing")

    dota = start_proc(fake_exe("Games/Dota 2/game/bin/osx64/Teez-Dota2.app/Contents/MacOS", "dota2"))

    @step("путь к бандлу osx64/teez-dota2.app; запущенная последней — Dota 2; закрыли — снова CS2")
    def _():
        wait_heartbeat(len(heartbeats()), is_game(DOTA), 25, "Dota heartbeat")
        n = len(heartbeats())
        stop(dota)
        h = wait_heartbeat(n, is_game(CS2), 25, "back to CS2")
        check(t0 - 1 <= h["started_at"] <= t0 + 2, "old started_at")

    @step("закрытие игры → ровно один null")
    def _():
        n = len(heartbeats())
        stop(cs2)
        wait_heartbeat(n, is_null, 25, "null heartbeat")
        time.sleep(22)
        after = heartbeats()[n:]
        first = next(i for i, h in enumerate(after) if is_null(h))
        check(len(after) == first + 1, f"heartbeats after null: {after[first:]}")

    @step("Steam: registry.vdf RunningAppID при запущенном steam_osx → Hades; 0 → null; Steam закрыт → null")
    def _():
        steam = start_proc(fake_exe("Steam.AppBundle/Steam/Contents/MacOS", "steam_osx"))
        write_registry("0")
        n = len(heartbeats())
        time.sleep(17)
        check(not [h for h in heartbeats()[n:] if h["game"]], "nothing while RunningAppID is 0")
        mtime = write_registry("1145360")
        h = wait_heartbeat(n, is_game(HADES), 25, "Hades heartbeat")
        check(abs(h["started_at"] - mtime) <= 1, f"started_at {h['started_at']} vs registry mtime {mtime}")
        n = len(heartbeats())
        write_registry("0")
        wait_heartbeat(n, is_null, 25, "null after RunningAppID 0")
        write_registry("1145360")
        wait_heartbeat(len(heartbeats()), is_game(HADES), 25, "Hades again")
        n = len(heartbeats())
        stop(steam)
        wait_heartbeat(n, is_null, 25, "null when Steam client is gone (stale RunningAppID)")

    @step("автозапуск: переключатель создаёт ~/Library/LaunchAgents/*.plist с --hidden и удаляет его")
    def _():
        u = ui_pid(core.pid) or wait_window(core.pid)[0]
        check(not launch_agents(), "no launch agents before")
        press(u, "Настройки")
        press(u, "Запускать при входе в систему", ("AXCheckBox",))
        plist = wait(launch_agents, 10, "launch agent plist")[0]
        text = plist.read_text()
        log(f"  {plist}:\n" + "\n".join("    " + line for line in text.splitlines()))
        data = plistlib.loads(plist.read_bytes())
        check(data["ProgramArguments"] == [os.path.realpath(BIN), "--hidden"], f"ProgramArguments {data}")
        check(data.get("RunAtLoad") is True, "RunAtLoad")
        check(subprocess.run(["plutil", "-lint", str(plist)]).returncode == 0, "plutil -lint")
        shutil.copy(plist, OUT / "launch-agent.plist")
        wait(lambda: ax("value", pid=u, label="Запускать при входе в систему", roles=["AXCheckBox"]) == "1", 5,
             "switch on")
        press(u, "Запускать при входе в систему", ("AXCheckBox",))
        wait(lambda: not launch_agents(), 10, "plist removed")
        press(u, "Назад")

    cs2 = start_proc(cs2_exe)

    @step("меню значка по левому клику: статус, «Пауза» → null, «Продолжить» → снова игра")
    def _():
        wait_heartbeat(len(heartbeats()), is_game(CS2), 25, "CS2 again")
        time.sleep(1)
        menu = open_tray_menu(core.pid)
        names = [i["name"] for i in menu]
        log(f"  меню: {menu}")
        s = ax("status", pid=core.pid)
        x, y, w, h = s["rect"]
        screenshot("tray-menu", (x - 300, 0, 520, 260))
        check(names[0] == "Играет: Counter-Strike 2" and not menu[0]["enabled"], f"status line {menu[0]}")
        check({"Открыть", "Пауза", "Выход"} <= set(names), f"items {names}")
        n = len(heartbeats())
        check(ax("menuClick", pid=core.pid, label="Пауза"), "click Пауза")
        wait_heartbeat(n, is_null, 10, "null on pause")
        check(config()["paused"] is True, "paused saved")
        menu = open_tray_menu(core.pid)
        check(menu[0]["name"] == "Пауза", f"status {menu[0]}")
        n = len(heartbeats())
        check(ax("menuClick", pid=core.pid, label="Продолжить"), "click Продолжить")
        wait_heartbeat(n, is_game(CS2), 10, "CS2 after resume")

    @step("замер: окно открыто (подключено, игра идёт)")
    def _():
        time.sleep(3)
        metrics.append(measure(core.pid, 20, "с окном (мини-каталог)"))

    @step("«Открыть» в меню значка при закрытом окне → окно поверх")
    def _():
        close_window(core.pid)
        metrics.append(measure(core.pid, 30, "фон после закрытия окна, игра идёт (мини-каталог)"))
        tray_click(core.pid, "Открыть")
        u, _w = wait_window(core.pid)
        wait(lambda: (window(u) or {}).get("frontmost"), 10, "window is frontmost after tray Открыть")

    @step("«Выход» в меню во время игры → последний null, процессы завершены")
    def _():
        u = ui_pid(core.pid)
        n = len(heartbeats())
        tray_click(core.pid, "Выход")
        check(core.wait(15) == 0, "core exit code 0")
        hb = heartbeats()[n:]
        check(hb and is_null(hb[-1]), f"final null: {hb}")
        wait(lambda: not any(r["pid"] == u for r in ps()), 10, "window process gone")

    core = start_app("--hidden")

    @step("перезапуск --hidden с сохранённым токеном и кэшем каталога → игра снова")
    def _():
        wait_heartbeat(len(heartbeats()), is_game(CS2), 30, "CS2 after restart")
        check(ui_pid(core.pid) is None, "--hidden: no window")

    @step("401 → токен удалён, значок «Не подключено», пульсов нет")
    def _():
        mock_post("/_mock/revoke")
        wait(lambda: not config().get("token"), 25, "token removed")
        wait_tooltip(core.pid, "Не подключено", 10)
        n = len(heartbeats())
        time.sleep(12)
        check(len(heartbeats()) == n, "no heartbeats after 401")
        start_app().wait(15)
        u, _w = wait_window(core.pid)
        wait_text(u, "Подключить через Telegram")
        close_window(core.pid)

    if args.skip_discord:
        return

    @step("полный каталог Discord (наш эндпоинт 404 → фолбэк на клиенте), замеры")
    def _():
        mock_post("/_mock/config", {"games": "404", "approve_after": 2})
        tray_click(core.pid, "Выход")
        core.wait(15)
        shutil.rmtree(HOME / "Library/Caches/cc.spoteez.presence", ignore_errors=True)
        app = start_app()
        u, _w = wait_window(app.pid)
        press(u, "Подключить через Telegram", ("AXButton",))
        wait(lambda: config().get("token"), 20, "paired again")
        close_browser()
        wait(lambda: "catalog: updated discord-" in (OUT / "app.log").read_text(), 240, "discord fallback")
        games = json.loads((HOME / "Library/Caches/cc.spoteez.presence/games-v3.json").read_text())["games"]
        log(f"  каталог Discord: {len(games)} игр")
        check(len(games) > 5000, "full catalog")
        steam = start_proc(fake_exe("Steam.AppBundle/Steam/Contents/MacOS", "steam_osx"))
        write_registry("730")
        wait_heartbeat(len(heartbeats()), is_game(CS2), 30, "CS2 by Steam AppId 730 from the real catalog")
        time.sleep(3)
        metrics.append(measure(app.pid, 20, "с окном, полный каталог Discord"))
        close_window(app.pid)
        time.sleep(5)
        metrics.append(measure(app.pid, 60, "фон без окна, полный каталог Discord, игра идёт"))
        n = len(heartbeats())
        tray_click(app.pid, "Выход")
        check(app.wait(15) == 0, "exit")
        check(is_null(heartbeats()[-1]) and len(heartbeats()) > n, "final null")
        stop(steam)


def dmg_smoke(dmg):
    """Запуск прямо из смонтированного .dmg: работает, но автозапуск с временным путём не включается."""
    global BIN
    out = subprocess.run(["hdiutil", "attach", "-nobrowse", "-readonly", "-plist", str(dmg)], check=True,
                         capture_output=True).stdout
    mnt = Path(next(e["mount-point"] for e in plistlib.loads(out)["system-entities"] if e.get("mount-point")))
    log(f"  смонтирован в {mnt}")
    saved = BIN
    try:
        apps = list(mnt.glob("*.app"))
        check(len(apps) == 1 and (mnt / "Applications").exists(), f"dmg content: {list(mnt.iterdir())}")
        check(subprocess.run(["codesign", "--verify", "--deep", "--strict", str(apps[0])]).returncode == 0,
              "codesign of the app inside the dmg")
        BIN = apps[0] / "Contents/MacOS/spoteez-presence"
        app = start_app()
        u, _w = wait_window(app.pid)
        if not config().get("token"):
            log("  не привязано — переключателя автозапуска нет, проверен только запуск")
        elif str(BIN).startswith("/Volumes/"):
            press(u, "Настройки")
            press(u, "Запускать при входе в систему", ("AXCheckBox",))
            time.sleep(3)
            check(not launch_agents(), "no launch agent from a disk image")
            check("autostart: the app runs from a disk image" in (OUT / "app.log").read_text(), "refusal logged")
        tray_click(app.pid, "Выход")
        check(app.wait(15) == 0, "exit")
    finally:
        BIN = saved
        subprocess.run(["hdiutil", "detach", str(mnt)], capture_output=True)


def rosetta_smoke():
    """x86_64-часть универсального бинарника под Rosetta: стартует, грузит каталог, не падает."""
    if subprocess.run(["arch", "-x86_64", "/usr/bin/true"], capture_output=True).returncode != 0:
        log("  Rosetta нет — пропуск")
        return "skipped"
    before = (OUT / "app.log").read_text()
    p = start_app("--hidden", arch="x86_64")
    wait(lambda: "catalog:" in (OUT / "app.log").read_text()[len(before):], 30, "x86_64 core logs catalog")
    time.sleep(3)
    check(p.poll() is None, "x86_64 core alive")
    p.send_signal(signal.SIGTERM)
    p.wait(10)
    return "ok"


def main():
    global args, WORK, HOME, OUT, BIN, APP
    ap = argparse.ArgumentParser()
    ap.add_argument("--app", required=True, help="путь к SpoTEEZ Presence.app")
    ap.add_argument("--out", default="e2e-macos")
    ap.add_argument("--skip-discord", action="store_true")
    ap.add_argument("--rosetta", action="store_true", help="проверить x86_64-часть под Rosetta")
    ap.add_argument("--dmg", help="запустить программу из смонтированного .dmg")
    args = ap.parse_args()
    APP = Path(args.app).resolve()
    BIN = APP / "Contents/MacOS/spoteez-presence"
    OUT = Path(args.out).resolve()
    OUT.mkdir(parents=True, exist_ok=True)
    WORK = Path(tempfile.mkdtemp(prefix="spz-e2e-"))
    HOME = WORK / "home"
    (HOME / "Library").mkdir(parents=True)
    check(BIN.exists(), f"нет {BIN}")
    info = plistlib.loads((APP / "Contents/Info.plist").read_bytes())
    check(info.get("LSUIElement") in (True, "1", "true"), "LSUIElement in Info.plist")
    for f in ("app.log", "mock.log"):
        (OUT / f).unlink(missing_ok=True)
    metrics = []
    status = 0
    start_mock()
    try:
        scenario(metrics)
        if args.dmg:
            @step(".dmg: содержимое, подпись, запуск из /Volumes без автозапуска со временным путём")
            def _():
                dmg_smoke(args.dmg)
        if args.rosetta:
            @step("Rosetta: x86_64-часть универсального бинарника запускается")
            def _():
                log(f"  {rosetta_smoke()}")
    except Fail as e:
        status = 1
        log(f"✗ FAIL: {e}")
        screenshot("failure")
        log("--- app.log (tail) ---\n" + "\n".join((OUT / "app.log").read_text().splitlines()[-40:]))
        log("--- mock.log (tail) ---\n" + "\n".join((OUT / "mock.log").read_text().splitlines()[-20:]))
        results.append({"step": f"FAIL: {e}", "seconds": 0})
    finally:
        for p in procs:
            if p.poll() is None:
                p.kill()
                p.wait()
        (OUT / "metrics.json").write_text(json.dumps(metrics, ensure_ascii=False, indent=1))
        (OUT / "results.json").write_text(json.dumps(results, ensure_ascii=False, indent=1))
        summary = os.environ.get("GITHUB_STEP_SUMMARY")
        if summary:
            with open(summary, "a") as f:
                f.write("### e2e macOS\n\n" + "\n".join(f"- {'❌' if r['step'].startswith('FAIL') else '✅'} "
                                                       f"{r['step']} ({r['seconds']} с)" for r in results))
                f.write("\n\n| замер | RSS, МБ | footprint, МБ | CPU, % |\n|---|---|---|---|\n")
                f.write("\n".join(f"| {m['label']} | {m['rss_mb']} | {m['footprint_mb']} | {m['cpu_pct']} |"
                                  for m in metrics) + "\n\n")
        shutil.rmtree(WORK, ignore_errors=True)
    if status == 0:
        log(f"OK: {len(results)} шагов")
    return status


if __name__ == "__main__":
    sys.exit(main())
