use std::path::PathBuf;

fn load_env_local() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let candidates = [
        manifest_dir.join("..").join(".env.local"),
        manifest_dir.join(".env.local"),
    ];
    println!("cargo:rerun-if-env-changed=HYGGER_COVER_UPLOAD_URL");
    for path in &candidates {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    for path in &candidates {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            if key != "HYGGER_COVER_UPLOAD_URL" {
                continue;
            }
            // Process environment variables take precedence over .env.local
            if std::env::var(key).ok().filter(|s| !s.trim().is_empty()).is_some() {
                continue;
            }
            let val = v.trim().trim_matches('"').trim_matches('\'');
            if !val.is_empty() {
                println!("cargo:rustc-env={key}={val}");
            }
        }
    }
}

fn main() {
    load_env_local();
    tauri_build::build();
}
