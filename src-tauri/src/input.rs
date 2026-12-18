//! Synthetic input and foreground-app lookup (Windows).

use crate::instant::{Action, ClickButton};
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use std::{thread::sleep, time::Duration};

pub fn key_from_name(name: &str) -> Option<Key> {
    Some(match name {
        "ctrl" => Key::Control,
        "alt" => Key::Alt,
        "shift" => Key::Shift,
        "win" => Key::Meta,
        "enter" => Key::Return,
        "tab" => Key::Tab,
        "esc" => Key::Escape,
        "space" => Key::Space,
        "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "up" => Key::UpArrow,
        "down" => Key::DownArrow,
        "left" => Key::LeftArrow,
        "right" => Key::RightArrow,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "f1" => Key::F1,
        "f2" => Key::F2,
        "f3" => Key::F3,
        "f4" => Key::F4,
        "f5" => Key::F5,
        "f6" => Key::F6,
        "f7" => Key::F7,
        "f8" => Key::F8,
        "f9" => Key::F9,
        "f10" => Key::F10,
        "f11" => Key::F11,
        "f12" => Key::F12,
        s if s.chars().count() == 1 => Key::Unicode(s.chars().next()?),
        _ => return None,
    })
}

/// Run one action against whatever window has focus.
pub fn execute(action: &Action) -> Result<(), String> {
    match action {
        Action::Wait(ms) => {
            // Sleep in short slices so Esc stops a wait right away.
            let mut left = *ms;
            while left > 0 {
                if esc_down() {
                    return Err("stopped".into());
                }
                let step = left.min(50);
                sleep(Duration::from_millis(step));
                left -= step;
            }
            return Ok(());
        }
        Action::Open(name) => return open_app(name),
        _ => {}
    }
    let mut e = Enigo::new(&Settings::default()).map_err(|e| e.to_string())?;
    match action {
        Action::Scroll(n) => e.scroll(*n, Axis::Vertical).map_err(|e| e.to_string()),
        Action::Click { button, double } => {
            let b = match button {
                ClickButton::Left => Button::Left,
                ClickButton::Right => Button::Right,
            };
            e.button(b, Direction::Click).map_err(|e| e.to_string())?;
            if *double {
                sleep(Duration::from_millis(60));
                e.button(b, Direction::Click).map_err(|e| e.to_string())?;
            }
            Ok(())
        }
        Action::Type(text) => e.text(text).map_err(|e| e.to_string()),
        Action::Drag(points) => drag_path(&mut e, points),
        Action::Draw(strokes) => {
            for st in strokes {
                if esc_down() {
                    return Err("stopped".into());
                }
                drag_path(&mut e, st)?;
                sleep(Duration::from_millis(25));
            }
            Ok(())
        }
        Action::At { x, y, click } => {
            e.move_mouse(*x, *y, Coordinate::Abs).map_err(|e| e.to_string())?;
            if let Some((button, double)) = click {
                sleep(Duration::from_millis(40));
                let b = match button {
                    ClickButton::Left => Button::Left,
                    ClickButton::Right => Button::Right,
                };
                e.button(b, Direction::Click).map_err(|e| e.to_string())?;
                if *double {
                    sleep(Duration::from_millis(60));
                    e.button(b, Direction::Click).map_err(|e| e.to_string())?;
                }
            }
            Ok(())
        }
        Action::Wait(_) | Action::Open(_) => Ok(()),
        Action::Press(keys) => {
            let keys: Vec<Key> = keys
                .iter()
                .map(|k| key_from_name(k).ok_or_else(|| format!("unknown key {k}")))
                .collect::<Result<_, _>>()?;
            let (last, mods) = keys.split_last().ok_or("empty chord")?;
            for m in mods {
                e.key(*m, Direction::Press).map_err(|e| e.to_string())?;
            }
            let res = e.key(*last, Direction::Click).map_err(|e| e.to_string());
            for m in mods.iter().rev() {
                let _ = e.key(*m, Direction::Release);
            }
            res
        }
    }
}

/// Let go of every mouse button and modifier key. Called whenever a run ends, however it ends,
/// so a stopped drag or half-sent shortcut never leaves something held down.
pub fn release_all() {
    if let Ok(mut e) = Enigo::new(&Settings::default()) {
        for b in [Button::Left, Button::Right, Button::Middle] {
            let _ = e.button(b, Direction::Release);
        }
        for k in [Key::Control, Key::Shift, Key::Alt, Key::Meta] {
            let _ = e.key(k, Direction::Release);
        }
    }
}

pub fn pointer() -> Option<(i32, i32)> {
    Enigo::new(&Settings::default()).ok()?.location().ok()
}

#[allow(dead_code)]
pub fn move_pointer(x: i32, y: i32) {
    if let Ok(mut e) = Enigo::new(&Settings::default()) {
        let _ = e.move_mouse(x, y, Coordinate::Abs);
    }
}

