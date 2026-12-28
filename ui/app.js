"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
// Команды выполняет процесс ядра; окно — отдельный процесс, см. src-tauri/src/window.rs.
const call = (cmd, args = {}) => invoke("rpc", { cmd, args });

const STRINGS = {
  ru: {
    welcome_title: "Покажите друзьям, во что вы играете",
    welcome_text: "Программа замечает запущенную игру и передаёт её @SpoTEEZbot — в чатах рядом с музыкой появится «играет в…».",
    step1: "Нажмите кнопку — откроется Telegram",
    step2: "Подтвердите компьютер в боте",
    step3: "Запускайте игры, остальное программа сделает сама",
    connect: "Подключить через Telegram",
    docs: "Инструкция",
    pairing_title: "Подтвердите в Telegram",
    pairing_text: "Мы открыли чат с @SpoTEEZbot. Нажмите там «Подключить» и проверьте, что код совпадает.",
    code: "Код",
    waiting: "Ждём подтверждения…",
    waiting_net: "Нет связи с сервером, пробуем ещё",
    reopen: "Открыть Telegram ещё раз",
    manual_link: "Telegram не открылся? Откройте ссылку вручную:",
    cancel: "Отмена",
    now: "Сейчас",
    nothing: "Ничего не запущено",
    nothing_sub: "Запустите игру — она появится здесь",
    nothing_sub_ai: "Запустите игру или ИИ-инструмент",
    loading: "Загружаем каталог игр…",
    loading_sub: "Это нужно один раз",
    paused_title: "Пауза",
    paused_sub: "Бот не видит, что запущено",
    pause_on: "Поставить на паузу",
    pause_off: "Продолжить",
    playing_for: "В игре {t}",
    vibing_for: "Вайбкодите {t}",
    settings: "Настройки",
    back: "Назад",
    group_show: "Что показывать",
    group_app: "Программа",
    primary_ai: "Главный инструмент",
    primary_ai_text: "Если запущено несколько ИИ-инструментов, бот покажет этот. Когда он закрыт, выбор идёт автоматически.",
    primary_auto: "Автоматически",
    primary_auto_sub: "T3 Code, если он открыт, иначе запущенный последним",
    update_auto: "Вышла версия {v} — установится сама, когда вы не в игре.",
    update_manual: "Вышла версия {v}.",
    update_download: "Скачать",
    auto_updates: "Автообновления",
    show_ai: "Показывать ИИ-инструменты",
    show_ai_sub: "В чате будет «вайбкодит в…»",
    show_calls: "Показывать звонок в Discord",
    show_calls_sub: "Бот увидит только, сколько в нём людей. Discord спросит доступ для «StreamKit Overlay».",
    calls_waiting: "Подтвердите доступ в окне Discord",
    err_calls_not_running: "Discord не запущен. Откройте его и включите ещё раз.",
    err_calls_rejected: "Доступ отклонён в Discord.",
    err_calls_failed: "Discord не дал доступ. Попробуйте ещё раз.",
    call_title: "Звонок в Discord",
    call_people: { one: "{n} человек", few: "{n} человека", many: "{n} человек", other: "{n} человека" },
    t3_mode: "Когда показывать T3 Code",
    t3_agents: "Работают агенты",
    t3_open: "Открыто окно",
    t3_agents_sub: "Пока на этом компьютере работают агенты или запущен другой ИИ-инструмент.",
    t3_open_sub: "Всё время, пока T3 Code открыт. Подходит, если агенты работают на сервере.",
    just_started: "Только что запустили",
    process: "Процесс: {name}",
    process_steam: "Определено через Steam",
    matched: "Совпало с правилом: {rule}",
    net_error: "Нет связи с сервером. Статус обновится, как только связь вернётся.",
    groups_off: "Показ в группах выключен в настройках бота.",
    autostart: "Запускать при входе в систему",
    start_minimized: "Запускать свёрнутым",
    start_minimized_sub: "Без окна, сразу в трей",
    close_hint: "Крестик сворачивает в трей. Выйти — через меню значка.",
    autostart_move: "Перенесите SpoTEEZ Presence в «Программы» и запустите оттуда — тогда автозапуск заработает.",
    unlink: "Отвязать компьютер",
    unlink_confirm: "Бот перестанет видеть игры с этого компьютера. Подключить снова можно в любой момент.",
    unlink_yes: "Отвязать",
    err_rejected: "Подключение отменено в Telegram.",
    err_expired: "Код истёк. Нажмите кнопку, чтобы получить новый.",
    err_network: "Нет связи с сервером. Проверьте интернет и попробуйте ещё раз.",
    err_rate_limited: "Слишком много попыток. Попробуйте через {s} с.",
    err_server: "Сервер ответил ошибкой. Попробуйте позже.",
    err_unlink: "Не получилось отвязать: нет связи с сервером.",
    sub_title: "Подпишитесь на канал",
    sub_text: "Бот показывает игры только подписчикам {channel}. Подпишитесь — статус включится сам.",
    sub_text_nameless: "Бот показывает игры только подписчикам канала SpoTEEZ. Подпишитесь — статус включится сам.",
    sub_channel_default: "Канал SpoTEEZ",
    sub_channel_sub: "Канал в Telegram",
    sub_waiting: "Проверяем раз в минуту",
    sub_checking: "Проверяем…",
    sub_open: "Открыть канал",
    sub_done: "Я подписался",
    sub_game: "«{game}» запущена — бот увидит её после подписки.",
    err_sub_required: "Подписка пока не найдена. Подпишитесь и нажмите ещё раз.",
    err_sub_failed: "Нет связи с сервером. Проверим снова через минуту.",
    no_tray: "Этот рабочий стол не показывает значки в трее. Программа работает и с закрытым окном — снова откройте её из меню приложений.",
    quit: "Выход",
    h: "ч",
    min: "мин",
  },
  en: {
    welcome_title: "Show friends what you're playing",
    welcome_text: "The app notices the game you launch and tells @SpoTEEZbot, so your chats show “playing …” next to your music.",
    step1: "Press the button — Telegram opens",
    step2: "Confirm this computer in the bot",
    step3: "Play — the app takes care of the rest",
    connect: "Connect with Telegram",
    docs: "How it works",
    pairing_title: "Confirm in Telegram",
    pairing_text: "We opened a chat with @SpoTEEZbot. Press “Connect” there and check that the code matches.",
    code: "Code",
    waiting: "Waiting for confirmation…",
    waiting_net: "Can't reach the server, retrying",
    reopen: "Open Telegram again",
    manual_link: "Telegram didn't open? Open this link yourself:",
    cancel: "Cancel",
    now: "Now",
    nothing: "Nothing running",
    nothing_sub: "Launch a game and it shows up here",
    nothing_sub_ai: "Launch a game or an AI tool",
    loading: "Loading the game list…",
    loading_sub: "This happens once",
    paused_title: "Paused",
    paused_sub: "The bot can't see what's running",
    pause_on: "Pause",
    pause_off: "Resume",
    playing_for: "Playing for {t}",
    vibing_for: "Vibe coding for {t}",
    settings: "Settings",
    back: "Back",
    group_show: "What to show",
    group_app: "App",
    primary_ai: "Main tool",
    primary_ai_text: "When several AI tools are running, the bot shows this one. While it is closed, the choice is automatic.",
    primary_auto: "Automatic",
    primary_auto_sub: "T3 Code if it is open, otherwise the last one started",
    update_auto: "Version {v} is out — it will install itself when you are not in a game.",
    update_manual: "Version {v} is out.",
    update_download: "Download",
    auto_updates: "Automatic updates",
    show_ai: "Show AI tools",
    show_ai_sub: "Chats will say “vibe coding in …”",
    show_calls: "Show Discord calls",
    show_calls_sub: "The bot only sees how many people are in it. Discord will ask about “StreamKit Overlay”.",
    calls_waiting: "Allow access in the Discord window",
    err_calls_not_running: "Discord isn't running. Open it and turn this on again.",
    err_calls_rejected: "Access was denied in Discord.",
    err_calls_failed: "Discord didn't give access. Try again.",
    call_title: "Discord call",
    call_people: { one: "{n} person", other: "{n} people" },
    t3_mode: "When to show T3 Code",
    t3_agents: "Agents working",
    t3_open: "Window open",
    t3_agents_sub: "While agents work on this computer or another AI tool is running.",
    t3_open_sub: "Whenever T3 Code is open. Use this if your agents run on a server.",
    just_started: "Just started",
    process: "Process: {name}",
    process_steam: "Reported by Steam",
    matched: "Matched rule: {rule}",
    net_error: "Can't reach the server. Your status updates once the connection is back.",
    groups_off: "Showing in groups is turned off in the bot settings.",
    autostart: "Start when I sign in",
    start_minimized: "Start minimized",
    start_minimized_sub: "No window, straight to the tray",
    close_hint: "Closing the window keeps the app in the tray. Quit from its menu.",
    autostart_move: "Move SpoTEEZ Presence to Applications and open it from there to turn on autostart.",
    unlink: "Disconnect this computer",
    unlink_confirm: "The bot will stop seeing games from this computer. You can connect again any time.",
    unlink_yes: "Disconnect",
    err_rejected: "Connection was cancelled in Telegram.",
    err_expired: "The code expired. Press the button to get a new one.",
    err_network: "Can't reach the server. Check your connection and try again.",
    err_rate_limited: "Too many attempts. Try again in {s} s.",
    err_server: "The server returned an error. Try again later.",
    err_unlink: "Couldn't disconnect: the server is unreachable.",
    sub_title: "Subscribe to the channel",
    sub_text: "The bot shows games only for subscribers of {channel}. Subscribe and your status turns on by itself.",
    sub_text_nameless: "The bot shows games only for subscribers of the SpoTEEZ channel. Subscribe and your status turns on by itself.",
    sub_channel_default: "SpoTEEZ channel",
    sub_channel_sub: "Telegram channel",
    sub_waiting: "Checking every minute",
    sub_checking: "Checking…",
    sub_open: "Open channel",
    sub_done: "I've subscribed",
    sub_game: "“{game}” is running — the bot will see it once you subscribe.",
    err_sub_required: "No subscription yet. Subscribe and press the button again.",
    err_sub_failed: "Can't reach the server. We'll check again in a minute.",
    no_tray: "This desktop doesn't show tray icons. The app keeps working with the window closed — open it again from the app menu.",
    quit: "Quit",
    h: "h",
    min: "min",
  },
};

