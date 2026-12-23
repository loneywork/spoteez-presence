//! Окно живёт в отдельном процессе `spoteez-presence --ui`: закрыли окно — процесс завершился и вся
//! память WebKit вернулась системе. Ядро (трей, опрос, пульс) WebKit не загружает.
//!
//! Обмен — JSON-строки: окно → ядро `{"id":1,"cmd":"…","args":{…}}` в stdout,
//! ядро → окно `{"id":1,"ok":…}` / `{"id":1,"err":"…"}` / `{"event":"state"|"focus",…}` в stdin.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
#[cfg(not(windows))]
use tauri_plugin_autostart::ManagerExt;
use tokio::sync::oneshot;

use crate::catalog::AiMode;
use crate::state::{AppState, Snapshot, DOCS_URL};

pub const UI_ARG: &str = "--ui";

// ---- ядро ---------------------------------------------------------------------------------

#[derive(Default)]
pub struct UiProcess {
    stdin: Mutex<Option<ChildStdin>>,
}

impl UiProcess {
    fn send(&self, msg: &Value) -> bool {
        let mut guard = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        let Some(stdin) = guard.as_mut() else {
            return false;
        };
        let ok = writeln!(stdin, "{msg}").and_then(|_| stdin.flush()).is_ok();
        if !ok {
            *guard = None;
        }
        ok
    }
}

/// Показать окно: поднять существующее или запустить процесс окна.
pub fn show(app: &AppHandle) {
    // Право вывести окно на передний план (есть после клика по трею или второго запуска)
    // передаём процессу окна.
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
        AllowSetForegroundWindow(ASFW_ANY);
    }
    let ui = app.state::<UiProcess>();
    if ui.send(&json!({"event": "focus"})) {
        return;
    }
    if let Err(e) = spawn(app) {
        log::error!("ui process: {e}");
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        app.state::<AppState>().refresh_me(&app).await;
    });
}

fn spawn(app: &AppHandle) -> std::io::Result<()> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg(UI_ARG).stdin(Stdio::piped()).stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let mut child: Child = cmd.spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    *app.state::<UiProcess>().stdin.lock().unwrap_or_else(|e| e.into_inner()) = child.stdin.take();
    log::info!("window process {} started", child.id());
    let app = app.clone();
    std::thread::Builder::new()
        .name("ui-bridge".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(req) = serde_json::from_str::<Request>(&line) else {
                    continue;
                };
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let reply = match handle(&app, &req.cmd, req.args).await {
                        Ok(v) => json!({"id": req.id, "ok": v}),
                        Err(e) => json!({"id": req.id, "err": e}),
                    };
                    app.state::<UiProcess>().send(&reply);
                });
            }
            *app.state::<UiProcess>().stdin.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let status = child.wait();
            log::info!("window process exited: {status:?}");
        })?;
    Ok(())
}

pub fn send_state(app: &AppHandle, snap: &Snapshot) {
    if let Some(ui) = app.try_state::<UiProcess>() {
        ui.send(&json!({"event": "state", "payload": snap}));
    }
}

