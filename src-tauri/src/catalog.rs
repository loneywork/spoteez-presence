//! Каталог игр: загрузка, кэш на диске и сопоставление процессов (PROTOCOL.md §3–4).

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::api::{Api, ApiError, GamesResponse};

pub const REFRESH_EVERY_SECS: u64 = 24 * 60 * 60;
const RETRY_FAILED_SECS: u64 = 30 * 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub version: String,
    pub games: Vec<Game>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Game {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub icon_hash: Option<String>,
    #[serde(default)]
    pub executables: Vec<Executable>,
    /// Steam AppId из `third_party_skus` Discord.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Executable {
    pub os: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    MacOs,
    Linux,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Linux
        }
    }

    pub fn api_name(self) -> &'static str {
        match self {
            Platform::Windows => "windows",
            Platform::MacOs => "macos",
            Platform::Linux => "linux",
        }
    }

    fn accepts(self, os: &str) -> bool {
        match self {
            Platform::Windows => os == "win32",
            // macOS: `win32` — игры в CrossOver/Wine/Whisky (их `.exe` ищется в аргументах Wine-процесса).
            Platform::MacOs => os == "darwin" || os == "win32",
            Platform::Linux => os == "linux" || os == "win32",
        }
    }

    /// Linux вдобавок берёт `darwin`-записи «точное имя + аргументы»: так описаны Java-игры
    /// (`>java` + `net.minecraft.client.main.Main`), которые на Linux запускаются тем же `java`.
    fn accepts_entry(self, e: &Executable) -> bool {
        self.accepts(&e.os)
            || (self == Platform::Linux
                && e.os == "darwin"
                && e.name.starts_with('>')
                && e.arguments.as_deref().is_some_and(|a| !a.trim().is_empty()))
    }
}

/// Процесс в том виде, в каком его отдаёт `detect`.
#[derive(Debug, Clone, Default)]
pub struct Proc {
    pub pid: u32,
    pub name: String,
    pub exe: Option<String>,
    pub cmd: Vec<String>,
    /// unix-время запуска, секунды
    pub start_time: u64,
    /// Steam AppId, если платформенный модуль знает, что процесс — игра Steam (напр. реестр `RunningAppID`).
    /// На всех ОС ещё разбирается `SteamLaunch AppId=N` в аргументах (`reaper` на Linux).
    pub steam_app: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GameInfo {
    pub id: String,
    pub name: String,
    pub icon_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected<'a> {
    pub game: &'a GameInfo,
    pub pid: u32,
    pub started_at: u64,
}

struct Rule {
    game: u32,
    path: Box<str>,
    arguments: Option<Box<str>>,
}

/// Индекс каталога под одну платформу: правила по последнему компоненту пути и по точному имени.
pub struct Matcher {
    platform: Platform,
    games: Vec<GameInfo>,
    by_basename: HashMap<Box<str>, Vec<Rule>>,
    by_exact_name: HashMap<Box<str>, Vec<Rule>>,
    by_steam: HashMap<Box<str>, u32>,
}

fn normalize(s: &str) -> String {
    s.to_lowercase().replace('\\', "/")
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl Matcher {
    pub fn new(catalog: &Catalog, platform: Platform) -> Self {
        let mut m = Matcher {
            platform,
            games: Vec::new(),
            by_basename: HashMap::new(),
            by_exact_name: HashMap::new(),
            by_steam: HashMap::new(),
        };
        for game in &catalog.games {
            let idx = m.games.len() as u32;
            let mut used = false;
            for exe in game.executables.iter().filter(|e| platform.accepts_entry(e)) {
                let name = normalize(exe.name.trim());
                let arguments = exe
                    .arguments
                    .as_deref()
                    .map(normalize)
                    .filter(|a| !a.is_empty())
                    .map(String::into_boxed_str);
                if let Some(exact) = name.strip_prefix('>') {
                    if exact.is_empty() {
                        continue;
                    }
                    m.by_exact_name.entry(exact.into()).or_default().push(Rule {
                        game: idx,
                        path: exact.into(),
                        arguments,
                    });
                } else {
                    let base = basename(&name);
                    if base.is_empty() {
                        continue;
                    }
                    m.by_basename.entry(base.into()).or_default().push(Rule {
                        game: idx,
                        path: name.as_str().into(),
                        arguments,
                    });
                }
                used = true;
            }
            if let Some(steam) = game.steam.as_deref().filter(|s| !s.is_empty()) {
                m.by_steam.entry(steam.into()).or_insert(idx);
                used = true;
            }
            if used {
                m.games.push(GameInfo {
                    id: game.id.clone(),
                    name: game.name.clone(),
                    icon_hash: game.icon_hash.clone().filter(|h| !h.is_empty()),
                });
            }
        }
        m.by_basename.shrink_to_fit();
        m.by_exact_name.shrink_to_fit();
        m.by_steam.shrink_to_fit();
        m.games.shrink_to_fit();
        m
    }

    pub fn len(&self) -> usize {
        self.games.len()
    }

    /// Игра, процесс которой запущен последним; свой процесс игнорируется.
    pub fn detect<'a>(&'a self, procs: &[Proc], self_pid: u32) -> Option<Detected<'a>> {
        let mut best: Option<(u64, u32, u32)> = None;
        for p in procs {
            if p.pid == self_pid {
                continue;
            }
            if let Some(game) = self.match_process(p) {
                let key = (p.start_time, p.pid, game);
                if best.is_none_or(|b| (key.0, key.1) > (b.0, b.1)) {
                    best = Some(key);
                }
            }
        }
        best.map(|(started_at, pid, game)| Detected {
            game: &self.games[game as usize],
            pid,
            started_at,
        })
    }

