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
    /// `ai` — ИИ-инструмент из списка сервера (`?ai=2`), иначе игра.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Среди ИИ-инструментов выигрывает больший (T3 Code — над агентами, которых он запускает).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Executable {
    pub os: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
    /// Имя родительского процесса (`t3` для `caffeinate`, который держит T3 Code).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Подстрока, которой не должно быть в пути процесса (`.app/`: `claude` из Claude.app — не Claude Code).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<String>,
    /// Правило работает только в этом режиме отслеживания ИИ (`open` — клиент T3 Code открыт).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// Как отслеживать T3 Code: пока работают его агенты (по умолчанию) или пока открыт клиент.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiMode {
    #[default]
    Agents,
    Open,
}

impl AiMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "agents" => Some(AiMode::Agents),
            "open" => Some(AiMode::Open),
            _ => None,
        }
    }
}

/// Настройки показа ИИ-инструментов.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiPrefs {
    pub mode: AiMode,
    /// `id` инструмента, который главнее остальных, пока он запущен; `None` — решает `rank`.
    pub primary: Option<String>,
}

/// Процессы, которые сами запускают ИИ-агентов: их дети — часть их работы, а не отдельный инструмент.
const AGENT_HOSTS: [&str; 2] = ["t3", "t3.exe"];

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
    pub ppid: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GameInfo {
    pub id: String,
    pub name: String,
    pub icon_hash: Option<String>,
    pub ai: bool,
    #[serde(skip)]
    rank: u8,
}

/// Процесс, по которому распознана игра. Только для окна и журнала, на сервер не уходит.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Source {
    /// `0` — игру назвал Steam, самого процесса мы не знаем.
    pub pid: u32,
    pub path: String,
    /// Сработавшее правило каталога.
    pub rule: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected<'a> {
    pub game: &'a GameInfo,
    pub source: Source,
    pub started_at: u64,
}

struct Rule {
    game: u32,
    path: Box<str>,
    arguments: Option<Box<str>>,
    parent: Option<Box<str>>,
    exclude: Option<Box<str>>,
    mode: Option<AiMode>,
}

impl Rule {
    fn source(&self, p: &Proc, matched: &str) -> Source {
        Source {
            pid: p.pid,
            path: original_case(p, matched),
            rule: match &self.arguments {
                Some(a) => format!("{} + {a}", self.path),
                None => self.path.to_string(),
            },
        }
    }
}

