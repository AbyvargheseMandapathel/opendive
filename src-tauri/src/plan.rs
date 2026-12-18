//! The planner. It sends a phrase (and, optionally, a screenshot) to a model,
//! reads the reply as it streams, and runs each command line the moment it is
//! complete, through the safety gate. With vision on it repeats: look, act,
//! look again, until the model says it is done.

use crate::capture::{self, Frame};
use crate::decide;
use crate::input;
use crate::instant::{self, Action, ClickButton, SharedMemory};
use crate::safety::{self, Verdict, MAX_COMMANDS, MAX_REPEATS};
use crate::settings::{self, Settings};
use crate::session::JobCtx;
use crate::uia;
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

const MAX_ROUNDS: usize = 4;

const BASE_PROMPT: &str = "You control a Windows PC by writing commands, one per line, and nothing else: no prose, no numbering, no code fences.\n\
Commands:\n\
open <app name>        (a Start-menu app name such as notepad, calculator or brave; use exactly the app the user named and never substitute another browser; never a path)\n\
press <chord>          (e.g. press ctrl+l, press enter, press win, press alt+tab; use ctrl, never cmd)\n\
type \"<text>\"          (literal text on one line, in double quotes)\n\
scroll up|down [N]\n\
wait <ms>              (at most 3000, to let an app open)\n\
say <short sentence>   (if the task cannot be done; then stop)\n\
done                   (the task is complete)\n\
Do exactly what the user asked and nothing more. Never open, play, click or change anything they did not ask for.\n\
Useful shortcuts: press f11 makes a browser full screen (hides tabs and toolbar; press it again to leave). press win+up maximizes a window, which is NOT full screen. In a video player press f for full screen.\n\
At most 10 lines per reply.";

const BLIND_EXTRA: &str = "\nclick | double click | right click   (at the current pointer)\n\
You cannot see the screen. Prefer keyboard shortcuts. To open an app: open <name>, then wait 1500. \
To search the web in a browser: press ctrl+l, type \"query\", press enter.";

const ELEMENT_EXTRA: &str = "\nclick #N | double click #N | right click #N | click \"name\"   (a control from the Controls list; ALWAYS prefer these over pixel coordinates, they are exact)";

const VISION_EXTRA: &str = "\nclick <x> <y> | double click <x> <y> | right click <x> <y> | move <x> <y>   (pixels in the screenshot, origin top-left; aim for the centre of the target)\n\
drag <x1> <y1> <x2> <y2> [<x3> <y3> ...]   (hold the left button and move through the points: drawing, selecting, sliders)\n\
clock <x> <y> <radius> [<hour> <minute>]   (draws a complete analogue clock with outline, 12 ticks, numerals and both hands in one command; ALWAYS use it when asked to draw a clock; the time defaults to 10:10)\n\
circle <x> <y> <radius>   (draw a circle outline with the left button held, in screenshot pixels)\n\
To draw, first pick the pencil or brush tool and a visible colour with clicks, then use drag and circle on the canvas. For other drawings use several drag and circle commands, and keep every point inside the canvas.\n\
look                   (end your reply with this when you need to see the result before going on; a fresh screenshot is sent)\n\
You are given a screenshot of the screen. Prefer keyboard shortcuts when they are reliable, and click when you must. \
Never click something you cannot see. Reply `done` as soon as the screenshot shows the task is complete.";

fn system_prompt(vision: bool) -> String {
    format!("{BASE_PROMPT}{ELEMENT_EXTRA}{}", if vision { VISION_EXTRA } else { BLIND_EXTRA })
}

#[derive(Serialize, Clone)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlanEvent {
    Step { text: String, ms: f64, status: String },
    Confirm { reason: String, text: String },
    Note { text: String },
    Done { ms: f64 },
    Error { message: String },
}

