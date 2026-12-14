#!/usr/bin/env python3
"""E2E под Windows: собранный exe против мока сервера (tools/mock_server.py в этом же процессе).

    python tools/e2e_windows.py --exe path\\to\\spoteez-presence.exe [--isolate] [--catalog-memory]
    python3 tools/e2e_windows.py --wine --exe target/x86_64-pc-windows-gnu/release/spoteez-presence.exe

Фиктивные игры — крошечный exe (собирается rustc), скопированный под путь из каталога мока.
Steam — значение HKCU\\Software\\Valve\\Steam\\RunningAppID и фиктивный steam.exe.
Окно (WebView2) управляется через CDP: ядро запускается с WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS,
процесс окна его наследует. Под Wine окно не проверяется: токен подкладывается в config.json.

--isolate (только для CI): Tauri берёт каталоги не из %APPDATA%/%LOCALAPPDATA%, а через
SHGetKnownFolderPath (crate dirs), поэтому переменные окружения не помогают — на время теста
значения AppData/Local AppData в HKCU\\…\\Explorer\\User Shell Folders указывают во временный каталог.
"""

import argparse
import copy
import ctypes
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import urllib.request
from http.server import ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))
import mock_server  # noqa: E402

CS2, DOTA = "1158877933042143272", "356875988589740042"
APP_ID = "cc.spoteez.presence"
PRODUCT = "SpoTEEZ Presence"
RUN_KEY = r"Software\Microsoft\Windows\CurrentVersion\Run"
STEAM_KEY = r"Software\Valve\Steam"
SHELL_FOLDERS = r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders"
CDP_PORT = 9339
WEBVIEW_POLICY = r"SOFTWARE\Policies\Microsoft\Edge\WebView2\AdditionalBrowserArguments"
IS_WIN = os.name == "nt"

results = []
metrics = {}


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


def wait_soft(cond, timeout, every=0.5):
    try:
        return wait(cond, timeout, "", every)
    except Fail:
        return None


def step(name, fn, *a):
    t = time.time()
    log(f"▶ {name}")
    fn(*a)
    results.append((name, round(time.time() - t, 1)))
    log(f"  ✓ {name}")


# ---- мок ------------------------------------------------------------------------------------

def mock_args(argv):
    """Аргументы мока его собственным парсером (со всеми текущими умолчаниями), без запуска сервера."""
    class Got(Exception):
        pass

    orig = argparse.ArgumentParser.parse_args

    def grab(self, *_a, **_kw):
        raise Got(orig(self, argv))

    argparse.ArgumentParser.parse_args = grab
    try:
        mock_server.main()
    except Got as g:
        return g.args[0]
    finally:
        argparse.ArgumentParser.parse_args = orig
    raise RuntimeError("mock_server.main() did not parse arguments")


class MockRunner:
    def __init__(self, port):
        catalog = copy.deepcopy(mock_server.MINI_CATALOG)
        steam = {CS2: "730", DOTA: "570"}
        for g in catalog["games"]:
            if g["id"] in steam:
                g["steam"] = steam[g["id"]]
        mock_server.MINI_CATALOG = catalog
        args = mock_args(["--port", str(port), "--approve-after", "3", "--interval", "5"])
        self.mock = mock_server.Mock(args)
        mock_server.Handler.mock = self.mock
        self.srv = ThreadingHTTPServer(("127.0.0.1", port), mock_server.Handler)
        self.url = f"http://127.0.0.1:{port}"
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def heartbeats(self):
        with self.mock.lock:
            return list(self.mock.heartbeats)

    def last_game(self):
        hb = self.heartbeats()
        return hb[-1] if hb else None

    def wait_game(self, game_id, since, timeout=45):
        def ok():
            hb = [h for h in self.heartbeats() if h["t"] >= since]
            if not hb:
                return None
            last = hb[-1]
            got = last["game"]["id"] if last["game"] else None
            return last if got == game_id else None
        return wait(ok, timeout, f"heartbeat with game {game_id}")

    def add_device(self):
        """Привязанное устройство без окна (для Wine): токен сразу в моке."""
        m = self.mock
        with m.lock:
            dev = m.next_device
            m.next_device += 1
            user = {"id": 1, "first_name": "Вася", "username": "vasya"}
            m.devices[dev] = {"name": "e2e", "os": "windows", "user": user}
            token = f"spd_e2e{dev}"
            m.tokens[token] = dev
        return {"token": token, "user": user, "paused": False}

    def revoke(self):
        with self.mock.lock:
            self.mock.tokens.clear()

    def stop(self):
        self.srv.shutdown()


