# SpoTEEZ Presence

<p>
  <img src="docs/screenshots/welcome-light.png" width="240" alt="Connect screen">
  <img src="docs/screenshots/connected-light.png" width="240" alt="Connected screen">
  <img src="docs/screenshots/connected-dark.png" width="240" alt="Connected screen, dark theme">
</p>

**English** · [Русский](#русский)

A small tray app, like Discord Rich Presence, for [@SpoTEEZbot](https://t.me/SpoTEEZbot).
Every 15 seconds it looks at the running processes, recognises the game using Discord's catalog of
detectable games (≈20 000 games, plus Steam AppIds) and tells the bot, so your Telegram chats show
“playing …” next to your music. Games never go to Last.fm.

## Download

[**Latest release**](https://github.com/loneywork/spoteez-presence/releases/latest)

| OS | File |
|---|---|
| Windows 10/11 x64 | `SpoTEEZ-Presence_<version>_windows_x64-setup.exe` (or `…-portable.exe`) |
| macOS 11+ (Apple Silicon and Intel) | `SpoTEEZ-Presence_<version>_macos_universal.dmg` |
| Linux x86_64 | `…_linux_amd64.deb` · `…_linux_x86_64.rpm` · `…_linux_x86_64.AppImage` |

Run it, press **Connect with Telegram** and confirm the computer in the bot. Showing games requires
a subscription to the [@spoteezy](https://t.me/spoteezy) channel — without it the app shows a
“Subscribe to the channel” screen and checks again every minute. The app lives in the tray; closing
the window does not stop it. “Start when I sign in” starts it hidden at login.
Full guide (in Russian): <https://spoteez.cc/docs/presence>.

### Windows

The installer puts the app into your profile (`%LOCALAPPDATA%\SpoTEEZ Presence`), no admin rights;
it downloads WebView2 if it is missing. The portable `.exe` needs WebView2. The builds are not
code-signed, so SmartScreen warns: **More info → Run anyway**. Left click on the tray icon opens the
window, right click — the menu. Autostart is the `SpoTEEZ Presence` value in
`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. Steam games are also detected via
`HKCU\Software\Valve\Steam\RunningAppID`.

### macOS

Open the `.dmg` and drag the app to Applications (don't run it from the disk image). It is not signed
by Apple: on first launch open **System Settings → Privacy & Security → Open Anyway** (on macOS 14 and
older a right click → Open is enough), or run
`xattr -dr com.apple.quarantine "/Applications/SpoTEEZ Presence.app"`. The app lives in the menu bar
and is not in the Dock (the Dock icon appears only while the window is open). Autostart is a login
agent `~/Library/LaunchAgents/SpoTEEZ Presence.plist`; macOS shows a “background item added” notice.
Games in CrossOver/Wine are detected too.

### Linux

`.deb` (Ubuntu 22.04+, Debian 12+), `.rpm` (Fedora, openSUSE), `.AppImage` (any distro with glibc 2.35+).
The packages pull WebKitGTK 4.1 and libayatana-appindicator; the AppImage carries them. GNOME needs the
“AppIndicator and KStatusNotifierItem Support” extension for the tray icon (Ubuntu has it); without a tray
the app still works and shows its window. Games via Wine/Proton/Lutris/Heroic are detected by their
`.exe`, Steam games (native and Proton) by Steam AppId. The package is called `spo-teez-presence`.

## Updates

Since 0.2.0, Presence checks GitHub Releases one minute after startup and every six hours. Windows Setup, macOS `.app` and Linux AppImage download and verify signed updates when no game is detected, install them and restart in the tray. Portable Windows, deb and rpm builds show a download link instead. Turn off **Automatic updates** to disable checks and installation.

## Privacy — what is sent

* **To api.spoteez.cc**, only after you connect: the game that was found (`id`, `name`, `icon_hash` from
  Discord's catalog) and the time it was started; `null` when nothing runs. While pairing — the computer
  name, the OS and the app version.
* **Discord calls** (off by default, “Show Discord calls” in Settings): only how many people are in the call you
  are in — no names, server or channel. The app asks the Discord client on this computer; Discord shows a consent
  window for “StreamKit Overlay”, its own app for overlays, because it grants this access to other apps only by request.
  The access token stays in the app config. To revoke it: Discord → Settings → Authorized Apps.
* **The process list never leaves your computer.** Matching happens locally; the app only reads process
  paths, command lines and start times — it never touches game memory.
* The game catalog is downloaded from api.spoteez.cc (or, if unavailable, from discord.com) once a day.
* The window loads game icons from `cdn.discordapp.com`.
* The device token is stored in the app config directory, readable only by you
  (`~/.config/cc.spoteez.presence` on Linux, `%APPDATA%\cc.spoteez.presence` on Windows,
  `~/Library/Application Support/cc.spoteez.presence` on macOS).
* **Pause** stops sending anything; **Disconnect** revokes the token on the server.

## Footprint

The background part is a Rust process with a tray icon. The window runs in a separate process
(`spoteez-presence --ui`) that exits when the window is closed, so WebView memory goes back to the system.
With the full catalog (20 399 games):

| | Windows (CI) | macOS 26 arm64 (CI) | Linux (Fedora 44, KDE) |
|---|---|---|---|
| background, no window | 34 MB working set / 19 MB private | 23 MB footprint | 83 MB RSS / 70 MB PSS |
| CPU in background | — | 0.1–0.2 % | ~0.1 % |

## Build

Requirements: Rust (stable), Node 22 (only for `tauri-cli`), and the Tauri 2 system dependencies.

```sh
npm ci
npx tauri build                 # installers for the current OS
cd src-tauri && cargo test      # catalog matching and heartbeat logic
```

Linux without `-devel` packages on the host — build in Docker (Fedora 44):

```sh
tools/build-linux.sh            # dist/linux/spoteez-presence
tools/build-linux.sh test       # cargo test
tools/build-linux.sh clippy     # cargo clippy -D warnings
tools/build-linux.sh bundle     # .deb, .rpm and .AppImage
```

Against the mock server (the protocol is in [docs/PROTOCOL.md](docs/PROTOCOL.md)):

```sh
python3 tools/mock_server.py &        # pairing auto-approved after 4 s; --require-subscription, --catalog-os, --games proxy
SPOTEEZ_API_URL=http://127.0.0.1:8787 dist/linux/spoteez-presence
python3 tools/e2e_linux.py            # end-to-end run on a Linux desktop
python tools/e2e_windows.py --exe <exe>   # Windows (or --wine on Linux)
node tools/screenshots.mjs            # docs/screenshots/*
```

CI (`.github/workflows/{windows,macos,linux}.yml`) runs tests, clippy, packaging and headless
end-to-end checks on every OS; on a `v*` tag it uploads the builds to the release.

Environment: `SPOTEEZ_API_URL` (default `https://api.spoteez.cc`), `SPOTEEZ_LANG=ru|en`,
`SPOTEEZ_LOG=debug|info|warn|off`.

## License

MIT

---

## Русский

Лёгкая программа в трее — как Discord Rich Presence, только для [@SpoTEEZbot](https://t.me/SpoTEEZbot).
Раз в 15 секунд смотрит список процессов, узнаёт игру по каталогу Discord (≈20 000 игр и Steam AppId)
и сообщает боту — в чатах рядом с музыкой появляется «играет в …». В Last.fm игры не уходят.

### Установка

Скачайте сборку под свою ОС из [последнего релиза](https://github.com/loneywork/spoteez-presence/releases/latest),
запустите и нажмите **«Подключить через Telegram»**, подтвердите компьютер в боте. Показ игр доступен
подписчикам канала [@spoteezy](https://t.me/spoteezy): без подписки программа покажет экран «Подпишитесь
на канал» и будет проверять раз в минуту. Программа живёт в трее: закрытие окна её не останавливает.
«Запускать при входе в систему» — автозапуск без окна. Подробная инструкция: <https://spoteez.cc/docs/presence>.

* **Windows:** `…_windows_x64-setup.exe`, ставится в профиль без прав администратора. SmartScreen:
  «Подробнее» → «Выполнить в любом случае».
* **macOS:** `.dmg`, перетащить в «Программы». Первый запуск: «Системные настройки → Конфиденциальность и
  безопасность → Всё равно открыть». Значок — в строке меню.
* **Linux:** `.deb`, `.rpm` или `.AppImage`. В GNOME для значка нужно расширение AppIndicator.

### Обновления

С версии 0.2.0 клиент проверяет GitHub Releases через минуту после запуска и затем раз в 6 часов. Когда игра не обнаружена, Windows Setup, macOS `.app` и Linux AppImage скачивают обновление, проверяют подпись, устанавливают его и перезапускаются в трей. Для portable, deb и rpm появится ссылка на скачивание. Переключатель «Автообновления» отключает проверку и установку.

### Приватность — что отправляется

* **На api.spoteez.cc**, только после подключения: найденная игра (`id`, `name`, `icon_hash` из каталога
  Discord) и время её запуска; `null`, когда ничего не запущено. При привязке — имя компьютера, ОС и версия.
* **Звонки в Discord** (по умолчанию выключено, «Показывать звонок в Discord» в настройках): только сколько людей в
  вашем звонке — без имён, сервера и канала. Программа спрашивает клиент Discord на этом компьютере; окно согласия
  Discord показывает от имени своего приложения «StreamKit Overlay», потому что другим даёт этот доступ только по
  заявке. Токен лежит в настройках программы. Отозвать: Discord → «Настройки» → «Авторизованные приложения».
* **Список процессов никуда не отправляется** — сопоставление идёт на компьютере; память игр программа не читает.
* Каталог игр скачивается раз в сутки с api.spoteez.cc (если недоступен — с discord.com).
* Иконки игр окно берёт с `cdn.discordapp.com`.
* Токен устройства хранится в каталоге настроек программы с доступом только для вас.
* **Пауза** — ничего не отправляется; **«Отвязать»** — токен отзывается на сервере.

### Сборка

См. раздел Build выше: `npx tauri build`, тесты — `cargo test` в `src-tauri`, на Linux без `-devel`
пакетов — `tools/build-linux.sh` (Docker, Fedora 44). Мок сервера — `tools/mock_server.py`,
e2e — `tools/e2e_linux.py`, `tools/e2e_windows.py`, CI — `.github/workflows/`.