    fn match_process(&self, p: &Proc) -> Option<u32> {
        let steam = p.steam_app.as_deref().or_else(|| steam_launch_app_id(&p.cmd));
        if let Some(game) = steam.and_then(|id| self.by_steam.get(id)) {
            return Some(*game);
        }
        let cand = Candidates::of(p, self.platform);
        let mut cmdline: Option<String> = None;
        let mut args_ok = |rule: &Rule| match &rule.arguments {
            None => true,
            Some(a) => cmdline
                .get_or_insert_with(|| normalize(&p.cmd.join(" ")))
                .contains(&**a),
        };
        for name in &cand.names {
            if let Some(rules) = self.by_exact_name.get(name.as_str()) {
                if let Some(r) = rules.iter().find(|r| args_ok(r)) {
                    return Some(r.game);
                }
            }
        }
        for path in &cand.paths {
            let Some(rules) = self.by_basename.get(basename(path)) else {
                continue;
            };
            for r in rules {
                if path_matches(path, &r.path) && args_ok(r) {
                    return Some(r.game);
                }
            }
        }
        None
    }
}

/// `…/reaper SteamLaunch AppId=730 -- …`: так Steam запускает каждую игру (нативную и через Proton).
fn steam_launch_app_id(cmd: &[String]) -> Option<&str> {
    let at = cmd.iter().position(|a| a == "SteamLaunch")?;
    cmd[at + 1..]
        .iter()
        .take_while(|a| *a != "--")
        .find_map(|a| a.strip_prefix("AppId="))
        .filter(|id| !id.is_empty() && id != &"0" && id.bytes().all(|b| b.is_ascii_digit()))
}

fn path_matches(path: &str, name: &str) -> bool {
    path == name
        || (path.len() > name.len()
            && path.ends_with(name)
            && path.as_bytes()[path.len() - name.len() - 1] == b'/')
}

/// Пути и имена, под которыми процесс сравнивается с каталогом.
struct Candidates {
    paths: Vec<String>,
    names: Vec<String>,
}

impl Candidates {
    fn of(p: &Proc, platform: Platform) -> Self {
        let mut c = Candidates {
            paths: Vec::with_capacity(2),
            names: Vec::with_capacity(2),
        };
        if let Some(exe) = p.exe.as_deref().filter(|e| !e.is_empty()) {
            c.add_path(normalize(exe));
        }
        if !p.name.is_empty() {
            c.add_name(normalize(&p.name));
        }
        if let Some(argv0) = p.cmd.first() {
            let a = normalize(argv0.trim_matches('"'));
            if a.contains('/') {
                c.add_path(a);
            }
        }
        match platform {
            // Wine/Proton: настоящий исполняемый файл — это `.exe` в аргументах. У прочих процессов
            // (`grep Game.exe`, редактор, оболочка) это просто текст — иначе они «запускались бы позже»
            // игры и подменяли её время запуска.
            Platform::Linux | Platform::MacOs if is_wine_process(p) => {
                for arg in &p.cmd {
                    for path in exe_paths_in(&normalize(arg)) {
                        c.add_path(path);
                    }
                }
            }
            // Каталог Discord для macOS указывает на бандл: `…/Game.app`.
            Platform::MacOs => {
                let exe = c.paths.first().cloned();
                if let Some(exe) = exe {
                    let mut from = 0;
                    while let Some(i) = exe[from..].find(".app/") {
                        let end = from + i + 4;
                        c.add_path(exe[..end].to_string());
                        from = end;
                    }
                }
            }
            Platform::Linux | Platform::Windows => {}
        }
        c
    }

