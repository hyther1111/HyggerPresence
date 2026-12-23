//! Independent of debug logging, SQLite, engine and hook service queues.
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

const WAKE_JUMP_MS: u64 = 10_000;

static START: LazyLock<Instant> = LazyLock::new(Instant::now);
static ENGINE: AtomicU64 = AtomicU64::new(0);
static UI: AtomicU64 = AtomicU64::new(0);
static PROBE: AtomicBool = AtomicBool::new(false);
static WATCHER: std::sync::OnceLock<std::thread::Thread> = std::sync::OnceLock::new();
static STOP: AtomicBool = AtomicBool::new(false);
static ATTACHED: AtomicBool = AtomicBool::new(false);
static GAME: Mutex<String> = Mutex::new(String::new());
static ENGINE_STAGE: AtomicUsize = AtomicUsize::new(0);
static HOOK_STAGE: AtomicUsize = AtomicUsize::new(0);
const STAGES: &[&str] = &["startup", "initial tick", "waiting", "tick", "detection",
    "clock", "checkpoint", "presence", "publish", "attach", "events", "history",
    "clipboard", "detach", "analytics", "idle"];

fn now() -> u64 { START.elapsed().as_millis() as u64 }

fn stage(slot: &AtomicUsize, name: &'static str) {
    slot.store(STAGES.iter().position(|s| *s == name).unwrap_or(0), Relaxed);
}

