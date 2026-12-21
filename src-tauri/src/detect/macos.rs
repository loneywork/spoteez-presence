//! macOS: sysinfo (`KERN_PROCARGS2`, без прав на чужие процессы — `proc_pidpath` без аргументов,
//! процессы других пользователей не видны). Бандлы `…/Game.app/Contents/MacOS/…` сопоставляет `catalog`.
//! Steam: `RunningAppID` из `~/Library/Application Support/Steam/registry.vdf`, пока запущен `steam_osx`.

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use sysinfo::System;

use crate::catalog::Proc;

const STEAM_PROCESS: &str = "steam_osx";
const REGISTRY_PATH: [&str; 5] = ["registry", "hkcu", "software", "valve", "steam"];

static STEAM: Mutex<Option<Steam>> = Mutex::new(None);

pub(super) fn processes(sys: &mut System) -> Vec<Proc> {
    super::refresh(sys);
    let mut procs = super::collect(sys);
    let mut steam = STEAM.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = steam.get_or_insert_with(Steam::from_home).running_game(&procs) {
        procs.push(p);
    }
    procs
}

/// Игра, запущенная Steam, по `RunningAppID`. Файл перечитывается только при смене mtime.
struct Steam {
    registry: PathBuf,
    /// mtime файла и AppId из него
    cached: Option<(SystemTime, Option<String>)>,
    /// AppId и время, с которого он запущен
    current: Option<(String, u64)>,
}

impl Steam {
    fn from_home() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        Steam::new(home.join("Library/Application Support/Steam/registry.vdf"))
    }

    fn new(registry: PathBuf) -> Self {
        Steam {
            registry,
            cached: None,
            current: None,
        }
    }

    fn running_game(&mut self, procs: &[Proc]) -> Option<Proc> {
        // Без клиента Steam значение в файле устарело (вылет, выключение посреди игры).
        let Some(client) = procs.iter().find(|p| p.name == STEAM_PROCESS) else {
            self.current = None;
            return None;
        };
        let mtime = fs::metadata(&self.registry).and_then(|m| m.modified()).ok();
        let Some(mtime) = mtime else {
            self.cached = None;
            self.current = None;
            return None;
        };
        if self.cached.as_ref().map(|c| c.0) != Some(mtime) {
            let app = fs::read(&self.registry)
                .ok()
                .and_then(|b| running_app_id(&String::from_utf8_lossy(&b)));
            self.cached = Some((mtime, app));
        }
        let app = self.cached.as_ref().and_then(|c| c.1.clone());
        let Some(app) = app else {
            self.current = None;
            return None;
        };
        if self.current.as_ref().map(|c| c.0.as_str()) != Some(app.as_str()) {
            // Steam пишет файл при запуске игры: mtime точнее, чем момент, когда мы это заметили.
            let now = secs(SystemTime::now());
            self.current = Some((app.clone(), secs(mtime).min(now)));
        }
        Some(Proc {
            pid: client.pid,
            start_time: self.current.as_ref().map_or(0, |c| c.1),
            steam_app: Some(app),
            ..Proc::default()
        })
    }
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `Registry/HKCU/Software/Valve/Steam/RunningAppID`; `0` — ничего не запущено.
fn running_app_id(vdf: &str) -> Option<String> {
    let mut path: Vec<String> = Vec::new();
    let mut key: Option<String> = None;
    for tok in tokens(vdf) {
        match tok {
            Token::Open => path.push(key.take().unwrap_or_default().to_ascii_lowercase()),
            Token::Close => {
                path.pop();
                key = None;
            }
            Token::Str(s) => match key.take() {
                None => key = Some(s),
                Some(k) => {
                    if k.eq_ignore_ascii_case("RunningAppID") && path == REGISTRY_PATH {
                        let id = s.trim();
                        return (!id.is_empty() && id != "0" && id.bytes().all(|b| b.is_ascii_digit()))
                            .then(|| id.to_string());
                    }
                }
            },
        }
    }
    None
}

enum Token {
    Open,
    Close,
    Str(String),
}