thread_local! {
    /// The generation of the run on this thread, stamped on everything it emits.
    static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[derive(Serialize, Clone)]
struct Envelope {
    generation: u64,
    #[serde(flatten)]
    event: PlanEvent,
}

fn emit(app: &AppHandle, e: PlanEvent) {
    let generation = GENERATION.with(|g| g.get());
    let _ = app.emit("plan", Envelope { generation, event: e });
}

/// A thread that is always joined, even on an early exit.
struct Joined<T>(Option<std::thread::JoinHandle<T>>);
impl<T> Joined<T> {
    fn finish(&mut self) -> Option<T> {
        self.0.take().and_then(|h| h.join().ok())
    }
}
impl<T> Drop for Joined<T> {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

static OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^open\s+(.+)$").unwrap());
static WAIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^wait\s+(\d{1,5})(?:\s*ms)?$").unwrap());
static TYPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)^type\s+(.+)$").unwrap());
static SAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)^say\s+(.+)$").unwrap());
/// A click on a listed control: `click #7` or `click "Save"`.
static ELEMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)^(double\s+click|right\s+click|click|move)\s+(?:#(\d{1,3})|"([^"]{1,80})")$"#).unwrap());
static POINT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(double\s+click|right\s+click|click|move)\s+(?:at\s+)?\(?(-?\d{1,5})\s*[, ]\s*(-?\d{1,5})\)?$").unwrap());

static DRAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:drag|draw)\s+(?:from\s+)?(-?\d[\d\s,.()\->to]*)$").unwrap());
static CIRCLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^circle\s+\(?(-?\d{1,5})\s*[, ]\s*(-?\d{1,5})\)?\s+(?:r\s*=?\s*)?(\d{1,5})$").unwrap());

static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^clock\s+\(?(-?\d{1,5})\s*[, ]\s*(-?\d{1,5})\)?\s+(?:r\s*=?\s*)?(\d{2,5})(?:\s+(\d{1,2})\s*[: ]\s*(\d{1,2}))?$").unwrap()
});

/// Stroke font for digits in a 1 x 2 box (y grows downward), each digit a list of polylines.
fn glyph(d: u8) -> &'static [&'static [(f64, f64)]] {
    match d {
        0 => &[&[(0., 0.), (1., 0.), (1., 2.), (0., 2.), (0., 0.)]],
        1 => &[&[(0.5, 0.), (0.5, 2.)], &[(0.1, 0.5), (0.5, 0.)]],
        2 => &[&[(0., 0.), (1., 0.), (1., 1.), (0., 1.), (0., 2.), (1., 2.)]],
        3 => &[&[(0., 0.), (1., 0.), (1., 2.), (0., 2.)], &[(0.2, 1.), (1., 1.)]],
        4 => &[&[(0., 0.), (0., 1.), (1., 1.)], &[(1., 0.), (1., 2.)]],
        5 => &[&[(1., 0.), (0., 0.), (0., 1.), (1., 1.), (1., 2.), (0., 2.)]],
        6 => &[&[(1., 0.), (0., 0.), (0., 2.), (1., 2.), (1., 1.), (0., 1.)]],
        7 => &[&[(0., 0.), (1., 0.), (1., 2.)]],
        8 => &[&[(0., 0.), (1., 0.), (1., 2.), (0., 2.), (0., 0.)], &[(0., 1.), (1., 1.)]],
        _ => &[&[(1., 1.), (0., 1.), (0., 0.), (1., 0.), (1., 2.), (0., 2.)]],
    }
}

/// A complete analogue clock as strokes, in screenshot pixels: outline, 12 ticks, numerals and hands.
fn clock_strokes(cx: f64, cy: f64, r: f64, hour: u32, minute: u32) -> Vec<Vec<(f64, f64)>> {
    let tau = std::f64::consts::TAU;
    // angle 0 = 12 o'clock, clockwise
    let at = |ang: f64, rad: f64| (cx + rad * (ang * tau).sin(), cy - rad * (ang * tau).cos());
    let mut out: Vec<Vec<(f64, f64)>> = Vec::new();
    out.push((0..=64).map(|i| at(i as f64 / 64.0, r)).collect());
    for h in 1..=12 {
        let a = h as f64 / 12.0;
        out.push(vec![at(a, r * 0.90), at(a, r)]);
        // numerals
        let (px, py) = at(a, r * 0.74);
        let digits: Vec<u8> = h.to_string().bytes().map(|b| b - b'0').collect();
        let hgt = r * 0.13;
        let wid = hgt * 0.5;
        let gap = wid * 0.5;
        let total = digits.len() as f64 * wid + (digits.len() as f64 - 1.0) * gap;
        for (i, d) in digits.iter().enumerate() {
            let x0 = px - total / 2.0 + i as f64 * (wid + gap);
            let y0 = py - hgt / 2.0;
            for stroke in glyph(*d) {
                out.push(stroke.iter().map(|(gx, gy)| (x0 + gx * wid, y0 + gy * hgt / 2.0)).collect());
            }
        }
    }
    let m = minute as f64;
    let h = (hour % 12) as f64 + m / 60.0;
    out.push(vec![(cx, cy), at(h / 12.0, r * 0.50)]);
    out.push(vec![(cx, cy), at(m / 60.0, r * 0.75)]);
    out
}

