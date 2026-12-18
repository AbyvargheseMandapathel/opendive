//! `opendive mcp`: a Model Context Protocol server on stdio, so a coding agent
//! (Claude Code, Codex, Cursor, OpenCode) can see and drive this PC.
//!
//! Line-delimited JSON-RPC 2.0. stdout carries only protocol messages.
//!
//! Safety rules, in order of importance:
//! - Every command goes through the same safety gate as the app.
//! - A step that needs confirmation is NOT run and cannot be confirmed over MCP.
//!   Confirmation is a local, human decision, so the caller is told to ask the user.
//! - A pointer command must name the screenshot it was aimed at, and is refused
//!   if a newer one exists.
//! - `session_stop` and Esc halt everything and release held keys and buttons.

use crate::session::{next, Event, State};
use crate::{capture, guard, input, instant, plan, safety, uia};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::Mutex;

struct Session {
    frame: Option<capture::Frame>,
    /// Ready, or Paused after a stop or a takeover. The same states and rules as the app.
    state: State,
    last: Option<(instant::Action, usize)>,
    takeover: guard::Takeover,
}

/// Stop and takeover both land in Paused here: there is no run to wind down, only a caller to hold back.
fn pause(s: &mut Session) {
    if let Some(st) = next(s.state, Event::Takeover) {
        s.state = st;
    } else {
        s.state = State::Paused;
    }
    input::release_all();
}

fn tools() -> Value {
    json!([
        {
            "name": "desktop_observe",
            "description": "Take a screenshot of the primary display. Returns the image and an observation_id. Pointer coordinates in desktop_act are pixels in this image.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "desktop_elements",
            "description": "List the controls of the front window (buttons, text boxes, links, menu items) with a number and a name. Returns an elements_id. Prefer `click #N` or `click \"name\"` in desktop_act over pixel coordinates: it is exact and it needs no screenshot.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "desktop_act",
            "description": "Run one command. Examples: `click 640 360`, `double click 100 80`, `drag 10 10 200 200`, `type hello`, `press ctrl+t`, `scroll down 5`, `open notepad`, `wait 500`. Pointer commands need observation_id from the latest desktop_observe. Risky steps (closing windows, deleting, destructive typed commands) are not run: ask the user to do them or to confirm in the OpenDive app.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "observation_id": { "type": "integer", "description": "Required for click, move, drag and circle commands that use pixel coordinates." },
                    "elements_id": { "type": "integer", "description": "Required for click #N or click \"name\"; from the latest desktop_elements." }
                },
                "required": ["command"]
            }
        },
        { "name": "session_status", "description": "The session state (ready or paused) and the newest observation_id and elements_id.", "inputSchema": { "type": "object", "properties": {} } },
        { "name": "session_stop", "description": "Pause at once: refuse further actions and release any held keys or mouse buttons.", "inputSchema": { "type": "object", "properties": {} } },
        { "name": "session_resume", "description": "Allow actions again after session_stop or a takeover.", "inputSchema": { "type": "object", "properties": {} } }
    ])
}

fn text(v: Value) -> Value {
    json!({ "content": [{ "type": "text", "text": v.to_string() }] })
}

fn is_pointer(a: &instant::Action) -> bool {
    matches!(a, instant::Action::At { .. } | instant::Action::Drag(_) | instant::Action::Draw(_))
}

fn elements() -> Value {
    match uia::refresh() {
        Ok((id, items)) => text(json!({ "elements_id": id, "foreground_app": input::foreground_app(), "elements": items })),
        Err(e) => json!({ "isError": true, "content": [{ "type": "text", "text": e }] }),
    }
}

fn observe(sess: &Mutex<Session>) -> Value {
    match capture::grab() {
        Ok(f) => {
            let info = json!({ "observation_id": f.id, "width": f.w, "height": f.h, "foreground_app": input::foreground_app() });
            let img = json!({ "type": "image", "data": f.jpeg_b64, "mimeType": "image/jpeg" });
            sess.lock().unwrap().frame = Some(f);
            json!({ "content": [img, { "type": "text", "text": info.to_string() }] })
        }
        Err(e) => json!({ "isError": true, "content": [{ "type": "text", "text": e }] }),
    }
}

