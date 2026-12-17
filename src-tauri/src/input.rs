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
            sleep(Duration::from_millis(*ms));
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

#[allow(dead_code)]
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
    std::process::Command::new("cmd")
        .args(["/C", "start", "", name])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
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
