//! Instant commands: short phrases that map straight to an action, with no
//! model, network or key. Anything that is not clearly one of these returns
//! `None` and goes to the planner.
//!
//! Approach: clean the phrase (drop filler words), split it into lowercase
//! words, and dispatch on the first word. Fixed phrases such as "reload" or
//! "select all" come from a small vocabulary table instead of patterns.

use std::sync::Mutex;
use std::time::{Duration, Instant};

const REPEAT_WINDOW: Duration = Duration::from_secs(15);
const DEFAULT_NOTCHES: i32 = 3;
const MAX_NOTCHES: i32 = 30;
const NOTCHES_PER_PAGE: i32 = 7;
const MAX_PAGES: i32 = 10;
const MAX_TYPED_CHARS: usize = 500;
/// Unquoted `type` text longer than this goes to the planner: it is probably a task.
const MAX_UNQUOTED_WORDS: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Wheel notches; positive scrolls down.
    Scroll(i32),
    Press(Vec<String>),
    Click { button: ClickButton, double: bool },
    Type(String),
    /// Launch an app by name (planner only).
    Open(String),
    /// Pause in milliseconds (planner only).
    Wait(u64),
    /// Move the pointer to a screen pixel and optionally click (planner only).
    At { x: i32, y: i32, click: Option<(ClickButton, bool)> },
    /// Hold the left button down and move through these screen points (drawing, selecting, sliders).
    Drag(Vec<(i32, i32)>),
    /// Several strokes in a row, each with the button held (a whole drawing in one step).
    Draw(Vec<Vec<(i32, i32)>>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClickButton {
    Left,
    Right,
}

#[derive(Clone, Debug)]
pub struct Matched {
    /// The cleaned phrase.
    pub heard: String,
    /// Past-tense description of what ran.
    pub label: String,
    pub action: Action,
}

#[derive(Default)]
pub struct Memory {
    last_scroll: Option<(Instant, i32)>,
}

pub type SharedMemory = Mutex<Memory>;

// ------------------------------------------------------------ vocabulary

struct Shortcut {
    phrases: &'static [&'static str],
    keys: &'static [&'static str],
    label: &'static str,
    /// Meaningless (or harmful) outside a web browser.
    browser_only: bool,
}

const SHORTCUTS: &[Shortcut] = &[
    Shortcut { phrases: &["find", "find on page", "find in page", "search page", "search this page", "open find"], keys: &["ctrl", "f"], label: "Opened find", browser_only: true },
    Shortcut { phrases: &["back", "go back"], keys: &["alt", "left"], label: "Went back", browser_only: true },
    Shortcut { phrases: &["go forward"], keys: &["alt", "right"], label: "Went forward", browser_only: true },
    Shortcut { phrases: &["reload", "refresh", "reload page", "refresh page", "reload the page", "refresh the page"], keys: &["ctrl", "r"], label: "Reloaded", browser_only: true },
    Shortcut { phrases: &["full screen", "fullscreen", "go full screen", "go fullscreen", "make it full screen", "exit full screen", "leave full screen", "exit fullscreen", "leave fullscreen"], keys: &["f11"], label: "Toggled full screen", browser_only: true },
    Shortcut { phrases: &["maximize", "maximise", "maximize window", "maximize the window"], keys: &["win", "up"], label: "Maximized the window", browser_only: false },
    Shortcut { phrases: &["minimize", "minimise", "minimize window", "minimize the window"], keys: &["win", "down"], label: "Minimized the window", browser_only: false },
    Shortcut { phrases: &["new tab", "open new tab", "open a new tab"], keys: &["ctrl", "t"], label: "Opened a new tab", browser_only: true },
    Shortcut { phrases: &["undo", "undo that", "undo it"], keys: &["ctrl", "z"], label: "Undid that", browser_only: false },
    Shortcut { phrases: &["redo", "redo that"], keys: &["ctrl", "y"], label: "Redid that", browser_only: false },
    Shortcut { phrases: &["copy", "copy that"], keys: &["ctrl", "c"], label: "Copied", browser_only: false },
    Shortcut { phrases: &["cut", "cut that"], keys: &["ctrl", "x"], label: "Cut", browser_only: false },
    Shortcut { phrases: &["paste", "paste that"], keys: &["ctrl", "v"], label: "Pasted", browser_only: false },
    Shortcut { phrases: &["select all"], keys: &["ctrl", "a"], label: "Selected all", browser_only: false },
];

const BROWSER_EXES: &[&str] = &[
    "chrome", "msedge", "edge", "firefox", "brave", "opera", "vivaldi", "arc", "chromium", "zen", "librewolf",
    "waterfox", "floorp", "thorium", "tor browser", "duckduckgo", "comet", "dia", "yandex", "whale",
];