/// Минимальный разбор KeyValues: строки в кавычках с `\`-экранированием, голые слова, `{`, `}`, `//`.
fn tokens(s: &str) -> impl Iterator<Item = Token> + '_ {
    let mut chars = s.chars().peekable();
    std::iter::from_fn(move || loop {
        let c = chars.next()?;
        match c {
            '{' => return Some(Token::Open),
            '}' => return Some(Token::Close),
            '"' => {
                let mut out = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some('n') => out.push('\n'),
                            Some('t') => out.push('\t'),
                            Some(c) => out.push(c),
                            None => break,
                        },
                        c => out.push(c),
                    }
                }
                return Some(Token::Str(out));
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            c if c.is_whitespace() => {}
            c => {
                let mut out = String::from(c);
                while let Some(&n) = chars.peek() {
                    if n.is_whitespace() || n == '"' || n == '{' || n == '}' {
                        break;
                    }
                    out.push(n);
                    chars.next();
                }
                return Some(Token::Str(out));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Catalog, Executable, Game, Matcher, Platform};

    const REGISTRY: &str = r#"
"Registry"
{
	"HKLM" { "Software" { "Valve" { "Steam" { "RunningAppID" "440" } } } }
	"HKCU"
	{
		"Software"
		{
			"Valve"
			{
				"Steam"
				{
					"language"		"russian"
					"AutoLoginUser"		"a \"quoted\" name"
					// comment { }
					"apps" { "730" { "Running" "1" "name" "x}" } }
					"RunningAppID"		"730"
				}
			}
		}
	}
}
"#;

    #[test]
    fn vdf_running_app_id() {
        assert_eq!(running_app_id(REGISTRY).as_deref(), Some("730"));
        assert_eq!(running_app_id(&REGISTRY.replace("\"730\"\n", "\"0\"\n")), None);
        assert_eq!(running_app_id(r#""Registry" { "HKCU" { "Software" { "Valve" { "Steam" { "RunningAppID" "0" } } } } }"#), None);
        assert_eq!(running_app_id(r#"Registry { HKCU { Software { Valve { Steam { runningappid 1145360 } } } } }"#).as_deref(), Some("1145360"));
        assert_eq!(running_app_id(r#""Registry" { "HKCU" { "Software" { "Valve" { "Steam" { "RunningAppID" "#), None);
        assert_eq!(running_app_id(""), None);
    }

    fn steam_client(pid: u32) -> Proc {
        Proc {
            pid,
            name: STEAM_PROCESS.into(),
            exe: Some("/Users/u/Library/Application Support/Steam/Steam.AppBundle/Steam/Contents/MacOS/steam_osx".into()),
            start_time: 10,
            ..Proc::default()
        }
    }

    fn write_registry(path: &std::path::Path, app: &str, mtime: u64) {
        fs::write(path, REGISTRY.replace("\"730\"\n", &format!("\"{app}\"\n"))).unwrap();
        let f = fs::File::options().write(true).open(path).unwrap();
        f.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(mtime)).unwrap();
    }

    #[test]
    fn steam_running_app_needs_client_and_keeps_start_time() {
        let dir = std::env::temp_dir().join(format!("spz-steam-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("registry.vdf");
        let mut steam = Steam::new(path.clone());
        let client = steam_client(42);

        assert!(steam.running_game(std::slice::from_ref(&client)).is_none(), "no file");
        write_registry(&path, "1145360", 1_000);
        assert!(steam.running_game(&[]).is_none(), "no Steam client");
        let p = steam.running_game(std::slice::from_ref(&client)).unwrap();
        assert_eq!((p.pid, p.steam_app.as_deref(), p.start_time), (42, Some("1145360"), 1_000));

        // Файл переписан по другой причине — время запуска то же.
        write_registry(&path, "1145360", 2_000);
        assert_eq!(steam.running_game(std::slice::from_ref(&client)).unwrap().start_time, 1_000);

        write_registry(&path, "730", 3_000);
        let p = steam.running_game(std::slice::from_ref(&client)).unwrap();
        assert_eq!((p.steam_app.as_deref(), p.start_time), (Some("730"), 3_000));

        write_registry(&path, "0", 4_000);
        assert!(steam.running_game(std::slice::from_ref(&client)).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn steam_proc_matches_catalog_by_app_id() {
        let catalog = Catalog {
            version: "t".into(),
            games: vec![Game {
                id: "hades".into(),
                name: "Hades".into(),
                icon_hash: None,
                executables: vec![Executable {
                    os: "darwin".into(),
                    name: "steam_osx.app".into(),
                    arguments: None,
                    parent: None,
                    exclude: None,
                    mode: None,
                }],
                steam: Some("1145360".into()),
                kind: None,
                rank: None,
            }],
        };
        let m = Matcher::new(&catalog, Platform::MacOs);
        let client = steam_client(42);
        assert!(m.detect(std::slice::from_ref(&client), 1).is_none());
        let game = Proc { pid: 42, start_time: 500, steam_app: Some("1145360".into()), ..Proc::default() };
        let d = m.detect(&[client, game], 1).unwrap();
        assert_eq!((d.game.id.as_str(), d.started_at), ("hades", 500));
    }

    fn mac(pid: u32, exe: &str, cmd: &[&str]) -> Proc {
        Proc {
            pid,
            name: exe.rsplit('/').next().unwrap().into(),
            exe: Some(exe.into()),
            cmd: cmd.iter().map(|s| (*s).into()).collect(),
            start_time: pid as u64,
            steam_app: None,
            ppid: None,
        }
    }

    /// Реальный каталог: `SPOTEEZ_DISCORD_JSON=/path/detectable.json cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn real_catalog_macos_paths() {
        let raw = fs::read(std::env::var("SPOTEEZ_DISCORD_JSON").expect("SPOTEEZ_DISCORD_JSON")).unwrap();
        let c = crate::catalog::compress_discord(&raw, "real".into()).unwrap();
        let m = Matcher::new(&c, Platform::MacOs);
        println!("macOS: {} games (darwin entries + Steam AppId)", m.len());
        let steam = "/Users/u/Library/Application Support/Steam/steamapps/common";
        let games = [
            ("/Applications/Hearthstone/Hearthstone.app/Contents/MacOS/Hearthstone", &[][..], "Hearthstone"),
            ("/Applications/World of Warcraft/_retail_/World of Warcraft.app/Contents/MacOS/World of Warcraft", &[], "World of Warcraft"),
            (&format!("{steam}/Terraria/Terraria.app/Contents/MacOS/Terraria"), &[], "Terraria"),
            (&format!("{steam}/dota 2 beta/game/bin/osx64/dota2.app/Contents/MacOS/dota2"), &[], "Dota 2"),
            (&format!("{steam}/Move or Die/love/osx32/love.app/Contents/MacOS/love"), &[], "Move or Die"),
            (&format!("{steam}/Team Fortress 2/hl2_osx"), &["hl2_osx", "-game", "tf", "-steam"], "Team Fortress 2"),
            ("/Applications/League of Legends.app/Contents/LoL/Game/LeagueofLegends.app/Contents/MacOS/LeagueofLegends", &[], "League of Legends"),
            ("/Library/Java/JavaVirtualMachines/jdk/Contents/Home/bin/java", &["java", "-Xmx2G", "net.minecraft.client.main.Main"], "Minecraft"),
        ];
        for (i, (exe, cmd, want)) in games.iter().enumerate() {
            let d = m.detect(&[mac(i as u32 + 10, exe, cmd)], 1);
            assert_eq!(d.map(|d| d.game.name.as_str()), Some(*want), "{exe}");
        }
        let not_games = [
            "/Applications/Safari.app/Contents/MacOS/Safari",
            "/Applications/Discord.app/Contents/Frameworks/Discord Helper (Renderer).app/Contents/MacOS/Discord Helper (Renderer)",
            "/Applications/Telegram.app/Contents/MacOS/Telegram",
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Xcode.app/Contents/MacOS/Xcode",
            "/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder",
            "/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock",
            "/Users/u/Library/Application Support/Steam/Steam.AppBundle/Steam/Contents/MacOS/steam_osx",
            "/Applications/SpoTEEZ Presence.app/Contents/MacOS/spoteez-presence",
            "/usr/bin/java",
        ];
        for (i, exe) in not_games.iter().enumerate() {
            let d = m.detect(&[mac(i as u32 + 100, exe, &[])], 1);
            assert_eq!(d.map(|d| d.game.name.clone()), None, "{exe}");
        }
        let cs2 = Proc { pid: 5, start_time: 1, steam_app: Some("730".into()), ..Proc::default() };
        assert_eq!(m.detect(&[cs2], 1).map(|d| d.game.name.as_str()), Some("Counter-Strike 2"));
    }
}
