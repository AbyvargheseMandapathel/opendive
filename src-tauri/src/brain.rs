//! The planner's model, behind one call. The rest of the app asks for a stream of
//! text and does not care who answers: the Claude CLI, the Anthropic API, or any
//! OpenAI-compatible service (OpenAI, DeepSeek, Gemini, Ollama, or your own server).
//!
//! Each provider is a row in `PRESETS`; picking one is a setting, not a code change.

use crate::plan::{stream_api, stream_cli};
use crate::settings::{self, Settings};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub struct Preset {
    pub name: &'static str,
    pub url: &'static str,
    pub model: &'static str,
    /// Environment variables checked for the key, in order.
    pub key_vars: &'static [&'static str],
    pub needs_key: bool,
}

pub const PRESETS: &[Preset] = &[
    Preset { name: "openai", url: "https://api.openai.com/v1", model: "gpt-4o-mini", key_vars: &["OPENAI_API_KEY"], needs_key: true },
    Preset { name: "deepseek", url: "https://api.deepseek.com/v1", model: "deepseek-chat", key_vars: &["DEEPSEEK_API_KEY"], needs_key: true },
    Preset { name: "gemini", url: "https://generativelanguage.googleapis.com/v1beta/openai", model: "gemini-2.5-flash", key_vars: &["GEMINI_API_KEY", "GOOGLE_API_KEY"], needs_key: true },
    Preset { name: "ollama", url: "http://127.0.0.1:11434/v1", model: "qwen2.5vl", key_vars: &[], needs_key: false },
    Preset { name: "custom", url: "", model: "", key_vars: &["OPENDIVE_PROVIDER_KEY"], needs_key: false },
];

pub fn preset(name: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.name == name)
}

pub fn key_vars(name: &str) -> &'static [&'static str] {
    preset(name).map(|p| p.key_vars).unwrap_or(&[])
}

/// What the planner will talk to, in words: for `doctor` and the UI.
pub fn describe(s: &Settings) -> String {
    match s.backend.as_str() {
        "api" => format!("Anthropic API ({})", s.api_model),
        "other" => {
            let (url, model) = endpoint(s);
            format!("{} ({model}) at {url}", s.provider)
        }
        _ => format!("Claude CLI ({})", s.cli_model),
    }
}

/// The base URL and model for the chosen provider, with settings overriding the preset.
pub fn endpoint(s: &Settings) -> (String, String) {
    let p = preset(&s.provider);
    let url = if !s.provider_url.trim().is_empty() { s.provider_url.trim().to_string() } else { p.map(|p| p.url.to_string()).unwrap_or_default() };
    let model = if !s.provider_model.trim().is_empty() { s.provider_model.trim().to_string() } else { p.map(|p| p.model.to_string()).unwrap_or_default() };
    (url.trim_end_matches('/').to_string(), model)
}

/// Stream the planner's reply to `on_text`. Returns when the model finishes or
/// `on_text` returns false.
pub fn stream(s: &Settings, system: &str, blocks: Vec<Value>, cancel: &Arc<AtomicBool>, on_text: &mut dyn FnMut(&str) -> bool) -> Result<(), String> {
    match s.backend.as_str() {
        "api" => stream_api(s, system, blocks, cancel, on_text),
        "other" => stream_openai(s, system, blocks, cancel, on_text),
        _ => stream_cli(s, system, blocks, cancel, on_text),
    }
}

/// Anthropic-style content blocks as OpenAI chat parts.
fn to_parts(blocks: &[Value]) -> Vec<Value> {
    blocks
        .iter()
        .filter_map(|b| match b["type"].as_str()? {
            "text" => Some(json!({ "type": "text", "text": b["text"] })),
            "image" => Some(json!({ "type": "image_url", "image_url": { "url": format!("data:{};base64,{}", b["source"]["media_type"].as_str()?, b["source"]["data"].as_str()?) } })),
            _ => None,
        })
        .collect()
}

/// Pull the text out of one streamed `data:` line of an OpenAI-style reply.
fn delta_text(data: &str) -> Option<String> {
    let v: Value = serde_json::from_str(data).ok()?;
    v["choices"][0]["delta"]["content"].as_str().map(String::from)
}

fn stream_openai(s: &Settings, system: &str, blocks: Vec<Value>, cancel: &Arc<AtomicBool>, on_text: &mut dyn FnMut(&str) -> bool) -> Result<(), String> {
    let (url, model) = endpoint(s);
    if url.is_empty() || model.is_empty() {
        return Err("Set a server address and model for this provider in Settings.".into());
    }
    let p = preset(&s.provider);
    let key = settings::provider_key(&s.provider);
    if key.is_none() && p.is_some_and(|p| p.needs_key) {
        return Err(format!("No {} API key. Add one in Settings.", s.provider));
    }
    let body = json!({
        "model": model, "max_tokens": 400, "stream": true, "temperature": 0,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": to_parts(&blocks) }
        ]
    });
    let mut req = ureq::post(&format!("{url}/chat/completions")).set("content-type", "application/json").timeout(Duration::from_secs(60));
    if let Some(k) = &key {
        req = req.set("authorization", &format!("Bearer {k}"));
    }
    let resp = req.send_json(body).map_err(|e| match e {
        ureq::Error::Status(code, r) => {
            let b: Value = r.into_json().unwrap_or_default();
            let msg = b["error"]["message"].as_str().or_else(|| b[0]["error"]["message"].as_str()).unwrap_or("request failed");
            format!("{} {code}: {msg}", s.provider)
        }
        other => format!("network error: {other}"),
    })?;
    for line in BufReader::new(resp.into_reader()).lines() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(line) = line else { break };
        let Some(data) = line.strip_prefix("data:") else { continue };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        if let Some(t) = delta_text(data) {
            if !t.is_empty() && !on_text(&t) {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_resolve() {
        let mut s = Settings::default();
        s.provider = "deepseek".into();
        assert_eq!(endpoint(&s), ("https://api.deepseek.com/v1".into(), "deepseek-chat".into()));
        s.provider = "custom".into();
        s.provider_url = "http://localhost:8000/v1/".into();
        s.provider_model = "mine".into();
        assert_eq!(endpoint(&s), ("http://localhost:8000/v1".into(), "mine".into()));
    }

    #[test]
    fn converts_blocks_and_stream_lines() {
        let blocks = vec![json!({ "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": "AAA" } }), json!({ "type": "text", "text": "hi" })];
        let parts = to_parts(&blocks);
        assert_eq!(parts[0]["image_url"]["url"], "data:image/jpeg;base64,AAA");
        assert_eq!(parts[1]["text"], "hi");
        assert_eq!(delta_text(r#"{"choices":[{"delta":{"content":"ok"}}]}"#).as_deref(), Some("ok"));
        assert_eq!(delta_text(r#"{"choices":[{"delta":{}}]}"#), None);
    }
}
