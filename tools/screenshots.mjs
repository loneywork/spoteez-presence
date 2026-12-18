// Скриншоты окна в headless-браузере с подменой Tauri API: node tools/screenshots.mjs
// По умолчанию Chromium из кэша Playwright; SCREENSHOT_ENGINE=webkit — WebKit (нужны его зависимости).
// Пишет docs/screenshots/{welcome,code,connected,subscribe}-{light,dark}.png (360×600, @2x).
// SCENES=subscribe,code — только эти сцены.
import { chromium, webkit } from "playwright-core";
import { fileURLToPath, pathToFileURL } from "node:url";
import path from "node:path";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const page_url = pathToFileURL(path.join(root, "ui/index.html")).href;
const lang = process.env.SPOTEEZ_LANG || "ru";

const base = {
  version: "0.1.0", lang, os: "linux", phase: "unpaired", pairing: null, pair_error: null, retry_after: null,
  user: null, game: null, paused: false, start_minimized: true, show_ai: true, net_error: false, catalog_ready: true, show_in_groups: true,
  subscription: null, tray_available: true,
};
const now = () => Math.floor(Date.now() / 1000);
const scenes = {
  welcome: { ...base },
  code: { ...base, phase: "pairing", pairing: { code: "K7M2Q9XA", url: "https://t.me/SpoTEEZbot?start=pc_K7M2Q9XA", expires_at: Date.now() + 564_000, net_error: false } },
  connected: {
    ...base, phase: "paired", user: { id: 1, first_name: "Вася", username: "vasya" },
    game: { id: "1158877933042143272", name: "Counter-Strike 2", icon_hash: "558f5a26ecb3b17c3dea3d15c1df537a", started_at: now() - 4320 },
  },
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
    await page.waitForTimeout(400);
    const file = path.join(root, "docs/screenshots", `${name}-${scheme}${lang === "ru" ? "" : "-" + lang}.png`);
    await page.screenshot({ path: file });
    console.log(file);
    await page.close();
  }
  await ctx.close();
}
await browser.close();