/// True when `app` (a process name such as `chrome.exe`) is a known web browser.
pub fn is_browser(app: Option<&str>) -> bool {
    let Some(app) = app else { return false };
    let name = app.trim().to_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name).trim();
    BROWSER_EXES.contains(&name)
}

// ------------------------------------------------------------ cleaning

const OPENERS: &[&str] = &["please", "hey opendive", "opendive", "can you", "could you", "would you", "go ahead and"];

/// Strip `prefix` (case-insensitive, whole words) and any separator after it.
fn strip_word_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    let rest = &s[prefix.len()..];
    match rest.chars().next() {
        None => Some(rest),
        Some(c) if c.is_whitespace() || c == ',' => Some(rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',')),
        _ => None,
    }
}

fn clean(text: &str) -> String {
    let mut s = text.trim().trim_end_matches(['.', '!']).trim();
    'again: loop {
        for opener in OPENERS {
            if let Some(rest) = strip_word_prefix(s, opener) {
                s = rest;
                continue 'again;
            }
        }
        break;
    }
    let lower = s.to_lowercase();
    if lower.ends_with(" please") {
        s = s[..s.len() - " please".len()].trim_end_matches(',').trim_end();
    }
    s.to_string()
}

fn number(word: &str) -> Option<i32> {
    const WORDS: [&str; 10] = ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];
    if let Some(i) = WORDS.iter().position(|w| *w == word) {
        return Some(i as i32 + 1);
    }
    word.parse().ok()
}

