// Скриншоты окна в headless-браузере с подменой Tauri API: node tools/screenshots.mjs
// По умолчанию Chromium из кэша Playwright; SCREENSHOT_ENGINE=webkit — WebKit (нужны его зависимости).
// Пишет docs/screenshots/{welcome,code,connected,ai,both,call,gamecall,idle,paused,settings,primary,subscribe}-{light,dark}.png (360×600, @2x).
// SCENES=subscribe,code — только эти сцены.
import { chromium, webkit } from "playwright-core";
import { fileURLToPath, pathToFileURL } from "node:url";
import path from "node:path";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const page_url = pathToFileURL(path.join(root, "ui/index.html")).href;
const lang = process.env.SPOTEEZ_LANG || "ru";

const tools = [["t3code", "T3 Code"], ["claude-code", "Claude Code"], ["codex", "Codex"], ["gemini-cli", "Gemini CLI"],
  ["opencode", "OpenCode"], ["pi", "Pi"], ["aider", "Aider"], ["cursor", "Cursor"], ["windsurf", "Windsurf"],
  ["antigravity", "Antigravity"], ["kiro", "Kiro"], ["claude", "Claude"], ["chatgpt", "ChatGPT"]]
  .map(([id, name]) => ({ id: `ai:${id}`, name }));
const base = {
  version: "0.4.0", lang, os: "linux", phase: "unpaired", pairing: null, pair_error: null, retry_after: null,
  user: null, game: null, call: null, show_calls: false, paused: false, start_minimized: true, show_ai: true, ai_mode: "agents", primary_ai: null, ai_tools: tools, updates_enabled: true, net_error: false, catalog_ready: true, show_in_groups: true,
  subscription: null, tray_available: true,
};
const now = () => Math.floor(Date.now() / 1000);
const paired = { ...base, phase: "paired", user: { id: 1, first_name: "Вася", username: "vasya" } };
const t3 = { id: "ai:t3code", name: "T3 Code", icon_hash: null, started_at: now() - 2400, ai: true,
  source: { pid: 5120, path: "/usr/bin/systemd-inhibit", rule: "systemd-inhibit + --who=t3 code" } };
const cs2 = { id: "1158877933042143272", name: "Counter-Strike 2", icon_hash: "558f5a26ecb3b17c3dea3d15c1df537a", started_at: now() - 4320,
  source: { pid: 48213, path: "/home/vasya/.local/share/Steam/steamapps/common/Counter-Strike Global Offensive/game/bin/linuxsteamrt64/cs2", rule: "linuxsteamrt64/cs2" } };
const scenes = {
  welcome: { ...base },
  code: { ...base, phase: "pairing", pairing: { code: "K7M2Q9XA", url: "https://t.me/SpoTEEZbot?start=pc_K7M2Q9XA", expires_at: Date.now() + 564_000, net_error: false } },
  connected: { ...paired, game: cs2 },
  ai: { ...paired, game: t3 },
  source: { ...paired, game: { ...cs2, also: t3 }, click: ["now-source summary"] },
  both: { ...paired, game: { ...cs2, also: t3 } },
  call: { ...paired, call: 4, show_calls: true },
  gamecall: { ...paired, game: cs2, call: 4, show_calls: true },
  idle: paired,
  paused: { ...paired, game: cs2, paused: true },
  settings: { ...paired, primary_ai: "ai:claude-code", click: ["btn-settings"] },
  primary: { ...paired, primary_ai: "ai:claude-code", click: ["btn-settings", "btn-primary-ai"] },
  subscribe: {
    ...base, phase: "paired", user: { id: 1, first_name: "Вася", username: "vasya" },
    game: { id: "1555078804370890823", name: "Petit Planet", icon_hash: "3576200fd1fef39953266829e23a9010", started_at: now() - 900 },
    subscription: { channel: "@spoteezy", url: "https://t.me/spoteezy" },
  },
};
const only = (process.env.SCENES || "").split(",").filter(Boolean);

function mock({ state, autostart }) {
  window.__TAURI__ = {
    core: { invoke: async (_, a) => (a?.cmd === "get_state" ? state : a?.cmd === "get_autostart" ? autostart : null) },
    event: { listen: async () => () => {} },
  };
}

const browser = await (process.env.SCREENSHOT_ENGINE === "webkit" ? webkit : chromium).launch();
for (const scheme of ["light", "dark"]) {
  const ctx = await browser.newContext({ viewport: { width: 360, height: 600 }, deviceScaleFactor: 2, colorScheme: scheme, reducedMotion: "reduce" });
  for (const [name, state] of Object.entries(scenes).filter(([n]) => !only.length || only.includes(n))) {
    const page = await ctx.newPage();
    await page.addInitScript(mock, { state, autostart: true });
    await page.goto(page_url);
    await page.waitForLoadState("networkidle");
    for (const id of state.click || []) await page.click(`#${id}`);
    await page.waitForTimeout(400);
    const file = path.join(process.env.OUT || path.join(root, "docs/screenshots"), `${name}-${scheme}${lang === "ru" ? "" : "-" + lang}.png`);
    await page.screenshot({ path: file });
    console.log(file);
    await page.close();
  }
  await ctx.close();
}
await browser.close();
