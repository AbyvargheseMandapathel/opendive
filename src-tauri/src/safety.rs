//! The safety gate: every command a model writes passes through here before it runs.

use crate::instant::Action;

pub const MAX_COMMANDS: usize = 12;
pub const MAX_WAIT_MS: u64 = 3000;
/// The same action may run this many times in a row before the run is stopped.
pub const MAX_REPEATS: usize = 3;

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

/// Typed text that looks like a destructive shell command. Keyword matching is a
/// heuristic and will miss things; Esc and the confirm prompt remain the real controls.
fn risky_text(text: &str) -> Option<String> {
    let t = text.to_lowercase();
    let words: Vec<&str> = t.split(|c: char| !c.is_alphanumeric() && c != '-').filter(|w| !w.is_empty()).collect();
    let first = words.first().copied().unwrap_or("");
    let destructive = ["rm", "del", "erase", "rmdir", "rd", "diskpart", "shutdown", "taskkill", "sudo", "mkfs"];
    if destructive.contains(&first) {
        return Some(format!("typing a \u{201c}{first}\u{201d} command could delete or change things"));
    }
    if t.contains("remove-item") || t.contains("git push --force") || t.contains("git push -f") || t.contains("git reset --hard") || t.contains("drop table") || t.contains("drop database") {
        return Some("this text looks like a destructive command".into());
    }
    None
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
            if has(&k, &["shift", "delete"]) || has(&k, &["ctrl", "shift", "delete"]) {
                return Verdict::Confirm("this deletes permanently or clears browsing data".into());
            }
            if has(&k, &["win", "l"]) {
                return Verdict::Confirm("this locks the PC".into());
            }
            if has(&k, &["ctrl", "enter"]) || has(&k, &["alt", "enter"]) {
                return Verdict::Confirm("this may send or submit what is on screen".into());
            }
            Verdict::Allow
        }
        Action::Type(t) if t.len() <= 500 => match risky_text(t) {
            Some(why) => Verdict::Confirm(why),
            None => Verdict::Allow,
        },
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
        assert!(matches!(check(&press("win+l")), Verdict::Confirm(_)));
        assert!(matches!(check(&Action::Type("rm -rf /".into())), Verdict::Confirm(_)));
        assert!(matches!(check(&Action::Type("git push --force".into())), Verdict::Confirm(_)));
        assert_eq!(check(&Action::Type("hello world".into())), Verdict::Allow);
        assert_eq!(check(&Action::Type("format my essay nicely".into())), Verdict::Allow);
    }
}