pub(crate) enum Line {
    Act(instant::Matched),
    Say(String),
    Look,
    Done,
    Skip,
    Unknown(String),
}

/// True when a command aims at a listed control instead of at pixels.
pub(crate) fn names_element(raw: &str) -> bool {
    ELEMENT.is_match(raw.trim())
}

pub(crate) fn parse_line(raw: &str, fg: Option<&str>, frame: Option<&Frame>, memory: &SharedMemory) -> Line {
    let t = raw.trim().trim_start_matches(['-', '*', '>', '`']).trim().trim_end_matches('`').trim();
    if t.is_empty() {
        return Line::Skip;
    }
    if t.eq_ignore_ascii_case("done") {
        return Line::Done;
    }
    if t.eq_ignore_ascii_case("look") {
        return Line::Look;
    }
    if let Some(c) = SAY.captures(t) {
        return Line::Say(c[1].trim().to_string());
    }
    if let Some(c) = TYPE.captures(t) {
        let body = c[1].trim().trim_matches(|ch| ch == '"' || ch == '\u{201c}' || ch == '\u{201d}').to_string();
        if body.is_empty() {
            return Line::Unknown(t.into());
        }
        return Line::Act(instant::Matched { heard: t.into(), label: format!("Typed \u{201c}{body}\u{201d}"), action: Action::Type(body) });
    }
    if let Some(c) = OPEN.captures(t) {
        let name = c[1].trim().trim_matches('"').to_string();
        return Line::Act(instant::Matched { heard: t.into(), label: format!("Opened {name}"), action: Action::Open(name) });
    }
    if let Some(c) = WAIT.captures(t) {
        let ms: u64 = c[1].parse().unwrap_or(0);
        return Line::Act(instant::Matched { heard: t.into(), label: format!("Waited {ms} ms"), action: Action::Wait(ms) });
    }
    if let (Some(c), Some(f)) = (CLOCK.captures(t), frame) {
        let (cx, cy, r): (f64, f64, f64) = (c[1].parse().unwrap_or(0.0), c[2].parse().unwrap_or(0.0), c[3].parse().unwrap_or(0.0));
        let (hh, mm) = match (c.get(4), c.get(5)) {
            (Some(h), Some(m)) => (h.as_str().parse().unwrap_or(10), m.as_str().parse().unwrap_or(10)),
            _ => {
                let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                // local time without a timezone crate: use the Windows local offset via the std clock is not available, so default to a classic 10:10 when no time is given
                let _ = secs;
                (10, 10)
            }
        };
        let strokes = clock_strokes(cx, cy, r, hh, mm).into_iter().map(|s| s.into_iter().map(|(x, y)| f.to_screen(x.round() as i32, y.round() as i32)).collect()).collect();
        return Line::Act(instant::Matched { heard: t.into(), label: format!("Drew a clock showing {hh}:{mm:02}"), action: Action::Draw(strokes) });
    }
    if let (Some(c), Some(f)) = (CIRCLE.captures(t), frame) {
        let (cx, cy, r): (f64, f64, f64) = (c[1].parse().unwrap_or(0.0), c[2].parse().unwrap_or(0.0), c[3].parse().unwrap_or(0.0));
        if r >= 2.0 {
            let pts: Vec<(i32, i32)> = (0..=48)
                .map(|i| {
                    let a = i as f64 / 48.0 * std::f64::consts::TAU;
                    f.to_screen((cx + r * a.cos()).round() as i32, (cy + r * a.sin()).round() as i32)
                })
                .collect();
            return Line::Act(instant::Matched { heard: t.into(), label: format!("Drew a circle at {}, {}", &c[1], &c[2]), action: Action::Drag(pts) });
        }
    }
    if let (Some(c), Some(f)) = (DRAG.captures(t), frame) {
        let nums: Vec<i32> = c[1].split(|ch: char| !(ch.is_ascii_digit() || ch == '-')).filter(|x| !x.is_empty() && *x != "-").filter_map(|x| x.parse().ok()).collect();
        if nums.len() >= 4 && nums.len() % 2 == 0 && nums.len() <= 240 {
            let pts: Vec<(i32, i32)> = nums.chunks(2).map(|p| f.to_screen(p[0], p[1])).collect();
            let label = if pts.len() == 2 { format!("Dragged {}, {} to {}, {}", nums[0], nums[1], nums[2], nums[3]) } else { format!("Drew a stroke through {} points", pts.len()) };
            return Line::Act(instant::Matched { heard: t.into(), label, action: Action::Drag(pts) });
        }
    }
    if let Some(c) = ELEMENT.captures(t) {
        let found = uia::resolve(c.get(2).and_then(|m| m.as_str().parse().ok()), c.get(3).map(|m| m.as_str()));
        let Some(el) = found else { return Line::Unknown(t.into()) };
        uia::expect_at(el.x, el.y, &el.name);
        let verb = c[1].to_lowercase();
        let (click, label) = if verb.starts_with("double") {
            (Some((ClickButton::Left, true)), "Double-clicked")
        } else if verb.starts_with("right") {
            (Some((ClickButton::Right, false)), "Right-clicked")
        } else if verb == "click" {
            (Some((ClickButton::Left, false)), "Clicked")
        } else {
            (None, "Moved the pointer to")
        };
        let what = if el.name.is_empty() { format!("the {}", el.role) } else { format!("\u{201c}{}\u{201d}", el.name) };
        return Line::Act(instant::Matched { heard: t.into(), label: format!("{label} {what}"), action: Action::At { x: el.x, y: el.y, click } });
    }
    if let (Some(c), Some(f)) = (POINT.captures(t), frame) {
        let (x, y) = f.to_screen(c[2].parse().unwrap_or(0), c[3].parse().unwrap_or(0));
        let verb = c[1].to_lowercase();
        let (click, label) = if verb.starts_with("double") {
            (Some((ClickButton::Left, true)), "Double-clicked")
        } else if verb.starts_with("right") {
            (Some((ClickButton::Right, false)), "Right-clicked")
        } else if verb == "click" {
            (Some((ClickButton::Left, false)), "Clicked")
        } else {
            (None, "Moved the pointer")
        };
        return Line::Act(instant::Matched {
            heard: t.into(),
            label: format!("{label} at {}, {}", &c[2], &c[3]),
            action: Action::At { x, y, click },
        });
    }
    match instant::parse(t, fg.or(Some("chrome.exe")), memory) {
        Some(m) => Line::Act(m),
        None => Line::Unknown(t.into()),
    }
}

