// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--texthook-host" {
        let code = hygger_presence_lib::texthook::host_worker::run_host_worker(
            std::path::Path::new(&args[2]),
        );
        std::process::exit(code);
    }
    hygger_presence_lib::run();
}
