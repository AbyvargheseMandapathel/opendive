//! The safety gate: every command a model writes passes through here before it runs.

use crate::instant::Action;

pub const MAX_COMMANDS: usize = 12;
pub const MAX_WAIT_MS: u64 = 3000;

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Allow,
    /// Runs only after the user says yes.
    Confirm(String),
    Block(String),
}

fn has(keys: &[String], want: &[&str]) -> bool {
    want.iter().all(|w| keys.iter().any(|k| k == w))
}

pub fn check(action: &Action) -> Verdict {
    match action {
        Action::Press(keys) => {
            let k: Vec<String> = keys.iter().map(|s| s.to_lowercase()).collect();
            if has(&k, &["ctrl", "alt", "delete"]) || has(&k, &["ctrl", "shift", "esc"]) {
                return Verdict::Block("system security keys are never sent".into());
            }
            if has(&k, &["alt", "f4"]) {
                return Verdict::Confirm("Alt+F4 closes the current window".into());
            }
            if has(&k, &["ctrl", "w"]) || has(&k, &["ctrl", "shift", "w"]) {
                return Verdict::Confirm("this closes the current tab or window".into());
            }
            if has(&k, &["win", "r"]) || has(&k, &["win", "x"]) {
                return Verdict::Confirm("this opens a system run or power menu".into());
            }
            if has(&k, &["shift", "delete"]) {
                return Verdict::Confirm("Shift+Delete deletes permanently".into());
            }
            Verdict::Allow
        }
        Action::Open(name) => {
            let n = name.to_lowercase();
            let bad_ext = [".bat", ".cmd", ".ps1", ".vbs", ".js", ".msi", ".scr", ".reg", ".lnk", ".exe"];
            if n.contains('\\') || n.contains('/') || n.contains(':') || bad_ext.iter().any(|e| n.ends_with(e)) {
                return Verdict::Block("only app names are allowed, not paths or files".into());
            }
            Verdict::Allow
        }
        Action::Wait(ms) if *ms > MAX_WAIT_MS => Verdict::Block("wait is too long".into()),
        Action::Type(t) if t.len() > 500 => Verdict::Block("text is too long".into()),
        _ => Verdict::Allow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn press(s: &str) -> Action {
        Action::Press(s.split('+').map(String::from).collect())
    }
    #[test]
    fn gate() {
        assert_eq!(check(&press("ctrl+t")), Verdict::Allow);
        assert!(matches!(check(&press("alt+f4")), Verdict::Confirm(_)));
        assert!(matches!(check(&press("ctrl+alt+delete")), Verdict::Block(_)));
        assert!(matches!(check(&Action::Open("C:\\x.exe".into())), Verdict::Block(_)));
        assert_eq!(check(&Action::Open("notepad".into())), Verdict::Allow);
        assert!(matches!(check(&Action::Wait(9000)), Verdict::Block(_)));
    }
}
