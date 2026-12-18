# SpoTEEZ Presence — протокол

Настольная программа сообщает боту [@SpoTEEZbot](https://t.me/SpoTEEZbot), во что сейчас играет пользователь.
Сервер: `https://api.spoteez.cc`. Все тела — JSON, ошибки — `{"error": "<code>", ...}`.

## 1. Привязка устройства

### `POST /api/v1/presence/pair` — без авторизации

```json
{"device_name": "DESKTOP-7Q2", "os": "windows", "app_version": "0.1.0"}
```

`os`: `windows` | `macos` | `linux`. `device_name` ≤ 64 символа.

`200`:

```json
{
  "code": "K7M2Q9XA",
  "secret": "<случайная строка, знает только устройство>",
  "url": "https://t.me/SpoTEEZbot?start=pc_K7M2Q9XA",
  "expires_in": 600,
  "interval": 2
}
```

Программа открывает `url` в браузере/Telegram. Бот в ЛС показывает
«Подключить компьютер «DESKTOP-7Q2» (Windows)?» с кнопками «Подключить» / «Отмена».
`secret` в ссылку не попадает: знание кода не даёт получить токен.
`429 {"error":"rate_limited","retry_after":N}` — слишком много попыток с IP.

### `POST /api/v1/presence/pair/poll` — без авторизации

```json
{"code": "K7M2Q9XA", "secret": "..."}
```

Опрашивать каждые `interval` секунд, пока не истечёт `expires_in`.

| Ответ | Значение |
|---|---|
| `202 {"status":"pending"}` | пользователь ещё не подтвердил |
| `200 {"status":"approved","token":"spd_…","user":{"id":1,"first_name":"Вася","username":"vasya"}}` | готово; токен отдаётся один раз |
| `403 {"error":"rejected"}` | пользователь нажал «Отмена» |
| `410 {"error":"expired"}` | код истёк, неверный секрет или токен уже выдан |

## 2. Работа устройства — `Authorization: Bearer spd_…`

`401 {"error":"invalid_token"}` на любом запросе — устройство отвязано: программа удаляет токен
и возвращается к экрану привязки.

`403 {"error":"subscription_required","channel":"@spoteezy","url":"https://t.me/spoteezy"}` на `heartbeat` —
пользователь не подписан на канал. Программа показывает экран «Подпишись на канал» с кнопкой на `url`
и повторяет пульс раз в минуту (и сразу по кнопке «Я подписался»). Сессия на сервере в это время не пишется.
`GET /me` отдаёт поле `"subscribed": true|false`. Бот при подтверждении привязки тоже просит подписаться.

### `GET /api/v1/presence/me`

```json
{
  "user": {"id": 1, "first_name": "Вася", "username": "vasya"},
  "device": {"id": 5, "name": "DESKTOP-7Q2", "os": "windows"},
  "show_in_groups": true
}
```

### `POST /api/v1/presence/heartbeat`

```json
{"game": {"id": "1158877933042143272", "name": "Counter-Strike 2", "icon_hash": "558f5a26ecb3b17c3dea3d15c1df537a"}, "started_at": 1765650000}
```

или `{"game": null, "started_at": null}` — ничего не запущено.

`game.id` — id приложения Discord из каталога игр (п. 3), `started_at` — unix-время запуска процесса.
Отправлять сразу при смене игры, пока игра идёт — каждые `interval` секунд, при закрытии игры — один
раз с `null`. Без пульса дольше 120 с сервер сам закрывает сессию (выключили компьютер, пропала сеть).

`200 {"ok": true, "interval": 30}`

### `DELETE /api/v1/presence/device`

Отвязать это устройство (кнопка в программе). Текущая сессия закрывается. `204`.

### Прочие ответы

- `400 {"error":"bad_game"|"bad_started_at"|"bad_body"|...}` — неверный запрос (ошибка клиента, писать в лог);
- `429` — лимит (`retry_after` в секундах, если есть);
- `5xx` (в т. ч. `503 catalog_unavailable`, `503 try_again`) и сетевые ошибки — повтор с бэкоффом.

Отвязкой считается только `401`. Сервер сам поправляет `started_at` (не раньше 12 ч назад и не раньше конца
предыдущей сессии), клиент шлёт настоящее время запуска процесса.

## 3. Каталог игр — `GET /api/v1/presence/games`, без авторизации

Сжатая копия каталога Discord (`discord.com/api/v9/applications/detectable`), сервер обновляет её раз в сутки.
Поддерживает `ETag` / `If-None-Match` → `304`, отдаётся с gzip.

```json
{
  "version": "2026-12-14",
  "games": [
    {"id": "1158877933042143272", "name": "Counter-Strike 2", "icon_hash": "558f5a26ecb3b17c3dea3d15c1df537a",
     "executables": [{"os": "win32", "name": "win64/cs2.exe"}], "steam": "730"},
    {"id": "...", "name": "Minecraft", "icon_hash": "...",
     "executables": [{"os": "win32", "name": ">javaw.exe", "arguments": "net.minecraft.client.main.Main"}]}
  ]
}
```

В каталог попадают игры с исполняемыми файлами или Steam AppId (`steam`, из `third_party_skus` Discord; у ~10 тыс.
игр есть только он); записи с `is_launcher: true` выброшены.
Иконка: `https://cdn.discordapp.com/app-icons/{id}/{icon_hash}.png?size=64`.

### ИИ-инструменты — `GET /api/v1/presence/games?ai=1`

С `?ai=1` (программа 0.2+) к играм добавляется список сервера с ИИ-инструментами: Claude Code, Codex, Gemini CLI,
OpenCode, Pi, Aider, Cursor, Windsurf, Antigravity, Kiro, Claude, ChatGPT и T3 Code. У них `id` вида `ai:claude-code`,
`"kind": "ai"`, у T3 Code ещё `"rank": 1`. Правила те же, плюс два поля:

- `parent` — имя родительского процесса (`caffeinate` считается T3 Code, только если его запустил `t3`);
- `exclude` — подстрока, которой не должно быть в пути процесса (`claude` из `Claude.app` — не Claude Code).

T3 Code определяется по процессу, которым он сам не даёт системе уснуть, пока работают агенты (и ещё 60 с после):
Linux — `systemd-inhibit --who=T3 Code`, macOS — `caffeinate -i -w <pid сервера>`, Windows — `powershell … -Namespace T3`.
Его агенты (дети процесса `t3`) отдельно не показываются.

Пульс с ИИ-инструментом — тот же `heartbeat` с `game.id = "ai:…"`; сервер принимает только известные id.
Если одновременно запущены игра и ИИ-инструмент, в `game` уходит игра, а ИИ-инструмент — в поля
`"ai": {"id": "ai:t3code", "name": "T3 Code", "icon_hash": null}` и `"ai_started_at"`. Не прислал `ai` — его
сессия на сервере закрывается. `ai` с id игры — `400 bad_ai`.
Бот показывает «вайбкодит в 🤖 …», время в ИИ-инструментах не входит в игровую статистику и ачивки.

## 4. Как программа узнаёт игру

Раз в 15 с — список процессов (путь к исполняемому файлу, имя, аргументы). Всё сравнивается в нижнем
регистре, `\` заменяется на `/`.

- `name` начинается с `>` — точное совпадение имени процесса с остатком строки;
- иначе — путь процесса равен `name` или заканчивается на `/` + `name`;
- если у записи есть `arguments` — они должны входить в командную строку процесса (подстрока строки,
  склеенной пробелами);
- имя процесса — имя файла из пути исполняемого файла (на Linux `comm` обрезан до 15 символов);
- macOS: записи `darwin` указывают на бандл (`hearthstone.app`), сравнивается и путь бандла
  `…/Hearthstone.app` из пути процесса;
- Steam: процесс, для которого известен Steam AppId, сопоставляется с игрой по полю `steam`, раньше
  правил по путям. AppId берётся из `SteamLaunch AppId=N` в аргументах (так Steam запускает игры через
  `reaper` на Linux, в том числе Proton) или из платформенного источника (Windows: реестр
  `HKCU\Software\Valve\Steam\RunningAppID`; macOS/Linux: `RunningAppID` в `registry.vdf` Steam).
  `registry.vdf` учитывается, только пока запущен клиент Steam (`steam`/`steam_osx`), время запуска — когда AppId
  впервые замечен (macOS — mtime файла). Steam на Linux с 2023 года `RunningAppID` не пишет, там рабочий путь —
  `SteamLaunch AppId=`.
- Windows: если процесс нельзя открыть (другой пользователь, защищённый процесс, античит), путь берётся без
  дескриптора (NT-путь `\Device\HarddiskVolume…`, сравнивается по суффиксу) или остаётся только имя;
  время запуска — когда процесс впервые замечен.

Платформы: Windows — записи `win32`; macOS — `darwin` и `win32`; Linux — `linux`, `win32` и `darwin`-записи
«`>имя` + `arguments`» (Java-игры вроде Minecraft). `win32` на Linux и macOS — игры через Wine/Proton/CrossOver:
путь `.exe` ищется в аргументах, и только у Wine-процессов (исполняемый файл `wine*`/`*-preloader` или имя `*.exe`),
иначе текст в командной строке оболочки подменял бы игру. Если подошло несколько игр —
берётся процесс, запущенный последним (игра всегда важнее ИИ-инструмента, среди ИИ — больший `rank`); время
запуска — самый ранний процесс выбранной игры. Наружу уходит только найденная игра; список процессов
не отправляется никуда.
