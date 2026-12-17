mod capture;
mod decide;
mod input;
mod instant;
mod plan;
mod safety;
mod settings;
mod voice;

use instant::{Memory, SharedMemory};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{sync::Mutex, thread::sleep, time::{Duration, Instant}};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Listener, Manager, PhysicalPosition, WebviewWindow, WindowEvent,
};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

static HAD_FOCUS: AtomicBool = AtomicBool::new(false);

#[derive(Serialize)]
struct Step {
    text: String,
    ms: f64,
}

#[derive(Serialize)]
struct RunResult {
    /// True when the instant grammar understood the phrase.
    matched: bool,
    heard: String,
    steps: Vec<Step>,
    error: Option<String>,
}

fn place(win: &WebviewWindow) {
    if let (Ok(Some(mon)), Ok(size)) = (win.primary_monitor(), win.outer_size()) {
        let s = mon.scale_factor();
        let margin = (12.0 * s) as i32;
        let taskbar = (52.0 * s) as i32;
        let x = mon.position().x + mon.size().width as i32 - size.width as i32 - margin;
        let y = mon.position().y + mon.size().height as i32 - size.height as i32 - taskbar - margin;
        let _ = win.set_position(PhysicalPosition::new(x, y));
    }
}

fn toggle(app: &AppHandle) {
    let Some(win) = app.get_webview_window("main") else { return };
    if win.is_visible().unwrap_or(false) && win.is_focused().unwrap_or(false) {
        let _ = win.hide();
    } else {
        place(&win);
        let _ = win.show();
        let _ = win.set_focus();
        let _ = app.emit("focus-input", ());
    }
}

/// Parse and run one phrase. `mode` is "dry-run", "background" or "drive".
#[tauri::command]
async fn run_text(
    app: AppHandle,
    memory: tauri::State<'_, SharedMemory>,
    text: String,
    mode: String,
) -> Result<RunResult, String> {
    let dry = mode == "dry-run";
    let win = app.get_webview_window("main");

    // Hand focus back to the app the user was in before the popover took it.
    if !dry {
        if let Some(w) = &win {
            let _ = w.hide();
        }
        sleep(Duration::from_millis(180));
    }
    // A dry run assumes a browser so every shortcut can be shown.
    let fg = if dry { Some("chrome.exe".to_string()) } else { input::foreground_app() };

    let started = Instant::now();
    let parsed = instant::parse(&text, fg.as_deref(), &memory);
    let parse_ms = started.elapsed().as_secs_f64() * 1000.0;
    let heard_step = |heard: &str| Step { text: format!("Heard \u{201c}{heard}\u{201d}"), ms: parse_ms };

    let result = match parsed {
        None => RunResult {
            matched: false,
            heard: text.trim().to_string(),
            steps: vec![],
            error: None,
        },
        Some(m) => {
            let mut steps = vec![heard_step(&m.heard)];
            let t0 = Instant::now();
            let error = if dry { None } else { input::execute(&m.action).err() };
            let label = if dry { format!("Would run: {}", m.label) } else { m.label.clone() };
            steps.push(Step { text: label, ms: t0.elapsed().as_secs_f64() * 1000.0 });
            RunResult { matched: true, heard: m.heard, steps, error }
        }
    };

    if !dry {
        if let Some(w) = &win {
            let _ = w.show();
        }
    }
    Ok(result)
}

/// Resize to the content height and keep the popover anchored above the taskbar.
#[tauri::command]
fn fit_window(app: AppHandle, height: f64) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_size(tauri::LogicalSize::new(392.0, height));
        place(&w);
    }
}

/// Stream a plan from the model and run it line by line. Progress arrives as
/// `plan` events; the command returns when the run is over.
#[tauri::command]
async fn plan_text(app: AppHandle, text: String, mode: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || plan::run(&app, &text, &mode)).await.map_err(|e| e.to_string())
}

#[tauri::command]
fn cancel_run(rt: tauri::State<'_, plan::Runtime>) {
    rt.cancel.store(true, Ordering::Relaxed);
    if let Some(tx) = rt.confirm_tx.lock().unwrap().take() {
        let _ = tx.send(false);
    }
}

#[tauri::command]
fn answer_confirm(rt: tauri::State<'_, plan::Runtime>, allow: bool) {
    if let Some(tx) = rt.confirm_tx.lock().unwrap().take() {
        let _ = tx.send(allow);
    }
}

#[derive(Serialize)]
struct SettingsView {
    backend: String,
    cli_model: String,
    api_model: String,
    vision: bool,
    decision: String,
    decision_model: String,
    local_url: String,
    cli_found: Option<String>,
    has_api_key: bool,
}