fn act(sess: &Mutex<Session>, memory: &instant::SharedMemory, args: &Value) -> Value {
    let command = args["command"].as_str().unwrap_or("").trim().to_string();
    if command.is_empty() {
        return json!({ "isError": true, "content": [{ "type": "text", "text": "command is required" }] });
    }
    let mut s = sess.lock().unwrap();
    if input::esc_down() {
        pause(&mut s);
    }
    if s.state != State::Ready {
        return text(json!({ "status": "paused", "detail": "The session is paused. Call session_resume to continue." }));
    }
    // Fence: a command naming a control must be aimed at the newest control list.
    let by_element = plan::names_element(&command);
    if by_element && args["elements_id"].as_u64() != Some(uia::latest_epoch()) {
        return text(json!({ "status": "stale_elements", "detail": "Call desktop_elements and pass its elements_id.", "latest": uia::latest_epoch() }));
    }
    // Fence: a pointer command must be aimed at the newest screenshot.
    let observation = args["observation_id"].as_u64();
    if let Some(id) = observation {
        if !guard::is_current(id) {
            return text(json!({ "status": "stale_observation", "detail": "The screen was captured again since that observation. Call desktop_observe and aim again.", "latest": capture::latest_id() }));
        }
    }
    let frame = if observation.is_some() { s.frame.as_ref() } else { None };
    let fg = input::foreground_app();
    let line = plan::parse_line(&command, fg.as_deref(), frame, memory);
    let m = match line {
        plan::Line::Act(m) => m,
        plan::Line::Unknown(_) => {
            let hint = if observation.is_none() { " (pointer commands need an observation_id)" } else { "" };
            return text(json!({ "status": "not_a_command", "detail": format!("Not a command I understand{hint}.") }));
        }
        _ => return text(json!({ "status": "ignored" })),
    };
    if is_pointer(&m.action) && !by_element && observation.is_none() {
        return text(json!({ "status": "needs_observation", "detail": "Call desktop_observe and pass its observation_id." }));
    }
    if s.takeover.happened() {
        pause(&mut s);
        return text(json!({ "status": "paused", "detail": "A person moved the mouse, so the session paused. Call session_resume once they are done." }));
    }
    let streak = match &s.last {
        Some((a, n)) if *a == m.action => n + 1,
        _ => 1,
    };
    if streak > safety::MAX_REPEATS && !matches!(m.action, instant::Action::Scroll(_) | instant::Action::Wait(_)) {
        return text(json!({ "status": "blocked", "detail": format!("The same step already ran {} times in a row.", safety::MAX_REPEATS) }));
    }
    s.last = Some((m.action.clone(), streak));
    match safety::check_with_target(&m.action) {
        safety::Verdict::Block(why) => return text(json!({ "status": "blocked", "detail": why })),
        safety::Verdict::Confirm(why) => {
            return text(json!({ "status": "needs_local_confirmation", "detail": format!("Not run: {why}. This cannot be confirmed over MCP. Ask the user to do it themselves.") }));
        }
        safety::Verdict::Allow => {}
    }
    if let instant::Action::At { x, y, click: Some(_) } = &m.action {
        if let Some(name) = uia::expectation(*x, *y).filter(|n| !n.is_empty()) {
            if !uia::still_there(*x, *y, &name) {
                return text(json!({ "status": "stale_elements", "detail": format!("\"{name}\" is no longer there. Call desktop_elements again.") }));
            }
        }
    }
    match input::execute(&m.action) {
        Ok(()) => {
            s.takeover.mark();
            text(json!({ "status": "done", "label": m.label }))
        }
        Err(e) => {
            input::release_all();
            json!({ "isError": true, "content": [{ "type": "text", "text": e }] })
        }
    }
}

fn call(sess: &Mutex<Session>, memory: &instant::SharedMemory, name: &str, args: &Value) -> Option<Value> {
    Some(match name {
        "desktop_observe" => observe(sess),
        "desktop_elements" => elements(),
        "desktop_act" => act(sess, memory, args),
        "session_status" => {
            let s = sess.lock().unwrap();
            text(json!({ "state": s.state, "latest_observation_id": capture::latest_id(), "latest_elements_id": uia::latest_epoch() }))
        }
        "session_stop" => {
            let mut s = sess.lock().unwrap();
            pause(&mut s);
            text(json!({ "state": s.state }))
        }
        "session_resume" => {
            let mut s = sess.lock().unwrap();
            s.state = State::Ready; // no run to restart here: resuming just lets the caller act again
            s.takeover = guard::Takeover::default();
            text(json!({ "state": s.state }))
        }
        _ => return None,
    })
}

