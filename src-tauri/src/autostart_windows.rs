//! Автозапуск на Windows — только `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//! tauri-plugin-autostart (auto-launch, режим `Dynamic`) у программы, запущенной от администратора,
//! пишет в HKLM: запуск у всех пользователей, выключить без прав администратора нельзя, и деинсталлятор
//! это значение не удаляет. Имя значения — productName, как в шаблоне деинсталлятора Tauri.

use std::ffi::c_void;
use std::io;

use tauri::AppHandle;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_BINARY, REG_SZ,
    RRF_RT_REG_BINARY, RRF_RT_REG_SZ,
};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Переключатель «Автозагрузки» диспетчера задач: первый байт 2 — включено, 3 — выключено.
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const APPROVED_ON: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn name(app: &AppHandle) -> Vec<u16> {
    wide(&app.package_info().name)
}

fn check(rc: u32) -> io::Result<()> {
    match rc {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
        e => Err(io::Error::from_raw_os_error(e as i32)),
    }
}

pub fn is_enabled(app: &AppHandle) -> bool {
    let name = name(app);
    let mut size = 0u32;
    let registered = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(RUN).as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    } == ERROR_SUCCESS;
    let mut flags = [0u8; 12];
    let mut size = flags.len() as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(APPROVED).as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_BINARY,
            std::ptr::null_mut(),
            flags.as_mut_ptr() as *mut c_void,
            &mut size,
        )
    };
    registered && (rc != ERROR_SUCCESS || flags[0] & 1 == 0)
}

pub fn set(app: &AppHandle, enabled: bool) -> io::Result<bool> {
    let name = name(app);
    let (run, approved) = (wide(RUN), wide(APPROVED));
    if enabled {
        let exe = std::env::current_exe()?;
        let cmd = wide(&format!("\"{}\" {}", exe.display(), crate::HIDDEN_ARG));
        check(unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                run.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                cmd.as_ptr() as *const c_void,
                (cmd.len() * 2) as u32,
            )
        })?;
        check(unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                approved.as_ptr(),
                name.as_ptr(),
                REG_BINARY,
                APPROVED_ON.as_ptr() as *const c_void,
                APPROVED_ON.len() as u32,
            )
        })?;
    } else {
        check(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, run.as_ptr(), name.as_ptr()) })?;
        check(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, approved.as_ptr(), name.as_ptr()) })?;
    }
    Ok(is_enabled(app))
}
