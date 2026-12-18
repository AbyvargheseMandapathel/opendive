//! Windows UI Automation: read the foreground app's controls as names, so the
//! model can say `click "Save"` or `click #7` instead of guessing pixels.
//!
//! Three jobs:
//! - `refresh` lists the visible, usable controls of the foreground window, each with
//!   a number, a role, a name and a screen position.
//! - `resolve` turns `#7` or `"Save"` from the latest list into a screen point.
//! - `labels_at` says what is under any point (and its parents), so even a click at raw
//!   coordinates can be checked against the safety gate by what it would press.
//!
//! All COM work runs on a short-lived thread with a timeout, so a slow app can never hang a run.

use serde::Serialize;
use std::sync::Mutex;
use std::time::Duration;

const MAX_ELEMENTS: usize = 120;
const TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Element {
    pub id: usize,
    pub role: &'static str,
    pub name: String,
    /// Centre of the control, in screen pixels.
    pub x: i32,
    pub y: i32,
    pub enabled: bool,
}

struct Snapshot {
    epoch: u64,
    items: Vec<Element>,
}

static STORE: Mutex<Snapshot> = Mutex::new(Snapshot { epoch: 0, items: Vec::new() });
/// Where the last resolved element sits and what it was called, checked again just before the click.
static EXPECT: Mutex<Option<((i32, i32), String)>> = Mutex::new(None);

/// The id of the newest element list. A command that names an element is only valid against it.
pub fn latest_epoch() -> u64 {
    STORE.lock().unwrap().epoch
}

/// The role we expose for a UIA control type, or `None` for things not worth clicking.
pub fn role_of(control_type: i32) -> Option<&'static str> {
    Some(match control_type {
        50000 => "button",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "edit",
        50005 => "link",
        50007 => "listitem",
        50011 => "menuitem",
        50013 => "radio",
        50015 => "slider",
        50019 => "tab",
        50024 => "treeitem",
        50031 => "splitbutton",
        50030 => "document",
        _ => return None,
    })
}

/// Controls worth listing: usable roles that have a name, plus unnamed text boxes.
fn worth_listing(role: &str, name: &str) -> bool {
    !name.trim().is_empty() || matches!(role, "edit" | "combobox" | "document")
}

fn clean(name: &str) -> String {
    let n: String = name.split_whitespace().collect::<Vec<_>>().join(" ");
    n.replace('"', "'").chars().take(60).collect()
}