// ---------------------------------------------------------------- backends

type Blocks = Vec<Value>;

pub(crate) fn user_blocks(text: &str, frame: Option<&Frame>) -> Blocks {
    let mut b = Vec::new();
    if let Some(f) = frame {
        b.push(json!({ "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": f.jpeg_b64 } }));
    }
    b.push(json!({ "type": "text", "text": text }));
    b
}

/// Streams text deltas to `on_text`; returns when the model finishes or
/// `on_text` returns false. Errors carry a plain-words message.
pub(crate) fn stream_cli(s: &Settings, system: &str, blocks: Blocks, cancel: &Arc<AtomicBool>, on_text: &mut dyn FnMut(&str) -> bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let path = settings::find_cli(s).ok_or("Claude CLI not found. Install Claude Code or set its path in Settings.")?;
    let mut child = Command::new(path)
        .args([
            "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--include-partial-messages", "--verbose",
            "--tools", "", "--setting-sources", "", "--strict-mcp-config", "--disable-slash-commands",
            "--no-session-persistence", "--model", &s.cli_model, "--system-prompt", system,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .map_err(|e| format!("could not start the Claude CLI: {e}"))?;
    {
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        let msg = json!({ "type": "user", "message": { "role": "user", "content": blocks } });
        writeln!(stdin, "{msg}").map_err(|e| e.to_string())?;
    } // stdin closes here: the CLI answers once and exits
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let child = Arc::new(Mutex::new(child));
    let finished = Arc::new(AtomicBool::new(false));
    {
        let (child, finished, cancel) = (child.clone(), finished.clone(), cancel.clone());
        std::thread::spawn(move || {
            while !finished.load(Ordering::Relaxed) {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.lock().map(|mut c| c.kill());
                    return;
                }
                sleep(Duration::from_millis(40));
            }
        });
    }
    let mut result = Ok(());
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        match v["type"].as_str() {
            Some("stream_event") if v["event"]["delta"]["type"] == "text_delta" => {
                if let Some(t) = v["event"]["delta"]["text"].as_str() {
                    if !on_text(t) {
                        break;
                    }
                }
            }
            Some("result") if v["is_error"] == true => {
                result = Err(v["result"].as_str().unwrap_or("the Claude CLI reported an error").to_string());
            }
            _ => {}
        }
    }
    finished.store(true, Ordering::Relaxed);
    if let Ok(mut c) = child.lock() {
        let _ = c.kill();
        let _ = c.wait();
    }
    result
}