const $ = (id) => document.getElementById(id);
let S = STRINGS.en;
let state = null;
let screen = "";
let gameKey = "";
let ticker = 0;
let lang = "";
let toolsKey = "";
let askingDiscord = false;

function t(key, vars) {
  let s = S[key] ?? key;
  for (const [k, v] of Object.entries(vars || {})) s = s.replace(`{${k}}`, () => v);
  return s;
}

function people(n) {
  const forms = S.call_people;
  return forms[new Intl.PluralRules(lang).select(n)].replace("{n}", n);
}

function applyLang(lang) {
  S = STRINGS[lang] || STRINGS.en;
  document.documentElement.lang = lang;
  for (const el of document.querySelectorAll("[data-i18n]")) el.textContent = t(el.dataset.i18n);
  for (const el of document.querySelectorAll("[data-i18n-label]")) el.setAttribute("aria-label", t(el.dataset.i18nLabel));
}

function elapsed(startedAt) {
  const mins = Math.floor((Date.now() / 1000 - startedAt) / 60);
  if (mins < 1) return null;
  const h = Math.floor(mins / 60);
  const m = mins % 60;
  if (h === 0) return `${m} ${S.min}`;
  return `${h} ${S.h} ${String(m).padStart(2, "0")} ${S.min}`;
}