/// Process name of the foreground window, e.g. `chrome.exe`.
#[cfg(windows)]
pub fn foreground_app() -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().map(|s| s.to_string())
    }
}

#[cfg(not(windows))]
pub fn foreground_app() -> Option<String> {
    None
}

/// Launch an app or folder by name through the shell (`start`). The name has
/// already passed the safety gate; no shell metacharacters can reach here.
fn open_app(name: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    // Prefer the Start-menu shortcut that matches what was asked for, so "brave" opens Brave
    // even when the app is not registered under a short name.
    let target = start_menu_shortcut(name).map(|p| p.display().to_string()).unwrap_or_else(|| name.to_string());
    std::process::Command::new("cmd")
        .args(["/C", "start", "", &target])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The best-matching Start-menu shortcut: exact name, then a name starting with it, then containing it.
fn start_menu_shortcut(name: &str) -> Option<std::path::PathBuf> {
    fn walk(dir: &std::path::Path, depth: u8, out: &mut Vec<std::path::PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if depth > 0 {
                    walk(&p, depth - 1, out);
                }
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
                out.push(p);
            }
        }
    }
    let want = name.trim().to_lowercase();
    if want.is_empty() || want.contains(['\\', '/', ':']) {
        return None;
    }
    let mut roots = Vec::new();
    if let Some(d) = std::env::var_os("ProgramData") {
        roots.push(std::path::PathBuf::from(d).join("Microsoft/Windows/Start Menu/Programs"));
    }
    if let Some(d) = std::env::var_os("APPDATA") {
        roots.push(std::path::PathBuf::from(d).join("Microsoft/Windows/Start Menu/Programs"));
    }
    let mut all = Vec::new();
    for r in &roots {
        walk(r, 2, &mut all);
    }
    let stem = |p: &std::path::PathBuf| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    let rank = |p: &std::path::PathBuf| {
        let n = stem(p);
        if n == want { 0 } else if n.starts_with(&want) { 1 } else if n.contains(&want) && !n.contains("uninstall") { 2 } else { 9 }
    };
    all.into_iter().filter(|p| rank(p) < 9).min_by_key(|p| (rank(p), stem(p).len()))
}

/// True while Esc is held down (the global kill-switch during a run).
#[cfg(windows)]
pub fn esc_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0 }
}
#[cfg(not(windows))]
pub fn esc_down() -> bool {
    false
}

/// The foreground window handle, as a plain number (0 = none).
#[cfg(windows)]
pub fn foreground_hwnd() -> isize {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe { GetForegroundWindow().0 as isize }
}

/// True when the window belongs to this process.
#[cfg(windows)]
pub fn is_own_window(h: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(HWND(h as *mut core::ffi::c_void), Some(&mut pid));
        pid == std::process::id()
    }
}

/// Give keyboard focus back to a window.
#[cfg(windows)]
pub fn focus_hwnd(h: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    unsafe {
        let _ = SetForegroundWindow(HWND(h as *mut core::ffi::c_void));
    }
}

#[cfg(not(windows))]
pub fn foreground_hwnd() -> isize { 0 }
#[cfg(not(windows))]
pub fn is_own_window(_h: isize) -> bool { false }
#[cfg(not(windows))]
pub fn focus_hwnd(_h: isize) {}

#[cfg(test)]
mod tests {
    #[test]
    fn rejects_paths() {
        assert!(super::start_menu_shortcut("C:\\evil.exe").is_none());
        assert!(super::start_menu_shortcut("").is_none());
    }
}

/// Hold the left button and move through the points in small steps, then let go.
fn drag_path(e: &mut Enigo, points: &[(i32, i32)]) -> Result<(), String> {
    let Some(&(x0, y0)) = points.first() else { return Ok(()) };
    e.move_mouse(x0, y0, Coordinate::Abs).map_err(|e| e.to_string())?;
    sleep(Duration::from_millis(40));
    e.button(Button::Left, Direction::Press).map_err(|e| e.to_string())?;
    sleep(Duration::from_millis(30));
    let mut res = Ok(());
    let mut prev = (x0, y0);
    'path: for &(x, y) in &points[1..] {
        let dist = (((x - prev.0).pow(2) + (y - prev.1).pow(2)) as f64).sqrt();
        let steps = ((dist / 10.0).ceil() as i32).max(1);
        for i in 1..=steps {
            let nx = prev.0 + (x - prev.0) * i / steps;
            let ny = prev.1 + (y - prev.1) * i / steps;
            if let Err(err) = e.move_mouse(nx, ny, Coordinate::Abs) {
                res = Err(err.to_string());
                break 'path;
            }
            sleep(Duration::from_millis(5));
        }
        prev = (x, y);
    }
    let _ = e.button(Button::Left, Direction::Release);
    res
}
