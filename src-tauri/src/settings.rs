//! Planner settings. Non-secret values live in a JSON file in the app config
//! directory; the Anthropic API key lives in Windows Credential Manager.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// "cli" (the Claude Code CLI, uses your login) or "api" (Anthropic API key).
    pub backend: String,
    pub cli_model: String,
    pub api_model: String,
    pub cli_path: Option<String>,
    /// Send screenshots to the model so it can click what it sees.
    pub vision: bool,
    /// Fast yes/no model: "auto" (Jev if a key is set, else Anthropic if a key is set, else the Claude CLI),
    /// "jev", "api" (Anthropic), "cli", "local" (OpenAI-compatible server) or "off".
    pub decision: String,
    pub decision_model: String,
    pub local_url: String,
    /// "windows" (built-in recognizer) or "local" (offline Whisper).
    pub voice_engine: String,
    /// Offline model: "tiny.en", "base.en" or "small.en".
    pub voice_model: String,
    /// Used when `backend` is "other": "openai", "deepseek", "gemini", "ollama" or "custom".
    pub provider: String,
    pub provider_model: String,
    /// Only for "custom" (any OpenAI-compatible server). Empty uses the provider's default address.
    pub provider_url: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self { backend: "cli".into(), cli_model: "haiku".into(), api_model: "claude-haiku-5-5".into(), cli_path: None, vision: true, decision: "auto".into(), decision_model: "claude-haiku-5-5".into(), local_url: "http://127.0.0.1:11434/v1".into(), voice_engine: "local".into(), voice_model: "base.en".into(), provider: "openai".into(), provider_model: String::new(), provider_url: String::new() }
    }
}

fn file(app: &AppHandle) -> Option<PathBuf> {
    let dir = app.path().app_config_dir().ok()?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("settings.json"))
}

pub fn load(app: &AppHandle) -> Settings {
    file(app).and_then(|f| std::fs::read_to_string(f).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save(app: &AppHandle, s: &Settings) -> Result<(), String> {
    let f = file(app).ok_or("no config directory")?;
    std::fs::write(f, serde_json::to_string_pretty(s).unwrap()).map_err(|e| e.to_string())
}

/// Settings read without the app window, for `opendive mcp`, `doctor` and `bench`.
pub fn load_standalone() -> Settings {
    std::env::var_os("APPDATA")
        .map(|d| PathBuf::from(d).join("app.opendive.desktop").join("settings.json"))
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn provider_entry(provider: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new("opendive-desktop", &format!("provider-{provider}-key")).map_err(|e| e.to_string())
}

/// Key for an OpenAI-compatible provider: the environment first, then Credential Manager.
pub fn provider_key(provider: &str) -> Option<String> {
    for var in crate::brain::key_vars(provider) {
        if let Ok(k) = std::env::var(var) {
            if !k.is_empty() {
                return Some(k);
            }
        }
    }
    provider_entry(provider).ok()?.get_password().ok()
}

pub fn set_provider_key(provider: &str, key: &str) -> Result<(), String> {
    let e = provider_entry(provider)?;
    if key.trim().is_empty() {
        let _ = e.delete_credential();
        Ok(())
    } else {
        e.set_password(key.trim()).map_err(|e| e.to_string())
    }
}

fn entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new("opendive-desktop", "anthropic-api-key").map_err(|e| e.to_string())
}

pub fn api_key() -> Option<String> {
    if let Ok(k) = std::env::var("ANTHROPIC_API_KEY") {
        if !k.is_empty() {
            return Some(k);
        }
    }
    entry().ok()?.get_password().ok()
}

pub fn set_api_key(key: &str) -> Result<(), String> {
    let e = entry()?;
    if key.trim().is_empty() {
        let _ = e.delete_credential();
        Ok(())
    } else {
        e.set_password(key.trim()).map_err(|e| e.to_string())
    }
}

fn jev_entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new("opendive-desktop", "typesafe-api-key").map_err(|e| e.to_string())
}

/// Key for the Jev decision model (TypeSafe AI).
pub fn jev_key() -> Option<String> {
    if let Ok(k) = std::env::var("TYPESAFE_API_KEY") {
        if !k.is_empty() {
            return Some(k);
        }
    }
    jev_entry().ok()?.get_password().ok()
}

pub fn set_jev_key(key: &str) -> Result<(), String> {
    let e = jev_entry()?;
    if key.trim().is_empty() {
        let _ = e.delete_credential();
        Ok(())
    } else {
        e.set_password(key.trim()).map_err(|e| e.to_string())
    }
}

/// Find the Claude Code CLI: the saved path, PATH, the VS Code extension's
/// bundled binary (newest), then ~/.local/bin.
pub fn find_cli(s: &Settings) -> Option<PathBuf> {
    if let Some(p) = &s.cli_path {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in ["claude.exe", "claude.cmd"] {
                let c = dir.join(name);
                if c.is_file() {
                    return Some(c);
                }
            }
        }
    }
    let home = PathBuf::from(std::env::var_os("USERPROFILE")?);
    let mut best: Option<PathBuf> = None;
    if let Ok(rd) = std::fs::read_dir(home.join(".vscode").join("extensions")) {
        let mut dirs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("anthropic.claude-code-")))
            .collect();
        dirs.sort();
        for d in dirs.into_iter().rev() {
            let c = d.join("resources").join("native-binary").join("claude.exe");
            if c.is_file() {
                best = Some(c);
                break;
            }
        }
    }
    best.or_else(|| {
        let c = home.join(".local").join("bin").join("claude.exe");
        c.is_file().then_some(c)
    })
}