fn keys(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

// ------------------------------------------------------------ parsing

/// Read `text` as an instant command. `app` is the foreground process name
/// (`None` = unknown); browser-only shortcuts match only in a browser.
pub fn parse(text: &str, app: Option<&str>, memory: &SharedMemory) -> Option<Matched> {
    let heard = clean(text);
    if heard.is_empty() {
        return None;
    }
    let lower = heard.to_lowercase().replace("-click", " click");
    let words: Vec<&str> = lower.split_whitespace().collect();
    let mut mem = memory.lock().ok()?;

    let hit = |label: String, action: Action| Some(Matched { heard: heard.clone(), label, action });

    // Fixed phrases first.
    if let Some(sc) = SHORTCUTS.iter().find(|s| s.phrases.contains(&lower.as_str())) {
        if sc.browser_only && !is_browser(app) {
            return None;
        }
        return hit(sc.label.into(), Action::Press(keys(sc.keys)));
    }

    match words[0] {
        "type" => {
            let body = heard.get(4..)?.trim();
            let quoted = body.len() >= 2 && body.starts_with(['"', '\u{201c}']) && body.ends_with(['"', '\u{201d}']);
            let body = if quoted { &body[body.chars().next()?.len_utf8()..body.len() - body.chars().last()?.len_utf8()] } else { body };
            let plain_words = body.split_whitespace().count();
            let sentence = body.contains([',', ';', ':', '!', '?']);
            if body.is_empty() || body.chars().count() > MAX_TYPED_CHARS {
                return None;
            }
            if !quoted && (plain_words > MAX_UNQUOTED_WORDS || sentence) {
                return None;
            }
            hit(format!("Typed \u{201c}{body}\u{201d}"), Action::Type(body.to_string()))
        }

        "press" | "hit" => {
            let chord = parse_combo(&words[1..].join(" "))?;
            hit(format!("Pressed {}", chord.join("+")), Action::Press(chord))
        }

        "scroll" | "go" | "move" if words.len() >= 2 && matches!(words[1], "up" | "down") => {
            let sign = if words[1] == "up" { -1 } else { 1 };
            let dir = words[1];
            let notches = scroll_amount(&words[2..])?;
            let n = sign * notches.0;
            mem.last_scroll = Some((Instant::now(), n));
            hit(format!("Scrolled {dir} {}", notches.1), Action::Scroll(n))
        }

        "page" if words.len() == 2 && matches!(words[1], "up" | "down") => {
            let key = if words[1] == "up" { "pageup" } else { "pagedown" };
            hit(format!("Pressed {key}"), Action::Press(keys(&[key])))
        }

        "again" | "repeat" | "more" | "once" | "another" | "one" | "next" | "a"
            if is_repeat(&words) =>
        {
            let page = words.last().is_some_and(|w| matches!(*w, "page" | "screen"));
            let half = words == ["a", "little", "more"] || words == ["a", "bit", "more"];
            let recent = mem.last_scroll.filter(|(at, _)| at.elapsed() <= REPEAT_WINDOW).map(|(_, n)| n);
            let n = match recent {
                Some(n) if half => match n / 2 {
                    0 => n.signum(),
                    h => h,
                },
                Some(n) => n,
                None if page => NOTCHES_PER_PAGE,
                None => return None,
            };
            mem.last_scroll = Some((Instant::now(), n));
            hit("Scrolled again".into(), Action::Scroll(n))
        }

        "next" | "previous" | "prev" | "switch" | "go" if tab_target(&words).is_some() => {
            let forward = tab_target(&words)?;
            let (chord, label) = if forward {
                (keys(&["ctrl", "tab"]), "Switched to the next tab")
            } else {
                (keys(&["ctrl", "shift", "tab"]), "Switched to the previous tab")
            };
            hit(label.into(), Action::Press(chord))
        }

        "zoom" if words.len() == 2 && matches!(words[1], "in" | "out") => {
            if words[1] == "in" {
                hit("Zoomed in".into(), Action::Press(keys(&["ctrl", "="])))
            } else {
                hit("Zoomed out".into(), Action::Press(keys(&["ctrl", "-"])))
            }
        }

        "click" | "double" | "right" => {
            let (button, double, rest) = match words[0] {
                "double" => (ClickButton::Left, true, &words[1..]),
                "right" => (ClickButton::Right, false, &words[1..]),
                _ => (ClickButton::Left, false, &words[..]),
            };
            let rest = if rest.first() == Some(&"click") { &rest[1..] } else { return None };
            if !rest.iter().all(|w| matches!(*w, "here" | "there" | "it" | "that")) {
                return None;
            }
            let label = match (button, double) {
                (ClickButton::Right, _) => "Right-clicked at the pointer",
                (_, true) => "Double-clicked at the pointer",
                _ => "Clicked at the pointer",
            };
            hit(label.into(), Action::Click { button, double })
        }

        _ => None,
    }
}

/// "again", "repeat", "more", "once more", "a little more", "another page", "one more page", "next page".
fn is_repeat(words: &[&str]) -> bool {
    matches!(
        words,
        ["again"] | ["repeat"] | ["more"] | ["once", "more"] | ["a", "little", "more"] | ["a", "bit", "more"]
            | ["another"] | ["another", "one"] | ["another", "page"] | ["another", "screen"]
            | ["one", "more", "page"] | ["one", "more", "screen"] | ["next", "page"] | ["next", "screen"]
    )
}

/// `Some(true)` for next tab, `Some(false)` for previous, from phrases like
/// "next tab", "go to the previous tab", "switch to prev tab".
fn tab_target(words: &[&str]) -> Option<bool> {
    let mut w = words;
    if matches!(w.first(), Some(&"go") | Some(&"switch")) && w.get(1) == Some(&"to") {
        w = &w[2..];
    }
    if w.first() == Some(&"the") {
        w = &w[1..];
    }
    match w {
        ["next", "tab"] => Some(true),
        ["previous", "tab"] | ["prev", "tab"] => Some(false),
        _ => None,
    }
}

/// Words after "scroll up|down": returns (notches, description).
fn scroll_amount(rest: &[&str]) -> Option<(i32, String)> {
    let rest: Vec<&str> = match rest {
        ["by", tail @ ..] => tail.to_vec(),
        other => other.to_vec(),
    };
    match rest.as_slice() {
        [] => Some((DEFAULT_NOTCHES, format!("{DEFAULT_NOTCHES} notches"))),
        ["more"] => Some((DEFAULT_NOTCHES, format!("{DEFAULT_NOTCHES} notches"))),
        ["a", "bit"] | ["a", "little"] | ["a", "little", "bit"] | ["little"] => Some((1, "a little".into())),
        ["a", "lot"] => Some((10, "a lot".into())),
        ["half", tail @ ..] if is_page_tail(tail, true) => Some((NOTCHES_PER_PAGE / 2, "half a page".into())),
        [n, unit @ ..] if number(n).is_some() || *n == "a" => {
            let count = if *n == "a" { 1 } else { number(n)? };
            match unit {
                [] => Some((count.clamp(1, MAX_NOTCHES), format!("{} notches", count.clamp(1, MAX_NOTCHES)))),
                [u] if matches!(*u, "times" | "notches" | "steps" | "lines") => {
                    Some((count.clamp(1, MAX_NOTCHES), format!("{} notches", count.clamp(1, MAX_NOTCHES))))
                }
                tail if is_page_tail(tail, false) => {
                    let pages = count.clamp(1, MAX_PAGES);
                    Some((pages * NOTCHES_PER_PAGE, format!("{pages} page{}", if pages == 1 { "" } else { "s" })))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// "page", "pages", "screen", "full page", "a page" (when `after_half`).
fn is_page_tail(tail: &[&str], after_half: bool) -> bool {
    let tail = match tail {
        ["a", rest @ ..] | ["of", "a", rest @ ..] if after_half => rest,
        ["full", rest @ ..] | ["whole", rest @ ..] | ["entire", rest @ ..] => rest,
        other => other,
    };
    matches!(tail, ["page"] | ["pages"] | ["screen"] | ["screens"])
}

/// "cmd+shift+t" or "control shift t" -> ["ctrl","shift","t"]. `cmd` means Ctrl on Windows.
pub fn parse_combo(s: &str) -> Option<Vec<String>> {
    let parts: Vec<String> = s
        .split(|c: char| c == '+' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .map(|p| match p.to_lowercase().as_str() {
            "cmd" | "command" | "control" | "ctrl" => "ctrl".to_string(),
            "option" | "opt" | "alt" => "alt".to_string(),
            "return" | "enter" => "enter".to_string(),
            "escape" | "esc" => "esc".to_string(),
            "meta" | "super" | "windows" | "win" => "win".to_string(),
            other => other.to_string(),
        })
        .collect();
    let valid = !parts.is_empty() && parts.len() <= 4 && parts.iter().all(|p| crate::input::key_from_name(p).is_some());
    valid.then_some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &str, app: Option<&str>) -> Option<Action> {
        parse(s, app, &Mutex::new(Memory::default())).map(|m| m.action)
    }

    #[test]
    fn scrolls() {
        assert_eq!(run("scroll down", None), Some(Action::Scroll(3)));
        assert_eq!(run("Please scroll up 5", None), Some(Action::Scroll(-5)));
        assert_eq!(run("scroll down two pages", None), Some(Action::Scroll(14)));
        assert_eq!(run("scroll up half a page", None), Some(Action::Scroll(-3)));
        assert_eq!(run("scroll down a lot", None), Some(Action::Scroll(10)));
        assert_eq!(run("scroll down 99", None), Some(Action::Scroll(30)));
        assert_eq!(run("scroll sideways", None), None);
        assert_eq!(run("go down 2 pages", None), Some(Action::Scroll(14)));
    }

    #[test]
    fn polite_wrappers() {
        assert_eq!(run("hey OpenDive, could you scroll down please", None), Some(Action::Scroll(3)));
        assert_eq!(run("  opendive scroll up.  ", None), Some(Action::Scroll(-3)));
    }

    #[test]
    fn keys_and_tabs() {
        assert_eq!(run("press cmd+t", None), Some(Action::Press(keys(&["ctrl", "t"]))));
        assert_eq!(run("press control shift t", None), Some(Action::Press(keys(&["ctrl", "shift", "t"]))));
        assert_eq!(run("next tab", None), Some(Action::Press(keys(&["ctrl", "tab"]))));
        assert_eq!(run("go to the previous tab", None), Some(Action::Press(keys(&["ctrl", "shift", "tab"]))));
        assert_eq!(run("zoom out", None), Some(Action::Press(keys(&["ctrl", "-"]))));
        assert_eq!(run("press banana", None), None);
        assert_eq!(run("press a b c d e", None), None);
    }

    #[test]
    fn clicks() {
        assert_eq!(run("click", None), Some(Action::Click { button: ClickButton::Left, double: false }));
        assert_eq!(run("double click", None), Some(Action::Click { button: ClickButton::Left, double: true }));
        assert_eq!(run("right click here", None), Some(Action::Click { button: ClickButton::Right, double: false }));
        assert_eq!(run("click the blue button", None), None);
    }

    #[test]
    fn browser_only_shortcuts() {
        assert_eq!(run("reload", None), None);
        assert!(run("reload", Some("chrome.exe")).is_some());
        assert!(matches!(run("full screen", Some("brave.exe")), Some(a) if a == Action::Press(vec!["f11".into()])));
        assert!(matches!(run("maximize", None), Some(a) if a == Action::Press(vec!["win".into(), "up".into()])));
        assert!(run("go back", Some("Firefox.exe")).is_some());
        assert!(run("undo", None).is_some());
        assert!(run("select all", Some("notepad.exe")).is_some());
    }

    #[test]
    fn typing() {
        assert_eq!(run("type hello", None), Some(Action::Type("hello".into())));
        assert_eq!(run("type \"a longer line, with punctuation!\"", None), Some(Action::Type("a longer line, with punctuation!".into())));
        assert_eq!(run("type a reply to Anna about the meeting", None), None);
        assert_eq!(run("type", None), None);
    }

    #[test]
    fn tasks_go_to_the_model() {
        assert_eq!(run("open the settings and turn on dark mode", None), None);
        assert_eq!(run("search for jev", None), None);
        assert_eq!(run("", None), None);
    }

    #[test]
    fn repeating() {
        let m = Mutex::new(Memory::default());
        assert!(parse("again", None, &m).is_none());
        parse("scroll down 4", None, &m).unwrap();
        assert_eq!(parse("again", None, &m).unwrap().action, Action::Scroll(4));
        assert_eq!(parse("a little more", None, &m).unwrap().action, Action::Scroll(2));
        assert_eq!(parse("another page", None, &Mutex::new(Memory::default())).unwrap().action, Action::Scroll(7));
    }
}
