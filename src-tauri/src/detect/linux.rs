//! Linux: sysinfo читает /proc. Игры под Wine/Proton распознаются в `catalog` по `.exe` в аргументах.
//!
//! sysinfo читает путь и аргументы процесса один раз, а Wine меняет их на ходу: процесс, пойманный
//! между `fork` и `exec` (или до того, как Wine переписал argv), остался бы с чужой командной строкой.
//! Поэтому у Wine-процессов (их единицы) путь и аргументы перечитываются при каждом опросе, а у
//! остальных — первую минуту жизни (`env … wine game.exe`, `start.sh` → `exec ./game`).
//!
//! Steam: основной путь — `SteamLaunch AppId=N` в аргументах `reaper` (catalog). Фолбэк —
//! `RunningAppID` из `registry.vdf`, файл перечитывается только при смене mtime/размера.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::catalog::{is_wine_process as is_wine, Proc};

/// Сколько секунд после запуска процесс может сменить себя через `exec`.
const YOUNG_SECS: u64 = 60;

/// Detector в программе один, поэтому состояние модуля — статическое.
static STATE: Mutex<State> = Mutex::new(State::new());

struct State {
    /// Wine-процессы и молодые процессы: путь и аргументы перечитываются при каждом опросе.
    reread: Vec<Pid>,
    steam: SteamRegistry,
}

impl State {
    const fn new() -> Self {
        State {
            reread: Vec::new(),
            steam: SteamRegistry::new(),
        }
    }
}

pub(super) fn processes(sys: &mut System) -> Vec<Proc> {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    super::refresh(sys);
    if !st.reread.is_empty() {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&st.reread),
            false,
            ProcessRefreshKind::nothing()
                .without_tasks()
                .with_exe(UpdateKind::Always)
                .with_cmd(UpdateKind::Always),
        );
    }
    let mut procs = super::collect(sys);
    let now = now_secs();
    st.reread = procs
        .iter()
        .filter(|p| is_wine(p) || p.start_time + YOUNG_SECS >= now)
        .map(|p| Pid::from_u32(p.pid))
        .collect();
    if let Some(p) = st.steam.running_game(&procs, now) {
        procs.push(p);
    }
    procs
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ---- Steam: registry.vdf --------------------------------------------------------------------

fn registry_paths() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    vec![
        home.join(".steam/registry.vdf"),
        home.join(".local/share/Steam/registry.vdf"),
        home.join(".var/app/com.valvesoftware.Steam/.steam/registry.vdf"),
    ]
}

#[derive(Clone, PartialEq)]
struct FileStamp {
    mtime: SystemTime,
    len: u64,
}

struct RegistryFile {
    path: PathBuf,
    stamp: Option<FileStamp>,
    app: Option<String>,
}

struct SteamRegistry {
    files: Vec<RegistryFile>,
    /// AppId и unix-время, когда программа впервые увидела его в `RunningAppID`.
    seen: Option<(String, u64)>,
}

impl SteamRegistry {
    const fn new() -> Self {
        SteamRegistry {
            files: Vec::new(),
            seen: None,
        }
    }

    /// `RunningAppID` самого свежего `registry.vdf`; файл читается, только если изменился.
    fn running_app(&mut self) -> Option<String> {
        if self.files.is_empty() {
            self.files = registry_paths()
                .into_iter()
                .map(|path| RegistryFile { path, stamp: None, app: None })
                .collect();
        }
        let mut best: Option<(SystemTime, &str)> = None;
        for f in &mut self.files {
            let stamp = std::fs::metadata(&f.path).ok().map(|m| FileStamp {
                mtime: m.modified().unwrap_or(UNIX_EPOCH),
                len: m.len(),
            });
            if stamp != f.stamp {
                f.app = stamp
                    .as_ref()
                    .filter(|s| s.len <= 1 << 20)
                    .and_then(|_| std::fs::read(&f.path).ok())
                    .and_then(|b| running_app_id(&String::from_utf8_lossy(&b)));
                f.stamp = stamp;
            }
            if let (Some(app), Some(stamp)) = (f.app.as_deref(), f.stamp.as_ref()) {
                if best.is_none_or(|(t, _)| stamp.mtime > t) {
                    best = Some((stamp.mtime, app));
                }
            }
        }
        best.map(|(_, app)| app.to_string())
    }

