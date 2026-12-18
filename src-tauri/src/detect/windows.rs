//! Windows: свой обход процессов вместо sysinfo. sysinfo открывает каждый процесс с
//! `PROCESS_QUERY_INFORMATION | PROCESS_VM_READ`, держит дескрипторы и для повышенных процессов
//! навсегда оставляет пустой путь. Здесь — снимок Toolhelp (pid, имя), и только для новых процессов
//! один раз: `PROCESS_QUERY_LIMITED_INFORMATION` (путь, время запуска, командная строка), а если и он
//! не дан (чужой пользователь, защищённый процесс, античит) — путь без дескриптора
//! (`SystemProcessIdInformation`), время — когда процесс впервые увидели.
//!
//! Steam: `HKCU\Software\Valve\Steam\RunningAppID` (DWORD, 0 — ничего) при запущенном `steam.exe`.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use sysinfo::System;
use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;
use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
use windows_sys::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_SUCCESS, FILETIME, HANDLE, INVALID_HANDLE_VALUE, UNICODE_STRING,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

use crate::catalog::Proc;

const SYSTEM_PROCESS_ID_INFORMATION: i32 = 88;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
/// 100-нс интервалы от 1601-01-01 до 1970-01-01.
const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;
const MAX_CMDLINE_BYTES: u32 = 64 * 1024;

struct Known {
    ppid: u32,
    name: String,
    exe: Option<String>,
    cmd: Vec<String>,
    start_time: u64,
}

#[derive(Default)]
struct State {
    procs: HashMap<u32, Known>,
    /// AppId из реестра и когда его впервые увидели.
    steam: Option<(u32, u64)>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

pub(super) fn processes(_sys: &mut System) -> Vec<Proc> {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entries) = snapshot() else {
        return Vec::new();
    };
    let now = now_secs();
    let mut procs = HashMap::with_capacity(entries.len());
    for (pid, name, ppid) in entries {
        let mut known = match st.procs.remove(&pid) {
            Some(k) if k.name == name => k,
            _ => inspect(pid, name, now),
        };
        known.ppid = ppid;
        procs.insert(pid, known);
    }
    st.procs = procs;

    let steam_running = st.procs.values().any(|k| k.name.eq_ignore_ascii_case("steam.exe"));
    let app = if steam_running { running_app_id() } else { None };
    st.steam = app.map(|id| match st.steam {
        Some((old, since)) if old == id => (id, since),
        _ => (id, now),
    });