# ---- платформа: Windows или Wine --------------------------------------------------------------

class Host:
    def __init__(self, args, work):
        self.wine = args.wine
        self.work = work
        self.env = dict(os.environ)
        if self.wine:
            self.prefix = Path(args.wineprefix or work / "wineprefix")
            self.env["WINEPREFIX"] = str(self.prefix)
            self.env["WINEDEBUG"] = "-all"
            self.env.setdefault("WINEDLLOVERRIDES", "mscoree,mshtml=")
            if not (self.prefix / "system.reg").exists():
                log(f"wineboot {self.prefix}")
                subprocess.run(["wineboot", "-i"], env=self.env, check=True, capture_output=True)
            user = os.environ.get("USER", "user")
            base = self.prefix / "drive_c/users" / user / "AppData"
            self.roaming, self.local = base / "Roaming", base / "Local"
            self.drive = self.prefix / "drive_c/spz-e2e"
        else:
            self.roaming = Path(os.environ["APPDATA"])
            self.local = Path(os.environ["LOCALAPPDATA"])
            self.drive = work / "games"
        self.shell_backup = None

    # -- процессы
    def spawn(self, exe, args=(), env=None, log_file=None):
        cmd = (["wine", str(exe)] if self.wine else [str(exe)]) + list(args)
        out = open(log_file, "ab") if log_file else subprocess.DEVNULL
        flags = 0x08000000 if IS_WIN else 0  # CREATE_NO_WINDOW
        return subprocess.Popen(cmd, env=env or self.env, stdin=subprocess.DEVNULL, stdout=out, stderr=out,
                                creationflags=flags)

    def kill(self, p):
        if p.poll() is None:
            p.kill()
            p.wait(10)

    def pids(self, image):
        if not IS_WIN:
            return []
        out = subprocess.run(["tasklist", "/FO", "CSV", "/NH", "/FI", f"IMAGENAME eq {image}"],
                             capture_output=True, text=True).stdout
        return [int(line.split('","')[1]) for line in out.splitlines() if line.startswith('"')]

    # -- реестр HKCU
    def reg_set_dword(self, key, name, value):
        if self.wine:
            subprocess.run(["wine", "reg", "add", f"HKCU\\{key}", "/v", name, "/t", "REG_DWORD", "/d", str(value), "/f"],
                           env=self.env, check=True, capture_output=True)
        else:
            import winreg
            with winreg.CreateKey(winreg.HKEY_CURRENT_USER, key) as k:
                winreg.SetValueEx(k, name, 0, winreg.REG_DWORD, value)

    def reg_get(self, key, name, root=None):
        import winreg
        try:
            with winreg.OpenKey(root or winreg.HKEY_CURRENT_USER, key) as k:
                return winreg.QueryValueEx(k, name)
        except FileNotFoundError:
            return None

    def reg_delete(self, key, name):
        if self.wine:
            subprocess.run(["wine", "reg", "delete", f"HKCU\\{key}", "/v", name, "/f"], env=self.env, capture_output=True)
            return
        import winreg
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key, 0, winreg.KEY_SET_VALUE) as k:
                winreg.DeleteValue(k, name)
        except FileNotFoundError:
            pass

    # -- изоляция профиля (CI)
    def isolate(self):
        import winreg
        roaming, local = self.work / "profile/Roaming", self.work / "profile/Local"
        roaming.mkdir(parents=True, exist_ok=True)
        local.mkdir(parents=True, exist_ok=True)
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, SHELL_FOLDERS, 0, winreg.KEY_READ | winreg.KEY_SET_VALUE) as k:
            self.shell_backup = {n: winreg.QueryValueEx(k, n) for n in ("AppData", "Local AppData")}
            winreg.SetValueEx(k, "AppData", 0, winreg.REG_EXPAND_SZ, str(roaming))
            winreg.SetValueEx(k, "Local AppData", 0, winreg.REG_EXPAND_SZ, str(local))
        self.roaming, self.local = roaming, local
        log(f"profile isolated: {roaming}, {local}")

    def webview_cdp_policy(self, exe_name):
        """WebView2 150+ у повышенного процесса (раннер GitHub) игнорирует переменную окружения;
        политика HKLM учитывается (tauri-apps/wry#1782). Без прав администратора — пропуск."""
        import winreg
        try:
            with winreg.CreateKeyEx(winreg.HKEY_LOCAL_MACHINE, WEBVIEW_POLICY, 0, winreg.KEY_SET_VALUE) as k:
                winreg.SetValueEx(k, exe_name, 0, winreg.REG_SZ, f"--remote-debugging-port={CDP_PORT}")
            self.policy_value = exe_name
            log(f"  WebView2 policy: HKLM\\{WEBVIEW_POLICY}\\{exe_name}")
        except PermissionError:
            pass

    def restore(self):
        if getattr(self, "policy_value", None):
            import winreg
            with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, WEBVIEW_POLICY, 0, winreg.KEY_SET_VALUE) as k:
                winreg.DeleteValue(k, self.policy_value)
            self.policy_value = None
        if self.shell_backup:
            import winreg
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, SHELL_FOLDERS, 0, winreg.KEY_SET_VALUE) as k:
                for n, (v, t) in self.shell_backup.items():
                    winreg.SetValueEx(k, n, 0, t, v)
            self.shell_backup = None
        if self.wine:
            subprocess.run(["wineserver", "-k"], env=self.env, capture_output=True)

    # -- память процесса
    def memory(self, pid):
        if self.wine:
            # wine-процесс — обычный процесс Linux
            st = Path(f"/proc/{pid}/status").read_text()
            kb = {line.split(":")[0]: int(line.split()[1]) for line in st.splitlines() if line.startswith(("VmRSS", "RssAnon"))}
            return {"rss_mb": round(kb["VmRSS"] / 1024, 1), "anon_mb": round(kb.get("RssAnon", 0) / 1024, 1)}
        from ctypes import wintypes

        class PMC(ctypes.Structure):
            _fields_ = [("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD)] + [
                (n, ctypes.c_size_t) for n in ("PeakWorkingSetSize", "WorkingSetSize", "QuotaPeakPagedPoolUsage",
                                               "QuotaPagedPoolUsage", "QuotaPeakNonPagedPoolUsage",
                                               "QuotaNonPagedPoolUsage", "PagefileUsage", "PeakPagefileUsage",
                                               "PrivateUsage")]
        k32 = ctypes.WinDLL("kernel32", use_last_error=True)
        k32.OpenProcess.restype = wintypes.HANDLE
        h = k32.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
        check(h, f"OpenProcess({pid})")
        pmc = PMC()
        pmc.cb = ctypes.sizeof(PMC)
        ok = k32.K32GetProcessMemoryInfo(wintypes.HANDLE(h), ctypes.byref(pmc), pmc.cb)
        k32.CloseHandle(wintypes.HANDLE(h))
        check(ok, "GetProcessMemoryInfo")
        return {"working_set_mb": round(pmc.WorkingSetSize / 2**20, 1), "private_mb": round(pmc.PrivateUsage / 2**20, 1)}


# ---- окна Win32 -------------------------------------------------------------------------------

def user32():
    from ctypes import wintypes
    u32 = ctypes.WinDLL("user32")
    u32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    u32.IsWindowVisible.argtypes = [wintypes.HWND]
    u32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
    u32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    u32.GetForegroundWindow.restype = wintypes.HWND
    return u32


def windows_of(pid):
    """Видимые окна верхнего уровня процесса: [(hwnd, title)]."""
    from ctypes import wintypes
    u32 = user32()
    found = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def cb(hwnd, _):
        owner = wintypes.DWORD()
        u32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == pid and u32.IsWindowVisible(hwnd):
            buf = ctypes.create_unicode_buffer(256)
            u32.GetWindowTextW(hwnd, buf, 256)
            found.append((hwnd, buf.value))
        return True

    u32.EnumWindows(cb, 0)
    return found


def foreground_pid():
    from ctypes import wintypes
    u32 = user32()
    pid = wintypes.DWORD()
    u32.GetWindowThreadProcessId(u32.GetForegroundWindow(), ctypes.byref(pid))
    return pid.value


def close_window(hwnd):
    user32().PostMessageW(hwnd, 0x0010, 0, 0)  # WM_CLOSE


# ---- CDP (WebView2) ----------------------------------------------------------------------------

class Page:
    def __init__(self, port):
        import websocket  # pip install websocket-client

        seen = []

        def target():
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/json", timeout=2) as r:
                    targets = json.load(r)
            except OSError:
                return None
            seen[:] = [(t.get("type"), t.get("url")) for t in targets]
            pages = [t for t in targets if t.get("type") == "page" and "tauri.localhost" in t.get("url", "")]
            return pages[0] if pages else None
        t = wait_soft(target, 30)
        check(t, f"WebView2 DevTools endpoint on :{port}, targets seen: {seen}")
        self.ws = websocket.create_connection(t["webSocketDebuggerUrl"], timeout=10, suppress_origin=True)
        self.n = 0

    def eval(self, expr):
        self.n += 1
        self.ws.send(json.dumps({"id": self.n, "method": "Runtime.evaluate",
                                 "params": {"expression": expr, "returnByValue": True, "awaitPromise": True}}))
        while True:
            msg = json.loads(self.ws.recv())
            if msg.get("id") == self.n:
                res = msg.get("result", {})
                if "exceptionDetails" in res:
                    raise Fail(f"js: {res['exceptionDetails']}")
                return res.get("result", {}).get("value")

    def screen(self):
        return self.eval("document.getElementById('app').dataset.screen")

    def click(self, el_id):
        self.eval(f"document.getElementById({el_id!r}).click()")

    def close(self):
        try:
            self.ws.close()
        except Exception:
            pass


# ---- сценарий ------------------------------------------------------------------------------------

class E2E:
    def __init__(self, args):
        self.args = args
        self.work = Path(tempfile.mkdtemp(prefix="spz-e2e-"))
        self.host = Host(args, self.work)
        self.mock = MockRunner(args.port)
        self.exe = Path(args.exe).resolve()
        self.log_file = self.work / "core.log"
        self.core = None
        self.games = []
        self.page = None
        self.ui = not args.wine and not args.no_ui

    # пути профиля
    @property
    def config(self):
        return self.host.roaming / APP_ID / "config.json"

    def token(self):
        try:
            return json.loads(self.config.read_text(encoding="utf-8")).get("token")
        except (OSError, ValueError):
            return None

    def core_env(self):
        env = dict(self.host.env)
        env.update(SPOTEEZ_API_URL=self.mock.url, SPOTEEZ_LOG="debug", SPOTEEZ_LANG="ru")
        if self.ui:
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = f"--remote-debugging-port={CDP_PORT}"
        return env

    def start_core(self, *args):
        self.core = self.host.spawn(self.exe, args, env=self.core_env(), log_file=self.log_file)
        time.sleep(2)
        check(self.core.poll() is None, f"core exited with {self.core.returncode}")
        log(f"  core pid {self.core.pid}")

    def sleeper(self):
        exe = self.work / "sleeper.exe"
        if not exe.exists():
            src = self.work / "sleeper.rs"
            src.write_text('#![windows_subsystem = "windows"]\n'
                           "fn main() { std::thread::sleep(std::time::Duration::from_secs(3600)); }\n")
            cmd = ["rustc", "-C", "opt-level=s", "-o", str(exe), str(src)]
            if self.args.wine:
                cmd += ["--target", "x86_64-pc-windows-gnu"]
            subprocess.run(cmd, check=True)
        return exe

    def launch_game(self, rel):
        path = self.host.drive / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(self.sleeper(), path)
        t = time.time()
        p = self.host.spawn(path)
        self.games.append(p)
        return p, t

    # --- шаги
    def s_start_hidden(self):
        if not self.ui:
            self.config.parent.mkdir(parents=True, exist_ok=True)
            self.config.write_text(json.dumps(self.mock.add_device()), encoding="utf-8")
        self.start_core("--hidden")
        if IS_WIN:
            time.sleep(2)
            check(self.host.pids(self.exe.name) == [self.core.pid], "--hidden must not open the window")

    def s_second_instance_opens_window(self):
        t = time.time()
        second = self.host.spawn(self.exe, env=self.core_env())
        check(second.wait(15) == 0, "second instance must exit")
        log(f"  second instance exited in {time.time() - t:.1f}s")
        ui = wait(lambda: [p for p in self.host.pids(self.exe.name) if p != self.core.pid], 15, "window process")
        self.ui_pid = ui[0]
        hw = wait(lambda: [w for w in windows_of(self.ui_pid) if w[1] == PRODUCT], 20, "visible window")
        self.hwnd = hw[0][0]
        try:
            wait(lambda: foreground_pid() == self.ui_pid, 5, "window in foreground", every=0.25)
            metrics["window_foreground"] = True
        except Fail:
            metrics["window_foreground"] = False
            log(f"  ! window is not in the foreground (foreground pid {foreground_pid()})")
        self.page = Page(CDP_PORT)
        wait(lambda: self.page.screen() == "unpaired", 15, "unpaired screen")

    def s_pair(self):
        since = time.time()
        self.page.click("btn-pair")
        wait(lambda: self.page.screen() == "pairing", 10, "pairing screen")
        wait(lambda: self.page.screen() == "paired", 20, "paired screen after mock approval")
        if not wait_soft(self.token, 5):
            real = Path(os.environ.get("APPDATA", "")) / APP_ID / "config.json"
            raise Fail(f"no token in {self.config}; in real %APPDATA%: {real.exists()}")
        devs = self.mock.mock.devices
        check(any(d["os"] == "windows" for d in devs.values()), f"device os: {devs}")
        name = self.page.eval("document.getElementById('user-name').textContent")
        check("Вася" in name, f"user name in window: {name!r}")
        log(f"  paired in {time.time() - since:.1f}s, config at {self.config}")

    def s_game(self):
        p, t = self.launch_game(r"Counter-Strike Global Offensive/game/bin/win64/cs2.exe")
        hb = self.mock.wait_game(CS2, t)
        check(abs(hb["started_at"] - t) <= 5, f"started_at {hb['started_at']} vs launch {t:.0f}")
        log(f"  heartbeat after {hb['t'] - t:.1f}s: {hb['game']['name']}, started_at ok")
        if self.page:
            title = wait(lambda: self.page.eval("document.getElementById('now-title').textContent"), 20, "game in window")
            check("Counter-Strike" in title, f"window title: {title!r}")
        n = len(self.mock.heartbeats())
        time.sleep(12)
        check(len(self.mock.heartbeats()) > n, "periodic heartbeats while playing (interval 5s)")
        t = time.time()
        self.host.kill(p)
        self.mock.wait_game(None, t)
        log(f"  null after close in {time.time() - t:.1f}s")

    def s_steam(self):
        steam, _ = self.launch_game("Steam/steam.exe")
        try:
            t = time.time()
            self.host.reg_set_dword(STEAM_KEY, "RunningAppID", 570)
            hb = self.mock.wait_game(DOTA, t)
            check(t - 2 <= hb["started_at"] <= t + 20, f"steam started_at {hb['started_at']} vs {t:.0f}")
            log(f"  RunningAppID=570 -> {hb['game']['name']} in {hb['t'] - t:.1f}s")
            t = time.time()
            self.host.reg_set_dword(STEAM_KEY, "RunningAppID", 0)
            self.mock.wait_game(None, t)
            log("  RunningAppID=0 -> null")
            self.host.reg_set_dword(STEAM_KEY, "RunningAppID", 570)
            self.mock.wait_game(DOTA, time.time())
            t = time.time()
            self.host.kill(steam)
            self.mock.wait_game(None, t)
            log("  steam.exe closed with stale RunningAppID -> null")
        finally:
            self.host.reg_delete(STEAM_KEY, "RunningAppID")
            self.host.kill(steam)

    def s_autostart(self):
        check(self.host.reg_get(RUN_KEY, PRODUCT) is None, "autostart must be off by default")
        self.page.click("tg-autostart")
        val = wait(lambda: self.host.reg_get(RUN_KEY, PRODUCT), 10, "Run value")[0]
        log(f"  HKCU\\…\\Run: {val}")
        check(val == f'"{self.exe}" --hidden', f"Run value {val!r}")
        import winreg
        check(self.host.reg_get(RUN_KEY, PRODUCT, winreg.HKEY_LOCAL_MACHINE) is None,
              "autostart must not go to HKLM even when elevated")
        check(self.page.eval("document.getElementById('tg-autostart').checked") is True, "switch on")
        self.page.click("tg-autostart")
        wait(lambda: self.host.reg_get(RUN_KEY, PRODUCT) is None, 10, "Run value removed")

    def s_close_window(self):
        self.page.close()
        self.page = None
        close_window(self.hwnd)
        wait(lambda: self.ui_pid not in self.host.pids(self.exe.name), 10, "window process exits")
        check(self.core.poll() is None, "core keeps running")

    def s_memory(self):
        time.sleep(self.args.settle)
        mem = self.host.memory(self.core.pid)
        metrics["background_mini_catalog"] = mem
        log(f"  background (no window, mini catalog): {mem}")

    def s_revoked(self):
        self.mock.revoke()
        p, t = self.launch_game("Dota 2/game/bin/win64/dota2.exe")
        wait(lambda: self.token() is None, 45, "token removed after 401")
        self.host.kill(p)
        check(self.core.poll() is None, "core keeps running after 401")
        log("  401 -> token dropped, back to pairing")

    def s_catalog_memory(self):
        """Настоящий каталог Discord (мок отвечает 404 — программа идёт на discord.com)."""
        self.host.kill(self.core)
        shutil.rmtree(self.host.local / APP_ID, ignore_errors=True)
        self.mock.mock.args.games = "404"
        self.config.write_text(json.dumps(self.mock.add_device()), encoding="utf-8")
        mark = self.log_file.stat().st_size
        self.start_core("--hidden")

        def loaded():
            txt = self.log_file.read_bytes()[mark:].decode("utf-8", "replace")
            if "catalog: updated" in txt:
                return "ok"
            if "; discord:" in txt:
                return txt[txt.index("; discord:"):][:300]
            return None
        got = wait(loaded, 180, "Discord catalog downloaded", every=2)
        if got != "ok":
            metrics["background_discord_catalog"] = f"skipped, discord.com unavailable: {got}"
            log(f"  ! skipped: {got}")
            return
        p, t = self.launch_game(r"Counter-Strike Global Offensive/game/bin/win64/cs2.exe")
        self.mock.wait_game(CS2, t)
        self.host.kill(p)
        time.sleep(self.args.settle)
        mem = self.host.memory(self.core.pid)
        metrics["background_discord_catalog"] = mem
        log(f"  background (no window, full Discord catalog): {mem}")

    def run(self):
        try:
            if self.args.isolate:
                self.host.isolate()
            for d in (self.host.roaming / APP_ID, self.host.local / APP_ID):
                check(self.args.force or self.args.isolate or self.args.wine or not d.exists(),
                      f"{d} exists — use --isolate (CI) or --force")
                shutil.rmtree(d, ignore_errors=True)
            self.host.reg_delete(STEAM_KEY, "RunningAppID")
            if self.ui:
                self.host.webview_cdp_policy(self.exe.name)
            step("core --hidden starts without window", self.s_start_hidden)
            if self.ui:
                step("second launch opens the window (single instance)", self.s_second_instance_opens_window)
                step("pairing through the mock", self.s_pair)
            step("fake game: heartbeat, periodic, null on close", self.s_game)
            step("Steam RunningAppID", self.s_steam)
            if self.ui:
                step("autostart on/off (HKCU Run)", self.s_autostart)
                step("closing the window ends the window process", self.s_close_window)
            step("memory without window", self.s_memory)
            step("401 resets the token", self.s_revoked)
            if self.args.catalog_memory:
                step("memory with the full Discord catalog", self.s_catalog_memory)
            ok = True
        except Exception as e:
            ok = False
            log(f"✗ {e}")
            traceback.print_exc()
            if self.log_file.exists():
                print("---- core.log (tail) ----")
                print(self.log_file.read_text("utf-8", "replace")[-6000:])
        finally:
            if self.page:
                self.page.close()
            for p in self.games + ([self.core] if self.core else []):
                try:
                    self.host.kill(p)
                except Exception:
                    pass
            if IS_WIN:
                for pid in self.host.pids(self.exe.name):
                    subprocess.run(["taskkill", "/F", "/PID", str(pid)], capture_output=True)
            self.host.reg_delete(RUN_KEY, PRODUCT)
            self.host.restore()
            self.mock.stop()
            if self.args.artifacts:
                out = Path(self.args.artifacts)
                out.mkdir(parents=True, exist_ok=True)
                if self.log_file.exists():
                    shutil.copy(self.log_file, out / "core.log")
                (out / "e2e.json").write_text(json.dumps({"ok": ok, "steps": results, "metrics": metrics,
                                                          "heartbeats": self.mock.heartbeats()},
                                                         ensure_ascii=False, indent=1), encoding="utf-8")
        log(("PASSED" if ok else "FAILED") + f": {len(results)} steps")
        for name, secs in results:
            log(f"  {secs:6.1f}s  {name}")
        if metrics:
            log(f"metrics: {json.dumps(metrics, ensure_ascii=False)}")
        return ok


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--exe", required=True)
    ap.add_argument("--port", type=int, default=8787)
    ap.add_argument("--wine", action="store_true", help="запуск под Wine с хоста Linux (без окна)")
    ap.add_argument("--wineprefix", help="свой WINEPREFIX (по умолчанию — во временном каталоге)")
    ap.add_argument("--no-ui", action="store_true", help="без окна и CDP")
    ap.add_argument("--isolate", action="store_true", help="перенаправить AppData/Local AppData (только CI)")
    ap.add_argument("--force", action="store_true", help="удалить существующие данные программы")
    ap.add_argument("--catalog-memory", action="store_true", help="замер памяти с полным каталогом Discord")
    ap.add_argument("--settle", type=float, default=20, help="секунд до замера памяти")
    ap.add_argument("--artifacts", help="каталог для core.log и e2e.json")
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    sys.exit(0 if E2E(args).run() else 1)


if __name__ == "__main__":
    main()
