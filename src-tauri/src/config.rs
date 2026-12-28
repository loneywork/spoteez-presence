//! Конфиг приложения: токен устройства, пользователь, пауза. Файл доступен только владельцу.

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::api::User;
use crate::catalog::{AiMode, AiPrefs};
use crate::discord::Tokens;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub paused: bool,
    /// При автозапуске (`--hidden`) всё же открыть окно — переключатель «Запускать свёрнутым» выключен.
    #[serde(default)]
    pub show_window_on_autostart: bool,
    /// Не показывать ИИ-инструменты (Claude Code, Cursor, T3 Code…) — только игры.
    #[serde(default)]
    pub hide_ai: bool,
    /// Как отслеживать T3 Code: пока работают агенты или пока открыт клиент.
    #[serde(default)]
    pub ai_mode: AiMode,
    /// `id` главного ИИ-инструмента; `None` — автоматически.
    #[serde(default)]
    pub primary_ai: Option<String>,
    /// Доступ к локальному Discord, чтобы показывать звонок; пусто — выключено.
    #[serde(default)]
    pub discord_tokens: Tokens,
    #[serde(default)]
    pub disable_updates: bool,
    /// Программу перезапустило автообновление: стартовать в трей, без окна.
    #[serde(default)]
    pub hidden_after_update: bool,
}

pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub fn new(dir: PathBuf) -> Self {
        ConfigStore {
            path: dir.join("config.json"),
        }
    }

    pub fn load(&self) -> Config {
        fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Атомарная запись: временный файл с правами 0600 и rename поверх старого.
    pub fn save(&self, cfg: &Config) -> io::Result<()> {
        let dir = self.path.parent().expect("config dir");
        create_private_dir(dir)?;
        let tmp = self.path.with_extension("json.tmp");
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(cfg)?)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &self.path)
    }
}

impl Config {
    /// Настройки ИИ-инструментов для детекта; `None` — не показывать.
    pub fn ai(&self) -> Option<AiPrefs> {
        (!self.hide_ai).then(|| AiPrefs { mode: self.ai_mode, primary: self.primary_ai.clone() })
    }
}

fn create_private_dir(dir: &std::path::Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        if !dir.exists() {
            return fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
        }
        Ok(())
    }
    #[cfg(not(unix))]
    fs::create_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_permissions() {
        let dir = std::env::temp_dir().join(format!("spz-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = ConfigStore::new(dir.join("nested"));
        assert_eq!(store.load(), Config::default());
        let cfg = Config {
            token: Some("spd_x".into()),
            user: Some(User { id: 1, first_name: "Вася".into(), username: Some("vasya".into()) }),
            paused: true,
            show_window_on_autostart: true,
            hide_ai: true,
            ai_mode: AiMode::Open,
            primary_ai: Some("ai:cursor".into()),
            discord_tokens: Tokens::from([("42".into(), "t".into())]),
            disable_updates: true,
            hidden_after_update: false,
        };
        store.save(&cfg).unwrap();
        assert_eq!(store.load(), cfg);
        fs::write(dir.join("nested/config.json"), r#"{"token":"spd_old","paused":false}"#).unwrap();
        assert!(!store.load().show_window_on_autostart, "old configs start minimized");
        assert_eq!(store.load().ai_mode, AiMode::Agents, "old configs track T3 Code by its agents");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join("nested/config.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