    let mut out: Vec<Proc> = st
        .procs
        .iter()
        .map(|(pid, k)| Proc {
            pid: *pid,
            name: k.name.clone(),
            exe: k.exe.clone(),
            cmd: k.cmd.clone(),
            start_time: k.start_time,
            steam_app: None,
            ppid: Some(k.ppid),
        })
        .collect();
    if let Some((id, since)) = st.steam {
        out.push(Proc {
            start_time: since,
            steam_app: Some(id.to_string()),
            ..Proc::default()
        });
    }
    out
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn from_wide(s: &[u16]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// pid и имя файла всех процессов, кроме Idle (0) и System (4).
fn snapshot() -> Option<Vec<(u32, String, u32)>> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            log::warn!("CreateToolhelp32Snapshot: {}", std::io::Error::last_os_error());
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut out = Vec::with_capacity(512);
        let mut ok = Process32FirstW(snap, &mut entry);
        while ok != 0 {
            if entry.th32ProcessID > 4 {
                out.push((entry.th32ProcessID, from_wide(&entry.szExeFile), entry.th32ParentProcessID));
            }
            ok = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
        Some(out)
    }
}

fn inspect(pid: u32, name: String, now: u64) -> Known {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    let (exe, start_time, cmd) = if handle.is_null() {
        (image_path_without_handle(pid), now, Vec::new())
    } else {
        let exe = full_image_name(handle).or_else(|| image_path_without_handle(pid));
        let start = creation_time(handle).unwrap_or(now);
        let cmd = command_line(handle);
        unsafe { CloseHandle(handle) };
        (exe, start, cmd)
    };
    // Без пути сравниваем хотя бы имя: оно совпадёт с правилами каталога без каталогов в пути.
    let exe = exe.filter(|e| !e.is_empty()).or_else(|| Some(name.clone()));
    Known {
        ppid: 0,
        name,
        exe,
        cmd,
        start_time,
    }
}

fn full_image_name(handle: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) };
    (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

#[repr(C)]
struct SystemProcessIdInformation {
    process_id: HANDLE,
    image_name: UNICODE_STRING,
}

/// Путь в виде `\Device\HarddiskVolume3\…\game.exe` — права на процесс не нужны. Для сравнения
/// с каталогом хватает: правила сопоставляются по концу пути.
fn image_path_without_handle(pid: u32) -> Option<String> {
    let mut chars: u16 = 512;
    for _ in 0..2 {
        let mut buf = vec![0u16; chars as usize];
        let mut info = SystemProcessIdInformation {
            process_id: pid as usize as HANDLE,
            image_name: UNICODE_STRING {
                Length: 0,
                MaximumLength: chars * 2,
                Buffer: buf.as_mut_ptr(),
            },
        };
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_PROCESS_ID_INFORMATION,
                &mut info as *mut _ as *mut c_void,
                size_of::<SystemProcessIdInformation>() as u32,
                std::ptr::null_mut(),
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH && info.image_name.MaximumLength > chars * 2 {
            chars = info.image_name.MaximumLength.div_ceil(2);
            continue;
        }
        if status < 0 {
            return None;
        }
        let len = (info.image_name.Length / 2) as usize;
        return Some(String::from_utf16_lossy(&buf[..len.min(buf.len())]));
    }
    None
}

fn creation_time(handle: HANDLE) -> Option<u64> {
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    let ok = unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    let t = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    t.checked_sub(FILETIME_UNIX_EPOCH).map(|t| t / 10_000_000)
}

/// Аргументы процесса: `ProcessCommandLineInformation` работает с ограниченным дескриптором
/// (Windows 8.1+), память процесса читать не нужно.
fn command_line(handle: HANDLE) -> Vec<String> {
    let mut need: u32 = 0;
    let mut buf: Vec<u64> = vec![0; 64];
    for _ in 0..2 {
        let bytes = (buf.len() * 8) as u32;
        let status = unsafe {
            NtQueryInformationProcess(
                handle,
                ProcessCommandLineInformation,
                buf.as_mut_ptr() as *mut c_void,
                bytes,
                &mut need,
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH && need > bytes && need <= MAX_CMDLINE_BYTES {
            buf = vec![0; (need as usize).div_ceil(8)];
            continue;
        }
        if status < 0 {
            return Vec::new();
        }
        let us = unsafe { &*(buf.as_ptr() as *const UNICODE_STRING) };
        if us.Buffer.is_null() || us.Length == 0 {
            return Vec::new();
        }
        let line = unsafe { std::slice::from_raw_parts(us.Buffer, (us.Length / 2) as usize) };
        return split_command_line(line);
    }
    Vec::new()
}

fn split_command_line(line: &[u16]) -> Vec<String> {
    let mut z: Vec<u16> = line.to_vec();
    z.push(0);
    let mut argc = 0;
    let argv = unsafe { CommandLineToArgvW(z.as_ptr(), &mut argc) };
    if argv.is_null() {
        return Vec::new();
    }
    let args = (0..argc.max(0) as usize)
        .map(|i| unsafe {
            let p = *argv.add(i);
            let len = (0..).take_while(|&j| *p.add(j) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
        })
        .collect();
    unsafe { LocalFree(argv as *mut c_void) };
    args
}

fn running_app_id() -> Option<u32> {
    let key = wide(r"Software\Valve\Steam");
    let value = wide("RunningAppID");
    let mut data: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut c_void,
            &mut size,
        )
    };
    (rc == ERROR_SUCCESS && data != 0).then_some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sees_itself_with_path_start_time_and_args() {
        let me = std::process::id();
        let procs = processes(&mut System::new().unwrap());
        let p = procs.iter().find(|p| p.pid == me).expect("own process listed");
        let exe = std::env::current_exe().unwrap();
        assert!(p.exe.as_deref().unwrap().eq_ignore_ascii_case(&exe.to_string_lossy()));
        assert!(p.start_time > 1_700_000_000 && p.start_time <= now_secs());
        // Wine не реализует ProcessCommandLineInformation.
        assert!(!p.cmd.is_empty() || std::env::var_os("WINEPREFIX").is_some());
        assert!(procs.len() > 5);
    }

    #[test]
    fn path_without_handle() {
        let path = image_path_without_handle(std::process::id()).expect("image path");
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().to_lowercase();
        assert!(path.to_lowercase().ends_with(&name), "{path}");
    }

    #[test]
    fn command_line_quoting() {
        let line: Vec<u16> = r#""C:\Program Files\Game\bin\game.exe" -game tf "a b""#.encode_utf16().collect();
        assert_eq!(split_command_line(&line), vec![r"C:\Program Files\Game\bin\game.exe", "-game", "tf", "a b"]);
    }
}
