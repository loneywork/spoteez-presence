//! Список процессов. Общий путь — sysinfo; платформенные модули могут заменить сбор целиком.

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::catalog::Proc;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "windows")]
use windows as platform;

pub struct Detector {
    sys: System,
}

impl Detector {
    pub fn new() -> Self {
        Detector {
            sys: System::new().expect("sysinfo is supported on this OS"),
        }
    }

    pub fn processes(&mut self) -> Vec<Proc> {
        platform::processes(&mut self.sys)
    }
}

/// Обновляет только то, что нужно для сопоставления: путь, аргументы (один раз на процесс)
/// и время запуска; потоки не перечисляются.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn refresh(sys: &mut System) {
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .without_tasks()
            .with_exe(UpdateKind::OnlyIfNotSet)
            .with_cmd(UpdateKind::OnlyIfNotSet),
    );
}

#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn collect(sys: &System) -> Vec<Proc> {
    sys.processes()
        .values()
        .filter_map(|p| {
            let exe = p.exe().map(|e| e.to_string_lossy().into_owned());
            let cmd: Vec<String> = p.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect();
            if exe.is_none() && cmd.is_empty() {
                return None;
            }
            Some(Proc {
                pid: p.pid().as_u32(),
                name: p.name().to_string_lossy().into_owned(),
                exe,
                cmd,
                start_time: p.start_time(),
                steam_app: None,
                ppid: p.parent().map(|pp| pp.as_u32()),
            })
        })
        .collect()
}
