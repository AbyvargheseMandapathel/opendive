#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Some(code) = opendive_lib::cli::try_run() {
        std::process::exit(code);
    }
    opendive_lib::run()
}