    fn add_path(&mut self, path: String) {
        let name = basename(&path).to_string();
        if !self.paths.contains(&path) {
            self.paths.push(path);
        }
        self.add_name(name);
    }

    fn add_name(&mut self, name: String) {
        if !name.is_empty() && !self.names.contains(&name) {
            self.names.push(name);
        }
    }
}

fn has_exe_suffix(s: &str) -> bool {
    let s = s.trim_end_matches(['"', '\'']);
    s.len() > 4 && s.is_char_boundary(s.len() - 4) && s[s.len() - 4..].eq_ignore_ascii_case(".exe")
}

/// Процесс Wine/Proton (Linux): исполняемый файл `wine*`/`wine*-preloader` или Windows-имя `*.exe`
/// (так Wine переименовывает свои процессы). `wineserver` — не игра.
pub(crate) fn is_wine_process(p: &Proc) -> bool {
    let exe = p.exe.as_deref().map(|e| e.rsplit('/').next().unwrap_or(e)).unwrap_or("");
    (exe.starts_with("wine") && !exe.starts_with("wineserver"))
        || has_exe_suffix(&p.name)
        || p.cmd.first().is_some_and(|a| has_exe_suffix(a))
}

/// Все `….exe` в аргументе, в том числе в кавычках и внутри целой командной строки.
fn exe_paths_in(arg: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = arg.as_bytes();
    let mut from = 0;
    let mut prev_end = 0;
    while let Some(i) = arg[from..].find(".exe") {
        let end = from + i + 4;
        let boundary = matches!(bytes.get(end), None | Some(b' ') | Some(b'"') | Some(b'\''));
        if boundary {
            let start = arg[..end].rfind('"').map_or(0, |q| q + 1).max(prev_end);
            let path = arg[start..end].trim_start_matches([' ', '"', '\'']);
            if path.len() > 4 {
                out.push(path.to_string());
            }
            prev_end = end;
        }
        from = end;
    }
    out
}