    /// Игра Steam по `RunningAppID`, если Steam запущен и `reaper` с тем же AppId не найден
    /// (у него точное время запуска). Время запуска — когда AppId впервые появился в файле.
    fn running_game(&mut self, procs: &[Proc], now: u64) -> Option<Proc> {
        let steam = procs.iter().find(|p| is_steam_client(p));
        let app = steam.and_then(|_| self.running_app());
        let Some(app) = app else {
            self.seen = None;
            return None;
        };
        let first_seen = match &self.seen {
            Some((id, t)) if *id == app => *t,
            _ => {
                self.seen = Some((app.clone(), now));
                now
            }
        };
        if procs.iter().any(|p| launched_by_steam(p, &app)) {
            return None;
        }
        Some(Proc {
            pid: steam.map_or(0, |p| p.pid),
            name: "steam".into(),
            exe: None,
            cmd: Vec::new(),
            start_time: first_seen,
            steam_app: Some(app),
            ppid: None,
        })
    }
}

/// Клиент Steam: `comm` = `steam` (в том числе во Flatpak, где путь к файлу из песочницы).
fn is_steam_client(p: &Proc) -> bool {
    p.name == "steam" || p.exe.as_deref().is_some_and(|e| e.ends_with("/ubuntu12_32/steam"))
}

fn launched_by_steam(p: &Proc, app: &str) -> bool {
    p.cmd.iter().any(|a| a == "SteamLaunch")
        && p.cmd.iter().any(|a| a.strip_prefix("AppId=") == Some(app))
}

/// `Registry/HKCU/Software/Valve/Steam/RunningAppID` из текстового VDF (KeyValues); `0` — ничего.
pub(crate) fn running_app_id(text: &str) -> Option<String> {
    const PATH: [&str; 5] = ["registry", "hkcu", "software", "valve", "steam"];
    let mut tokens = Tokens { s: text.as_bytes(), i: 0 };
    let mut stack: Vec<String> = Vec::new();
    let mut key: Option<String> = None;
    while let Some(t) = tokens.next() {
        match t {
            Token::Open => stack.push(key.take()?.to_ascii_lowercase()),
            Token::Close => {
                stack.pop()?;
                key = None;
            }
            Token::Str(s) => match key.take() {
                None => key = Some(s),
                Some(k) => {
                    if k.eq_ignore_ascii_case("RunningAppID") && stack.iter().map(String::as_str).eq(PATH) {
                        let v = s.trim();
                        let ok = !v.is_empty() && v != "0" && v.bytes().all(|b| b.is_ascii_digit());
                        return ok.then(|| v.to_string());
                    }
                }
            },
            Token::Cond => {}
        }
    }
    None
}

enum Token {
    Open,
    Close,
    Str(String),
    /// `[$WIN32]` — условие после значения, на разбор не влияет.
    Cond,
}

struct Tokens<'a> {
    s: &'a [u8],
    i: usize,
}