/// Совпавший путь в исходном регистре. Берётся только он: в остальных аргументах бывают токены.
fn original_case(p: &Proc, matched: &str) -> String {
    p.exe
        .iter()
        .chain(&p.cmd)
        .find_map(|s| {
            let lower = normalize(s);
            let at = lower.find(matched).filter(|_| lower.len() == s.len())?;
            s.get(at..at + matched.len())
        })
        .unwrap_or(matched)
        .to_string()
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

/// Программа из каталога Windows (службы, драйверы): `c:/windows/…`, `//?/c:/windows/…`,
/// `/device/harddiskvolume3/windows/…`. Путь уже нормализован.
fn in_windows_dir(path: &str) -> bool {
    let path = path.strip_prefix("//?/").unwrap_or(path);
    let rest = match path.strip_prefix("/device/") {
        Some(p) => p.split_once('/').map(|(_, rest)| rest),
        None => path.get(1..).and_then(|p| p.strip_prefix(":/")),
    };
    rest.is_some_and(|r| r.starts_with("windows/"))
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
                let opt = |v: &Option<String>| {
                    v.as_deref().map(normalize).filter(|a| !a.is_empty()).map(String::into_boxed_str)
                };
                let (arguments, parent, exclude) = (opt(&exe.arguments), opt(&exe.parent), opt(&exe.exclude));
                // Неизвестный режим — из будущей версии протокола, такое правило не наше.
                let mode = match exe.mode.as_deref() {
                    None => None,
                    Some(s) => match AiMode::parse(s) {
                        Some(mode) => Some(mode),
                        None => continue,
                    },
                };
                if let Some(exact) = name.strip_prefix('>') {
                    if exact.is_empty() {
                        continue;
                    }
                    m.by_exact_name.entry(exact.into()).or_default().push(Rule {
                        game: idx,
                        path: exact.into(),
                        arguments,
                        parent,
                        exclude,
                        mode,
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
                        parent,
                        exclude,
                        mode,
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
                    ai: game.kind.as_deref() == Some("ai"),
                    rank: game.rank.unwrap_or(0),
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

    /// ИИ-инструменты, которые бывают на этой ОС, — для выбора главного.
    pub fn ai_tools(&self) -> Vec<AiTool> {
        self.games.iter().filter(|g| g.ai).map(|g| AiTool { id: g.id.clone(), name: g.name.clone() }).collect()
    }

    #[cfg(test)]
    pub fn detect<'a>(&'a self, procs: &[Proc], self_pid: u32) -> Option<Detected<'a>> {
        self.detect_with(procs, self_pid, Some(AiMode::Agents))
    }

    /// Главное: игра, а если игры нет — ИИ-инструмент.
    #[cfg(test)]
    pub fn detect_with<'a>(&'a self, procs: &[Proc], self_pid: u32, ai_mode: Option<AiMode>) -> Option<Detected<'a>> {
        let prefs = ai_mode.map(|mode| AiPrefs { mode, primary: None });
        let (game, ai) = self.detect_both(procs, self_pid, prefs.as_ref());
        game.or(ai)
    }

    /// Игра и ИИ-инструмент по отдельности: в каждом классе — процесс, запущенный последним (среди ИИ —
    /// сначала больший `rank`). Время запуска — самый ранний процесс выбранного (у игры и редактора бывает
    /// много процессов). Свой процесс игнорируется. `ai: None` — ИИ-инструменты не показывать.
    /// Выбранный пользователем `primary` важнее любого `rank`.
    /// Открытый клиент T3 Code и в режиме `Agents` заменяет собой найденный инструмент меньшего `rank`.
    pub fn detect_both<'a>(
        &'a self,
        procs: &[Proc],
        self_pid: u32,
        ai: Option<&AiPrefs>,
    ) -> (Option<Detected<'a>>, Option<Detected<'a>>) {
        let parents: HashMap<u32, String> = procs
            .iter()
            .map(|p| {
                let exe = p.exe.as_deref().map(normalize);
                let name = exe.as_deref().map(basename).filter(|n| !n.is_empty()).map(str::to_string);
                (p.pid, name.unwrap_or_else(|| normalize(&p.name)))
            })
            .collect();
        let priority = |info: &GameInfo| {
            if info.ai && ai.is_some_and(|a| a.primary.as_ref() == Some(&info.id)) { u8::MAX } else { info.rank }
        };
        let mut best: [Option<(Key, Source)>; 2] = [None, None];
        let mut earliest: HashMap<u32, u64> = HashMap::new();
        let mut client: Option<u32> = None;
        for p in procs {
            if p.pid == self_pid {
                continue;
            }
            let parent = p.ppid.and_then(|pp| parents.get(&pp)).map(String::as_str);
            match self.match_process(p, parent, ai) {
                Some(Match::Running(game, source)) => {
                    let info = &self.games[game as usize];
                    let slot = &mut best[usize::from(info.ai)];
                    let key = (priority(info), p.start_time, p.pid, game);
                    if slot.as_ref().is_none_or(|b| key > b.0) {
                        *slot = Some((key, source));
                    }
                    let e = earliest.entry(game).or_insert(p.start_time);
                    *e = (*e).min(p.start_time);
                }
                Some(Match::ClientOpen(game)) => client = Some(game),
                None => {}
            }
        }
        let [game, ai] = best.map(|b| {
            b.map(|((.., game), source)| Detected {
                game: &self.games[game as usize],
                source,
                started_at: earliest[&game],
            })
        });
        let mut ai = ai;
        if let (Some(tool), Some(client)) = (ai.as_mut(), client) {
            let client = &self.games[client as usize];
            // Время — от инструмента: сам клиент может быть открыт сутками.
            if priority(client) > priority(tool.game) {
                tool.game = client;
            }
        }
        (game, ai)
    }

    fn match_process(&self, p: &Proc, parent: Option<&str>, ai: Option<&AiPrefs>) -> Option<Match> {
        let ai_mode = ai.map(|a| a.mode);
        let steam = p.steam_app.as_deref().or_else(|| steam_launch_app_id(&p.cmd));
        if let Some((id, game)) = steam.and_then(|id| Some((id, self.by_steam.get(id)?))) {
            let source = Source {
                pid: if p.steam_app.is_some() { 0 } else { p.pid },
                path: p.exe.clone().filter(|_| p.steam_app.is_none()).unwrap_or_default(),
                rule: format!("Steam AppId {id}"),
            };
            return Some(Match::Running(*game, source));
        }
        let cand = Candidates::of(p, self.platform);
        let mut cmdline: Option<String> = None;
        let mut client: Option<u32> = None;
        let exe = p.exe.as_deref().map(normalize).unwrap_or_default();
        let system = in_windows_dir(&exe);
        let mut ok = |rule: &Rule| {
            let info = &self.games[rule.game as usize];
            // `LMS.exe` из DriverStore — служба Intel, а не Last Man Standing.
            if system && !info.ai {
                return false;
            }
            // Дети T3 Code — его агенты; признак работы самого T3 (rank > 0) тоже его ребёнок.
            // Инструмент, выбранный главным, виден и внутри T3.
            let primary = ai.is_some_and(|a| a.primary.as_ref() == Some(&info.id));
            let hosted = !primary && info.rank == 0 && rule.parent.is_none() && parent.is_some_and(|n| AGENT_HOSTS.contains(&n));
            if info.ai && (ai_mode.is_none() || hosted) {
                return false;
            }
            if rule.parent.as_deref().is_some_and(|want| parent != Some(want)) {
                return false;
            }
            if rule.exclude.as_deref().is_some_and(|x| exe.contains(x)) {
                return false;
            }
            let arguments_match = match &rule.arguments {
                None => true,
                Some(a) => cmdline
                    .get_or_insert_with(|| normalize(&p.cmd.join(" ")))
                    .contains(&**a),
            };
            if arguments_match && rule.mode.is_some_and(|m| Some(m) != ai_mode) {
                if rule.mode == Some(AiMode::Open) {
                    client = Some(rule.game);
                }
                return false;
            }
            arguments_match
        };
        for name in &cand.names {
            if let Some(rules) = self.by_exact_name.get(name.as_str()) {
                if let Some(r) = rules.iter().find(|r| ok(r)) {
                    let path = cand.paths.iter().find(|p| basename(p) == name).unwrap_or(name);
                    return Some(Match::Running(r.game, r.source(p, path)));
                }
            }
        }
        for path in &cand.paths {
            let Some(rules) = self.by_basename.get(basename(path)) else {
                continue;
            };
            for r in rules {
                if path_matches(path, &r.path) && ok(r) {
                    return Some(Match::Running(r.game, r.source(p, path)));
                }
            }
        }
        client.map(Match::ClientOpen)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AiTool {
    pub id: String,
    pub name: String,
}

/// Порядок выбора: приоритет, время запуска, pid, индекс в `Matcher::games`.
type Key = (u8, u64, u32, u32);

/// Чем оказался процесс: индекс в `Matcher::games`.
enum Match {
    Running(u32, Source),
    /// Клиент T3 Code открыт, но выбран режим «работают агенты».
    ClientOpen(u32),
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
            } else if !a.is_empty() {
                // Нативный Claude Code — файл с именем версии, а запущен как `claude`.
                c.add_name(a);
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
                        parent: None,
                        exclude: None,
                        mode: None,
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
                kind: None,
                rank: None,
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
        // v3: каталог `?ai=2` (режимы T3 Code) — после обновления скачать заново, не дожидаясь суток.
        self.dir.join("games-v3.json")
    }

    fn meta_path(&self) -> PathBuf {
        self.dir.join("games-v3.meta.json")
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
                    parent: None,
                    exclude: None,
                    mode: None,
                })
                .collect(),
            steam: None,
            kind: None,
            rank: None,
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
            ppid: None,
        }
    }

    fn ai_catalog() -> Catalog {
        let exe = |os: &str, name: &str, args: Option<&str>, parent: Option<&str>, exclude: Option<&str>| Executable {
            os: os.into(),
            name: name.into(),
            arguments: args.map(Into::into),
            parent: parent.map(Into::into),
            exclude: exclude.map(Into::into),
            mode: None,
        };
        let open = |os: &str, name: &str| Executable { mode: Some("open".into()), ..exe(os, name, None, None, None) };
        let ai = |id: &str, rank: Option<u8>, exes: Vec<Executable>| Game {
            id: id.into(),
            name: id.into(),
            icon_hash: None,
            executables: exes,
            steam: None,
            kind: Some("ai".into()),
            rank,
        };
        let mut c = catalog();
        c.games.extend([
            ai("t3", Some(1), vec![
                exe("linux", ">systemd-inhibit", Some("--who=T3 Code"), None, None),
                exe("darwin", ">caffeinate", Some("-i -w"), Some("t3"), None),
                exe("win32", ">powershell.exe", Some("-Namespace T3 -PassThru"), None, None),
                open("linux", ">t3code"),
                open("darwin", "t3 code (beta).app"),
                open("win32", ">t3 code (beta).exe"),
                Executable { mode: Some("someday".into()), ..exe("win32", ">t3 code (dev).exe", None, None, None) },
            ]),
            ai("claude-code", None, vec![
                exe("linux", ">claude", None, None, None),
                exe("darwin", ">claude", None, None, Some(".app/")),
            ]),
            ai("claude", None, vec![exe("darwin", "claude.app", None, None, None)]),
            ai("pi", None, vec![exe("linux", ">pi", None, None, None)]),
            ai("cursor", None, vec![exe("linux", "cursor/cursor", None, None, None)]),
        ]);
        c
    }

    fn child(mut p: Proc, ppid: u32) -> Proc {
        p.ppid = Some(ppid);
        p
    }

    #[test]
    fn ai_tools() {
        let m = Matcher::new(&ai_catalog(), Platform::Linux);
        let t3 = proc(100, "t3", Some("/home/u/.t3/runtime/versions/1/t3"), &["/home/u/.t3/runtime/versions/1/t3", "serve"], 10);
        let agent = child(proc(101, "pi", Some("/usr/bin/node"), &["pi"], 20), 100);
        let inhibit = child(
            proc(102, "systemd-inhibit", Some("/usr/bin/systemd-inhibit"),
                 &["systemd-inhibit", "--what=idle:sleep", "--who=T3 Code", "--why=Agents are working", "tail"], 30),
            100,
        );
        assert_eq!(detect_id(&m, &[t3.clone(), agent.clone()]), None, "an idle T3 agent is not a separate tool");
        let d = m.detect(&[t3.clone(), agent.clone(), inhibit.clone()], 1).unwrap();
        assert_eq!((d.game.id.as_str(), d.game.ai, d.started_at), ("t3", true, 30));
        let own_pi = proc(103, "pi", Some("/usr/bin/node"), &["pi"], 40);
        assert_eq!(detect_id(&m, &[t3.clone(), inhibit.clone(), own_pi.clone()]).as_deref(), Some("t3"),
                   "T3 Code outranks agents in a terminal");
        assert_eq!(detect_id(&m, std::slice::from_ref(&own_pi)).as_deref(), Some("pi"));
        let game = proc(104, "factorio", Some("/games/factorio/bin/factorio"), &[], 5);
        let (g, ai) = m.detect_both(&[inhibit.clone(), own_pi.clone(), game.clone()], 1, Some(&AiPrefs::default()));
        assert_eq!((g.map(|d| d.game.id.as_str()), ai.map(|d| d.game.id.as_str())), (Some("factorio"), Some("t3")),
                   "a game and an AI tool at the same time");
        assert_eq!(detect_id(&m, &[inhibit.clone(), own_pi.clone(), game.clone()]).as_deref(), Some("factorio"),
                   "a game wins over AI tools even if it started earlier");
        assert_eq!(m.detect_with(&[t3.clone(), inhibit.clone(), own_pi.clone()], 1, None), None, "AI tools hidden");

        // Native Claude Code: the file is named after the version, the process was started as `claude`.
        let native = proc(105, "2.0.14", Some("/home/u/.local/share/claude/versions/2.0.14"), &["claude"], 50);
        assert_eq!(detect_id(&m, &[native]).as_deref(), Some("claude-code"));

        // Electron editors: many processes, the session starts with the first one.
        let editor: Vec<Proc> = (0..3)
            .map(|i| proc(200 + i, "cursor", Some("/usr/share/cursor/cursor"), &["/usr/share/cursor/cursor"], 60 + i as u64))
            .collect();
        let d = m.detect(&editor, 1).unwrap();
        assert_eq!((d.game.id.as_str(), d.started_at), ("cursor", 60));
    }

    #[test]
    fn ai_tools_on_macos_and_windows() {
        let mac = Matcher::new(&ai_catalog(), Platform::MacOs);
        let desktop = proc(2, "Claude", Some("/Applications/Claude.app/Contents/MacOS/Claude"), &[], 5);
        assert_eq!(detect_id(&mac, &[desktop]).as_deref(), Some("claude"), "Claude.app is not Claude Code");
        let t3 = proc(10, "t3", Some("/Users/u/.t3/runtime/versions/1/t3"), &["t3", "serve"], 1);
        let held = child(proc(11, "caffeinate", Some("/usr/bin/caffeinate"), &["caffeinate", "-i", "-w", "10"], 7), 10);
        assert_eq!(detect_id(&mac, &[t3.clone(), held.clone()]).as_deref(), Some("t3"));
        let other = child(proc(12, "caffeinate", Some("/usr/bin/caffeinate"), &["caffeinate", "-i", "-w", "99"], 8), 99);
        assert_eq!(detect_id(&mac, &[other]), None, "someone else's caffeinate");

        let win = Matcher::new(&ai_catalog(), Platform::Windows);
        let ps = proc(20, "powershell.exe", Some(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
                      &["powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
                        "$t = Add-Type -Name Power -Namespace T3 -PassThru -MemberDefinition '...'; Wait-Process -Id 5"], 9);
        assert_eq!(detect_id(&win, &[ps]).as_deref(), Some("t3"));
    }

    #[test]
    fn primary_ai_tool() {
        let m = Matcher::new(&ai_catalog(), Platform::Linux);
        let t3 = proc(100, "t3", Some("/home/u/.t3/runtime/versions/1/t3"), &["t3", "serve"], 10);
        let hosted = child(proc(101, "claude", Some("/usr/bin/claude"), &["claude"], 20), 100);
        let inhibit = child(proc(102, "systemd-inhibit", Some("/usr/bin/systemd-inhibit"),
                                 &["systemd-inhibit", "--who=T3 Code"], 30), 100);
        let client = proc(103, "t3code", Some("/opt/t3code"), &["t3code"], 5);
        let cursor = proc(104, "cursor", Some("/usr/share/cursor/cursor"), &[], 40);
        let pi = proc(105, "pi", Some("/usr/bin/node"), &["pi"], 50);
        let game = proc(106, "factorio", Some("/games/factorio/bin/factorio"), &[], 1);
        let id = |primary: &str, procs: &[Proc]| {
            let prefs = AiPrefs { mode: AiMode::Agents, primary: Some(primary.into()) };
            m.detect_both(procs, 1, Some(&prefs)).1.map(|d| d.game.id.clone())
        };
        let all = [t3, hosted, inhibit, client.clone(), cursor.clone(), pi.clone(), game.clone()];
        assert_eq!(id("cursor", &all).as_deref(), Some("cursor"), "the chosen tool wins over T3 Code");
        assert_eq!(id("claude-code", &all).as_deref(), Some("claude-code"), "even when T3 Code runs it");
        assert_eq!(id("t3", &all).as_deref(), Some("t3"));
        assert_eq!(id("cursor", &[client.clone(), pi.clone()]).as_deref(), Some("t3"), "not running: as automatic");
        assert_eq!(id("cursor", &[client, cursor.clone(), pi.clone()]).as_deref(), Some("cursor"));
        assert_eq!(id("cursor", &[cursor, pi.clone()]).as_deref(), Some("cursor"), "even if started earlier");
        assert_eq!(id("factorio", &[pi, game]).as_deref(), Some("pi"), "games are not affected");
        assert_eq!(m.ai_tools().iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["t3", "claude-code", "pi", "cursor"],
                   "only tools of this OS");
    }

    #[test]
    fn t3_open_mode() {
        let exe = r"C:\Users\u\AppData\Local\Programs\t3-code\T3 Code (Beta).exe";
        let client: Vec<Proc> = (0..2).map(|i| proc(30 + i, "T3 Code (Beta).exe", Some(exe), &[exe], 100 + i as u64)).collect();
        let win = Matcher::new(&ai_catalog(), Platform::Windows);
        let id = |mode| win.detect_with(&client, 1, mode).map(|d| (d.game.id.clone(), d.started_at));
        assert_eq!(id(Some(AiMode::Agents)), None, "an open client is not agents at work");
        assert_eq!(id(Some(AiMode::Open)), Some(("t3".into(), 100)));
        assert_eq!(id(None), None, "AI tools hidden");
        let dev = proc(40, "T3 Code (Dev).exe", Some(r"C:\t3\T3 Code (Dev).exe"), &[], 5);
        assert_eq!(detect_id(&win, std::slice::from_ref(&dev)), None, "unknown mode is ignored");
        assert_eq!(win.detect_with(&[dev], 1, Some(AiMode::Open)), None);

        let mac = Matcher::new(&ai_catalog(), Platform::MacOs);
        let helper = proc(50, "T3 Code (Beta) Helper",
            Some("/Applications/T3 Code (Beta).app/Contents/Frameworks/T3 Code (Beta) Helper.app/Contents/MacOS/T3 Code (Beta) Helper"), &[], 7);
        assert_eq!(mac.detect_with(&[helper], 1, Some(AiMode::Open)).map(|d| d.game.id.clone()).as_deref(), Some("t3"));

        let main = proc(51, "T3 Code (Beta)", Some("/Applications/T3 Code (Beta).app/Contents/MacOS/T3 Code (Beta)"), &[], 6);
        let claude = child(proc(52, "claude", Some("/Users/u/.local/bin/claude"), &["claude"], 90), 51);
        let desktop = proc(53, "Claude", Some("/Applications/Claude.app/Contents/MacOS/Claude"), &[], 95);
        let agents = |procs: &[Proc]| {
            mac.detect_with(procs, 1, Some(AiMode::Agents)).map(|d| (d.game.id.clone(), d.started_at))
        };
        assert_eq!(agents(std::slice::from_ref(&main)), None, "an open client alone is not agents at work");
        assert_eq!(agents(&[main.clone(), claude.clone()]), Some(("t3".into(), 90)), "T3 Code instead of its agent");
        assert_eq!(agents(&[desktop.clone(), claude.clone(), main.clone()]), Some(("t3".into(), 95)));
        assert_eq!(agents(&[desktop.clone(), claude]), Some(("claude".into(), 95)), "T3 Code is closed");
        assert_eq!(mac.detect_with(&[main, desktop], 1, None), None, "AI tools hidden");

        let linux = Matcher::new(&ai_catalog(), Platform::Linux);
        let appimage = proc(60, "t3code", Some("/tmp/.mount_T3-CodXXXX/t3code"), &["/tmp/.mount_T3-CodXXXX/t3code"], 8);
        let inhibit = proc(61, "systemd-inhibit", Some("/usr/bin/systemd-inhibit"), &["systemd-inhibit", "--who=T3 Code"], 9);
        assert_eq!(linux.detect_with(std::slice::from_ref(&appimage), 1, Some(AiMode::Open)).map(|d| d.started_at), Some(8));
        assert_eq!(linux.detect_with(&[appimage, inhibit.clone()], 1, Some(AiMode::Agents)).map(|d| d.started_at), Some(9));
        assert!(linux.detect_with(&[inhibit], 1, Some(AiMode::Open)).is_some(), "agents at work count when open too");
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
        assert_eq!((d.game.id.as_str(), d.source.pid, d.started_at), ("cs2", 40, 200));
        let d = m.detect(&[newer, older], 1).unwrap();
        assert_eq!(d.game.id, "cs2");
    }

    #[test]
    fn source_names_the_matched_process() {
        let mut cat = catalog();
        cat.games[0].steam = Some("730".into());
        let source = |platform, p: Proc| {
            let s = Matcher::new(&cat, platform).detect(&[p], 1).unwrap().source;
            (s.pid, s.path, s.rule)
        };
        let win = proc(10, "cs2.exe", Some(r"C:\Steam\Win64\cs2.exe"), &[], 5);
        assert_eq!(source(Platform::Windows, win), (10, r"C:\Steam\Win64\cs2.exe".into(), "win64/cs2.exe".into()));
        let wine = proc(11, "cs2.exe", Some("/usr/bin/wine64-preloader"), &[r"Z:\Games\Win64\cs2.exe", "-novid"], 5);
        assert_eq!(source(Platform::Linux, wine), (11, r"Z:\Games\Win64\cs2.exe".into(), "win64/cs2.exe".into()));
        let java = proc(12, "java", Some("/usr/lib/JVM/bin/java"),
                        &["java", "net.minecraft.client.main.Main", "--accessToken", "secret"], 5);
        assert_eq!(source(Platform::Linux, java),
                   (12, "/usr/lib/JVM/bin/java".into(), "java + net.minecraft.client.main.main".into()));
        let registry = Proc { steam_app: Some("730".into()), ..proc(13, "steam", None, &[], 5) };
        assert_eq!(source(Platform::Linux, registry), (0, String::new(), "Steam AppId 730".into()));
    }

    #[test]
    fn windows_system_programs_are_not_games() {
        let mut c = ai_catalog();
        c.games.push(game("lms", &[("win32", "lms.exe", None)]));
        let m = Matcher::new(&c, Platform::Windows);
        for path in [
            r"C:\Windows\System32\DriverStore\FileRepository\lms.inf_amd64_84c8651a9ebb25c9\LMS.exe",
            r"\\?\C:\Windows\System32\LMS.exe",
            r"\Device\HarddiskVolume3\Windows\System32\LMS.exe",
        ] {
            assert_eq!(detect_id(&m, &[proc(10, "LMS.exe", Some(path), &[], 5)]), None, "{path}");
        }
        for path in [r"D:\Games\Last Man Standing\LMS.exe", r"D:\Games\Windows\LMS.exe", r"\Device\HarddiskVolume3\Games\LMS.exe"] {
            assert_eq!(detect_id(&m, &[proc(10, "LMS.exe", Some(path), &[], 5)]).as_deref(), Some("lms"), "{path}");
        }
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
