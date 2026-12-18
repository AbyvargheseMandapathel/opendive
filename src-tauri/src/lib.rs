mod brain;
mod capture;
pub mod cli;
mod decide;
mod doctor;
mod guard;
mod input;
mod mcp;
mod localvoice;
mod instant;
mod plan;
mod safety;
mod session;
mod settings;
mod uia;
mod voice;

use instant::{Memory, SharedMemory};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU64, Ordering};
use std::{sync::Mutex, thread::sleep, time::{Duration, Instant}};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Listener, Manager, PhysicalPosition, WebviewWindow, WindowEvent,
};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

const UNSET: i32 = i32::MIN;
/// Where you dragged the notch (centre x, top y); UNSET = top centre of the main display.
static CENTER_X: AtomicI32 = AtomicI32::new(UNSET);
static TOP_Y: AtomicI32 = AtomicI32::new(0);
/// Set when the panel opened by itself to show a result: clicking elsewhere must not hide it.
static KEEP_OPEN: AtomicBool = AtomicBool::new(false);
static HAD_FOCUS: AtomicBool = AtomicBool::new(false);
/// True while the full panel is showing; false while it is the small pill.
static EXPANDED: AtomicBool = AtomicBool::new(false);
/// The window that had focus before the panel took it, so focus can go back.
static PREV_FG: AtomicIsize = AtomicIsize::new(0);
static SHOWN_AT_MS: AtomicU64 = AtomicU64::new(0);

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