impl Tokens<'_> {
    fn next(&mut self) -> Option<Token> {
        loop {
            while self.s.get(self.i).is_some_and(|b| b.is_ascii_whitespace()) {
                self.i += 1;
            }
            if self.s[self.i..].starts_with(b"//") {
                while self.s.get(self.i).is_some_and(|b| *b != b'\n') {
                    self.i += 1;
                }
                continue;
            }
            break;
        }
        let b = *self.s.get(self.i)?;
        self.i += 1;
        match b {
            b'{' => Some(Token::Open),
            b'}' => Some(Token::Close),
            b'[' => {
                while self.s.get(self.i).is_some_and(|b| *b != b']') {
                    self.i += 1;
                }
                self.i += 1;
                Some(Token::Cond)
            }
            b'"' => {
                let mut out = Vec::new();
                while let Some(&c) = self.s.get(self.i) {
                    self.i += 1;
                    match c {
                        b'"' => return Some(Token::Str(String::from_utf8_lossy(&out).into_owned())),
                        b'\\' => {
                            let e = *self.s.get(self.i)?;
                            self.i += 1;
                            out.push(match e {
                                b'n' => b'\n',
                                b't' => b'\t',
                                e => e,
                            });
                        }
                        c => out.push(c),
                    }
                }
                None
            }
            _ => {
                let start = self.i - 1;
                while self
                    .s
                    .get(self.i)
                    .is_some_and(|b| !b.is_ascii_whitespace() && !matches!(b, b'{' | b'}' | b'"'))
                {
                    self.i += 1;
                }
                Some(Token::Str(String::from_utf8_lossy(&self.s[start..self.i]).into_owned()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRY: &str = r#""Registry"
{
	"HKLM"
	{
		"Software"
		{
			"Valve"
			{
				"Steam"
				{
					"SteamPID"		"21172"
					"RunningAppID"		"440"
				}
			}
		}
	}
	"HKCU"
	{
		"Software"
		{
			"Valve"
			{
				"Steam"
				{
					"SourceModInstallPath"		"/home/u/.local/share/Steam/steamapps\\sourcemods"
					"language"		"english"
					"Apps"
					{
						"730"
						{
							"RunningAppID"		"999"
							"Running"		"1"
						}
					}
					"RunningAppID"		"1145360"
					"AutoLoginUser"		"u"
				}
			}
		}
	}
}
"#;

    #[test]
    fn vdf_running_app_id_from_hkcu_only() {
        assert_eq!(running_app_id(REGISTRY).as_deref(), Some("1145360"));
    }

    #[test]
    fn vdf_zero_missing_and_garbage() {
        assert_eq!(running_app_id(&REGISTRY.replace("\"1145360\"", "\"0\"")), None);
        assert_eq!(running_app_id(&REGISTRY.replace("\"RunningAppID\"\t\t\"1145360\"", "")), None);
        assert_eq!(running_app_id(&REGISTRY.replace("\"1145360\"", "\"12ab\"")), None);
        assert_eq!(running_app_id(""), None);
        assert_eq!(running_app_id("}}}{{"), None);
        assert_eq!(running_app_id("\"Registry\" { \"HKCU\" { \"Software\""), None);
        assert_eq!(running_app_id("\"unterminated"), None);
        assert_eq!(running_app_id("\"a\" \"b\\"), None);
    }

    #[test]
    fn vdf_case_comments_unquoted_and_conditions() {
        let text = "// Steam registry\nregistry\n{\n hkcu { software { valve { steam {\n \
                    \"Esc\" \"a \\\"quoted\\\" {brace}\" // comment }\n \
                    \"Cond\" \"x\" [$LINUX]\n runningappid 730\n } } } }\n}\n";
        assert_eq!(running_app_id(text).as_deref(), Some("730"));
    }

    fn p(pid: u32, name: &str, exe: Option<&str>, cmd: &[&str]) -> Proc {
        Proc {
            pid,
            name: name.into(),
            exe: exe.map(Into::into),
            cmd: cmd.iter().map(|s| (*s).into()).collect(),
            start_time: 1,
            steam_app: None,
            ppid: None,
        }
    }

    fn registry_in(dir: &std::path::Path, app: &str) -> SteamRegistry {
        std::fs::write(dir.join("registry.vdf"), REGISTRY.replace("1145360", app)).unwrap();
        SteamRegistry {
            files: vec![RegistryFile { path: dir.join("registry.vdf"), stamp: None, app: None }],
            seen: None,
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("spz-steam-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn steam_registry_game_needs_running_client_and_keeps_first_seen() {
        let dir = tmp("first-seen");
        let mut reg = registry_in(&dir, "1145360");
        let steam = p(50, "steam", Some("/home/u/.local/share/Steam/ubuntu12_32/steam"), &["steam"]);
        assert!(reg.running_game(&[], 100).is_none(), "Steam is not running: stale RunningAppID");
        let g = reg.running_game(std::slice::from_ref(&steam), 200).unwrap();
        assert_eq!((g.pid, g.start_time, g.steam_app.as_deref()), (50, 200, Some("1145360")));
        let g = reg.running_game(std::slice::from_ref(&steam), 260).unwrap();
        assert_eq!(g.start_time, 200, "time of first sighting is kept");
        let reaper = p(60, "reaper", None, &["reaper", "SteamLaunch", "AppId=1145360", "--", "/g/Hades"]);
        assert!(reg.running_game(&[steam.clone(), reaper], 270).is_none(), "reaper has the exact start time");
        std::fs::write(dir.join("registry.vdf"), REGISTRY.replace("1145360", "0 ")).unwrap();
        assert!(reg.running_game(std::slice::from_ref(&steam), 300).is_none(), "re-read after the file changed");
        std::fs::write(dir.join("registry.vdf"), REGISTRY.replace("1145360", "730")).unwrap();
        assert_eq!(reg.running_game(&[steam], 400).unwrap().start_time, 400);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn steam_registry_is_not_reread_while_unchanged() {
        let dir = tmp("mtime");
        let mut reg = registry_in(&dir, "730");
        let steam = p(50, "steam", None, &[]);
        assert!(reg.running_game(std::slice::from_ref(&steam), 1).is_some());
        // Подменяем закэшированное значение: если файл не перечитывается, оно и вернётся.
        reg.files[0].app = Some("42".into());
        assert_eq!(reg.running_game(&[steam], 2).unwrap().steam_app.as_deref(), Some("42"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wine_processes() {
        assert!(is_wine(&p(1, "wine64-preload", Some("/opt/proton/files/bin/wine64-preloader"), &[])));
        assert!(is_wine(&p(2, "PetitPlanet.exe", Some("/x/wine/i386-unix/wine64-preloader"), &[r"Z:\g\PetitPlanet.exe"])));
        assert!(is_wine(&p(3, "steam.exe", None, &[r"c:\windows\system32\steam.exe", "/g/Game.exe"])));
        assert!(is_wine(&p(4, "wine", Some("/usr/bin/wine"), &["wine", "game.exe"])));
        assert!(!is_wine(&p(5, "wineserver", Some("/usr/bin/wineserver"), &["wineserver"])));
        assert!(!is_wine(&p(6, "python3", Some("/usr/bin/python3.14"), &["python3", "/p/proton", "run", "/g/a.exe"])));
        assert!(!is_wine(&p(7, "bash", Some("/usr/bin/bash"), &["bash"])));
    }

    /// Живой замер опроса (нужен доступ к /proc хоста):
    /// `cargo test --release scan_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn scan_cost() {
        let rounds = 200;
        let mut sys = System::new().unwrap();
        super::super::refresh(&mut sys);
        let t = std::time::Instant::now();
        for _ in 0..rounds {
            super::super::refresh(&mut sys);
            std::hint::black_box(super::super::collect(&sys));
        }
        let base = t.elapsed() / rounds;
        let mut sys = System::new().unwrap();
        processes(&mut sys);
        let t = std::time::Instant::now();
        let mut n = 0;
        for _ in 0..rounds {
            n = processes(&mut sys).len();
        }
        let with = t.elapsed() / rounds;
        let wine = STATE.lock().unwrap().reread.len();
        let mut sys = System::new().unwrap();
        let stat_only = ProcessRefreshKind::nothing().without_tasks();
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, stat_only);
        let t = std::time::Instant::now();
        for _ in 0..rounds {
            sys.refresh_processes_specifics(ProcessesToUpdate::All, true, stat_only);
        }
        let floor = t.elapsed() / rounds;
        println!(
            "{n} processes, {wine} re-read: OnlyIfNotSet {base:?}/scan, with wine re-read + registry {with:?}/scan, \
             stat only {floor:?}/scan"
        );
    }
}