pub(crate) fn stream_api(s: &Settings, system: &str, blocks: Blocks, cancel: &Arc<AtomicBool>, on_text: &mut dyn FnMut(&str) -> bool) -> Result<(), String> {
    let key = settings::api_key().ok_or("No Anthropic API key. Add one in Settings.")?;
    let body = json!({
        "model": s.api_model, "max_tokens": 400, "stream": true, "system": system,
        "messages": [{ "role": "user", "content": blocks }]
    });
    let resp = ureq::post("https://api.anthropic.com/v1/messages")
        .set("x-api-key", &key)
        .set("anthropic-version", "2023-06-01")
        .set("content-type", "application/json")
        .timeout(Duration::from_secs(60))
        .send_json(body)
        .map_err(|e| match e {
            ureq::Error::Status(code, r) => {
                let b: Value = r.into_json().unwrap_or_default();
                format!("Anthropic API {code}: {}", b["error"]["message"].as_str().unwrap_or("request failed"))
            }
            other => format!("network error: {other}"),
        })?;
    for line in BufReader::new(resp.into_reader()).lines() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(line) = line else { break };
        let Some(data) = line.strip_prefix("data: ") else { continue };
        let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
        if v["type"] == "content_block_delta" {
            if let Some(t) = v["delta"]["text"].as_str() {
                if !on_text(t) {
                    break;
                }
            }
        } else if v["type"] == "error" {
            return Err(v["error"]["message"].as_str().unwrap_or("stream error").to_string());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- the run

#[derive(PartialEq, Clone, Copy)]
enum Flow {
    Go,
    Stop,
}

/// Everything one run shares across rounds.
struct Run<'a> {
    app: &'a AppHandle,
    ctx: &'a JobCtx,
    win: Option<WebviewWindow>,
    memory: &'a SharedMemory,
    cancel: Arc<AtomicBool>,
    dry: bool,
    t0: Instant,
    fg: Option<String>,
    commands: usize,
    /// Labels of what already ran, told to the model in later rounds.
    history: Vec<String>,
    wants_look: bool,
    finished: bool,
    first_line_seen: bool,
    /// The last action that ran and how many times in a row, for the repeat guard.
    last_action: Option<(Action, usize)>,
    takeover: crate::guard::Takeover,
}

impl Run<'_> {
    fn ms(&self) -> f64 {
        self.t0.elapsed().as_secs_f64() * 1000.0
    }
    fn step(&self, status: &str, text: String) {
        emit(self.app, PlanEvent::Step { text, ms: self.ms(), status: status.into() });
    }
    fn show(&self) {
        if let Some(w) = &self.win {
            let _ = w.show();
        }
    }
    fn hide(&self) {
        if let Some(w) = &self.win {
            let _ = w.hide();
        }
    }

    fn handle(&mut self, raw: &str, frame: Option<&Frame>) -> Flow {
        let line = parse_line(raw, self.fg.as_deref(), frame, self.memory);
        if !self.first_line_seen && !matches!(line, Line::Skip) {
            self.first_line_seen = true;
            self.step("ok", "Plan started".into());
        }
        match line {
            Line::Skip => Flow::Go,
            Line::Done => {
                self.step("ok", "Model replied: done".into());
                self.finished = true;
                Flow::Stop
            }
            Line::Look => {
                self.step("ok", if self.dry { "Model asked to look again (not done in dry-run)".into() } else { "Looking again".into() });
                self.wants_look = !self.dry;
                Flow::Stop
            }
            Line::Say(t) => {
                emit(self.app, PlanEvent::Note { text: t });
                self.finished = true;
                Flow::Stop
            }
            Line::Unknown(t) => {
                self.step("skipped", format!("Skipped \u{201c}{t}\u{201d} (not a command)"));
                Flow::Go
            }
            Line::Act(m) => self.act(m),
        }
    }

    fn act(&mut self, m: instant::Matched) -> Flow {
        self.commands += 1;
        if self.commands > MAX_COMMANDS * MAX_ROUNDS {
            emit(self.app, PlanEvent::Note { text: "Stopped: the plan was too long.".into() });
            self.finished = true;
            return Flow::Stop;
        }
        // Takeover: the pointer is not where our last action left it, so a person moved it.
        // Pause and wait: Resume re-reads the screen and re-plans, Stop ends the run.
        if !self.dry && self.takeover.happened() {
            self.step("skipped", "You moved the mouse, so I paused. Resume or stop.".into());
            if self.ctx.paused() {
                self.takeover.mark();
                self.step("ok", "Resumed: looking at the screen again".into());
                self.wants_look = true;
            } else {
                self.finished = true;
            }
            return Flow::Stop;
        }
        // Repeat guard: a model stuck in a loop must not hammer the same action forever.
        let streak = match &self.last_action {
            Some((a, n)) if *a == m.action => n + 1,
            _ => 1,
        };
        if streak > MAX_REPEATS && !matches!(m.action, Action::Scroll(_) | Action::Wait(_)) {
            self.step("blocked", format!("Blocked {}: the same step already ran {MAX_REPEATS} times in a row", m.heard));
            self.finished = true;
            return Flow::Stop;
        }
        self.last_action = Some((m.action.clone(), streak));
        // A click aimed at a named control must still find that control there.
        if let Action::At { x, y, click: Some(_) } = &m.action {
            if let Some(name) = uia::expectation(*x, *y).filter(|n| !n.is_empty()) {
                if !self.dry && !uia::still_there(*x, *y, &name) {
                    self.step("skipped", format!("Skipped {}: the screen changed, so \u{201c}{name}\u{201d} is no longer there", m.heard));
                    self.wants_look = true; // read the controls again and re-plan
                    return Flow::Stop;
                }
            }
        }
        match safety::check_with_target(&m.action) {
            Verdict::Block(why) => {
                self.step("blocked", format!("Blocked {}: {why}", m.heard));
                return Flow::Go;
            }
            Verdict::Confirm(why) if !self.dry => {
                crate::expand(self.app); // the panel drops down so you can answer
                emit(self.app, PlanEvent::Confirm { reason: why, text: m.heard.clone() });
                let allow = self.ctx.confirm();
                crate::collapse(self.app);
                sleep(Duration::from_millis(250));
                self.takeover.mark(); // answering Confirm moved the mouse; that is not a takeover
                if !allow {
                    self.step("skipped", format!("Skipped {}", m.heard));
                    return Flow::Go;
                }
            }
            _ => {}
        }
        if self.dry {
            self.step("would", format!("Would run: {}", m.label));
            return Flow::Go;
        }
        match input::execute(&m.action) {
            Ok(()) => {
                self.takeover.mark();
                self.step("ok", m.label.clone());
                self.history.push(m.label);
            }
            Err(e) => {
                emit(self.app, PlanEvent::Error { message: e });
                self.finished = true;
                return Flow::Stop;
            }
        }
        if self.cancel.load(Ordering::Relaxed) { Flow::Stop } else { Flow::Go }
    }
}