/// Закрыть окно при выходе из программы.
pub fn close(app: &AppHandle) {
    if let Some(ui) = app.try_state::<UiProcess>() {
        *ui.stdin.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[derive(Deserialize)]
struct Request {
    id: u64,
    cmd: String,
    #[serde(default)]
    args: Value,
}

#[cfg(target_os = "macos")]
fn macos_temporary_location(exe: &str) -> bool {
    exe.starts_with("/Volumes/") || exe.contains("/AppTranslocation/")
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn macos_temporary_locations() {
    let exe = "SpoTEEZ Presence.app/Contents/MacOS/spoteez-presence";
    assert!(macos_temporary_location(&format!("/Volumes/SpoTEEZ Presence/{exe}")));
    assert!(macos_temporary_location(&format!("/private/var/folders/x/T/AppTranslocation/0A1B/d/{exe}")));
    assert!(!macos_temporary_location(&format!("/Applications/{exe}")));
    assert!(!macos_temporary_location(&format!("/Users/u/Applications/{exe}")));
}

fn arg_bool(args: &Value, key: &str) -> Result<bool, String> {
    args.get(key).and_then(Value::as_bool).ok_or_else(|| format!("missing {key}"))
}

/// Команды окна. Только этот список — окно не может ничего другого.
async fn handle(app: &AppHandle, cmd: &str, args: Value) -> Result<Value, String> {
    let state = app.state::<AppState>();
    match cmd {
        "get_state" => Ok(serde_json::to_value(state.snapshot()).map_err(|e| e.to_string())?),
        "start_pairing" => {
            state.start_pairing(app).await;
            Ok(Value::Null)
        }
        "open_pair_link" => {
            state.open_pair_link(app);
            Ok(Value::Null)
        }
        "cancel_pairing" => {
            state.cancel_pairing(app);
            Ok(Value::Null)
        }
        "set_paused" => {
            state.set_paused(app, arg_bool(&args, "paused")?);
            Ok(Value::Null)
        }
        "set_updates_enabled" => {
            state.set_updates_enabled(app, arg_bool(&args, "enabled")?);
            Ok(Value::Null)
        }
        "set_show_ai" => {
            state.set_show_ai(app, arg_bool(&args, "show")?);
            Ok(Value::Null)
        }
        "set_ai_mode" => {
            let mode = args.get("mode").and_then(Value::as_str).and_then(AiMode::parse).ok_or("bad mode")?;
            state.set_ai_mode(app, mode);
            Ok(Value::Null)
        }
        "set_primary_ai" => {
            state.set_primary_ai(app, args.get("id").and_then(Value::as_str).map(str::to_string));
            Ok(Value::Null)
        }
        "set_start_minimized" => {
            state.set_start_minimized(app, arg_bool(&args, "minimized")?);
            Ok(Value::Null)
        }
        "unlink" => state.unlink(app).await.map(|_| Value::Null),
        #[cfg(windows)]
        "get_autostart" => Ok(crate::autostart_windows::is_enabled(app).into()),
        #[cfg(windows)]
        "set_autostart" => crate::autostart_windows::set(app, arg_bool(&args, "enabled")?)
            .map(Value::from)
            .map_err(|e| e.to_string()),
        #[cfg(not(windows))]
        "get_autostart" => Ok(app.autolaunch().is_enabled().unwrap_or(false).into()),
        #[cfg(not(windows))]
        "set_autostart" => {
            let enabled = arg_bool(&args, "enabled")?;
            // Из образа диска или из копии, которую Gatekeeper запустил во временном каталоге,
            // агент входа указывал бы на путь, которого после перезагрузки нет.
            #[cfg(target_os = "macos")]
            if enabled && std::env::current_exe().is_ok_and(|p| macos_temporary_location(&p.to_string_lossy())) {
                log::warn!("autostart: the app runs from a disk image or a translocated copy");
                return Err("move_to_applications".into());
            }
            let al = app.autolaunch();
            if enabled { al.enable() } else { al.disable() }.map_err(|e| e.to_string())?;
            Ok(al.is_enabled().unwrap_or(enabled).into())
        }
        "open_releases" => {
            crate::state::open_link(app, "https://github.com/loneywork/spoteez-presence/releases/latest");
            Ok(Value::Null)
        }
        "open_docs" => {
            crate::state::open_link(app, DOCS_URL);
            Ok(Value::Null)
        }
        _ => state.ui_command(app, cmd, &args).await,
    }
}

// ---- процесс окна -------------------------------------------------------------------------

#[derive(Default)]
struct Bridge {
    next: AtomicU64,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    out: Mutex<()>,
}

#[derive(Deserialize)]
struct Incoming {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    ok: Option<Value>,
    #[serde(default)]
    err: Option<String>,
    #[serde(default)]
    event: Option<String>,
    #[serde(default)]
    payload: Value,
}

#[tauri::command]
async fn rpc(bridge: tauri::State<'_, Bridge>, cmd: String, args: Value) -> Result<Value, String> {
    let id = bridge.next.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    bridge.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
    {
        let _guard = bridge.out.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = std::io::stdout().lock();
        writeln!(out, "{}", json!({"id": id, "cmd": cmd, "args": args}))
            .and_then(|_| out.flush())
            .map_err(|e| e.to_string())?;
    }
    rx.await.map_err(|_| "core is gone".to_string())?
}

#[tauri::command]
fn window_ready(window: tauri::WebviewWindow) {
    let _ = window.show();
    let _ = window.set_focus();
}

fn focus(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Точка входа процесса окна. Выходит, когда окно закрыто или ядро завершилось.
pub fn run_ui(context: tauri::Context) {
    tauri::Builder::default()
        .manage(Bridge::default())
        .invoke_handler(tauri::generate_handler![rpc, window_ready])
        .setup(|app| {
            let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("SpoTEEZ Presence")
                .inner_size(360.0, 600.0)
                .resizable(false)
                .maximizable(false)
                .center()
                .visible(false)
                .build()?;
            // Окно показывает сам интерфейс после первой отрисовки; это страховка.
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                let _ = window.show();
            });
            let handle = app.handle().clone();
            std::thread::Builder::new().name("core-bridge".into()).spawn(move || {
                for line in std::io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    let Ok(msg) = serde_json::from_str::<Incoming>(&line) else {
                        continue;
                    };
                    match (msg.id, msg.event.as_deref()) {
                        (Some(id), _) => {
                            let bridge = handle.state::<Bridge>();
                            let tx = bridge.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                            if let Some(tx) = tx {
                                let _ = tx.send(match msg.err {
                                    Some(e) => Err(e),
                                    None => Ok(msg.ok.unwrap_or(Value::Null)),
                                });
                            }
                        }
                        (None, Some("state")) => {
                            let _ = handle.emit_to("main", "state", msg.payload);
                        }
                        (None, Some("focus")) => {
                            let h = handle.clone();
                            let _ = handle.run_on_main_thread(move || focus(&h));
                        }
                        _ => {}
                    }
                }
                handle.exit(0);
            })?;
            Ok(())
        })
        .run(context)
        .expect("failed to run window");
}