/// Сжатие `applications/detectable` в формат §3.
pub fn compress_discord(bytes: &[u8], version: String) -> Result<Catalog, serde_json::Error> {
    #[derive(Deserialize)]
    struct DApp {
        id: String,
        name: String,
        #[serde(default)]
        icon_hash: Option<String>,
        #[serde(default)]
        executables: Option<Vec<DExe>>,
        #[serde(default)]
        third_party_skus: Option<Vec<DSku>>,
    }
    #[derive(Deserialize)]
    struct DSku {
        #[serde(default)]
        distributor: Option<String>,
        #[serde(default)]
        id: Option<String>,
    }
    #[derive(Deserialize)]
    struct DExe {
        #[serde(default)]
        os: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        arguments: Option<String>,
        #[serde(default)]
        is_launcher: bool,
    }
    let apps: Vec<DApp> = serde_json::from_slice(bytes)?;
    let games = apps
        .into_iter()
        .filter_map(|a| {
            let executables: Vec<Executable> = a
                .executables
                .unwrap_or_default()
                .into_iter()
                .filter(|e| !e.is_launcher)
                .filter_map(|e| {
                    Some(Executable {
                        os: e.os?,
                        name: e.name.filter(|n| !n.is_empty())?,
                        arguments: e.arguments.filter(|a| !a.is_empty()),
                    })
                })
                .collect();
            let steam = a
                .third_party_skus
                .unwrap_or_default()
                .into_iter()
                .find(|s| s.distributor.as_deref() == Some("steam"))
                .and_then(|s| s.id)
                .filter(|id| !id.is_empty());
            (!executables.is_empty() || steam.is_some()).then_some(Game {
                id: a.id,
                name: a.name,
                icon_hash: a.icon_hash,
                executables,
                steam,
            })
        })
        .collect();
    Ok(Catalog { version, games })
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Meta {
    etag: Option<String>,
    fetched_at: u64,
    source: String,
}

/// Кэш каталога в каталоге кэша приложения: `games.json` + `games.meta.json`.
pub struct CatalogStore {
    dir: PathBuf,
    last_attempt: u64,
}

pub enum Refresh {
    NotModified,
    Updated(Catalog),
}

impl CatalogStore {
    pub fn new(dir: PathBuf) -> Self {
        CatalogStore {
            dir,
            last_attempt: 0,
        }
    }

    fn data_path(&self) -> PathBuf {
        self.dir.join("games.json")
    }

    fn meta_path(&self) -> PathBuf {
        self.dir.join("games.meta.json")
    }

    fn meta(&self) -> Meta {
        fs::read(self.meta_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn load_cached(&self) -> Option<Catalog> {
        let bytes = fs::read(self.data_path()).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Пора ли обновлять: раз в сутки, после неудачи — не чаще раза в 30 минут.
    pub fn is_due(&self, have_catalog: bool) -> bool {
        let now = now_secs();
        let fresh = now.saturating_sub(self.meta().fetched_at) < REFRESH_EVERY_SECS;
        if have_catalog && fresh {
            return false;
        }
        now.saturating_sub(self.last_attempt) >= RETRY_FAILED_SECS
    }

    /// Наш эндпоинт с ETag; если он недоступен или 404 — каталог Discord, сжатый на клиенте.
    pub async fn refresh(&mut self, api: &Api, have_catalog: bool) -> Result<Refresh, String> {
        self.last_attempt = now_secs();
        let meta = self.meta();
        let etag = if have_catalog { meta.etag.clone() } else { None };
        let primary = match api.games(etag.as_deref()).await {
            Ok(GamesResponse::NotModified) => {
                self.save_meta(&Meta {
                    fetched_at: now_secs(),
                    ..meta
                });
                return Ok(Refresh::NotModified);
            }
            Ok(GamesResponse::Fresh { body, etag }) => match serde_json::from_slice::<Catalog>(&body)
            {
                Ok(c) => {
                    self.save(&c, etag, "spoteez");
                    return Ok(Refresh::Updated(c));
                }
                Err(e) => format!("bad catalog: {e}"),
            },
            Err(ApiError::Status(code, _)) => format!("catalog http {code}"),
            Err(e) => e.to_string(),
        };
        let body = api
            .discord_detectable()
            .await
            .map_err(|e| format!("{primary}; discord: {e}"))?;
        let version = format!("discord-{}", now_secs());
        let catalog = compress_discord(&body, version).map_err(|e| format!("discord json: {e}"))?;
        drop(body);
        self.save(&catalog, None, "discord");
        Ok(Refresh::Updated(catalog))
    }

    fn save(&self, catalog: &Catalog, etag: Option<String>, source: &str) {
        if fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        if let Ok(bytes) = serde_json::to_vec(catalog) {
            let tmp = self.dir.join("games.json.tmp");
            if fs::write(&tmp, bytes).is_ok() {
                let _ = fs::rename(&tmp, self.data_path());
            }
        }
        self.save_meta(&Meta {
            etag,
            fetched_at: now_secs(),
            source: source.into(),
        });
    }

    fn save_meta(&self, meta: &Meta) {
        let _ = fs::create_dir_all(&self.dir);
        if let Ok(bytes) = serde_json::to_vec(meta) {
            let _ = fs::write(self.meta_path(), bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(id: &str, exes: &[(&str, &str, Option<&str>)]) -> Game {
        Game {
            id: id.into(),
            name: format!("Game {id}"),
            icon_hash: Some(format!("hash{id}")),
            executables: exes
                .iter()
                .map(|(os, name, args)| Executable {
                    os: (*os).into(),
                    name: (*name).into(),
                    arguments: args.map(Into::into),
                })
                .collect(),
            steam: None,
        }
    }

    fn catalog() -> Catalog {
        Catalog {
            version: "test".into(),
            games: vec![
                game("cs2", &[("win32", "win64/cs2.exe", None), ("linux", "linuxsteamrt64/cs2", None)]),
                game(
                    "mc",
                    &[("win32", ">javaw.exe", Some("net.minecraft.client.main.Main")), ("linux", ">java", Some("net.minecraft.client.main.Main"))],
                ),
                game("gmod", &[("win32", "garrysmod/hl2.exe", Some("-game garrysmod"))]),
                game("tf2", &[("win32", "hl2.exe", Some("-game tf"))]),
                game("factorio", &[("linux", "factorio", None)]),
                game("wow", &[("darwin", "_retail_/world of warcraft.app", None)]),
                game("mac-only", &[("darwin", ">hl2_osx", None)]),
            ],
        }
    }

    fn proc(pid: u32, name: &str, exe: Option<&str>, cmd: &[&str], start: u64) -> Proc {
        Proc {
            pid,
            name: name.into(),
            exe: exe.map(Into::into),
            cmd: cmd.iter().map(|s| (*s).into()).collect(),
            start_time: start,
            steam_app: None,
        }
    }

    #[test]
    fn steam_app_id_from_reaper_and_from_platform() {
        let mut cat = catalog();
        cat.games.push(Game { steam: Some("1145360".into()), ..game("hades", &[]) });
        cat.games[0].steam = Some("730".into());
        let m = Matcher::new(&cat, Platform::Linux);
        let reaper = proc(
            20,
            "reaper",
            Some("/home/u/.local/share/Steam/ubuntu12_32/reaper"),
            &["/home/u/.local/share/Steam/ubuntu12_32/reaper", "SteamLaunch", "AppId=1145360", "--", "/x/Hades"],
            7,
        );
        assert_eq!(detect_id(&m, &[reaper]).as_deref(), Some("hades"));
        let not_launch = proc(21, "sh", None, &["sh", "-c", "echo", "--", "SteamLaunch", "--", "AppId=730"], 8);
        assert_eq!(detect_id(&m, &[not_launch]), None);
        let mut from_registry = proc(22, "steam.exe", Some(r"C:\Steam\steam.exe"), &[], 9);
        from_registry.steam_app = Some("730".into());
        assert_eq!(detect_id(&Matcher::new(&cat, Platform::Windows), &[from_registry]).as_deref(), Some("cs2"));
    }

    #[test]
    fn compress_keeps_steam_only_games() {
        let raw = br#"[
            {"id":"1","name":"Hades","icon_hash":"h","executables":[],"third_party_skus":[{"distributor":"epic","id":"x"},{"distributor":"steam","id":"1145360"}]},
            {"id":"2","name":"Nothing","executables":[]},
            {"id":"3","name":"Exe","executables":[{"os":"win32","name":"a.exe","is_launcher":false}]}
        ]"#;
        let cat = compress_discord(raw, "v".into()).unwrap();
        let got: Vec<_> = cat.games.iter().map(|g| (g.id.as_str(), g.steam.as_deref())).collect();
        assert_eq!(got, vec![("1", Some("1145360")), ("3", None)]);
    }

    fn detect_id(m: &Matcher, procs: &[Proc]) -> Option<String> {
        m.detect(procs, 1).map(|d| d.game.id.clone())
    }

    #[test]
    fn path_suffix_on_windows() {
        let m = Matcher::new(&catalog(), Platform::Windows);
        let p = proc(10, "cs2.exe", Some(r"C:\Steam\steamapps\common\Counter-Strike Global Offensive\game\bin\Win64\cs2.exe"), &[], 5);
        assert_eq!(detect_id(&m, &[p]).as_deref(), Some("cs2"));
    }

    #[test]
    fn suffix_must_be_whole_component() {
        let m = Matcher::new(&catalog(), Platform::Windows);
        let p = proc(10, "xcs2.exe", Some(r"C:\Games\notwin64\cs2.exe"), &[], 5);
        assert_eq!(detect_id(&m, &[p]), None);
        let p = proc(11, "cs2.exe", Some(r"C:\cs2.exe"), &[], 5);
        assert_eq!(detect_id(&m, &[p]), None);
    }

    #[test]
    fn exact_name_with_arguments() {
        let m = Matcher::new(&catalog(), Platform::Windows);
        let with = proc(10, "javaw.exe", Some(r"C:\Java\bin\javaw.exe"), &["javaw.exe", "-Xmx2G", "net.minecraft.client.main.Main"], 5);
        let without = proc(11, "javaw.exe", Some(r"C:\Java\bin\javaw.exe"), &["javaw.exe", "-jar", "idea.jar"], 6);
        assert_eq!(detect_id(&m, std::slice::from_ref(&with)).as_deref(), Some("mc"));
        assert_eq!(detect_id(&m, &[without]), None);
        let renamed = proc(12, "Javaw.EXE", None, &["javaw", "net.minecraft.client.main.Main"], 5);
        assert_eq!(detect_id(&m, &[renamed]).as_deref(), Some("mc"));
    }

    #[test]
    fn exact_name_is_not_suffix() {
        let m = Matcher::new(&catalog(), Platform::Windows);
        let p = proc(10, "notjavaw.exe", Some(r"C:\x\notjavaw.exe"), &["net.minecraft.client.main.Main"], 5);
        assert_eq!(detect_id(&m, &[p]), None);
    }

    #[test]
    fn arguments_pick_between_games_with_same_exe() {
        let m = Matcher::new(&catalog(), Platform::Windows);
        let tf = proc(10, "hl2.exe", Some(r"D:\Steam\common\Team Fortress 2\hl2.exe"), &["hl2.exe", "-steam", "-game", "tf"], 5);
        assert_eq!(detect_id(&m, &[tf]).as_deref(), Some("tf2"));
        let bare = proc(10, "hl2.exe", Some(r"D:\Steam\common\Team Fortress 2\hl2.exe"), &["hl2.exe"], 5);
        assert_eq!(detect_id(&m, &[bare]), None);
        let gm_wrong_dir = proc(11, "hl2.exe", Some(r"D:\Steam\common\GMod\hl2.exe"), &["hl2.exe", "-game", "garrysmod"], 5);
        assert_eq!(detect_id(&m, &[gm_wrong_dir]), None, "path has no garrysmod/ component");
        let gm = proc(11, "hl2.exe", Some(r"D:\Steam\common\GarrysMod\garrysmod\hl2.exe"), &["hl2.exe", "-GAME", "GarrysMod"], 5);
        assert_eq!(detect_id(&m, &[gm]).as_deref(), Some("gmod"));
    }

    #[test]
    fn linux_native_and_platform_filter() {
        let m = Matcher::new(&catalog(), Platform::Linux);
        let p = proc(10, "factorio", Some("/home/u/.local/share/Steam/steamapps/common/Factorio/bin/x64/factorio"), &[], 5);
        assert_eq!(detect_id(&m, &[p]).as_deref(), Some("factorio"));
        let mac = proc(11, "hl2_osx", Some("/x/hl2_osx"), &[], 5);
        assert_eq!(detect_id(&m, &[mac]), None);
        let w = Matcher::new(&catalog(), Platform::Windows);
        let p = proc(12, "factorio", Some("/opt/factorio/bin/x64/factorio"), &[], 5);
        assert_eq!(detect_id(&w, &[p]), None, "linux entries are not used on windows");
    }

    #[test]
    fn linux_truncated_comm_uses_exe_basename() {
        let mut c = catalog();
        c.games.push(game("long", &[("linux", ">averylongprocessname", None)]));
        let m = Matcher::new(&c, Platform::Linux);
        let p = proc(10, "averylongproces", Some("/opt/g/averylongprocessname"), &[], 5);
        assert_eq!(detect_id(&m, &[p]).as_deref(), Some("long"));
    }

    #[test]
    fn linux_uses_darwin_exact_name_with_arguments() {
        let mut c = catalog();
        c.games.push(game("mc-mac", &[("darwin", ">java", Some("net.minecraft.client.main.Main"))]));
        c.games.push(game("mac-noargs", &[("darwin", ">java", None)]));
        let m = Matcher::new(&c, Platform::Linux);
        let java = proc(10, "java", Some("/usr/lib/jvm/java-21/bin/java"), &["java", "-cp", "x.jar", "net.minecraft.client.main.Main"], 5);
        assert!(detect_id(&m, &[java]).is_some_and(|id| id.starts_with("mc")));
        let ide = proc(11, "java", Some("/usr/lib/jvm/java-21/bin/java"), &["java", "-jar", "idea.jar"], 5);
        assert_eq!(detect_id(&m, &[ide]), None, "java without the game arguments is not a game");
        let mut only_mac = catalog();
        only_mac.games = vec![game("mc-mac", &[("darwin", ">java", Some("net.minecraft.client.main.Main"))])];
        let java = proc(12, "java", Some("/usr/bin/java"), &["java", "net.minecraft.client.main.Main"], 5);
        assert_eq!(detect_id(&Matcher::new(&only_mac, Platform::Linux), &[java]).as_deref(), Some("mc-mac"));
        assert_eq!(Matcher::new(&only_mac, Platform::Windows).len(), 0);
    }

    #[test]
    fn wine_and_proton_exe_in_arguments() {
        let m = Matcher::new(&catalog(), Platform::Linux);
        let wine = proc(10, "cs2.exe", Some("/usr/bin/wine64-preloader"), &[r"Z:\home\u\Games\CS\game\bin\win64\cs2.exe", "-novid"], 5);
        assert_eq!(detect_id(&m, &[wine]).as_deref(), Some("cs2"));
        let shim = proc(
            11,
            "steam.exe",
            Some("/opt/GE-Proton/files/lib/wine/x86_64-unix/wine-preloader"),
            &[r"c:\windows\system32\steam.exe", "/home/u/.steam/steam/steamapps/common/Counter-Strike Global Offensive/game/bin/win64/cs2.exe"],
            6,
        );
        assert_eq!(detect_id(&m, &[shim]).as_deref(), Some("cs2"));
        let proton = proc(
            14,
            "python3",
            Some("/usr/bin/python3.12"),
            &["python3", "/home/u/.steam/steam/steamapps/common/Proton 9.0/proton", "waitforexitandrun", "/home/u/.steam/steam/steamapps/common/Counter-Strike Global Offensive/game/bin/win64/cs2.exe"],
            6,
        );
        assert_eq!(detect_id(&m, &[proton]), None, "the Proton wrapper is not the game; its wine processes are");
        let grep = proc(15, "bash", Some("/usr/bin/bash"), &["bash", "-c", r"pgrep -af 'win64\cs2.exe'"], 99);
        assert_eq!(detect_id(&m, &[grep]), None, "text in a shell command is not a running game");
        let quoted = proc(12, "wine", Some("/usr/bin/wine"), &[r#""C:\Program Files\Valve\win64\cs2.exe" -x"#], 7);
        assert_eq!(detect_id(&m, &[quoted]).as_deref(), Some("cs2"));
        let mc = proc(13, "javaw.exe", Some("/usr/bin/wine64-preloader"), &[r"C:\jre\bin\javaw.exe", "net.minecraft.client.main.Main"], 7);
        assert_eq!(detect_id(&m, &[mc]).as_deref(), Some("mc"));
    }

    #[test]
    fn exe_paths_are_not_read_on_windows_from_args() {
        let m = Matcher::new(&catalog(), Platform::Windows);
        let p = proc(10, "steam.exe", Some(r"C:\Steam\steam.exe"), &["steam.exe", r"C:\Steam\common\game\bin\win64\cs2.exe"], 5);
        assert_eq!(detect_id(&m, &[p]), None);
    }

    #[test]
    fn exe_paths_in_variants() {
        assert_eq!(exe_paths_in("c:/a b/game.exe"), vec!["c:/a b/game.exe"]);
        assert_eq!(exe_paths_in("\"c:/a b/game.exe\" -x"), vec!["c:/a b/game.exe"]);
        assert_eq!(exe_paths_in("c:/game.exec"), Vec::<String>::new());
        assert_eq!(exe_paths_in("a.exe b.exe"), vec!["a.exe", "b.exe"]);
    }

    #[test]
    fn macos_app_bundle() {
        let m = Matcher::new(&catalog(), Platform::MacOs);
        let p = proc(10, "World of Warcraft", Some("/Applications/World of Warcraft/_retail_/World of Warcraft.app/Contents/MacOS/World of Warcraft"), &[], 5);
        assert_eq!(detect_id(&m, &[p]).as_deref(), Some("wow"));
        let p = proc(11, "hl2_osx", Some("/Steam/hl2_osx"), &[], 5);
        assert_eq!(detect_id(&m, &[p]).as_deref(), Some("mac-only"));
    }

    #[test]
    fn latest_started_process_wins() {
        let m = Matcher::new(&catalog(), Platform::Linux);
        let older = proc(50, "factorio", Some("/opt/factorio/bin/x64/factorio"), &[], 100);
        let newer = proc(40, "cs2", Some("/s/game/bin/linuxsteamrt64/cs2"), &[], 200);
        let d = m.detect(&[older.clone(), newer.clone()], 1).unwrap();
        assert_eq!((d.game.id.as_str(), d.pid, d.started_at), ("cs2", 40, 200));
        let d = m.detect(&[newer, older], 1).unwrap();
        assert_eq!(d.game.id, "cs2");
    }

    #[test]
    fn own_process_is_ignored() {
        let m = Matcher::new(&catalog(), Platform::Linux);
        let me = proc(77, "factorio", Some("/opt/factorio"), &[], 100);
        assert!(m.detect(std::slice::from_ref(&me), 77).is_none());
        assert!(m.detect(&[me], 1).is_some());
    }

    #[test]
    fn games_without_platform_entries_are_dropped() {
        assert_eq!(Matcher::new(&catalog(), Platform::Windows).len(), 4);
        assert_eq!(Matcher::new(&catalog(), Platform::Linux).len(), 5);
        assert_eq!(Matcher::new(&catalog(), Platform::MacOs).len(), 6);
    }

    #[test]
    fn crossover_on_macos() {
        let m = Matcher::new(&catalog(), Platform::MacOs);
        let wine = proc(
            10,
            "cs2.exe",
            Some("/Applications/CrossOver.app/Contents/SharedSupport/CrossOver/lib/wine/x86_64-unix/wine-preloader"),
            &[r"C:\Program Files (x86)\Steam\steamapps\common\CS\game\bin\win64\cs2.exe"],
            5,
        );
        assert_eq!(detect_id(&m, &[wine]).as_deref(), Some("cs2"));
        let grep = proc(11, "zsh", Some("/bin/zsh"), &["zsh", "-c", r"pgrep 'win64\cs2.exe'"], 9);
        assert_eq!(detect_id(&m, &[grep]), None);
    }

    #[test]
    fn compress_discord_format() {
        let raw = br#"[
          {"id":"1","name":"A","icon_hash":"h1","aliases":[],"hook":true,
           "executables":[{"is_launcher":false,"name":"a.exe","os":"win32"},{"is_launcher":true,"name":"launcher.exe","os":"win32"}]},
          {"id":"2","name":"Launcher only","icon_hash":"h2","executables":[{"is_launcher":true,"name":"l.exe","os":"win32"}]},
          {"id":"3","name":"Empty","icon_hash":null,"executables":[]},
          {"id":"4","name":"Args","icon_hash":null,"executables":[{"is_launcher":false,"name":">x","os":"darwin","arguments":"-game x"}]}
        ]"#;
        let c = compress_discord(raw, "v".into()).unwrap();
        assert_eq!(c.games.len(), 2);
        assert_eq!(c.games[0].executables.len(), 1);
        assert_eq!(c.games[0].executables[0].name, "a.exe");
        assert_eq!(c.games[1].executables[0].arguments.as_deref(), Some("-game x"));
        let json = serde_json::to_string(&c).unwrap();
        assert!(!json.contains("is_launcher") && !json.contains("aliases"));
        let back: Catalog = serde_json::from_str(&json).unwrap();
        assert_eq!(back.games.len(), 2);
    }

    #[test]
    fn parses_protocol_example() {
        let raw = r#"{"version":"2026-12-14","games":[
          {"id":"1158877933042143272","name":"Counter-Strike 2","icon_hash":"558f5a26ecb3b17c3dea3d15c1df537a",
           "executables":[{"os":"win32","name":"win64/cs2.exe"}]},
          {"id":"9","name":"Minecraft","icon_hash":"x",
           "executables":[{"os":"win32","name":">javaw.exe","arguments":"net.minecraft.client.main.Main"}]}]}"#;
        let c: Catalog = serde_json::from_str(raw).unwrap();
        let m = Matcher::new(&c, Platform::Windows);
        let p = proc(3, "cs2.exe", Some(r"C:\S\game\bin\win64\cs2.exe"), &[], 1);
        let d = m.detect(&[p], 1).unwrap();
        assert_eq!(d.game.name, "Counter-Strike 2");
        assert_eq!(d.game.icon_hash.as_deref(), Some("558f5a26ecb3b17c3dea3d15c1df537a"));
    }

    /// Реальный каталог: `SPOTEEZ_DISCORD_JSON=/path/detectable.json cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn real_discord_catalog() {
        let path = std::env::var("SPOTEEZ_DISCORD_JSON").expect("SPOTEEZ_DISCORD_JSON");
        let raw = fs::read(path).unwrap();
        let t = std::time::Instant::now();
        let c = compress_discord(&raw, "real".into()).unwrap();
        let json = serde_json::to_vec(&c).unwrap();
        println!("games: {}, compressed json: {} KiB, {:?}", c.games.len(), json.len() / 1024, t.elapsed());
        for p in [Platform::Windows, Platform::Linux, Platform::MacOs] {
            println!("{p:?}: {} games", Matcher::new(&c, p).len());
        }
        let m = Matcher::new(&c, Platform::Linux);
        let procs: Vec<Proc> = (0..600)
            .map(|i| proc(i, "bash", Some("/usr/bin/bash"), &["bash", "-c", "x"], 1))
            .chain([proc(9999, "cs2.exe", Some("/usr/bin/wine64-preloader"), &[r"Z:\s\game\bin\win64\cs2.exe"], 5)])
            .collect();
        let t = std::time::Instant::now();
        let d = m.detect(&procs, 1).unwrap();
        println!("detect over {} procs: {:?} -> {}", procs.len(), t.elapsed(), d.game.name);
        assert_eq!(d.game.name, "Counter-Strike 2");
    }
}
