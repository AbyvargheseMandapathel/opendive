//! The decision model: a small, fast model for bounded yes/no questions, so the
//! big planner does not have to run for them. Today it answers one question:
//! "does the screen show the task is complete?", asked after each round of
//! actions. It runs against the Anthropic API (Haiku) or any local
//! OpenAI-compatible server (Ollama, LM Studio, vLLM) that accepts images.
//!
//! It is advisory: any failure returns `None` and the planner carries on.

use crate::capture::Frame;
use crate::settings::{self, Settings};
use serde_json::{json, Value};
use std::time::Duration;

const SYSTEM: &str = "You check whether a computer task has been completed, from a screenshot and the list of actions already taken. Every listed action ran successfully. Answer yes if the actions cover every part of the task and the screenshot does not contradict it. Some results look different from what you might expect: a browser in full screen shows no tabs, address bar or taskbar; a maximized window fills the screen; a typed message may be out of view. Answer no only if a part of the task clearly has not been done, or the screenshot contradicts it. Answer with exactly one word: yes or no.";

fn question(task: &str, done: &[String]) -> String {
    let steps = if done.is_empty() { "none".to_string() } else { done.join("; ") };
    format!("Task: {task}\nActions already taken: {steps}\nDoes the screenshot show the task is complete? Answer yes or no.")
}

/// `Some(true)` for yes, `Some(false)` for no, `None` if the reply is neither.
fn parse_yes_no(reply: &str) -> Option<bool> {
    let w = reply.trim().trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    if w.starts_with("yes") {
        Some(true)
    } else if w.starts_with("no") {
        Some(false)
    } else {
        None
    }
}

fn ask_anthropic(base: &str, key: &str, model: &str, q: &str, jpeg_b64: &str) -> Option<bool> {
    let body = json!({
        "model": model, "max_tokens": 4, "system": SYSTEM,
        "messages": [{ "role": "user", "content": [
            { "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": jpeg_b64 } },
            { "type": "text", "text": q }
        ]}]
    });
    let v: Value = ureq::post(&format!("{base}/v1/messages"))
        .set("x-api-key", key)
        .set("anthropic-version", "2023-06-01")
        .timeout(Duration::from_secs(8))
        .send_json(body)
        .ok()?
        .into_json()
        .ok()?;
    parse_yes_no(v["content"][0]["text"].as_str()?)
}

fn ask_openai_compatible(base: &str, model: &str, q: &str, jpeg_b64: &str) -> Option<bool> {
    let body = json!({
        "model": model, "max_tokens": 4, "temperature": 0,
        "messages": [
            { "role": "system", "content": SYSTEM },
            { "role": "user", "content": [
                { "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{jpeg_b64}") } },
                { "type": "text", "text": q }
            ]}
        ]
    });
    let v: Value = ureq::post(&format!("{}/chat/completions", base.trim_end_matches('/')))
        .timeout(Duration::from_secs(20))
        .send_json(body)
        .ok()?
        .into_json()
        .ok()?;
    parse_yes_no(v["choices"][0]["message"]["content"].as_str()?)
}

/// Jev (TypeSafe AI): a hosted "System One" model that answers typed questions with a probability.
/// It accepts images, so the screenshot goes along as an asset.
fn ask_jev(key: &str, task: &str, done: &[String], frame: &Frame) -> Option<bool> {
    let steps = if done.is_empty() { "none".to_string() } else { done.join("; ") };
    let asset = format!("shot-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let body = json!({
        "model": "jev-latest",
        "state": { "task": task, "actions_taken": steps, "screen": asset },
        "assets": { asset.clone(): { "type": "image", "format": "jpg", "data_base64": frame.jpeg_b64 } },
        "questions": { "done": {
            "type": "noul",
            "instructions": "Every action in `actions_taken` ran successfully. Is the task in `task` complete, given those actions and the screenshot in `screen`? A browser in full screen shows no tabs or address bar; a maximized window fills the screen.",
            "criteria": { "true": "The screen clearly shows the requested result", "false": "The requested result is not visible yet or something else is shown" }
        }}
    });
    let v: Value = ureq::post("https://api.typesafe.ai/v1/systemone")
        .set("Authorization", &format!("Bearer {key}"))
        .set("TypeSafe-Danger-Zone-Images", "true")
        .timeout(Duration::from_secs(15))
        .send_json(body)
        .ok()?
        .into_json()
        .ok()?;
    parse_noul(v["answers"]["done"]["noul"].as_f64()?)
}

