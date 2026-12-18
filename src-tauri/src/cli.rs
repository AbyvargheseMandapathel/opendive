//! Command-line modes. `opendive` alone starts the app; these run and exit:
//!
//!   opendive mcp [--print-config]   MCP server on stdio for coding agents
//!   opendive doctor [--json]        what works on this PC
//!   opendive bench [--json]         how fast it is
//!   opendive elements               list the controls of the front window (3 s delay)

use crate::{doctor, mcp};
use std::io::Write;

/// Make the terminal that launched us usable for output (the release build has no console of its own).
#[cfg(windows)]
fn attach_console() -> Option<std::fs::File> {
    use windows::Win32::System::Console::{AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        let redirected = GetStdHandle(STD_OUTPUT_HANDLE).map(|h| !h.is_invalid() && !h.0.is_null()).unwrap_or(false);
        if redirected {
            return None;
        }
    }
    std::fs::OpenOptions::new().write(true).open("CONOUT$").ok()
}
#[cfg(not(windows))]
fn attach_console() -> Option<std::fs::File> {
    None
}

fn print(console: &mut Option<std::fs::File>, s: &str) {
    match console {
        Some(f) => {
            let _ = writeln!(f, "{s}");
        }
        None => println!("{s}"),
    }
}

/// Run a command-line mode if one was asked for. `Some(code)` means "exit with this".
pub fn try_run() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    match args.first().map(String::as_str)? {
        "mcp" => {
            if flag("--print-config") {
                let mut c = attach_console();
                print(&mut c, &mcp::print_config());
                return Some(0);
            }
            Some(mcp::serve())
        }
        "doctor" => {
            let mut c = attach_console();
            let (text, ok) = doctor::doctor(flag("--json"));
            print(&mut c, text.trim_end());
            Some(if ok { 0 } else { 1 })
        }
        "elements" => {
            // Switch to the app you want to inspect; the list is read after a short pause.
            let mut c = attach_console();
            print(&mut c, "Reading the front window in 3 seconds...");
            std::thread::sleep(std::time::Duration::from_secs(3));
            let t = std::time::Instant::now();
            match crate::uia::refresh() {
                Ok((_, items)) => print(&mut c, &format!("{}\n\n{} controls in {} ms", crate::uia::prompt_list(&items), items.len(), t.elapsed().as_millis())),
                Err(e) => print(&mut c, &format!("failed: {e}")),
            }
            Some(0)
        }
        "bench" => {
            let mut c = attach_console();
            let v = doctor::bench();
            let out = if flag("--json") { serde_json::to_string_pretty(&v).unwrap() } else { v.as_object().unwrap().iter().map(|(k, v)| format!("{k:<28} p50 {:.2} ms   p95 {:.2} ms", v["p50"].as_f64().unwrap_or(0.0), v["p95"].as_f64().unwrap_or(0.0))).collect::<Vec<_>>().join("\n") };
            print(&mut c, &out);
            Some(0)
        }
        _ => None,
    }
}