/// Pin the window to the top-centre of the main display, like a notch.
fn place(win: &WebviewWindow) {
    let Ok(size) = win.outer_size() else { return };
    let cx = CENTER_X.load(Ordering::Relaxed);
    if cx != UNSET {
        // You dragged it somewhere: keep that spot, growing and shrinking around its centre.
        let _ = win.set_position(PhysicalPosition::new(cx - size.width as i32 / 2, TOP_Y.load(Ordering::Relaxed)));
    } else if let Ok(Some(mon)) = win.primary_monitor() {
        let x = mon.position().x + (mon.size().width as i32 - size.width as i32) / 2;
        let _ = win.set_position(PhysicalPosition::new(x, mon.position().y));
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn remember_prev_focus() {
    let h = input::foreground_hwnd();
    if h != 0 && !input::is_own_window(h) {
        PREV_FG.store(h, Ordering::Relaxed);
    }
}

fn restore_prev_focus() {
    let h = PREV_FG.load(Ordering::Relaxed);
    if h != 0 {
        input::focus_hwnd(h);
    }
}

/// Drop the full panel down from the pill, with keyboard focus.
pub(crate) fn expand(app: &AppHandle) {
    KEEP_OPEN.store(true, Ordering::Relaxed);
    remember_prev_focus();
    SHOWN_AT_MS.store(now_ms(), Ordering::Relaxed);
    let _ = app.emit("expand", ());
}

/// Shrink back to the pill and hand focus back to the app you were using.
pub(crate) fn collapse(app: &AppHandle) {
    KEEP_OPEN.store(false, Ordering::Relaxed);
    EXPANDED.store(false, Ordering::Relaxed);
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_focusable(false);
    }
    let _ = app.emit("collapse", ());
    restore_prev_focus();
}

fn toggle(app: &AppHandle) {
    if EXPANDED.load(Ordering::Relaxed) {
        collapse(app);
    } else {
        expand(app);
    }
}

/// The page tells us its size. The window follows it, stays pinned to the top
/// centre, and can take focus only while expanded.
#[tauri::command]
fn set_layout(app: AppHandle, expanded: bool, width: f64, height: f64) {
    let Some(w) = app.get_webview_window("main") else { return };
    if expanded {
        remember_prev_focus();
        let _ = w.set_focusable(true);
    }
    EXPANDED.store(expanded, Ordering::Relaxed);
    let _ = w.set_size(tauri::LogicalSize::new(width.max(60.0), height.max(30.0)));
    place(&w);
    if expanded {
        SHOWN_AT_MS.store(now_ms(), Ordering::Relaxed);
        let _ = w.set_focus();
    } else {
        let _ = w.set_focusable(false);
    }
}

/// The page asked to collapse (the minus button, Esc).
#[tauri::command]
fn collapse_window(app: AppHandle) {
    KEEP_OPEN.store(false, Ordering::Relaxed);
    EXPANDED.store(false, Ordering::Relaxed);
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_focusable(false);
    }
    restore_prev_focus();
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

    // Shrink to the pill and hand focus back to the app you were using.
    if !dry {
        collapse(&app);
        sleep(Duration::from_millis(250));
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

    // Open the panel again so the outcome can be read; it stays until you collapse it.
    if !dry {
        sleep(Duration::from_millis(150));
        expand(&app);
    }
    Ok(result)
}

/// Start a planned run. Progress arrives as `plan` events; the command returns when the
/// run is over. Starting while another run is live stops that one first (newest wins).
#[tauri::command]
async fn plan_text(owner: tauri::State<'_, session::Handle>, text: String, mode: String) -> Result<(), String> {
    let done = owner.start(&text, &mode);
    tauri::async_runtime::spawn_blocking(move || {
        let _ = done.recv();
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn cancel_run(owner: tauri::State<'_, session::Handle>) {
    owner.stop();
}

#[tauri::command]
fn answer_confirm(owner: tauri::State<'_, session::Handle>, allow: bool) {
    owner.answer(allow);
}

#[tauri::command]
fn resume_run(owner: tauri::State<'_, session::Handle>) {
    owner.resume();
}

#[tauri::command]
fn session_state(owner: tauri::State<'_, session::Handle>) -> session::State {
    owner.state()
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
    voice_engine: String,
    voice_model: String,
    voice_models_installed: Vec<String>,
    cli_found: Option<String>,
    has_api_key: bool,
    has_jev_key: bool,
    provider: String,
    provider_model: String,
    provider_url: String,
    has_provider_key: bool,
}

fn view(app: &AppHandle) -> SettingsView {
    let s = settings::load(app);
    SettingsView {
        cli_found: settings::find_cli(&s).map(|p| p.display().to_string()),
        has_api_key: settings::api_key().is_some(),
        has_jev_key: settings::jev_key().is_some(),
        has_provider_key: settings::provider_key(&s.provider).is_some(),
        provider: s.provider,
        provider_model: s.provider_model,
        provider_url: s.provider_url,
        backend: s.backend,
        cli_model: s.cli_model,
        api_model: s.api_model,
        vision: s.vision,
        decision: s.decision,
        decision_model: s.decision_model,
        local_url: s.local_url,
        voice_engine: s.voice_engine,
        voice_model: s.voice_model,
        voice_models_installed: localvoice::installed_models(app),
    }
}

#[tauri::command]
fn get_settings(app: AppHandle) -> SettingsView {
    view(&app)
}

#[tauri::command]
fn save_settings(app: AppHandle, backend: String, cli_model: String, api_model: String, vision: bool, decision: String, decision_model: String, local_url: String, voice_engine: String, voice_model: String, api_key: Option<String>, jev_key: Option<String>, provider: Option<String>, provider_model: Option<String>, provider_url: Option<String>, provider_key: Option<String>) -> Result<SettingsView, String> {
    let mut s = settings::load(&app);
    if ["cli", "api", "other"].contains(&backend.as_str()) {
        s.backend = backend;
    }
    if !cli_model.trim().is_empty() {
        s.cli_model = cli_model.trim().into();
    }
    if !api_model.trim().is_empty() {
        s.api_model = api_model.trim().into();
    }
    s.vision = vision;
    if ["off", "auto", "jev", "api", "cli", "local"].contains(&decision.as_str()) {
        s.decision = decision;
    }
    if !decision_model.trim().is_empty() {
        s.decision_model = decision_model.trim().into();
    }
    if !local_url.trim().is_empty() {
        s.local_url = local_url.trim().into();
    }
    if voice_engine == "windows" || voice_engine == "local" {
        s.voice_engine = voice_engine;
    }
    if localvoice::MODELS.iter().any(|m| m.0 == voice_model) {
        s.voice_model = voice_model;
    }
    if let Some(p) = provider.filter(|p| brain::preset(p).is_some()) {
        s.provider = p;
    }
    if let Some(m) = provider_model {
        s.provider_model = m.trim().into();
    }
    if let Some(u) = provider_url {
        s.provider_url = u.trim().into();
    }
    settings::save(&app, &s)?;
    if let Some(k) = provider_key {
        settings::set_provider_key(&s.provider, &k)?;
    }
    if let Some(k) = api_key {
        settings::set_api_key(&k)?;
    }
    if let Some(k) = jev_key {
        settings::set_jev_key(&k)?;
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
fn download_voice_model(app: AppHandle, name: String) {
    localvoice::download(&app, &name);
}

#[tauri::command]
fn stop_listening() {
    voice::stop();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let shortcut = Shortcut::new(Some(Modifiers::CONTROL), Code::Space);
    let talk = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::Space);
    let mut builder = tauri::Builder::default();
    // Test runs (OPENDIVE_*TEST) may run beside an installed copy.
    if ["OPENDIVE_VOICETEST", "OPENDIVE_SELFTEST", "OPENDIVE_MODELTEST"].iter().all(|k| std::env::var_os(k).is_none()) {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| expand(app)));
    }
    builder
        .manage(Mutex::new(Memory::default()) as SharedMemory)
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |app, sc, ev| {
                    if ev.state() != ShortcutState::Pressed {
                        return;
                    }
                    if sc == &talk {
                        // Push-to-talk: the pill shows what you say; no window takes focus.
                        voice::start(app);
                    } else {
                        toggle(app);
                    }
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![open_privacy_settings, start_listening, stop_listening, run_text, plan_text, cancel_run, answer_confirm, resume_run, session_state, get_settings, save_settings, set_layout, collapse_window, download_voice_model])
        .setup(move |app| {
            // The one owner of run state: every start, stop, answer and pause goes through it.
            let run_app = app.handle().clone();
            let note_app = app.handle().clone();
            app.manage(session::Handle::spawn(
                std::sync::Arc::new(move |ctx, text, mode| plan::run(&run_app, ctx, text, mode)),
                std::sync::Arc::new(move |state, generation| {
                    let _ = note_app.emit("session", serde_json::json!({ "state": state, "generation": generation }));
                }),
                std::sync::Arc::new(input::release_all),
            ));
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
                let mode = std::env::var("OPENDIVE_SELFTEST_MODE").unwrap_or_else(|_| "dry-run".into());
                let _ = app.state::<session::Handle>().start(&phrase, &mode);
            }

            if std::env::var_os("OPENDIVE_MODELTEST").is_some() {
                app.listen("voice-model", |ev| eprintln!("MODEL {}", ev.payload()));
                localvoice::download(app.handle(), "base.en");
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

            // Start as the small pill at the top of the screen, never taking focus.
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_focusable(false);
                place(&w);
                let _ = w.show();
            }
            Ok(())
        })
        .on_window_event(|window, ev| match ev {
            WindowEvent::Moved(pos) => {
                if let Ok(size) = window.outer_size() {
                    CENTER_X.store(pos.x + size.width as i32 / 2, Ordering::Relaxed);
                    TOP_Y.store(pos.y, Ordering::Relaxed);
                }
            }
            WindowEvent::Focused(true) => HAD_FOCUS.store(true, Ordering::Relaxed),
            // Clicking elsewhere collapses the panel to the pill (only after it has really had
            // focus, and not in the first moments after it opened).
            WindowEvent::Focused(false)
                if HAD_FOCUS.swap(false, Ordering::Relaxed)
                    && EXPANDED.load(Ordering::Relaxed)
                    && !KEEP_OPEN.load(Ordering::Relaxed)
                    && std::env::var_os("OPENDIVE_PIN").is_none()
                    && now_ms().saturating_sub(SHOWN_AT_MS.load(Ordering::Relaxed)) > 800 =>
            {
                EXPANDED.store(false, Ordering::Relaxed);
                let _ = window.set_focusable(false);
                let _ = window.emit("collapse", ());
            }
            // Alt+F4 never closes the notch; use the tray menu to quit.
            WindowEvent::CloseRequested { api, .. } => api.prevent_close(),
            _ => {}
        })
        .run(tauri::generate_context!())
        .expect("error while running OpenDive");
}
