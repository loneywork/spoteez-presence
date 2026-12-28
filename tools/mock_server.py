#!/usr/bin/env python3
"""Мок сервера SpoTEEZ Presence по docs/PROTOCOL.md (только stdlib).

    python3 tools/mock_server.py [--port 8787] [--approve-after 4] [--games mini|proxy|404] [--require-subscription]
    SPOTEEZ_API_URL=http://127.0.0.1:8787 ./spoteez-presence

Привязка подтверждается сама через --approve-after секунд (или --reject — отклоняется).
Служебные ручки для тестов:
    GET  /_mock/state             — устройства, пульсы, текущие сессии (JSON)
    POST /_mock/revoke            — отозвать все токены (следующий запрос получит 401)
    POST /_mock/approve?code=X    — подтвердить привязку сразу
    POST /_mock/reject?code=X     — отклонить привязку
    POST /_mock/config            — поменять настройки на лету: {"approve_after": -1, "games": "404",
                                    "require_subscription": true, "channel": null, ...}
    POST /_mock/seed              — завести устройство с готовым токеном: {"token": "spd_…", "name": "host"}

--require-subscription: пульс получает 403 subscription_required (сессия закрывается, попытка
пишется в "rejected" в /_mock/state), /me отдаёт "subscribed": false.
"""

import argparse
import gzip
import hashlib
import json
import secrets
import sys
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

DISCORD = "https://discord.com/api/v9/applications/detectable"

MINI_CATALOG = {
    "version": "mock-2026-12-14",
    "games": [
        {"id": "1158877933042143272", "name": "Counter-Strike 2", "icon_hash": "558f5a26ecb3b17c3dea3d15c1df537a",
         "executables": [{"os": "win32", "name": "win64/cs2.exe"}, {"os": "linux", "name": "teez-cs2"}], "steam": "730"},
        {"id": "1402418342127472751", "name": "Hades", "icon_hash": "88f408a5a858b71d27091722deedb256",
         "executables": [], "steam": "1145360"},
        {"id": "356875988589740042", "name": "Dota 2", "icon_hash": "6b4b3fa4c83555d3008de69d33a60588",
         "executables": [{"os": "win32", "name": "dota2.exe"}, {"os": "linux", "name": "teez-dota2"}], "steam": "570"},
        {"id": "1402418491272986635", "name": "Minecraft", "icon_hash": "166fbad351ecdd02d11a3b464748f66b",
         "executables": [{"os": "win32", "name": ">javaw.exe", "arguments": "net.minecraft.client.main.Main"}]},
        {"id": "358422126602223616", "name": "Factorio", "icon_hash": "7624a1d91d9828ed2f2dc3510bbe09e6",
         "executables": [{"os": "win32", "name": "factorio.exe"}, {"os": "linux", "name": "factorio"}]},
        {"id": "363431029484027904", "name": "Hollow Knight", "icon_hash": "b7f2b032a4f5f84e9520dff2f3fe27bb",
         "executables": [{"os": "win32", "name": "hollow_knight.exe"}]},
    ],
}


def compress_discord(apps):
    games = []
    for a in apps:
        exes = [
            {k: v for k, v in (("os", e.get("os")), ("name", e.get("name")), ("arguments", e.get("arguments"))) if v}
            for e in a.get("executables") or []
            if not e.get("is_launcher") and e.get("os") and e.get("name")
        ]
        steam = next((s.get("id") for s in a.get("third_party_skus") or [] if s.get("distributor") == "steam"), None)
        if exes or steam:
            game = {"id": a["id"], "name": a["name"], "icon_hash": a.get("icon_hash"), "executables": exes}
            if steam:
                game["steam"] = steam
            games.append(game)
    return {"version": time.strftime("%Y-%m-%d"), "games": games}


class Mock:
    def __init__(self, args):
        self.args = args
        self.lock = threading.Lock()
        self.pairings = {}  # code -> dict
        self.tokens = {}  # token -> device id
        self.devices = {}  # id -> dict
        self.heartbeats = []
        self.rejected = []  # пульсы, отвергнутые из-за подписки
        self.sessions = {}  # device id -> {"game":..., "started_at":..., "last": ts}
        self.next_device = 1
        self.catalog_body = None
        self.catalog_etag = None

    def catalog(self):
        if self.catalog_body is None:
            if self.args.games == "proxy" and self.args.discord_json:
                with open(self.args.discord_json, encoding="utf-8") as f:
                    data = compress_discord(json.load(f))
            elif self.args.games == "proxy":
                log("downloading Discord catalog…")
                req = urllib.request.Request(DISCORD, headers={"User-Agent": "spoteez-mock"})
                with urllib.request.urlopen(req, timeout=120) as r:
                    data = compress_discord(json.load(r))
            else:
                data = MINI_CATALOG
            if self.args.catalog_os:
                keep = self.args.catalog_os
                data = {**data, "games": [{**g, "executables": [e for e in g["executables"] if e["os"] == keep]}
                                           for g in data["games"]]}
            self.catalog_body = json.dumps(data, ensure_ascii=False, separators=(",", ":")).encode()
            self.catalog_etag = '"%s"' % hashlib.sha1(self.catalog_body).hexdigest()[:16]
        return self.catalog_body, self.catalog_etag


