# SpoTEEZ Presence

<p>
  <img src="docs/screenshots/welcome-light.png" width="240" alt="Connect screen">
  <img src="docs/screenshots/connected-light.png" width="240" alt="Connected screen">
  <img src="docs/screenshots/connected-dark.png" width="240" alt="Connected screen, dark theme">
</p>

**English** · [Русский](#русский)

A small tray app, like Discord Rich Presence, for [@SpoTEEZbot](https://t.me/SpoTEEZbot).
Every 15 seconds it looks at the running processes, recognises the game using Discord's catalog of
detectable games and tells the bot, so your Telegram chats show “playing …” next to your music.

## Install

Download the build for your OS from Releases, run it and press **Connect with Telegram**.
Confirm the computer in the bot — that's it. The app lives in the tray; closing the window does not
stop it. “Start when I sign in” starts it hidden at login.

## Privacy — what is sent

* **To api.spoteez.cc**, only after you connect: the name of the game that was found
  (`id`, `name`, `icon_hash` from Discord's catalog) and the time it was started; `null` when nothing runs.
  While pairing — the computer name (host name), the OS and the app version.
* **The process list never leaves your computer.** Matching happens locally.
* The game catalog is downloaded from api.spoteez.cc (or, if unavailable, from discord.com) once a day.
* The window loads game icons from `cdn.discordapp.com`.
* The device token is stored in the app config directory, readable only by you
  (`~/.config/cc.spoteez.presence/config.json` on Linux, `%APPDATA%\cc.spoteez.presence` on Windows,
  `~/Library/Application Support/cc.spoteez.presence` on macOS).
* **Pause** stops sending anything; **Disconnect** revokes the token on the server.

## Footprint

The background part is a Rust process with a tray icon. The window runs in a separate process
(`spoteez-presence --ui`) that exits when the window is closed, so WebKit memory goes back to the system.
Measured on Fedora 44 / KDE Wayland with Discord's full catalog (10 471 games):

| | RSS | PSS | CPU |
|---|---|---|---|
| background, no window | 72 MB | 56 MB | ~0.1 % |
| window open (incl. WebKit processes) | 492 MB | 318 MB | ~0.2 % |
| after closing the window | 72 MB | 56 MB | ~0.07 % |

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
tools/build-linux.sh bundle     # .deb and .rpm
```

Against the mock server (the protocol is in [docs/PROTOCOL.md](docs/PROTOCOL.md)):

```sh
python3 tools/mock_server.py &                       # pairing is auto-approved after 4 s
SPOTEEZ_API_URL=http://127.0.0.1:8787 dist/linux/spoteez-presence
python3 tools/e2e_linux.py                           # full end-to-end run on a Linux desktop
node tools/screenshots.mjs                           # docs/screenshots/*
```

Environment: `SPOTEEZ_API_URL` (default `https://api.spoteez.cc`), `SPOTEEZ_LANG=ru|en`,
`SPOTEEZ_LOG=debug|info|warn|off`.

## License

MIT

---

## Русский

Лёгкая программа в трее — как Discord Rich Presence, только для [@SpoTEEZbot](https://t.me/SpoTEEZbot).
Раз в 15 секунд смотрит список процессов, узнаёт игру по каталогу Discord и сообщает боту —
в чатах рядом с музыкой появляется «играет в …».

### Установка

Скачайте сборку под свою ОС, запустите и нажмите **«Подключить через Telegram»**, подтвердите компьютер
в боте. Программа живёт в трее: закрытие окна её не останавливает. «Запускать при входе в систему» —
автозапуск без окна.

### Приватность — что отправляется

* **На api.spoteez.cc**, только после подключения: найденная игра (`id`, `name`, `icon_hash` из каталога
  Discord) и время её запуска; `null`, когда ничего не запущено. При привязке — имя компьютера, ОС и версия.
* **Список процессов никуда не отправляется** — сопоставление идёт на компьютере.
* Каталог игр скачивается раз в сутки с api.spoteez.cc (если недоступен — с discord.com).
* Иконки игр окно берёт с `cdn.discordapp.com`.
* Токен устройства хранится в каталоге настроек программы с доступом только для вас.
* **Пауза** — ничего не отправляется; **«Отвязать»** — токен отзывается на сервере.

### Сборка

См. раздел Build выше: `npx tauri build`, тесты — `cargo test` в `src-tauri`, на Linux без `-devel`
пакетов — `tools/build-linux.sh` (Docker, Fedora 44). Мок сервера — `tools/mock_server.py`,
e2e на Linux — `tools/e2e_linux.py`.