pub fn engine_stage(name: &'static str) { stage(&ENGINE_STAGE, name); }
pub fn hook_stage(name: &'static str) { stage(&HOOK_STAGE, name); }
pub fn attached(value: bool) { ATTACHED.store(value, Relaxed); }

pub fn beat(name: &'static str) {
    engine_stage(name);
    ENGINE.store(now(), Relaxed);
}

pub fn publish(snap: &crate::engine::EngineStateSnapshot) {
    beat("publish");
    let title = snap.game.as_ref().and_then(|g| {
        ["original", "title"].iter().find_map(|k| g.get(k)?.as_str().filter(|s| !s.is_empty()))
    }).unwrap_or("-");
    if let Ok(mut game) = GAME.try_lock() {
        if game.as_str() != title { *game = title.into(); }
    }
}

fn safe_title(s: &str) -> String {
    if s.contains(['/', '\\', '@', '=', '?']) || s.split_whitespace().any(|word|
        word.len() > 30 && word.is_ascii() || word.to_ascii_lowercase().starts_with("bearer")) {
        return "[redacted]".into();
    }
    s.chars().filter(|c| !c.is_control()).take(80).collect()
}

fn check(path: &Path, time: u64, ui: u64, engine: u64, last: &mut Option<u64>) {
    let (u, e) = (time.saturating_sub(ui), time.saturating_sub(engine));
    if u.max(e) < 15_000 || last.is_some_and(|t| time.saturating_sub(t) < 60_000) {
        return;
    }
    *last = Some(time);
    let component = match (u >= 15_000, e >= 15_000) {
        (true, true) => "UI+Engine",
        (true, false) => "UI",
        _ => "Engine",
    };
    let game = GAME.try_lock().map(|g| safe_title(&g)).unwrap_or_default();
    let line = format!("{} [HANG DETECTED] v{} stalled={component} ui_ms={u} engine_ms={e} engine_stage={} hook_stage={} attached={} game={game}",
        chrono::Local::now().to_rfc3339(), crate::core::APP_VERSION, STAGES[ENGINE_STAGE.load(Relaxed)],
        STAGES[HOOK_STAGE.load(Relaxed)], ATTACHED.load(Relaxed));
    if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(log, "{line}");
    }
}

fn advance_resume_floor(
    before_mono: u64,
    after_mono: u64,
    wall_step_ms: u64,
    resume_floor: &mut u64,
) {
    if after_mono.saturating_sub(before_mono) >= WAKE_JUMP_MS || wall_step_ms >= WAKE_JUMP_MS {
        *resume_floor = (*resume_floor).max(after_mono);
    }
}

pub fn start(app: tauri::AppHandle) {
    UI.store(now(), Relaxed);
    beat("startup");
    let _ = std::thread::Builder::new().name("hp-watchdog".into()).spawn(move || {
        let _ = WATCHER.set(std::thread::current());
        let mut last = None;
        let mut resume_floor = 0u64;
        let path = crate::core::crash_log_file();
        loop {
            let before_mono = now();
            let before_wall = SystemTime::now();
            std::thread::park_timeout(Duration::from_secs(5));
            if STOP.load(Relaxed) { break; }
            let after_mono = now();
            let wall_step_ms = SystemTime::now()
                .duration_since(before_wall)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            advance_resume_floor(before_mono, after_mono, wall_step_ms, &mut resume_floor);
            let ui = UI.load(Relaxed).max(resume_floor);
            let engine = ENGINE.load(Relaxed).max(resume_floor);
            check(&path, after_mono, ui, engine, &mut last);
            // One outstanding post at most. Never wait on a main-thread reply.
            if !PROBE.swap(true, Relaxed) && app.run_on_main_thread(|| {
                UI.store(now(), Relaxed);
                PROBE.store(false, Relaxed);
            }).is_err() {
                PROBE.store(false, Relaxed);
            }
        }
    });
}

pub fn stop() {
    STOP.store(true, Relaxed);
    if let Some(thread) = WATCHER.get() { thread.unpark(); }
}

#[test]
fn stalled_heartbeat_logs_only_on_threshold_and_once_per_minute() {
    let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
    let path = dir.path().join("crash.log");
    let mut last = None;
    check(&path, 14_999, 0, 0, &mut last);
    assert!(!path.exists());
    check(&path, 15_000, 0, 14_000, &mut last);
    check(&path, 74_999, 0, 0, &mut last);
    check(&path, 75_000, 75_000, 0, &mut last);
    let log = std::fs::read_to_string(path).unwrap();
    assert_eq!(log.matches("[HANG DETECTED]").count(), 2);
    assert!(log.contains("stalled=UI ui_ms=15000") && log.contains("stalled=Engine"));
    assert!(log.contains("hook_stage=") && log.contains("attached=") && log.contains("game="));
    assert_eq!(safe_title("C:/private/game"), "[redacted]");
}

#[test]
fn sleep_resume_rebaselines_without_false_hang_but_detects_post_wake_stall() {
    let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
    let path = dir.path().join("crash.log");
    let mut last = None;
    let mut resume_floor = 0u64;

    // 2-hour Windows Modern Standby / Sleep jump while UI & Engine last beat at t=4s.
    let (ui, engine) = (4_000u64, 4_000u64);
    advance_resume_floor(5_000, 7_205_000, 7_200_000, &mut resume_floor);
    check(&path, 7_205_000, ui.max(resume_floor), engine.max(resume_floor), &mut last);
    assert!(!path.exists(), "must not log false hang immediately on OS wake");

    // S3 wall-clock jump where monotonic clock barely moved.
    advance_resume_floor(7_205_000, 7_210_000, 3_600_000, &mut resume_floor);
    check(&path, 7_210_000, ui.max(resume_floor), engine.max(resume_floor), &mut last);
    assert!(!path.exists(), "must not log false hang on wall-clock suspend resume");

    // Genuine stall persisting 15s AFTER wake IS still caught cleanly.
    advance_resume_floor(7_210_000, 7_215_000, 5_000, &mut resume_floor);
    check(&path, 7_215_000, ui.max(resume_floor), engine.max(resume_floor), &mut last);
    assert!(!path.exists());
    advance_resume_floor(7_220_000, 7_225_000, 5_000, &mut resume_floor);
    check(&path, 7_225_000, ui.max(resume_floor), engine.max(resume_floor), &mut last);
    let log = std::fs::read_to_string(path).unwrap();
    assert_eq!(log.matches("[HANG DETECTED]").count(), 1);
    assert!(log.contains("stalled=UI+Engine ui_ms=15000 engine_ms=15000"));
}