def log(*a):
    print(time.strftime("%H:%M:%S"), *a, flush=True)


class Handler(BaseHTTPRequestHandler):
    server_version = "spoteez-mock/1"
    mock: Mock = None

    def log_message(self, fmt, *a):
        if self.mock.args.verbose:
            log(self.command, self.path, "->", a[1] if len(a) > 1 else "")

    def reply(self, status, body=None, headers=None):
        raw = b"" if body is None else (body if isinstance(body, bytes) else json.dumps(body, ensure_ascii=False).encode())
        self.send_response(status)
        if body is not None and "Content-Type" not in (headers or {}):
            self.send_header("Content-Type", "application/json; charset=utf-8")
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        if raw and self.command != "HEAD":
            self.wfile.write(raw)

    def body(self):
        n = int(self.headers.get("Content-Length") or 0)
        try:
            return json.loads(self.rfile.read(n) or b"{}")
        except json.JSONDecodeError:
            return None

    def device(self):
        auth = self.headers.get("Authorization", "")
        token = auth[7:] if auth.startswith("Bearer ") else ""
        with self.mock.lock:
            dev = self.mock.tokens.get(token)
        if dev is None:
            self.reply(401, {"error": "invalid_token"})
        return dev

    # --- маршруты -------------------------------------------------------------------------

    def do_GET(self):
        url = urlparse(self.path)
        m = self.mock
        if url.path == "/api/v1/presence/games":
            if m.args.games == "404":
                return self.reply(404, {"error": "not_found"})
            body, etag = m.catalog()
            if self.headers.get("If-None-Match") == etag:
                log("games: 304")
                return self.reply(304, headers={"ETag": etag})
            headers = {"ETag": etag, "Content-Type": "application/json; charset=utf-8"}
            if "gzip" in (self.headers.get("Accept-Encoding") or ""):
                body = gzip.compress(body)
                headers["Content-Encoding"] = "gzip"
            log(f"games: 200 ({len(body)} bytes)")
            return self.reply(200, body, headers)
        if url.path == "/api/v1/presence/me":
            dev = self.device()
            if dev is None:
                return
            d = m.devices[dev]
            return self.reply(200, {"user": d["user"], "device": {"id": dev, "name": d["name"], "os": d["os"]},
                                    "show_in_groups": not m.args.groups_off,
                                    "subscribed": not m.args.require_subscription})
        if url.path == "/_mock/state":
            with m.lock:
                return self.reply(200, {"devices": m.devices, "heartbeats": m.heartbeats, "sessions": m.sessions,
                                        "rejected": m.rejected,
                                        "pairings": {c: {k: v for k, v in p.items() if k != "secret"}
                                                     for c, p in m.pairings.items()}})
        self.reply(404, {"error": "not_found"})

    def do_DELETE(self):
        if urlparse(self.path).path != "/api/v1/presence/device":
            return self.reply(404, {"error": "not_found"})
        dev = self.device()
        if dev is None:
            return
        with self.mock.lock:
            self.mock.tokens = {t: d for t, d in self.mock.tokens.items() if d != dev}
            self.mock.sessions.pop(dev, None)
            self.mock.devices[dev]["unlinked"] = True
        log(f"device {dev}: unlinked")
        self.reply(204)

    def do_POST(self):
        url = urlparse(self.path)
        m = self.mock
        q = {k: v[0] for k, v in parse_qs(url.query).items()}
        if url.path == "/api/v1/presence/pair":
            b = self.body() or {}
            if b.get("os") not in ("windows", "macos", "linux") or not b.get("device_name"):
                return self.reply(400, {"error": "bad_request"})
            code = "".join(secrets.choice("ABCDEFGHJKLMNPQRSTUVWXYZ23456789") for _ in range(8))
            with m.lock:
                m.pairings[code] = {"secret": secrets.token_urlsafe(24), "created": time.time(), "status": "pending",
                                    "device_name": b["device_name"][:64], "os": b["os"],
                                    "app_version": b.get("app_version")}
                secret = m.pairings[code]["secret"]
            log(f"pair: {code} for {b['device_name']!r} ({b['os']}, v{b.get('app_version')})")
            if m.args.approve_after >= 0:
                threading.Timer(m.args.approve_after, self.decide, (code, "rejected" if m.args.reject else "approved")).start()
            return self.reply(200, {"code": code, "secret": secret, "url": f"https://t.me/SpoTEEZbot?start=pc_{code}",
                                    "expires_in": m.args.expires, "interval": 2})
        if url.path == "/api/v1/presence/pair/poll":
            b = self.body() or {}
            with m.lock:
                p = m.pairings.get(b.get("code"))
                if not p or p["secret"] != b.get("secret") or p["status"] in ("issued", "expired") \
                        or time.time() - p["created"] > m.args.expires:
                    return self.reply(410, {"error": "expired"})
                if p["status"] == "rejected":
                    return self.reply(403, {"error": "rejected"})
                if p["status"] == "pending":
                    return self.reply(202, {"status": "pending"})
                dev = m.next_device
                m.next_device += 1
                user = {"id": 1, "first_name": m.args.first_name, "username": m.args.username or None}
                m.devices[dev] = {"name": p["device_name"], "os": p["os"], "user": user}
                token = "spd_" + secrets.token_urlsafe(24)
                m.tokens[token] = dev
                p["status"] = "issued"
            log(f"pair: {b.get('code')} -> device {dev}")
            return self.reply(200, {"status": "approved", "token": token, "user": user})
        if url.path == "/api/v1/presence/heartbeat":
            dev = self.device()
            if dev is None:
                return
            b = self.body()
            if b is None or "game" not in b:
                return self.reply(400, {"error": "bad_request"})
            game = b.get("game")
            if m.args.require_subscription:
                with m.lock:
                    m.rejected.append({"t": round(time.time(), 1), "device": dev, "game": game,
                                       "started_at": b.get("started_at")})
                    m.sessions.pop(dev, None)
                log(f"heartbeat device {dev}: 403 subscription_required")
                return self.reply(403, {"error": "subscription_required", "channel": m.args.channel,
                                        "url": m.args.channel_url})
            with m.lock:
                m.heartbeats.append({"t": round(time.time(), 1), "device": dev, "game": game,
                                     "started_at": b.get("started_at"), "call": b.get("call")})
                if game:
                    m.sessions[dev] = {"game": game, "started_at": b.get("started_at"), "last": time.time()}
                else:
                    m.sessions.pop(dev, None)
            log(f"heartbeat device {dev}: " + (f"{game['name']} (id {game['id']}, started {b.get('started_at')})" if game else "null")
                + (f", call {b['call']}" if b.get("call") else ""))
            return self.reply(200, {"ok": True, "interval": m.args.interval})
        if url.path == "/_mock/revoke":
            with m.lock:
                m.tokens.clear()
            log("all tokens revoked")
            return self.reply(200, {"ok": True})
        if url.path == "/_mock/seed":
            b = self.body() or {}
            token = b.get("token") or "spd_" + secrets.token_urlsafe(24)
            with m.lock:
                dev = m.next_device
                m.next_device += 1
                user = {"id": 1, "first_name": m.args.first_name, "username": m.args.username or None}
                m.devices[dev] = {"name": b.get("name") or "seeded", "os": b.get("os") or "linux", "user": user}
                m.tokens[token] = dev
            log(f"seed: device {dev}")
            return self.reply(200, {"token": token, "device": dev, "user": user})
        if url.path == "/_mock/config":
            b = self.body() or {}
            for k, v in b.items():
                setattr(m.args, k, v)
            if "games" in b:
                m.catalog_body = None
            log(f"config: {b}")
            return self.reply(200, {"ok": True})
        if url.path in ("/_mock/approve", "/_mock/reject"):
            self.decide(q.get("code"), "approved" if url.path.endswith("approve") else "rejected")
            return self.reply(200, {"ok": True})
        self.reply(404, {"error": "not_found"})

    def decide(self, code, status):
        with self.mock.lock:
            p = self.mock.pairings.get(code)
            if p and p["status"] == "pending":
                p["status"] = status
                log(f"pair: {code} {status}")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8787)
    ap.add_argument("--approve-after", type=float, default=4, help="секунд до автоподтверждения; -1 — вручную")
    ap.add_argument("--reject", action="store_true", help="автоматически отклонять привязку")
    ap.add_argument("--expires", type=int, default=600)
    ap.add_argument("--interval", type=int, default=30, help="interval в ответе на пульс")
    ap.add_argument("--games", choices=("mini", "proxy", "404"), default="mini")
    ap.add_argument("--catalog-os", choices=("win32", "linux", "darwin"),
                    help="оставить в каталоге только записи этой ОС (e2e не видит чужие игры под Wine)")
    ap.add_argument("--discord-json", help="--games proxy: взять applications/detectable из файла, а не из сети")
    ap.add_argument("--first-name", default="Вася")
    ap.add_argument("--username", default="vasya")
    ap.add_argument("--groups-off", action="store_true")
    ap.add_argument("--require-subscription", action="store_true", help="пульс → 403 subscription_required")
    ap.add_argument("--channel", default="@spoteezy", help="channel в ответе 403 (пусто — null)")
    ap.add_argument("--channel-url", default="https://t.me/spoteezy")
    ap.add_argument("-v", "--verbose", action="store_true")
    args = ap.parse_args()
    args.channel = args.channel or None
    Handler.mock = Mock(args)
    srv = ThreadingHTTPServer((args.host, args.port), Handler)
    log(f"mock SpoTEEZ API on http://{args.host}:{args.port} (games={args.games})")
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass
    sys.exit(0)


if __name__ == "__main__":
    main()
