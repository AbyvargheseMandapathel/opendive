//! `opendive doctor` and `opendive bench`: say what works on this PC, and how fast.
//! Neither sends keys, prompts or screenshots anywhere; the endpoint check only
//! opens a TCP connection to see if the address answers.

use crate::settings::{self, Settings};
use crate::{brain, capture, input, instant, plan};
use serde_json::{json, Value};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

fn check(name: &'static str, ok: bool, detail: impl Into<String>) -> Check {
    Check { name, ok, detail: detail.into() }
}

/// `host:port` from a URL, defaulting the port from the scheme.
fn host_port(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split('/').next()?;
    if authority.is_empty() {
        return None;
    }
    if authority.contains(':') {
        Some(authority.to_string())
    } else {
        Some(format!("{authority}:{}", if scheme == "https" { 443 } else { 80 }))
    }
}

fn reachable(url: &str) -> Check {
    let Some(hp) = host_port(url) else { return check("endpoint", false, format!("not a valid address: {url}")) };
    let t = Instant::now();
    let ok = hp.to_socket_addrs().ok().and_then(|mut a| a.next()).is_some_and(|a| TcpStream::connect_timeout(&a, Duration::from_secs(3)).is_ok());
    check("endpoint", ok, if ok { format!("{hp} answered in {} ms", t.elapsed().as_millis()) } else { format!("{hp} did not answer") })
}

fn mic() -> Check {
    use cpal::traits::{DeviceTrait, HostTrait};
    match cpal::default_host().default_input_device() {
        Some(d) => check("microphone", true, d.name().unwrap_or_else(|_| "default input".into())),
        None => check("microphone", false, "no input device (voice will not work; typing still does)"),
    }
}

pub fn checks(s: &Settings) -> Vec<Check> {
    let mut v = Vec::new();
    let t = Instant::now();
    match capture::grab() {
        Ok(f) => v.push(check("screen capture", true, format!("{}x{} in {} ms", f.w, f.h, t.elapsed().as_millis()))),
        Err(e) => v.push(check("screen capture", false, e)),
    }
    v.push(match input::pointer() {
        Some((x, y)) => check("mouse and keyboard", true, format!("pointer at {x}, {y}")),
        None => check("mouse and keyboard", false, "cannot read the pointer"),
    });
    v.push(check("planner", true, brain::describe(s)));
    match s.backend.as_str() {
        "api" => v.push(check("planner key", settings::api_key().is_some(), "Anthropic API key")),
        "other" => {
            let needs = brain::preset(&s.provider).is_some_and(|p| p.needs_key);
            let has = settings::provider_key(&s.provider).is_some();
            v.push(check("planner key", has || !needs, if has { "saved" } else if needs { "missing" } else { "not needed" }));
            v.push(reachable(&brain::endpoint(s).0));
        }
        _ => {
            let cli = settings::find_cli(s);
            v.push(check("claude cli", cli.is_some(), cli.map(|p| p.display().to_string()).unwrap_or_else(|| "not found".into())));
        }
    }
    v.push(check("fast check model", true, format!("{} ({})", s.decision, s.decision_model)));
    v.push(mic());
    v
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() as f64 - 1.0) * p).round() as usize]
}

fn time_ms<F: FnMut()>(n: usize, mut f: F) -> (f64, f64) {
    let mut t: Vec<f64> = (0..n)
        .map(|_| {
            let s = Instant::now();
            f();
            s.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    t.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (pct(&t, 0.5), pct(&t, 0.95))
}

pub fn bench() -> Value {
    let memory = Mutex::new(instant::Memory::default());
    let (cp50, cp95) = time_ms(20, || {
        let _ = capture::grab();
    });
    let (pp50, pp95) = time_ms(200, || {
        let _ = input::pointer();
    });
    let (ip50, ip95) = time_ms(2000, || {
        let _ = plan::parse_line("scroll down 5", Some("chrome.exe"), None, &memory);
    });
    json!({
        "capture_ms": { "p50": cp50, "p95": cp95, "runs": 20 },
        "pointer_read_ms": { "p50": pp50, "p95": pp95, "runs": 200 },
        "instant_command_parse_ms": { "p50": ip50, "p95": ip95, "runs": 2000 },
    })
}

pub fn doctor(json_out: bool) -> (String, bool) {
    let s = settings::load_standalone();
    let cs = checks(&s);
    let all_ok = cs.iter().all(|c| c.ok);
    if json_out {
        let items: Vec<Value> = cs.iter().map(|c| json!({ "name": c.name, "ok": c.ok, "detail": c.detail })).collect();
        return (serde_json::to_string_pretty(&json!({ "ok": all_ok, "checks": items })).unwrap(), all_ok);
    }
    let mut out = String::new();
    for c in &cs {
        out.push_str(&format!("[{}] {:<18} {}\n", if c.ok { " ok " } else { "FAIL" }, c.name, c.detail));
    }
    out.push_str(if all_ok { "\nAll good.\n" } else { "\nSomething needs attention (see FAIL above).\n" });
    (out, all_ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_addresses() {
        assert_eq!(host_port("https://api.openai.com/v1").as_deref(), Some("api.openai.com:443"));
        assert_eq!(host_port("http://127.0.0.1:11434/v1").as_deref(), Some("127.0.0.1:11434"));
        assert_eq!(host_port("nonsense"), None);
    }

    #[test]
    fn percentiles() {
        assert_eq!(pct(&[1.0, 2.0, 3.0], 0.5), 2.0);
        assert_eq!(pct(&[], 0.5), 0.0);
    }
}