function showScreen(name) {
  if (name === screen) return;
  screen = name;
  document.getElementById("app").dataset.screen = name;
  for (const el of document.querySelectorAll(".screen")) {
    const on = el.id === `screen-${name}`;
    el.hidden = !on;
    el.classList.toggle("enter", on);
  }
  showView("home");
}

function showView(name, focus) {
  $("screen-paired").dataset.view = name;
  $("screen-paired").scrollTop = 0;
  $("unlink").dataset.confirm = "false";
  $("unlink-error").hidden = true;
  if (!focus) return;
  // Иначе при возврате на главный экран анимации играли бы заново
  $("screen-paired").classList.remove("enter");
  $("now").classList.remove("swap");
  focus.focus({ focusVisible: false });
}

const AI_ICONS = new Set(["t3code", "claude-code", "codex", "gemini-cli", "opencode", "pi", "aider", "cursor",
  "windsurf", "antigravity", "kiro", "claude", "chatgpt"]);

function iconUrl(g) {
  const ai = g.id.startsWith("ai:") ? g.id.slice(3) : "";
  if (ai) return AI_ICONS.has(ai) ? `img/ai/${ai}.png` : null;
  return g.icon_hash
    ? `https://cdn.discordapp.com/app-icons/${encodeURIComponent(g.id)}/${encodeURIComponent(g.icon_hash)}.png?size=96`
    : null;
}