/// The list as the model reads it.
pub fn prompt_list(items: &[Element]) -> String {
    items
        .iter()
        .map(|e| {
            let off = if e.enabled { "" } else { " (disabled)" };
            if e.name.is_empty() { format!("#{} {}{off}", e.id, e.role) } else { format!("#{} {} \"{}\"{off}", e.id, e.role, e.name) }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Find an element in the latest list by number or by name (exact first, then contains).
pub fn resolve(by_id: Option<usize>, by_name: Option<&str>) -> Option<Element> {
    let s = STORE.lock().unwrap();
    pick(&s.items, by_id, by_name)
}

fn pick(items: &[Element], by_id: Option<usize>, by_name: Option<&str>) -> Option<Element> {
    if let Some(id) = by_id {
        return items.iter().find(|e| e.id == id).cloned();
    }
    let want = by_name?.trim().to_lowercase();
    let usable = || items.iter().filter(|e| e.enabled);
    usable().find(|e| e.name.to_lowercase() == want).or_else(|| usable().find(|e| e.name.to_lowercase().contains(&want))).cloned()
}

/// Remember what we expect to find at a point just before clicking it.
pub fn expect_at(x: i32, y: i32, name: &str) {
    *EXPECT.lock().unwrap() = Some(((x, y), name.to_string()));
}

/// If a click at this point was aimed at a named element, say what it was.
pub fn expectation(x: i32, y: i32) -> Option<String> {
    EXPECT.lock().unwrap().as_ref().filter(|(p, _)| *p == (x, y)).map(|(_, n)| n.clone())
}

/// True when the thing under the point still carries the name we aimed at.
pub fn still_there(x: i32, y: i32, name: &str) -> bool {
    let want = name.to_lowercase();
    labels_at(x, y).iter().any(|l| l.to_lowercase() == want)
}

/// List the foreground window's controls and make them the current list.
pub fn refresh() -> Result<(u64, Vec<Element>), String> {
    let items = on_thread(imp::snapshot)?;
    let mut s = STORE.lock().unwrap();
    s.epoch += 1;
    s.items = items.clone();
    Ok((s.epoch, items))
}

/// The names of whatever is under the point: the control itself, then up to three parents.
pub fn labels_at(x: i32, y: i32) -> Vec<String> {
    on_thread(move || imp::labels_at(x, y)).unwrap_or_default()
}

fn on_thread<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(TIMEOUT).map_err(|_| "the app took too long to describe itself".to_string())?
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
    use windows::Win32::UI::Accessibility::*;

    fn automation() -> Result<IUIAutomation, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())
        }
    }

    pub fn snapshot() -> Result<Vec<Element>, String> {
        let hwnd = crate::input::foreground_hwnd();
        if hwnd == 0 || crate::input::is_own_window(hwnd) {
            return Err("no other app window is in front".into());
        }
        unsafe {
            let uia = automation()?;
            let root = uia.ElementFromHandle(HWND(hwnd as *mut core::ffi::c_void)).map_err(|e| e.to_string())?;
            let cache = uia.CreateCacheRequest().map_err(|e| e.to_string())?;
            for p in [UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_BoundingRectanglePropertyId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId] {
                cache.AddProperty(p).map_err(|e| e.to_string())?;
            }
            let everything = uia.CreateTrueCondition().map_err(|e| e.to_string())?;
            let all = root.FindAllBuildCache(TreeScope_Descendants, &everything, &cache).map_err(|e| e.to_string())?;
            let mut out: Vec<Element> = Vec::new();
            for i in 0..all.Length().unwrap_or(0) {
                let Ok(el) = all.GetElement(i) else { continue };
                if el.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
                    continue;
                }
                let Ok(ct) = el.CachedControlType() else { continue };
                let Some(role) = role_of(ct.0) else { continue };
                let name = clean(&el.CachedName().map(|b| b.to_string()).unwrap_or_default());
                if !worth_listing(role, &name) {
                    continue;
                }
                let Ok(r) = el.CachedBoundingRectangle() else { continue };
                if r.right - r.left < 2 || r.bottom - r.top < 2 {
                    continue;
                }
                let enabled = el.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
                out.push(Element { id: 0, role, name, x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2, enabled });
            }
            // Reading order: top to bottom, then left to right (rows within 12 px count as one row).
            out.sort_by_key(|e| (e.y / 12, e.x));
            out.truncate(MAX_ELEMENTS);
            for (i, e) in out.iter_mut().enumerate() {
                e.id = i + 1;
            }
            Ok(out)
        }
    }

    pub fn labels_at(x: i32, y: i32) -> Result<Vec<String>, String> {
        unsafe {
            let uia = automation()?;
            let mut el = uia.ElementFromPoint(POINT { x, y }).map_err(|e| e.to_string())?;
            let walker = uia.ControlViewWalker().map_err(|e| e.to_string())?;
            let mut names = Vec::new();
            for _ in 0..4 {
                if let Ok(n) = el.CurrentName() {
                    let n = clean(&n.to_string());
                    if !n.is_empty() {
                        names.push(n);
                    }
                }
                match walker.GetParentElement(&el) {
                    Ok(p) => el = p,
                    Err(_) => break,
                }
            }
            Ok(names)
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn snapshot() -> Result<Vec<Element>, String> {
        Err("UI Automation needs Windows".into())
    }
    pub fn labels_at(_x: i32, _y: i32) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(id: usize, role: &'static str, name: &str, enabled: bool) -> Element {
        Element { id, role, name: name.into(), x: id as i32 * 10, y: 5, enabled }
    }

    #[test]
    fn roles_and_listing() {
        assert_eq!(role_of(50000), Some("button"));
        assert_eq!(role_of(50020), None); // plain text is not clickable
        assert!(worth_listing("edit", ""));
        assert!(!worth_listing("button", "  "));
        assert_eq!(clean("  Save\n  as…  "), "Save as…");
    }

    #[test]
    fn resolves_by_id_and_name() {
        let items = vec![el(1, "button", "Save", true), el(2, "button", "Save as", true), el(3, "button", "Cancel", false)];
        assert_eq!(pick(&items, Some(2), None).unwrap().name, "Save as");
        assert_eq!(pick(&items, None, Some("save")).unwrap().id, 1); // exact beats contains
        assert_eq!(pick(&items, None, Some("as")).unwrap().id, 2);
        assert!(pick(&items, None, Some("cancel")).is_none()); // disabled controls are not clickable
        assert!(pick(&items, Some(9), None).is_none());
    }

    #[test]
    fn list_reads_cleanly() {
        let l = prompt_list(&[el(1, "button", "Save", true), el(2, "edit", "", true), el(3, "link", "Help", false)]);
        assert_eq!(l, "#1 button \"Save\"\n#2 edit\n#3 link \"Help\" (disabled)");
    }
}
