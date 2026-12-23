#!/usr/bin/env python3
"""AppImage на рабочем столе Linux: окно, трей, привязка, ссылки и автозапуск.

    python3 tools/appimage_e2e_linux.py dist/linux/SpoTEEZ-Presence_0.1.0_linux_x86_64.AppImage

Проверяет то, чего нет в обычной сборке: процесс программы — потомок рантайма AppImage; ссылки
открываются `xdg-open` без библиотек из AppImage (LD_LIBRARY_PATH, GIO_MODULE_DIR); запись автозапуска
указывает на сам файл AppImage ($APPIMAGE), а не на временную точку монтирования. Использует
функции tools/e2e_linux.py (AT-SPI, StatusNotifierItem) и те же изолированные XDG-каталоги.
"""

import os
import shutil
import sys
import time
from pathlib import Path
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parent))
import e2e_linux as e  # noqa: E402


def app_process(root):
    """Ядро программы в дереве рантайма AppImage (не процесс окна `--ui`)."""
    for pid in e.tree(root):
        try:
            exe = os.path.basename(os.readlink(f"/proc/{pid}/exe"))
            cmd = open(f"/proc/{pid}/cmdline", "rb").read().split(b"\0")
        except OSError:
            continue
        if exe == "spoteez-presence" and b"--ui" not in cmd:
            return pid
    return None


def main():
    image = Path(sys.argv[1]).resolve()
    e.BIN = image
    e.check(image.exists(), f"нет {image}")
    e.check(not e._ping(), f"порт {e.PORT} занят")
    e.check(not e.foreign_instances(), "уже запущена программа")
    for d in e.APP_DIRS:
        shutil.rmtree(d, ignore_errors=True)
    (e.WORK / "bin").mkdir(parents=True, exist_ok=True)
    for f in ("app.log", "mock.log", "opened.log", "opened-env.log"):
        (e.WORK / f).unlink(missing_ok=True)
    shim = e.WORK / "bin/xdg-open"
    shim.write_text(f'#!/bin/sh\necho "$*" >> {e.WORK}/opened.log\n'
                    f'echo "LD_LIBRARY_PATH=$LD_LIBRARY_PATH GIO_MODULE_DIR=$GIO_MODULE_DIR APPDIR=$APPDIR" '
                    f'>> {e.WORK}/opened-env.log\n')
    shim.chmod(0o755)
    autostart_before = e.autostart_files()
    e.start_mock()
    try:
        runtime = e.start_app()
        pid = e.wait(lambda: app_process(runtime.pid), 20, "app process inside the AppImage")
        app = SimpleNamespace(pid=pid)
        e.log(f"рантайм {runtime.pid}, программа {pid}: {open(f'/proc/{pid}/cmdline', 'rb').read()!r}")

        @e.step("AppImage: окно привязки и трей")
        def _():
            e.wait(lambda: e.window_open(pid), 20, "window")
            e.wait_text(pid, "Покажите друзьям, во что вы играете")
            e.wait_tray(pid, "Не подключено", 15)
        _()

        @e.step("привязка: ссылка уходит в xdg-open без библиотек AppImage")
        def _():
            e.pair(app)
            env = (e.WORK / "opened-env.log").read_text().strip().splitlines()[-1]
            e.log(f"  окружение xdg-open: {env}")
            e.check(".mount_" not in env and "squashfs-root" not in env, f"AppImage env leaked: {env}")
            e.wait_text(pid, "@vasya")
            e.wait_tray(pid, "Ничего не запущено", 20)
        _()

        @e.step("автозапуск: Exec указывает на файл AppImage, с --hidden")
        def _():
            e.click(pid, "Настройки")
            e.click(pid, "Запускать при входе в систему")
            new = e.wait(lambda: e.autostart_files() - autostart_before, 5, "desktop file")
            f = next(iter(new))
            text = f.read_text()
            e.log(f"  {f}:\n" + "\n".join("    " + line for line in text.splitlines()))
            exec_line = next(line for line in text.splitlines() if line.startswith("Exec="))
            e.check(str(image) in exec_line and "--hidden" in exec_line and ".mount_" not in exec_line, exec_line)
            e.click(pid, "Запускать при входе в систему")
            e.wait(lambda: not (e.autostart_files() - autostart_before), 5, "desktop file removed")
        _()

        @e.step("игра → пульс; «Выход» из трея завершает и рантайм AppImage")
        def _():
            game = e.start_game("teez-cs2")
            e.wait_heartbeat(0, e.is_game(e.CS2), 25, "CS2 heartbeat")
            n = len(e.heartbeats())
            e.tray_click(pid, "Выход")
            runtime.wait(15)
            e.check(e.is_null(e.heartbeats()[-1]) and len(e.heartbeats()) > n, "final null")
            game.kill()
        _()
    except e.Fail as err:
        e.log(f"✗ FAIL: {err}")
        e.log("--- app.log ---\n" + "\n".join((e.WORK / "app.log").read_text().splitlines()[-30:]))
        return 1
    finally:
        for p in e.procs:
            if p.poll() is None:
                for c in reversed(e.tree(p.pid)):
                    try:
                        os.kill(c, 9)
                    except OSError:
                        pass
                p.wait()
        for f in e.autostart_files() - autostart_before:
            f.unlink()
        for d in e.APP_DIRS:
            shutil.rmtree(d, ignore_errors=True)
    e.log(f"OK: {len(e.results)} шагов")
    for name, sec in e.results:
        print(f"  ✓ {name} ({sec} с)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