function setArt(icon, letter, g) {
  letter.textContent = g ? g.name.trim().charAt(0).toUpperCase() : "";
  const url = g && iconUrl(g);
  icon.hidden = !url;
  icon.onerror = () => { icon.hidden = true; };
  if (url) icon.src = url;
  else icon.removeAttribute("src");
}

function setTeez(name) {
  const src = `img/${name}.png`;
  if ($("teez").getAttribute("src") !== src) $("teez").src = src;
}

function setSource(id, g) {
  $(`${id}-source`).hidden = !g;
  if (!g) return;
  const { pid, path, rule } = g.source;
  $(`${id}-process`).textContent = path ? t("process", { name: path.split(/[\\/]/).pop() }) : t("process_steam");
  $(`${id}-path`).textContent = path && `${path} (PID ${pid})`;
  $(`${id}-rule`).textContent = t("matched", { rule });
}

function renderUnpaired(s) {
  const err = $("pair-error");
  if (s.pair_error) {
    err.textContent = t(`err_${s.pair_error}`, { s: s.retry_after ?? 30 });
    err.hidden = false;
  } else {
    err.hidden = true;
  }
}

function renderPairing(s) {
  const code = s.pairing.code;
  $("pair-code").textContent = code.length === 8 ? `${code.slice(0, 4)} ${code.slice(4)}` : code;
  $("pair-url").textContent = s.pairing.url.replace(/^https:\/\//, "");
  $("pair-status").textContent = s.pairing.net_error ? t("waiting_net") : t("waiting");
  document.querySelector(".waiting").classList.toggle("trouble", s.pairing.net_error);
  tickPairing();
}

function tickPairing() {
  if (!state || !state.pairing) return;
  const left = Math.max(0, Math.round((state.pairing.expires_at - Date.now()) / 1000));
  $("pair-countdown").textContent = `${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}`;
}

function renderSubscribe(s) {
  const sub = s.subscription;
  $("sub-text").textContent = sub.channel ? t("sub_text", { channel: sub.channel }) : t("sub_text_nameless");
  $("sub-channel").textContent = sub.channel || t("sub_channel_default");
  $("btn-channel").hidden = !sub.url;
  const game = $("sub-game");
  game.hidden = !s.game || s.paused || !$("sub-error").hidden;
  if (s.game) game.textContent = t("sub_game", { game: s.game.name });
  document.querySelector("#screen-subscribe .waiting").classList.toggle("trouble", s.net_error);
}

function renderPaired(s) {
  const u = s.user || { first_name: "", username: null };
  $("user-name").textContent = u.first_name;
  $("user-handle").textContent = u.username ? `@${u.username}` : "";
  $("avatar").textContent = (u.first_name || u.username || "?").trim().charAt(0).toUpperCase();

  const now = $("now");
  const g = s.game;
  const kind = s.paused ? "paused" : g || s.call ? "playing" : s.catalog_ready ? "idle" : "loading";
  const key = [kind, g, g && g.also].map((x) => (x && x.id ? `${x.id}:${x.started_at}` : x)).join("|");
  if (key !== gameKey) {
    if (gameKey) {
      now.classList.remove("swap");
      void now.offsetWidth;
      now.classList.add("swap");
    }
    gameKey = key;
    $("now-source").open = $("also-source").open = false;
    now.dataset.state = kind;
    setTeez(kind === "loading" ? "teez-think" : kind !== "playing" || !g ? "teez" : g.ai ? "teez-code" : "teez-game");
    const shown = kind === "playing" ? g : null;
    $("game-art").hidden = !shown;
    setArt($("game-icon"), $("game-letter"), shown);
    $("main-activity").hidden = kind === "playing" && !g;
    $("now-title").textContent = shown ? g.name : t(kind === "paused" ? "paused_title" : kind === "loading" ? "loading" : "nothing");
    const also = shown && g.also;
    $("also").hidden = !also;
    setArt($("also-icon"), $("also-letter"), also);
    $("also-title").textContent = also ? also.name : "";
  }
  setSource("now", kind === "playing" ? g : null);
  setSource("also", kind === "playing" && g ? g.also : null);
  $("call").hidden = kind !== "playing" || !s.call;
  if (s.call) $("call-sub").textContent = people(s.call);
  tickPaired();

  $("btn-pause").classList.toggle("resume", s.paused);
  $("pause-label").textContent = t(s.paused ? "pause_off" : "pause_on");
  $("net-error").hidden = !s.net_error;
  $("groups-off").hidden = s.show_in_groups;
  $("no-tray").hidden = s.tray_available !== false;
  $("tg-minimized").checked = s.start_minimized;
  $("tg-ai").checked = s.show_ai;
  if (!askingDiscord) $("tg-calls").checked = s.show_calls;
  $("calls-sub").textContent = t(askingDiscord ? "calls_waiting" : "show_calls_sub");
  for (const el of document.querySelectorAll("[data-ai-only]")) el.hidden = !s.show_ai;
  for (const r of document.querySelectorAll('input[name="t3-mode"]')) r.checked = r.value === s.ai_mode;
  $("t3-mode-sub").textContent = t(s.ai_mode === "open" ? "t3_open_sub" : "t3_agents_sub");
  renderTools(s);
  $("tg-updates").checked = s.updates_enabled !== false;
  const note = $("update-note");
  note.hidden = !s.update;
  if (s.update) {
    note.textContent = t(s.update.manual ? "update_manual" : "update_auto", { v: s.update.version });
    if (s.update.manual) {
      const a = document.createElement("a");
      a.href = "#";
      a.textContent = " " + t("update_download");
      a.addEventListener("click", (e) => { e.preventDefault(); call("open_releases"); });
      note.append(a);
    }
  }
}

function renderTools(s) {
  const tools = s.ai_tools || [];
  const primary = tools.find((x) => x.id === s.primary_ai);
  $("primary-ai-name").textContent = primary ? primary.name : t("primary_auto");
  $("btn-primary-ai").parentElement.hidden = !s.show_ai || !tools.length;
  const key = lang + tools.map((x) => x.id).join();
  if (key !== toolsKey) {
    toolsKey = key;
    $("tools").replaceChildren(...[{ id: "", name: t("primary_auto"), sub: t("primary_auto_sub") }, ...tools].map(toolRow));
  }
  for (const r of document.querySelectorAll('input[name="primary-ai"]')) r.checked = r.value === (primary ? primary.id : "");
}

function toolRow(tool) {
  const row = document.createElement("label");
  row.className = "tool";
  const radio = document.createElement("input");
  radio.type = "radio";
  radio.name = "primary-ai";
  radio.value = tool.id;
  radio.addEventListener("change", () => call("set_primary_ai", { id: tool.id || null }));
  const art = document.createElement("span");
  art.className = "game-art tool-art";
  art.setAttribute("aria-hidden", "true");
  const icon = document.createElement("img");
  icon.alt = "";
  const letter = document.createElement("span");
  art.append(icon, letter);
  if (tool.id) setArt(icon, letter, tool);
  else icon.src = "teez.svg";
  const text = document.createElement("span");
  text.className = "row-text";
  const name = document.createElement("span");
  name.textContent = tool.name;
  text.append(name);
  if (tool.sub) {
    const sub = document.createElement("span");
    sub.className = "row-sub";
    sub.textContent = tool.sub;
    text.append(sub);
  }
  row.append(radio, art, text);
  row.insertAdjacentHTML("beforeend", '<svg class="icon check" viewBox="0 0 24 24" aria-hidden="true"><path d="m5 12.5 4.5 4.5L19 7.5"/></svg>');
  return row;
}

function activityText(g) {
  const e = elapsed(g.started_at);
  return e ? t(g.ai ? "vibing_for" : "playing_for", { t: e }) : t("just_started");
}

function tickPaired() {
  if (!state || screen !== "paired") return;
  const g = state.game;
  const sub = $("now-sub");
  if (state.paused) sub.textContent = t("paused_sub");
  else if (g) sub.textContent = activityText(g);
  else sub.textContent = t(!state.catalog_ready ? "loading_sub" : state.show_ai ? "nothing_sub_ai" : "nothing_sub");
  if (g && g.also) $("also-sub").textContent = activityText(g.also);
}

function render(s) {
  state = s;
  if (lang !== s.lang) {
    lang = s.lang;
    applyLang(lang);
  }
  for (const el of document.querySelectorAll(".version")) el.textContent = `v${s.version}`;
  const noTray = s.tray_available === false;
  for (const el of document.querySelectorAll("[data-quit], [data-quit-only]")) el.hidden = !noTray;
  const name = s.phase === "paired" && s.subscription ? "subscribe" : s.phase;
  if (name !== "subscribe") $("sub-error").hidden = true;
  showScreen(name);
  if (s.phase === "unpaired") renderUnpaired(s);
  else if (s.phase === "pairing") renderPairing(s);
  else if (name === "subscribe") renderSubscribe(s);
  else renderPaired(s);

  clearInterval(ticker);
  if (s.phase === "pairing") ticker = setInterval(tickPairing, 1000);
  else if (s.phase === "paired" && s.game) ticker = setInterval(tickPaired, 15000);
}

function goBack() {
  const view = $("screen-paired").dataset.view;
  if (view === "primary") showView("settings", $("btn-primary-ai"));
  else if (view === "settings") showView("home", $("btn-settings"));
}

async function busy(button, fn) {
  if (button.disabled) return;
  button.disabled = true;
  button.classList.add("busy");
  try {
    await fn();
  } finally {
    button.disabled = false;
    button.classList.remove("busy");
  }
}

function bind() {
  $("btn-pair").addEventListener("click", (e) => busy(e.currentTarget, () => call("start_pairing")));
  $("btn-reopen").addEventListener("click", () => call("open_pair_link"));
  $("btn-cancel").addEventListener("click", () => call("cancel_pairing"));
  for (const el of document.querySelectorAll("[data-docs]")) el.addEventListener("click", () => call("open_docs"));
  for (const el of document.querySelectorAll("[data-quit]")) el.addEventListener("click", () => call("quit"));

  $("btn-channel").addEventListener("click", () => call("open_channel"));
  $("btn-subscribed").addEventListener("click", (e) =>
    busy(e.currentTarget, async () => {
      const status = $("sub-status");
      const err = $("sub-error");
      err.hidden = true;
      status.textContent = t("sub_checking");
      let result = "failed";
      try {
        result = await call("check_subscription");
      } catch {}
      status.textContent = t("sub_waiting");
      if (result !== "subscribed" && screen === "subscribe") {
        err.textContent = t(result === "required" ? "err_sub_required" : "err_sub_failed");
        err.hidden = false;
        $("sub-game").hidden = true;
      }
    }),
  );

  $("btn-pause").addEventListener("click", () => call("set_paused", { paused: !state.paused }));
  $("btn-settings").addEventListener("click", () => showView("settings", document.querySelector('[data-back="home"]')));
  $("btn-primary-ai").addEventListener("click", () => showView("primary", document.querySelector('[data-back="settings"]')));
  for (const el of document.querySelectorAll("[data-back]")) el.addEventListener("click", goBack);
  $("tg-updates").addEventListener("change", (e) => call("set_updates_enabled", { enabled: e.target.checked }));
  $("tg-ai").addEventListener("change", (e) => call("set_show_ai", { show: e.currentTarget.checked }));
  $("tg-calls").addEventListener("change", async (e) => {
    const box = e.currentTarget;
    const err = $("calls-error");
    err.hidden = true;
    box.disabled = true;
    askingDiscord = box.checked;
    render(state);
    try {
      await call("set_show_calls", { show: box.checked });
    } catch (code) {
      err.textContent = t(`err_calls_${["not_running", "rejected"].includes(code) ? code : "failed"}`);
      err.hidden = false;
    } finally {
      askingDiscord = false;
      box.disabled = false;
      render(state);
    }
  });
  for (const r of document.querySelectorAll('input[name="t3-mode"]'))
    r.addEventListener("change", (e) => call("set_ai_mode", { mode: e.currentTarget.value }));
  $("tg-minimized").addEventListener("change", (e) =>
    call("set_start_minimized", { minimized: e.currentTarget.checked }));
  $("tg-autostart").addEventListener("change", async (e) => {
    const box = e.currentTarget;
    box.disabled = true;
    try {
      box.checked = await call("set_autostart", { enabled: box.checked });
      $("row-minimized").hidden = !box.checked;
      $("autostart-move").hidden = true;
    } catch (err) {
      box.checked = !box.checked;
      $("autostart-move").hidden = !String(err).includes("move_to_applications");
    } finally {
      box.disabled = false;
    }
  });

  $("btn-unlink").addEventListener("click", () => {
    $("unlink").dataset.confirm = "true";
    $("unlink-error").hidden = true;
  });
  $("btn-unlink-no").addEventListener("click", () => { $("unlink").dataset.confirm = "false"; });
  $("btn-unlink-yes").addEventListener("click", (e) =>
    busy(e.currentTarget, async () => {
      try {
        await call("unlink");
      } catch {
        $("unlink-error").textContent = t("err_unlink");
        $("unlink-error").hidden = false;
      }
    }),
  );

  document.addEventListener("keydown", (e) => {
    if (e.key !== "Escape" || screen !== "paired") return;
    if ($("unlink").dataset.confirm === "true") $("unlink").dataset.confirm = "false";
    else goBack();
  });
  document.addEventListener("contextmenu", (e) => e.preventDefault());
}

async function main() {
  bind();
  await listen("state", (e) => render(e.payload));
  render(await call("get_state"));
  $("tg-autostart").checked = await call("get_autostart");
  $("row-minimized").hidden = !$("tg-autostart").checked;
  requestAnimationFrame(() => invoke("window_ready"));
}

main();