pub fn run(app: &AppHandle, ctx: &JobCtx, text: &str, mode: &str) {
    GENERATION.with(|g| g.set(ctx.generation));
    let memory = app.state::<SharedMemory>();
    let cancel = ctx.cancel.clone();
    let dry = mode == "dry-run";
    let s = settings::load(app);

    let mut r = Run {
        app,
        ctx,
        win: app.get_webview_window("main"),
        memory: &memory,
        cancel: cancel.clone(),
        dry,
        t0: Instant::now(),
        fg: None,
        commands: 0,
        history: vec![],
        wants_look: false,
        finished: false,
        first_line_seen: false,
        last_action: None,
        takeover: Default::default(),
    };

    // Shrink to the pill so focus returns to the app you were using.
    if !dry {
        crate::collapse(app);
        sleep(Duration::from_millis(250));
        r.fg = input::foreground_app();
    }

    // Esc is a global kill-switch while a run is live. The watcher belongs to this run and is joined at its end.
    let alive = Arc::new(AtomicBool::new(true));
    let mut esc = Joined(Some({
        let (alive, owner) = (alive.clone(), ctx.owner());
        std::thread::spawn(move || {
            while alive.load(Ordering::Relaxed) {
                if input::esc_down() {
                    owner.stop();
                    break;
                }
                sleep(Duration::from_millis(30));
            }
        })
    }));

    let system = system_prompt(s.vision);
    let rounds = if s.vision && !dry { MAX_ROUNDS } else { 1 };
    let mut error: Option<String> = None;

    let mut attempt = 0;
    loop {
        for round in 0..rounds {
            // Read the front window's controls while the screenshot is taken.
            let mut controls = Joined((!dry).then(|| {
                std::thread::spawn(|| {
                    let t = Instant::now();
                    (uia::refresh(), t.elapsed())
                })
            }));
            // Look.
            // The pill steps out of the way for the screenshot, then returns.
            let frame = if s.vision {
                r.hide();
                sleep(Duration::from_millis(120));
                let shot = capture::grab();
                r.show();
                match shot {
                    Ok(f) => Some(f),
                    Err(e) => {
                        error = Some(e);
                        break;
                    }
                }
            } else {
                None
            };
            if let Some(f) = &frame {
                r.step("ok", format!("Looked at the screen ({}\u{d7}{})", f.w, f.h));
            }
            // Check: a small model decides whether the task is already finished, so a
            // full planning round is skipped when it is.
            if round > 0 {
                if let Some(f) = &frame {
                    let t = Instant::now();
                    if decide::task_done(&s, text, &r.history, f) == Some(true) {
                        r.step("ok", format!("Checked the screen: task complete ({} ms)", t.elapsed().as_millis()));
                        break;
                    }
                }
            }
            let mut prompt = format!("Foreground app: {}\nTask: {}", r.fg.as_deref().unwrap_or("unknown"), text.trim());
            if let Some(f) = &frame {
                prompt.push_str(&format!("\nScreenshot size: {}x{} pixels.", f.w, f.h));
            }
            if let Some((Ok((_, items)), took)) = controls.finish() {
                if !items.is_empty() {
                    prompt.push_str(&format!("\nControls in the front window (use click #N or click \"name\"):\n{}", uia::prompt_list(&items)));
                    r.step("ok", format!("Read {} controls ({} ms)", items.len(), took.as_millis()));
                }
            }
            if attempt > 0 {
                prompt.push_str("\nA check of the screen says the task is NOT complete yet. Look at the screenshot and do only what is still missing.");
            }
            if !r.history.is_empty() {
                prompt.push_str(&format!("\nAlready done (in order): {}.", r.history.join("; ")));
                prompt.push_str("\nThe screenshot shows the screen now. Check it against the task. If the requested result is already visible (for example the video is playing, the page is open, the text is typed), reply `done` and nothing else. Only continue if a step the user asked for is still missing. Never start another video, tab or item on your own; if unsure, reply `done`.");
            }
            let blocks = user_blocks(&prompt, frame.as_ref());

            // Act.
            r.wants_look = false;
            let mut buf = String::new();
            let mut on_text = |chunk: &str| -> bool {
                buf.push_str(chunk);
                while let Some(i) = buf.find('\n') {
                    let line: String = buf.drain(..=i).collect();
                    if r.handle(line.trim_end(), frame.as_ref()) == Flow::Stop {
                        return false;
                    }
                }
                !cancel.load(Ordering::Relaxed)
            };
            let result = crate::brain::stream(&s, &system, blocks, &cancel, &mut on_text);
            if result.is_ok() && !cancel.load(Ordering::Relaxed) && !r.finished && !r.wants_look && !buf.trim().is_empty() {
                let rest = std::mem::take(&mut buf);
                r.handle(rest.trim(), frame.as_ref());
            }
            if let Err(e) = result {
                if !cancel.load(Ordering::Relaxed) {
                    error = Some(e);
                }
                break;
            }
            if cancel.load(Ordering::Relaxed) || r.finished || !r.wants_look {
                break;
            }
            if round + 1 == rounds {
                emit(app, PlanEvent::Note { text: "Stopped: reached the step limit.".into() });
            }
            sleep(Duration::from_millis(700)); // let the screen settle before looking again
        }

        // Final check: the fast decision model looks at the finished screen and says whether the
        // task really is done, so a wrong outcome is flagged instead of reported as success.
        if s.vision && !dry && error.is_none() && s.decision != "off" && !r.history.is_empty() && !cancel.load(Ordering::Relaxed) {
            sleep(Duration::from_millis(900));
            r.hide();
            sleep(Duration::from_millis(120));
            let shot = capture::grab();
            r.show();
            if let Ok(f) = shot {
                let t = Instant::now();
                match decide::task_done(&s, text, &r.history, &f) {
                    Some(true) => r.step("ok", format!("Verified: the screen shows the task is done ({} ms)", t.elapsed().as_millis())),
                    Some(false) if attempt == 0 => {
                    // The check says something is still missing: look again and finish the job, once.
                    r.step("ok", "Not finished yet, trying again".to_string());
                    r.finished = false;
                    r.wants_look = false;
                    attempt += 1;
                    continue;
                }
                Some(false) => r.step("blocked", "Could not confirm the task is complete. Please check the screen.".to_string()),
                    None => {}
                }
            }
        }
        break;
    }

    alive.store(false, Ordering::Relaxed);
    esc.finish();
    if cancel.load(Ordering::Relaxed) {
        emit(app, PlanEvent::Note { text: "Stopped.".into() });
    } else if let Some(e) = error {
        emit(app, PlanEvent::Error { message: e });
    }
    emit(app, PlanEvent::Done { ms: r.ms() });
    // Always open the panel at the end so the final result is there to read.
    crate::expand(app);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instant::Memory;

    fn p(s: &str) -> Line {
        parse_line(s, Some("chrome.exe"), None, &Mutex::new(Memory::default()))
    }

    #[test]
    fn drawing_commands() {
        let f = crate::capture::test_frame();
        let m = Mutex::new(Memory::default());
        match parse_line("drag 10 10 50 50", None, Some(&f), &m) {
            Line::Act(a) => assert_eq!(a.action, Action::Drag(vec![(20, 20), (100, 100)])),
            _ => panic!("drag"),
        }
        match parse_line("circle 50 50 20", None, Some(&f), &m) {
            Line::Act(a) => assert!(matches!(a.action, Action::Drag(ref v) if v.len() == 49 && v[0] == v[48])),
            _ => panic!("circle"),
        }
    }

    #[test]
    fn clock_command() {
        let f = crate::capture::test_frame();
        let m = Mutex::new(Memory::default());
        match parse_line("clock 50 50 40 3 15", None, Some(&f), &m) {
            // outline + 12 ticks + numerals + 2 hands
            Line::Act(a) => assert!(matches!(a.action, Action::Draw(ref v) if v.len() > 30 && v[0].len() == 65)),
            _ => panic!("clock"),
        }
    }

    #[test]
    fn lines() {
        assert!(matches!(p("press ctrl+l"), Line::Act(_)));
        assert!(matches!(p("type \"hello there, how are you\""), Line::Act(m) if m.action == Action::Type("hello there, how are you".into())));
        assert!(matches!(p("open notepad"), Line::Act(m) if m.action == Action::Open("notepad".into())));
        assert!(matches!(p("wait 1500"), Line::Act(m) if m.action == Action::Wait(1500)));
        assert!(matches!(p("say I can't see the screen"), Line::Say(_)));
        assert!(matches!(p("look"), Line::Look));
        assert!(matches!(p("done"), Line::Done));
        assert!(matches!(p("Sure, here you go!"), Line::Unknown(_)));
        assert!(matches!(p("```"), Line::Skip));
    }

    #[test]
    fn pointer_lines_need_a_screenshot() {
        // Without a frame there is nothing to map to, so a coordinate click is not a command.
        assert!(matches!(p("click 100 200"), Line::Unknown(_)));
    }
}
