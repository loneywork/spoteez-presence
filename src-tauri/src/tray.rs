//! Иконка в трее: строка статуса, «Открыть», «Пауза/Продолжить», «Выход».

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIcon, TrayIconBuilder};
#[cfg(not(target_os = "macos"))]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

use crate::state::{AppState, Lang, Phase, Snapshot};

pub struct Tray {
    status: MenuItem<Wry>,
    pause: MenuItem<Wry>,
    icon: TrayIcon<Wry>,
}

struct Texts {
    playing: &'static str,
    vibing: &'static str,
    call: &'static str,
    idle: &'static str,
    unpaired: &'static str,
    pairing: &'static str,
    paused: &'static str,
    subscribe: &'static str,
    open: &'static str,
    pause: &'static str,
    resume: &'static str,
    quit: &'static str,
}

fn texts(lang: Lang) -> Texts {
    match lang {
        Lang::Ru => Texts {
            playing: "Играет: ",
            vibing: "Вайбкодит: ",
            call: "В звонке: ",
            idle: "Ничего не запущено",
            unpaired: "Не подключено",
            pairing: "Ждём подтверждения в Telegram",
            paused: "Пауза",
            subscribe: "Нужна подписка на канал",
            open: "Открыть",
            pause: "Пауза",
            resume: "Продолжить",
            quit: "Выход",
        },
        Lang::En => Texts {
            playing: "Playing: ",
            vibing: "Vibe coding: ",
            call: "In a call: ",
            idle: "Nothing running",
            unpaired: "Not connected",
            pairing: "Waiting for Telegram",
            paused: "Paused",
            subscribe: "Channel subscription required",
            open: "Open",
            pause: "Pause",
            resume: "Resume",
            quit: "Quit",
        },
    }
}

fn status_text(t: &Texts, s: &Snapshot) -> String {
    match s.phase {
        Phase::Unpaired => t.unpaired.into(),
        Phase::Pairing => t.pairing.into(),
        Phase::Paired if s.subscription.is_some() => t.subscribe.into(),
        Phase::Paired if s.paused => t.paused.into(),
        Phase::Paired => {
            let mut text = String::new();
            let mut add = |label: &str, value: &str| {
                if text.is_empty() {
                    text = format!("{label}{value}");
                } else {
                    text += &format!(" · {}{value}", label.to_lowercase());
                }
            };
            if let Some(g) = &s.game {
                add(if g.ai { t.vibing } else { t.playing }, &g.name.chars().take(40).collect::<String>());
                if let Some(a) = &g.also {
                    add(t.vibing, &a.name.chars().take(30).collect::<String>());
                }
            }
            if let Some(people) = s.call {
                add(t.call, &people.to_string());
            }
            if text.is_empty() { t.idle.into() } else { text }
        }
    }
}

#[cfg(target_os = "macos")]
fn icon() -> Image<'static> {
    Image::from_bytes(include_bytes!("../icons/tray-template.png")).expect("tray icon")
}

#[cfg(not(target_os = "macos"))]
fn icon() -> Image<'static> {
    Image::from_bytes(include_bytes!("../icons/tray.png")).expect("tray icon")
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let state = app.state::<AppState>();
    let t = texts(state.lang);
    let snap = state.snapshot();
    let status = MenuItem::with_id(app, "status", status_text(&t, &snap), false, None::<&str>)?;
    let open = MenuItem::with_id(app, "open", t.open, true, None::<&str>)?;
    let pause = MenuItem::with_id(
        app,
        "pause",
        if snap.paused { t.resume } else { t.pause },
        snap.phase == Phase::Paired,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, "quit", t.quit, true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&status, &sep, &open, &pause, &sep2, &quit])?;

    let builder = TrayIconBuilder::with_id("main");
    // macOS: меню по клику, как у всех значков строки меню; окно — пунктом «Открыть».
    #[cfg(target_os = "macos")]
    let builder = builder.icon_templated(icon()).show_menu_on_left_click(true);
    #[cfg(not(target_os = "macos"))]
    let builder = builder
        .icon(icon())
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                crate::show_window(tray.app_handle());
            }
        });
    let icon = builder
        .tooltip("SpoTEEZ Presence")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => crate::show_window(app),
            "pause" => {
                let state = app.state::<AppState>();
                state.set_paused(app, !state.paused());
            }
            "quit" => crate::quit(app),
            _ => {}
        })
        .build(app)?;
    app.manage(Tray { status, pause, icon });
    Ok(())
}

pub fn update(app: &AppHandle, snap: &Snapshot) {
    let Some(tray) = app.try_state::<Tray>() else {
        return;
    };
    let t = texts(snap.lang);
    let status = status_text(&t, snap);
    let _ = tray.status.set_text(&status);
    let _ = tray.pause.set_text(if snap.paused { t.resume } else { t.pause });
    let _ = tray.pause.set_enabled(snap.phase == Phase::Paired);
    let _ = tray.icon.set_tooltip(Some(format!("SpoTEEZ Presence · {status}")));
}