/// A probability becomes a verdict only when it is clear; the middle band means "unsure".
fn parse_noul(p: f64) -> Option<bool> {
    if p >= 0.6 {
        Some(true)
    } else if p <= 0.4 {
        Some(false)
    } else {
        None
    }
}

/// The Claude CLI as the decision model: no API key needed, uses your Claude login.
fn ask_cli(s: &Settings, q: &str, frame: &Frame) -> Option<bool> {
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let blocks = crate::plan::user_blocks(q, Some(frame));
    let mut out = String::new();
    crate::plan::stream_cli(s, SYSTEM, blocks, &cancel, &mut |chunk: &str| {
        out.push_str(chunk);
        true
    })
    .ok()?;
    parse_yes_no(&out)
}

/// Ask whether the task looks complete. `None` means "unknown, keep planning".
/// "auto" tries Jev (if a key is saved), then Anthropic (if a key is saved), then the Claude CLI.
pub fn task_done(s: &Settings, task: &str, done: &[String], frame: &Frame) -> Option<bool> {
    let q = question(task, done);
    let jev = || settings::jev_key().and_then(|k| ask_jev(&k, task, done, frame));
    let api = || settings::api_key().and_then(|k| ask_anthropic("https://api.anthropic.com", &k, &s.decision_model, &q, &frame.jpeg_b64));
    let cli = || ask_cli(s, &q, frame);
    match s.decision.as_str() {
        "off" => None,
        "local" => ask_openai_compatible(&s.local_url, &s.decision_model, &q, &frame.jpeg_b64),
        "jev" => jev().or_else(cli),
        "api" => api().or_else(cli),
        "cli" => cli(),
        _ => {
            if settings::jev_key().is_some() {
                jev().or_else(cli)
            } else if settings::api_key().is_some() {
                api().or_else(cli)
            } else {
                cli()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    #[test]
    fn noul_needs_a_clear_answer() {
        assert_eq!(parse_noul(0.95), Some(true));
        assert_eq!(parse_noul(0.05), Some(false));
        assert_eq!(parse_noul(0.5), None);
    }

    #[test]
    fn reads_yes_and_no() {
        assert_eq!(parse_yes_no("Yes"), Some(true));
        assert_eq!(parse_yes_no(" yes."), Some(true));
        assert_eq!(parse_yes_no("No"), Some(false));
        assert_eq!(parse_yes_no("Not sure"), Some(false)); // starts with "no": err on the side of planning
        assert_eq!(parse_yes_no("maybe"), None);
        assert_eq!(parse_yes_no(""), None);
    }

    /// One-shot HTTP server: returns `reply` and hands back the request body it saw.
    fn mock(reply: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let (mut sock, _) = l.accept().unwrap();
            let mut r = BufReader::new(sock.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if line.to_lowercase().starts_with("content-length:") {
                    len = line[15..].trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0u8; len];
            r.read_exact(&mut body).unwrap();
            write!(sock, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", reply.len(), reply).unwrap();
            String::from_utf8(body).unwrap()
        });
        (url, h)
    }

    #[test]
    fn anthropic_round_trip() {
        let (url, seen) = mock(r#"{"content":[{"type":"text","text":"Yes"}]}"#);
        assert_eq!(ask_anthropic(&url, "k", "claude-haiku-5-5", "q", "QUJD"), Some(true));
        let body: Value = serde_json::from_str(&seen.join().unwrap()).unwrap();
        assert_eq!(body["model"], "claude-haiku-5-5");
        assert_eq!(body["messages"][0]["content"][0]["source"]["data"], "QUJD");
    }

    #[test]
    fn local_round_trip() {
        let (url, seen) = mock(r#"{"choices":[{"message":{"content":"no"}}]}"#);
        assert_eq!(ask_openai_compatible(&url, "llava", "q", "QUJD"), Some(false));
        let body: Value = serde_json::from_str(&seen.join().unwrap()).unwrap();
        assert_eq!(body["messages"][1]["content"][0]["image_url"]["url"], "data:image/jpeg;base64,QUJD");
    }

    #[test]
    fn failures_are_unknown_not_errors() {
        // Nothing is listening on this port.
        assert_eq!(ask_openai_compatible("http://127.0.0.1:9", "m", "q", "QUJD"), None);
    }
}