/// Handle one JSON-RPC message. `None` means no reply (a notification).
fn handle(sess: &Mutex<Session>, memory: &instant::SharedMemory, msg: &Value) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let reply = |result: Value| json!({ "jsonrpc": "2.0", "id": id, "result": result });
    let fail = |code: i64, message: &str| json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
    Some(match msg["method"].as_str().unwrap_or("") {
        "initialize" => reply(json!({
            "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2024-11-05"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "opendive", "version": env!("CARGO_PKG_VERSION") }
        })),
        "ping" => reply(json!({})),
        "tools/list" => reply(json!({ "tools": tools() })),
        "tools/call" => match call(sess, memory, msg["params"]["name"].as_str().unwrap_or(""), &msg["params"]["arguments"]) {
            Some(r) => reply(r),
            None => fail(-32602, "unknown tool"),
        },
        _ => fail(-32601, "method not found"),
    })
}

/// Ready-to-paste client entry.
pub fn print_config() -> String {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "opendive".into());
    serde_json::to_string_pretty(&json!({ "mcpServers": { "opendive": { "command": exe, "args": ["mcp"] } } })).unwrap()
}

pub fn serve() -> i32 {
    let sess = Mutex::new(Session { frame: None, state: State::Ready, last: None, takeover: guard::Takeover::default() });
    let memory: instant::SharedMemory = Mutex::new(instant::Memory::default());
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            let _ = writeln!(out, "{}", json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "parse error" } }));
            let _ = out.flush();
            continue;
        };
        if let Some(r) = handle(&sess, &memory, &msg) {
            let _ = writeln!(out, "{r}");
            let _ = out.flush();
        }
    }
    input::release_all();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rig() -> (Mutex<Session>, instant::SharedMemory) {
        (Mutex::new(Session { frame: None, state: State::Ready, last: None, takeover: guard::Takeover::default() }), Mutex::new(instant::Memory::default()))
    }

    fn rpc(method: &str, params: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
    }

    fn status(r: &Value) -> String {
        let t = r["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str::<Value>(t).unwrap()["status"].as_str().unwrap().to_string()
    }

    #[test]
    fn lists_tools_and_ignores_notifications() {
        let (s, m) = rig();
        let r = handle(&s, &m, &rpc("tools/list", json!({}))).unwrap();
        assert_eq!(r["result"]["tools"].as_array().unwrap().len(), 6);
        assert!(handle(&s, &m, &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
        assert_eq!(handle(&s, &m, &rpc("nope", json!({}))).unwrap()["error"]["code"], -32601);
    }

    #[test]
    fn risky_steps_are_not_run_and_cannot_be_confirmed() {
        let (s, m) = rig();
        let r = handle(&s, &m, &rpc("tools/call", json!({ "name": "desktop_act", "arguments": { "command": "press alt+f4" } }))).unwrap();
        assert_eq!(status(&r), "needs_local_confirmation");
        let r = handle(&s, &m, &rpc("tools/call", json!({ "name": "desktop_act", "arguments": { "command": "press ctrl+alt+delete" } }))).unwrap();
        assert_eq!(status(&r), "blocked");
    }

    #[test]
    fn stale_observations_are_refused() {
        let (s, m) = rig();
        let stale = capture::latest_id() + 5;
        let r = handle(&s, &m, &rpc("tools/call", json!({ "name": "desktop_act", "arguments": { "command": "click 10 10", "observation_id": stale } }))).unwrap();
        assert_eq!(status(&r), "stale_observation");
    }

    #[test]
    fn stop_blocks_actions_until_resume() {
        let (s, m) = rig();
        handle(&s, &m, &rpc("tools/call", json!({ "name": "session_stop", "arguments": {} })));
        let r = handle(&s, &m, &rpc("tools/call", json!({ "name": "desktop_act", "arguments": { "command": "scroll down" } }))).unwrap();
        assert_eq!(status(&r), "paused");
        handle(&s, &m, &rpc("tools/call", json!({ "name": "session_resume", "arguments": {} })));
        let st = handle(&s, &m, &rpc("tools/call", json!({ "name": "session_status", "arguments": {} }))).unwrap();
        assert!(st["result"]["content"][0]["text"].as_str().unwrap().contains("ready"));
    }
}