fn view(app: &AppHandle) -> SettingsView {
    let s = settings::load(app);
    SettingsView {
        cli_found: settings::find_cli(&s).map(|p| p.display().to_string()),
        has_api_key: settings::api_key().is_some(),
        backend: s.backend,
        cli_model: s.cli_model,
        api_model: s.api_model,
        vision: s.vision,
        decision: s.decision,
        decision_model: s.decision_model,
        local_url: s.local_url,
    }
}

#[tauri::command]
fn get_settings(app: AppHandle) -> SettingsView {
    view(&app)
}

#[tauri::command]
fn save_settings(app: AppHandle, backend: String, cli_model: String, api_model: String, vision: bool, decision: String, decision_model: String, local_url: String, api_key: Option<String>) -> Result<SettingsView, String> {
    let mut s = settings::load(&app);
    if backend == "cli" || backend == "api" {
        s.backend = backend;
    }
    if !cli_model.trim().is_empty() {
        s.cli_model = cli_model.trim().into();
    }
    if !api_model.trim().is_empty() {
        s.api_model = api_model.trim().into();
    }
    s.vision = vision;
    if ["off", "api", "local"].contains(&decision.as_str()) {
        s.decision = decision;
    }
    if !decision_model.trim().is_empty() {
        s.decision_model = decision_model.trim().into();
    }
    if !local_url.trim().is_empty() {
        s.local_url = local_url.trim().into();
    }
    settings::save(&app, &s)?;
    if let Some(k) = api_key {
        settings::set_api_key(&k)?;
    }
    Ok(view(&app))
}

/// Open one of the two Windows privacy pages voice input may need.
#[tauri::command]
fn open_privacy_settings(page: String) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let uri = match page.as_str() {
        "speech" => "ms-settings:privacy-speech",
        "microphone" => "ms-settings:privacy-microphone",
        _ => return Err("unknown page".into()),
    };
    std::process::Command::new("cmd").args(["/C", "start", "", uri]).creation_flags(0x0800_0000).spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[tauri::command]
fn start_listening(app: AppHandle) {
    voice::start(&app);
}

#[tauri::command]
fn stop_listening() {
    voice::stop();
}

#[tauri::command]
fn hide_window(app: AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let shortcut = Shortcut::new(Some(Modifiers::CONTROL), Code::Space);
    let talk = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::Space);
    tauri::Builder::default()
        .manage(Mutex::new(Memory::default()) as SharedMemory)
        .manage(plan::Runtime::default())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |app, sc, ev| {
                    if ev.state() != ShortcutState::Pressed {
                        return;
                    }
                    if sc == &talk {
                        // Push-to-talk: show the popover (without taking focus from your app) and listen.
                        if let Some(w) = app.get_webview_window("main") {
                            place(&w);
                            let _ = w.show();
                        }
                        voice::start(app);
                    } else {
                        toggle(app);
                    }
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![open_privacy_settings, start_listening, stop_listening, run_text, plan_text, cancel_run, answer_confirm, get_settings, save_settings, hide_window, fit_window])
        .setup(move |app| {
            let _ = app.global_shortcut().register(talk);
            if app.global_shortcut().register(shortcut).is_err() {
                // Ctrl+Space can be taken by an input method or another instance.
                let alt = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Space);
                if let Err(e) = app.global_shortcut().register(alt) {
                    eprintln!("could not register a global hotkey: {e}");
                }
            }

            // Headless check: OPENDIVE_SELFTEST="open notepad" runs the planner in dry-run
            // and prints each event to stderr. Nothing is executed.
            if let Ok(phrase) = std::env::var("OPENDIVE_SELFTEST") {
                app.listen("plan", |ev| eprintln!("PLAN {}", ev.payload()));
                let h = app.handle().clone();
                std::thread::spawn(move || plan::run(&h, &phrase, "dry-run"));
            }

            if std::env::var_os("OPENDIVE_VOICETEST").is_some() {
                app.listen("voice", |ev| eprintln!("VOICE {}", ev.payload()));
                voice::start(app.handle());
            }

            let quit = MenuItem::with_id(app, "quit", "Quit OpenDive", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&quit])?;
            TrayIconBuilder::new()
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip("OpenDive (Ctrl+Space)")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, ev| {
                    if ev.id.as_ref() == "quit" {
                        app.exit(0);
                    }
                })
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                        toggle(tray.app_handle());
                    }
                })
                .build(app)?;

            if let Some(w) = app.get_webview_window("main") {
                place(&w);
                let _ = w.show();
                let _ = w.set_focus();
            }
            Ok(())
        })
        .on_window_event(|window, ev| match ev {
            WindowEvent::Focused(true) => HAD_FOCUS.store(true, Ordering::Relaxed),
            // Hide like a popover, but only once the window has really had focus.
            WindowEvent::Focused(false)
                if HAD_FOCUS.swap(false, Ordering::Relaxed) && std::env::var_os("OPENDIVE_PIN").is_none() => {
                let _ = window.hide();
            }
            _ => {}
        })
        .run(tauri::generate_context!())
        .expect("error while running OpenDive");
}
