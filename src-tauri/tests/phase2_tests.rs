use hygger_presence_lib::detector::{Detector, FocusState, SystemEnv};
use hygger_presence_lib::discord_rpc::{
    build_handshake_payload, build_set_activity_payload, decode_frame_header, encode_frame,
    parse_ipc_response, ActivityButton, ActivityPayload, RpcConnection, RpcConnector,
    RpcSupervisor, OP_CLOSE, OP_FRAME, OP_HANDSHAKE,
};
use hygger_presence_lib::emulators::{
    clean_rom_title, emulator_key_from_exe, inspect_eden_open_files, inspect_eden_pid,
    inspect_ryujinx_open_files, inspect_ryujinx_pid, match_ryujinx_game, match_vita3k_game,
    normalize_ryujinx_title_id, normalize_vita3k_title_id, parse_eden_log_state,
    parse_ryujinx_log_text, parse_vita3k_window_title, update_eden_log_state,
    update_ryujinx_log_state, EmulatorLogState, EmulatorMatchInfo,
};
use hygger_presence_lib::engine::{
    clip, default_engine_templates, rating_text, same_game, Engine, RouteInput,
    EMULATOR_MISSING_GRACE, MISSING_GRACE, SESSION_GRACE,
};
use hygger_presence_lib::stats::StatsStore;
use hygger_presence_lib::winapi::{self, ProcEntry};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::{tempdir_in, TempDir};

fn test_tempdir() -> TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test_tmp");
    fs::create_dir_all(&base).unwrap();
    tempdir_in(&base).unwrap()
}

// ====================== MOCK SYSTEM ENV ======================

#[derive(Default)]
struct MockState {
    procs: Vec<ProcEntry>,
    exes: HashMap<u32, PathBuf>,
    ancestors: HashMap<u32, Vec<u32>>,
    fg_pid: Option<u32>,
    fg_title: String,
    visible_titles: HashMap<u32, Vec<String>>,
    folder_exes: HashMap<String, HashSet<String>>,
    ryujinx: HashMap<u32, EmulatorMatchInfo>,
    eden: HashMap<u32, EmulatorMatchInfo>,
    idle_seconds: f64,
    alive_pids: Option<HashSet<u32>>,
}

struct MockEnv {
    state: Mutex<MockState>,
}

impl MockEnv {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MockState::default()),
        })
    }

    fn set_proc(&self, pid: u32, ppid: u32, name: &str, exe: Option<&str>) {
        let mut st = self.state.lock().unwrap();
        st.procs.retain(|p| p.pid != pid);
        st.procs.push(ProcEntry {
            pid,
            ppid,
            name_lower: name.to_lowercase(),
        });
        if let Some(e) = exe {
            st.exes.insert(pid, PathBuf::from(e));
        } else {
            st.exes.remove(&pid);
        }
    }

    fn clear_procs(&self) {
        let mut st = self.state.lock().unwrap();
        st.procs.clear();
        st.exes.clear();
    }
}

impl SystemEnv for MockEnv {
    fn snapshot_processes(&self) -> Arc<Vec<ProcEntry>> {
        let st = self.state.lock().unwrap();
        Arc::new(st.procs.clone())
    }

    fn process_exe(&self, pid: u32) -> Option<PathBuf> {
        let st = self.state.lock().unwrap();
        st.exes.get(&pid).cloned()
    }

    fn cached_proc_name(&self, pid: u32) -> String {
        let st = self.state.lock().unwrap();
        st.procs
            .iter()
            .find(|p| p.pid == pid)
            .map(|p| p.name_lower.clone())
            .unwrap_or_default()
    }

    fn get_foreground_pid(&self) -> Option<u32> {
        self.state.lock().unwrap().fg_pid
    }

    fn foreground_window_title(&self) -> String {
        self.state.lock().unwrap().fg_title.clone()
    }

    fn visible_window_titles_for_pid(&self, pid: u32) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .visible_titles
            .get(&pid)
            .cloned()
            .unwrap_or_default()
    }

    fn get_ancestor_pids(&self, pid: u32) -> Vec<u32> {
        self.state
            .lock()
            .unwrap()
            .ancestors
            .get(&pid)
            .cloned()
            .unwrap_or_default()
    }

    fn folder_exe_names(&self, folder: &Path) -> Arc<HashSet<String>> {
        let key = folder.to_string_lossy().to_lowercase();
        let st = self.state.lock().unwrap();
        Arc::new(st.folder_exes.get(&key).cloned().unwrap_or_default())
    }

    fn inspect_ryujinx(&self, pid: u32, _exe_hint: &str) -> Option<EmulatorMatchInfo> {
        self.state.lock().unwrap().ryujinx.get(&pid).cloned()
    }

    fn inspect_eden(&self, pid: u32, _exe_hint: &str) -> Option<EmulatorMatchInfo> {
        self.state.lock().unwrap().eden.get(&pid).cloned()
    }

    fn effective_idle_seconds(&self) -> f64 {
        self.state.lock().unwrap().idle_seconds
    }

    fn pid_exists(&self, pid: u32) -> bool {
        let st = self.state.lock().unwrap();
        if let Some(ref set) = st.alive_pids {
            set.contains(&pid)
        } else {
            st.procs.iter().any(|p| p.pid == pid)
        }
    }

    fn resolve_path(&self, raw: &str) -> Option<PathBuf> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(trimmed))
        }
    }
}

// ====================== MOCK RPC CONNECTOR ======================

struct MockRpcLog {
    updates: Vec<ActivityPayload>,
    clears: usize,
    fail_on_image: Option<String>,
    always_error: Option<String>,
}

struct MockRpcConn {
    log: Arc<Mutex<MockRpcLog>>,
}

impl RpcConnection for MockRpcConn {
    fn is_alive(&self) -> bool {
        true
    }

    fn update(&mut self, payload: &ActivityPayload) -> Result<(), String> {
        let mut log = self.log.lock().unwrap();
        if let Some(ref err) = log.always_error {
            return Err(err.clone());
        }
        if let Some(ref bad) = log.fail_on_image {
            if payload.large_image.as_deref() == Some(bad.as_str()) {
                return Err("bad custom image URL".to_string());
            }
        }
        log.updates.push(payload.clone());
        Ok(())
    }

    fn clear(&mut self) -> Result<(), String> {
        let mut log = self.log.lock().unwrap();
        log.clears += 1;
        Ok(())
    }

    fn close(self: Box<Self>) {}
}

struct MockRpcConnector {
    log: Arc<Mutex<MockRpcLog>>,
}

impl RpcConnector for MockRpcConnector {
    fn connect(&self, _client_id: &str) -> Result<Box<dyn RpcConnection>, String> {
        Ok(Box::new(MockRpcConn {
            log: Arc::clone(&self.log),
        }))
    }
}

// ====================== 1. WINAPI TESTS ======================

#[test]
fn test_winapi_snapshot_ancestors_and_idle() {
    let snap = winapi::snapshot_processes(0.0);
    let my_pid = std::process::id();
    assert!(
        snap.iter().any(|p| p.pid == my_pid),
        "current process must appear in Toolhelp snapshot"
    );
    assert!(winapi::pid_exists(my_pid));
    assert!(!winapi::pid_exists(0));
    assert!(winapi::process_exe(my_pid).is_some());
    assert!(winapi::process_create_time(my_pid).is_some());
    assert!(!winapi::cached_proc_name(my_pid).is_empty());

    // Ancestor chain with cycle guard + max_depth = 12
    let mut parents = HashMap::new();
    for i in 1..=20u32 {
        parents.insert(i, i + 1);
    }
    let anc = winapi::ancestor_pids_from_map(1, &parents, 12);
    assert_eq!(anc.len(), 12);
    assert_eq!(anc[0], 2);
    assert_eq!(anc[11], 13);

    // Cycle should terminate immediately
    let mut cyc = HashMap::new();
    cyc.insert(10, 20);
    cyc.insert(20, 10);
    assert_eq!(winapi::ancestor_pids_from_map(10, &cyc, 12), vec![20]);

    let idle = winapi::get_idle_seconds();
    assert!(idle.is_finite() && idle >= 0.0);
    let eff = winapi::effective_idle_seconds();
    assert!(eff.is_finite() && eff >= 0.0);
}

#[test]
fn test_winapi_open_files_detects_held_temp_file() {
    let dir = test_tempdir();
    let file_path = dir.path().join("hygger_open_handle_probe.nsp");
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .read(true)
        .open(&file_path)
        .unwrap();
    writeln!(f, "probe").unwrap();

    let opened = winapi::process_open_files(std::process::id(), 0.0);
    let target_name = "hygger_open_handle_probe.nsp";
    assert!(
        opened
            .iter()
            .any(|p| p.to_lowercase().ends_with(target_name)),
        "expected open file probe in process_open_files(), got {} files",
        opened.len()
    );
    drop(f);
}

#[test]
fn test_winapi_folder_exe_names_and_is_under() {
    let dir = test_tempdir();
    fs::write(dir.path().join("Game.EXE"), b"").unwrap();
    fs::create_dir_all(dir.path().join("bin").join("sub")).unwrap();
    fs::write(dir.path().join("bin").join("SiglusEngine.exe"), b"").unwrap();
    fs::write(
        dir.path().join("bin").join("sub").join("DeepHelper.exe"),
        b"",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("bin").join("sub").join("too_deep")).unwrap();
    fs::write(
        dir.path()
            .join("bin")
            .join("sub")
            .join("too_deep")
            .join("Ignored.exe"),
        b"",
    )
    .unwrap();
    fs::write(dir.path().join("readme.txt"), b"").unwrap();

    let names = winapi::folder_exe_names_default(dir.path());
    assert!(names.contains("game.exe"));
    assert!(names.contains("siglusengine.exe"));
    assert!(names.contains("deephelper.exe"));
    assert!(!names.contains("ignored.exe"));
    assert!(!names.contains("readme.txt"));

    assert!(winapi::is_under(
        &dir.path().join("Game.EXE"),
        dir.path(),
        2
    ));
    assert!(winapi::is_under(
        &dir.path().join("bin").join("sub").join("DeepHelper.exe"),
        dir.path(),
        2
    ));
    assert!(!winapi::is_under(
        &dir.path()
            .join("bin")
            .join("sub")
            .join("too_deep")
            .join("Ignored.exe"),
        dir.path(),
        2
    ));
}

#[test]
fn test_winapi_wait_for_process_exit_and_cancel() {
    // 1. Cancel waiter on current process -> callback must NOT fire
    let fired_cancel = Arc::new(AtomicBool::new(false));
    let fc = Arc::clone(&fired_cancel);
    let waiter = winapi::wait_for_process_exit(
        std::process::id(),
        move || {
            fc.store(true, Ordering::SeqCst);
        },
        None,
    )
    .expect("waiter on self pid");
    waiter.cancel();
    std::thread::sleep(Duration::from_millis(50));
    assert!(!fired_cancel.load(Ordering::SeqCst));

    // 2. Real short-lived child process -> callback fires on exit
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new("cmd");
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let mut child = cmd.args(["/C", "exit", "0"])
        .spawn()
        .expect("spawn cmd");
    let cpid = child.id();
    let fired_exit = Arc::new(AtomicBool::new(false));
    let fe = Arc::clone(&fired_exit);
    let _w2 = winapi::wait_for_process_exit(
        cpid,
        move || {
            fe.store(true, Ordering::SeqCst);
        },
        Some(5000),
    );
    let _ = child.wait();
    for _ in 0..40 {
        if fired_exit.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(fired_exit.load(Ordering::SeqCst));
}

// ====================== 2. EMULATORS TESTS ======================

#[test]
fn test_emulator_exe_registry_and_versioned_matching() {
    assert_eq!(emulator_key_from_exe("C:\\Emu\\Vita3K.exe"), "vita3k");
    assert_eq!(emulator_key_from_exe("Ryujinx.exe"), "ryujinx");
    assert_eq!(emulator_key_from_exe("Ryujinx.Console.exe"), "ryujinx");
    assert_eq!(emulator_key_from_exe("Ryujinx-Canary.exe"), "ryujinx");
    assert_eq!(emulator_key_from_exe("Ryujinx.Canary.exe"), "ryujinx");
    assert_eq!(emulator_key_from_exe("Ryubing.exe"), "ryujinx");
    assert_eq!(emulator_key_from_exe("Ryujinx_1.4.4.exe"), "ryujinx");
    assert_eq!(emulator_key_from_exe("Ryubing-Canary-2.exe"), "ryujinx");
    assert_eq!(emulator_key_from_exe("eden.exe"), "eden");
    assert_eq!(emulator_key_from_exe("eden-cli.exe"), "eden");
    assert_eq!(emulator_key_from_exe("eden-nightly.exe"), "eden");
    assert_eq!(emulator_key_from_exe("eden-master.exe"), "eden");

    // Excluded helper tools and regular games
    assert_eq!(emulator_key_from_exe("eden-updater.exe"), "");
    assert_eq!(emulator_key_from_exe("eden-room.exe"), "");
    assert_eq!(emulator_key_from_exe("SiglusEngine.exe"), "");
}

#[test]
fn test_vita3k_title_normalization_and_window_parsing() {
    assert_eq!(normalize_vita3k_title_id("pcsg00181"), "PCSG00181");
    assert_eq!(
        normalize_vita3k_title_id("Game Name (pcse00400)"),
        "PCSE00400"
    );
    assert_eq!(normalize_vita3k_title_id("Vita3K v0.2.0"), "");

    let p1 = parse_vita3k_window_title(
        "神次元アイドル ネプテューヌPP (PCSG00181) | Vulkan | 61 FPS (17 ms) | 960x544 | Bilinear",
    )
    .expect("valid Vita3K game window");
    assert_eq!(p1.title_id, "PCSG00181");
    assert_eq!(p1.game_title, "神次元アイドル ネプテューヌPP");

    let p2 = parse_vita3k_window_title("Vita3K | Steins;Gate (PCSE00644)").unwrap();
    assert_eq!(p2.title_id, "PCSE00644");
    assert_eq!(p2.game_title, "Steins;Gate");

    // Menu & ignored chrome windows must return None
    assert!(parse_vita3k_window_title("Vita3K v0.2.0").is_none());
    assert!(parse_vita3k_window_title("__wgldummywindowfodder (PCSG00181)").is_none());
    assert!(parse_vita3k_window_title("Default IME (PCSG00181)").is_none());

    let game = json!({
        "emulator": "vita3k",
        "emulator_title_id": "pcsg00181",
        "exe": "C:\\Vita3K\\Vita3K.exe",
    });
    let (sc, info) = match_vita3k_game(
        &game,
        &[
            "Vita3K v0.2.0".to_string(),
            "Neptunia (PCSG00181) | Vulkan".to_string(),
        ],
    );
    assert_eq!(sc, 100);
    assert_eq!(info.unwrap().title_id, "PCSG00181");
}

#[test]
fn test_ryujinx_log_lifecycle_open_files_and_incremental_reader() {
    assert_eq!(
        normalize_ryujinx_title_id("0100ca7025eb0000"),
        "0100CA7025EB0000"
    );
    assert_eq!(
        normalize_ryujinx_title_id("Game [0100F3B01A76C000][1.0.0].nsp"),
        "0100F3B01A76C000"
    );
    assert_eq!(
        clean_rom_title("C:\\ROMs\\White Album 2 [0100F3B01A76C000][1.0.0] (JPN).nsp"),
        "White Album 2"
    );
    assert_eq!(clean_rom_title("C:\\ROMs\\0100ca7025eb0000.nsp"), "");

    let mut st = EmulatorLogState::default();
    update_ryujinx_log_state(
        &mut st,
        "00:00:01.000 |I| Loader Load: Application Loaded: Clannad v1.0.0 [0100ca7025eb0000] [64-bit]\n",
    );
    assert!(st.running);
    assert!(!st.paused);
    assert_eq!(st.title_id, "0100CA7025EB0000");
    assert_eq!(st.game_title, "Clannad");

    update_ryujinx_log_state(&mut st, "00:01:00.000 |I| Emulation was paused.\n");
    assert!(st.paused);

    update_ryujinx_log_state(&mut st, "00:01:10.000 |I| Emulation was resumed.\n");
    assert!(!st.paused);

    update_ryujinx_log_state(
        &mut st,
        "00:02:00.000 |I| ServiceNv Close: Closing channel\n",
    );
    assert!(!st.running);
    assert!(st.title_id.is_empty());

    // Process identity fallback + <unknown name> clearing
    let parsed = parse_ryujinx_log_text(
        "Application Loaded: <unknown name> v1.0 [0100112233445566]\nProcess identity: application=0100AABBCCDDEEFF\n",
    )
    .unwrap();
    assert_eq!(parsed.title_id, "0100AABBCCDDEEFF");
    assert_eq!(parsed.game_title, "");

    // Open-files fallback when logging disabled (ignores system applet + registered/)
    let fallback = inspect_ryujinx_open_files(&[
        "C:\\Ryujinx\\games\\0100000000001000\\cache.bin".to_string(),
        "C:\\Ryujinx\\nand\\registered\\0100999999999999.nsp".to_string(),
        "D:\\Switch\\Tsukihime [0100F3B01A76C000] (JP).xci".to_string(),
    ])
    .expect("ROM fallback");
    assert_eq!(fallback.title_id, "0100F3B01A76C000");
    assert_eq!(fallback.game_title, "Tsukihime");

    // Authoritative log overrides stale ROM handle after stop
    let dir = test_tempdir();
    let logs_dir = dir.path().join("portable").join("Logs");
    fs::create_dir_all(&logs_dir).unwrap();
    let log_file = logs_dir.join("Ryujinx_test.log");
    fs::write(
        &log_file,
        "Application Loaded: Summer Pockets v1.0.0 [0100F3B01A76C000]\nApplication ReloadConfig: stopped\n",
    )
    .unwrap();
    let stopped = inspect_ryujinx_open_files(&[
        log_file.to_string_lossy().into_owned(),
        "D:\\Switch\\Summer Pockets [0100F3B01A76C000].nsp".to_string(),
    ]);
    assert!(
        stopped.is_none(),
        "stop marker in active log must override stale .nsp handle"
    );

    // Incremental inspect_ryujinx_pid on temp portable log
    let fake_exe = dir.path().join("Ryujinx.exe");
    fs::write(
        &log_file,
        "Application Loaded: Rewrite+ v1.0.0 [0100ABCD00001111]\n",
    )
    .unwrap();
    let fake_pid = 990_001;
    let info1 = inspect_ryujinx_pid(fake_pid, &fake_exe.to_string_lossy(), Some(0.0))
        .expect("initial load");
    assert_eq!(info1.title_id, "0100ABCD00001111");
    assert!(!info1.paused);

    let mut fh = OpenOptions::new().append(true).open(&log_file).unwrap();
    writeln!(fh, "Emulation was paused.").unwrap();
    drop(fh);
    let info2 = inspect_ryujinx_pid(fake_pid, &fake_exe.to_string_lossy(), Some(0.0))
        .expect("paused state");
    assert!(info2.paused);

    let game = json!({
        "emulator": "ryujinx",
        "emulator_title_id": "0100F3B01A76C000",
    });
    let (sc, _) = match_ryujinx_game(
        &game,
        &["D:\\Switch\\Tsukihime [0100F3B01A76C000].nsp".to_string()],
    );
    assert_eq!(sc, 100);
}

#[test]
fn test_eden_log_lifecycle_open_files_and_incremental_reader() {
    let mut st = EmulatorLogState::default();
    update_eden_log_state(
        &mut st,
        "[0.100] Frontend <Info> Booting game: 0100CA7025EB0000 | Witch on the Holy Night (64-bit) | 1.0.0\n",
    );
    assert!(st.running);
    assert_eq!(st.title_id, "0100CA7025EB0000");
    assert_eq!(st.game_title, "Witch on the Holy Night");

    // System applet ID must be ignored
    update_eden_log_state(
        &mut st,
        "[0.200] Frontend <Info> Booting game: 0100000000001000 | qlaunch | 1.0.0\n",
    );
    assert_eq!(st.title_id, "0100CA7025EB0000");

    update_eden_log_state(&mut st, "[1.000] Frontend <Info> Emulation paused\n");
    assert!(st.paused);
    update_eden_log_state(&mut st, "[2.000] Frontend <Info> Emulation resumed\n");
    assert!(!st.paused);

    // Core Load line updates title (strips 32-bit suffix)
    update_eden_log_state(
        &mut st,
        "[3.000] Core <Info> core.cpp:Load: Loading Mahoyo (32-bit) (0100CA7025EB0000)\n",
    );
    assert_eq!(st.game_title, "Mahoyo");

    // Stop marker clears state
    let stopped = parse_eden_log_state(
        "Booting game: 0100CA7025EB0000 | Mahoyo (64-bit) | 1.0\nShutting down emulation\n",
    );
    assert!(!stopped.running);
    assert!(stopped.title_id.is_empty());

    // Open-files fallback via shader cache
    let open = inspect_eden_open_files(&[
        "C:\\Eden\\user\\shader\\0100555566667777\\vulkan.bin".to_string(),
    ])
    .expect("shader cache fallback");
    assert_eq!(open.title_id, "0100555566667777");

    // Incremental inspect_eden_pid
    let dir = test_tempdir();
    let log_dir = dir.path().join("user").join("log");
    fs::create_dir_all(&log_dir).unwrap();
    let log_file = log_dir.join("eden_log.txt");
    fs::write(
        &log_file,
        "Booting game: 0100998877665544 | Fate/stay night (64-bit) | 1.0.0\n",
    )
    .unwrap();
    let fake_exe = dir.path().join("eden-nightly.exe");
    let info = inspect_eden_pid(990_002, &fake_exe.to_string_lossy(), Some(0.0))
        .expect("eden log load");
    assert_eq!(info.title_id, "0100998877665544");
    assert_eq!(info.game_title, "Fate/stay night");
}

// ====================== 3. DETECTOR TESTS ======================

#[test]
fn test_detector_5_tier_scoring_and_blocked_emulator_guard() {
    let env = MockEnv::new();
    let mut det = Detector::new(env.clone());

    let games = vec![
        // 0: tier 100 exact path match
        json!({ "title": "Exact", "exe": "C:\\Games\\Alpha\\game.exe", "process_names": [] }),
        // 1: tier 90 same parent + name (when path differs or casing matches parent)
        json!({ "title": "SameFolder", "exe": "C:\\Games\\Beta\\runner.exe", "process_names": [] }),
        // 2: tier 70 process_names
        json!({ "title": "Helper", "exe": "C:\\Games\\Gamma\\launcher.exe", "process_names": ["siglusengine.exe"] }),
        // 3: tier 60 exclusive folder other exe
        json!({ "title": "FolderOnly", "exe": "C:\\Games\\Delta\\start.exe", "process_names": [] }),
        // 4: tier 10 unique bare filename
        json!({ "title": "UniqueName", "exe": "C:\\OldPath\\unique_vn.exe", "process_names": [] }),
        // 5: plain entry pointing at emulator exe -> MUST BE BLOCKED
        json!({ "title": "BlockedEmu", "exe": "C:\\Emu\\Vita3K.exe", "process_names": [] }),
        // 6 & 7: duplicate bare filename -> tier 10 must NOT trigger
        json!({ "title": "DupA", "exe": "C:\\Flat\\dup_a\\engine.exe", "process_names": [] }),
        json!({ "title": "DupB", "exe": "C:\\Flat\\dup_b\\engine.exe", "process_names": [] }),
    ];

    {
        let mut st = env.state.lock().unwrap();
        let mut delta_exes = HashSet::new();
        delta_exes.insert("start.exe".to_string());
        delta_exes.insert("patched.exe".to_string());
        st.folder_exes
            .insert("c:\\games\\delta".to_string(), delta_exes);
    }

    // Blocked emulator exe never matches plain PC entry
    env.set_proc(100, 1, "vita3k.exe", Some("C:\\Emu\\Vita3K.exe"));
    assert!(det.find_active_game(&games).is_none());
    env.clear_procs();

    // Non-unique bare filename at unrelated path does NOT match tier 10
    env.set_proc(101, 1, "engine.exe", Some("D:\\Elsewhere\\engine.exe"));
    assert!(det.find_active_game(&games).is_none());
    env.clear_procs();

    // Tier 10: unique bare filename at moved path
    env.set_proc(102, 1, "unique_vn.exe", Some("D:\\Moved\\unique_vn.exe"));
    let (idx, _) = det.find_active_game(&games).expect("tier 10");
    assert_eq!(idx, 4);

    // Tier 60 beats tier 10: exclusive folder other exe
    env.set_proc(103, 1, "patched.exe", Some("C:\\Games\\Delta\\patched.exe"));
    let (idx, _) = det.find_active_game(&games).expect("tier 60");
    assert_eq!(idx, 3);

    let mut shared = games.clone();
    shared.push(json!({"title": "Nested", "exe": r"C:\Games\Delta\sub\other.exe"}));
    assert_eq!(det.find_active_game(&shared).unwrap().0, 4);

    // Tier 70 beats tier 60: process_names
    env.set_proc(
        104,
        1,
        "siglusengine.exe",
        Some("D:\\Wrapper\\SiglusEngine.exe"),
    );
    let (idx, _) = det.find_active_game(&games).expect("tier 70");
    assert_eq!(idx, 2);

    // Tier 100 beats everything: exact full resolved path
    env.set_proc(105, 1, "game.exe", Some("c:\\games\\alpha\\GAME.EXE"));
    let (idx, _) = det.find_active_game(&games).expect("tier 100");
    assert_eq!(idx, 0);
}

#[test]
fn test_detector_resolve_focus_pc_ancestors_and_emulators() {
    let env = MockEnv::new();
    let mut det = Detector::new(env.clone());

    let games = vec![
        json!({ "title": "PCGame", "exe": "C:\\VN\\pc.exe", "process_names": ["helper.exe"] }),
        json!({ "title": "VitaVN", "emulator": "vita3k", "emulator_title_id": "PCSG00181", "exe": "C:\\Emu\\Vita3K.exe" }),
        json!({ "title": "SwitchVN", "emulator": "ryujinx", "emulator_title_id": "0100CA7025EB0000", "exe": "C:\\Emu\\Ryujinx.exe" }),
    ];

    let mut pids = HashSet::new();
    pids.insert(500);

    // No foreground window -> Unknown
    env.state.lock().unwrap().fg_pid = None;
    let (focus, reason) = det.resolve_focus(&games, 0, &pids);
    assert_eq!(focus, FocusState::Unknown);
    assert_eq!(reason, "no-foreground-window");

    // Foreground is matched PID -> Focused
    env.state.lock().unwrap().fg_pid = Some(500);
    let (focus, reason) = det.resolve_focus(&games, 0, &pids);
    assert_eq!(focus, FocusState::Focused);
    assert_eq!(reason, "foreground-is-matched-pid");

    // Foreground is child of matched launcher (Locale Emulator / GalFC) -> Focused
    {
        let mut st = env.state.lock().unwrap();
        st.fg_pid = Some(501);
        st.ancestors.insert(501, vec![500, 1]);
    }
    let (focus, reason) = det.resolve_focus(&games, 0, &pids);
    assert_eq!(focus, FocusState::Focused);
    assert_eq!(reason, "foreground-child-of-500");

    // Foreground matches helper process_names fallback -> Focused
    {
        let mut st = env.state.lock().unwrap();
        st.ancestors.clear();
        st.fg_pid = Some(600);
        st.procs.push(ProcEntry {
            pid: 600,
            ppid: 1,
            name_lower: "helper.exe".to_string(),
        });
    }
    let (focus, reason) = det.resolve_focus(&games, 0, &pids);
    assert_eq!(focus, FocusState::Focused);
    assert_eq!(reason, "foreground-looks-like-game");

    // Unrelated foreground window -> Paused
    env.state.lock().unwrap().fg_pid = Some(999);
    let (focus, _) = det.resolve_focus(&games, 0, &pids);
    assert_eq!(focus, FocusState::Paused);

    // Vita3K: menu window focused -> Paused; game window focused -> Focused
    let mut vita_pids = HashSet::new();
    vita_pids.insert(700);
    {
        let mut st = env.state.lock().unwrap();
        st.fg_pid = Some(700);
        st.fg_title = "Vita3K v0.2.0".to_string();
    }
    let (focus, reason) = det.resolve_focus(&games, 1, &vita_pids);
    assert_eq!(focus, FocusState::Paused);
    assert_eq!(reason, "vita3k-non-game-window-focused");

    env.state.lock().unwrap().fg_title = "My VN (PCSG00181) | Vulkan".to_string();
    let (focus, _) = det.resolve_focus(&games, 1, &vita_pids);
    assert_eq!(focus, FocusState::Focused);

    // Ryujinx: emulation paused -> Paused
    let mut ryu_pids = HashSet::new();
    ryu_pids.insert(800);
    {
        let mut st = env.state.lock().unwrap();
        st.fg_pid = Some(800);
        st.ryujinx.insert(
            800,
            EmulatorMatchInfo {
                title_id: "0100CA7025EB0000".to_string(),
                game_title: "SwitchVN".to_string(),
                rom_path: String::new(),
                paused: true,
            },
        );
    }
    let (focus, reason) = det.resolve_focus(&games, 2, &ryu_pids);
    assert_eq!(focus, FocusState::Paused);
    assert_eq!(reason, "ryujinx-emulation-paused");
}

// ====================== 4. DISCORD RPC TESTS ======================

#[test]
fn test_discord_ipc_framing_and_payloads() {
    let hs = build_handshake_payload("1234567890");
    assert_eq!(hs["v"], 1);
    assert_eq!(hs["client_id"], "1234567890");

    let frame = encode_frame(OP_HANDSHAKE, &hs).unwrap();
    let (op, len) = decode_frame_header(frame[..8].try_into().unwrap());
    assert_eq!(op, OP_HANDSHAKE);
    assert_eq!(len as usize, frame.len() - 8);

    let act = ActivityPayload {
        name: Some("White Album 2".to_string()),
        details: Some("Leaf | 2010".to_string()),
        state: Some("Reading".to_string()),
        start: Some(1_700_000_000),
        large_image: Some("https://t.vndb.org/cv/12/3456.jpg".to_string()),
        large_text: Some("White Album 2".to_string()),
        small_image: None,
        small_text: None,
        buttons: vec![
            ActivityButton {
                label: "A very long button label exceeding thirty two characters".to_string(),
                url: "https://vndb.org/v2920".to_string(),
            },
            ActivityButton {
                label: "Invalid".to_string(),
                url: "ftp://invalid.example".to_string(),
            },
        ],
    };
    let req = build_set_activity_payload(4242, Some(&act), "nonce-1");
    assert_eq!(req["cmd"], "SET_ACTIVITY");
    assert_eq!(req["args"]["pid"], 4242);
    assert_eq!(req["args"]["activity"]["name"], "White Album 2");
    assert_eq!(req["args"]["activity"]["timestamps"]["start"], 1_700_000_000);
    let btns = req["args"]["activity"]["buttons"].as_array().unwrap();
    assert_eq!(btns.len(), 1);
    assert!(btns[0]["label"].as_str().unwrap().chars().count() <= 32);

    // Clear payload sets activity: null
    let clr = build_set_activity_payload(4242, None, "nonce-2");
    assert!(clr["args"]["activity"].is_null());

    // Error response parsing
    let err_json = br#"{"evt":"ERROR","data":{"code":4000,"message":"Rate limited"}}"#;
    let err = parse_ipc_response(OP_FRAME, err_json).unwrap_err();
    assert!(err.to_lowercase().contains("rate"));
    assert!(parse_ipc_response(OP_CLOSE, br#"{"message":"bye"}"#).is_err());
}

#[test]
fn test_discord_rpc_supervisor_bad_image_fallback_and_rate_limit() {
    let log = Arc::new(Mutex::new(MockRpcLog {
        updates: Vec::new(),
        clears: 0,
        fail_on_image: Some("https://bad.invalid/img.png".to_string()),
        always_error: None,
    }));
    let sup = RpcSupervisor::new(
        "999999".to_string(),
        Arc::new(MockRpcConnector {
            log: Arc::clone(&log),
        }),
    );

    let payload = ActivityPayload {
        name: Some("Test VN".to_string()),
        large_image: Some("https://bad.invalid/img.png".to_string()),
        ..Default::default()
    };
    sup.submit_push(payload, Some("https://t.vndb.org/cv/cover.jpg".to_string()));

    for _ in 0..40 {
        if !log.lock().unwrap().updates.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    {
        let l = log.lock().unwrap();
        assert_eq!(l.updates.len(), 1);
        assert_eq!(
            l.updates[0].large_image.as_deref(),
            Some("https://t.vndb.org/cv/cover.jpg")
        );
    }

    // Trigger rate-limit backoff (60s)
    log.lock().unwrap().always_error = Some("rate limit exceeded".to_string());
    sup.submit_push(
        ActivityPayload {
            name: Some("Rate Test".to_string()),
            ..Default::default()
        },
        None,
    );
    for _ in 0..40 {
        let snap = sup.snapshot();
        if snap.next_push_at > 0.0 {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs_f64();
            assert!(
                snap.next_push_at - now >= 50.0,
                "rate limit should trigger ~60s backoff"
            );
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    sup.close();
}

// ====================== 5. ENGINE TESTS ======================

#[test]
fn test_engine_var_map_19_vars_clip_and_rating() {
    assert_eq!(rating_text(Some(&json!(87.5))), "8.75");
    assert_eq!(rating_text(Some(&json!(8.75))), "8.75");
    assert_eq!(rating_text(Some(&json!("8,50"))), "8.50");
    assert_eq!(rating_text(Some(&json!("N/A"))), "N/A");
    assert_eq!(rating_text(None), "N/A");

    let long_line = "a".repeat(150);
    let clipped = clip(&long_line, 128);
    assert_eq!(clipped.chars().count(), 128);
    assert!(clipped.ends_with('\u{2026}'));

    let env = MockEnv::new();
    let log = Arc::new(Mutex::new(MockRpcLog {
        updates: Vec::new(),
        clears: 0,
        fail_on_image: None,
        always_error: None,
    }));
    let mut eng = Engine::with_backends(
        String::new(),
        default_engine_templates(),
        json!({}),
        json!({}),
        None,
        Some(300.0),
        true,
        env,
        Arc::new(MockRpcConnector { log }),
    );
    eng.session_seconds = 95.0;
    eng.total_seconds = 3665.0;

    let game = json!({
        "title": "SubaHibi",
        "original": "素晴らしき日々",
        "romanized": "Subarashiki Hibi",
        "developer": "KeroQ",
        "year": "2010",
        "vndb_id": "v3144",
        "rating_average": 88.2,
        "rating_weighted": "N/A",
        "vndb_rank": "#12",
        "vndb_popularity": "#30",
        "bangumi_rating": "8.9",
        "bangumi_rank": "#15",
        "egs_median": "90",
        "egs_average": "89",
        "egs_rank": "#8",
        "vndb_vote": "10.0",
        "vndb_labels": ["Playing", "Favorite"],
    });

    let vars = eng.var_map(&game, "Reading");
    assert_eq!(vars.len(), 19);
    assert_eq!(vars["title"], "素晴らしき日々");
    assert_eq!(vars["romanized_title"], "Subarashiki Hibi");
    assert_eq!(vars["developer"], "KeroQ");
    assert_eq!(vars["year"], "2010");
    assert_eq!(vars["status"], "Reading");
    assert_eq!(vars["session_time"], "1m 35s");
    assert_eq!(vars["total_time"], "1h 01m 05s");
    assert_eq!(vars["rating_average"], "8.82");
    // Weighted falls back to average when N/A
    assert_eq!(vars["rating_weighted"], "8.82");
    assert_eq!(vars["vndb"], "v3144");
    assert_eq!(vars["vndb_rank"], "#12");
    assert_eq!(vars["vndb_popularity"], "#30");
    assert_eq!(vars["bangumi_rating"], "8.9");
    assert_eq!(vars["bangumi_rank"], "#15");
    assert_eq!(vars["egs_median"], "90");
    assert_eq!(vars["egs_average"], "89");
    assert_eq!(vars["egs_rank"], "#8");
    assert_eq!(vars["vndb_user_vote"], "10.0");
    assert_eq!(vars["vndb_label"], "Playing, Favorite");
}

#[test]
fn test_engine_routes_accumulative_duplicate_orders_and_count() {
    let env = MockEnv::new();
    let log = Arc::new(Mutex::new(MockRpcLog {
        updates: Vec::new(),
        clears: 0,
        fail_on_image: None,
        always_error: None,
    }));
    let saves = Arc::new(AtomicUsize::new(0));
    let saves_c = Arc::clone(&saves);

    let mut eng = Engine::with_backends(
        String::new(),
        default_engine_templates(),
        json!({}),
        json!({}),
        None,
        None,
        true,
        env,
        Arc::new(MockRpcConnector { log }),
    );
    eng.on_save = Some(Arc::new(move |_| {
        saves_c.fetch_add(1, Ordering::SeqCst);
    }));
    eng.games.push(json!({ "title": "WA2", "exe": "C:\\WA2\\wa2.exe" }));

    assert!(eng.add_route(0, "IC", 3600.0, None, Some(1), true, "Main"));
    assert!(eng.add_route(0, "Setsuna", 7200.0, None, Some(2), true, "CC"));
    // Duplicate name rejected
    assert!(!eng.add_route(0, "IC", 100.0, None, None, true, ""));

    // Rename route & update seconds
    assert!(eng.rename_route(0, "IC", "Introductory Chapter", Some(4000.0), None));
    assert_eq!(Engine::route_seconds(&eng.games[0], "Introductory Chapter"), 4000.0);

    // Set all routes with out-of-list read orders, duplicate order=2, and count=false
    let ok = eng.set_all_routes(
        0,
        &[
            RouteInput {
                name: "Coda".to_string(),
                seconds: 500.0,
                acc: 0.0,
                count: Some(true),
                category: Some("End".to_string()),
                order: Some(3),
            },
            RouteInput {
                name: "SideStory".to_string(),
                seconds: 999.0,
                acc: 0.0,
                count: Some(false),
                category: Some("Extra".to_string()),
                order: Some(2),
            },
            RouteInput {
                name: "CC".to_string(),
                seconds: 300.0,
                acc: 0.0,
                count: Some(true),
                category: Some("Mid".to_string()),
                order: Some(2),
            },
            RouteInput {
                name: "IC".to_string(),
                seconds: 100.0,
                acc: 0.0,
                count: Some(true),
                category: Some("Start".to_string()),
                order: Some(1),
            },
        ],
    );
    assert!(ok);

    let rows = Engine::routes(&eng.games[0]);
    // Order walked: IC(order=1, +100 -> 100), SideStory(order=2, count=false -> 100),
    // CC(order=2, +300 -> 400), Coda(order=3, +500 -> 900)
    assert_eq!(rows[3].name, "IC");
    assert_eq!(rows[3].acc, 100.0);
    assert_eq!(rows[1].name, "SideStory");
    assert_eq!(rows[1].acc, 100.0);
    assert_eq!(rows[2].name, "CC");
    assert_eq!(rows[2].acc, 400.0);
    assert_eq!(rows[0].name, "Coda");
    assert_eq!(rows[0].acc, 900.0);
    assert_eq!(Engine::route_total(&eng.games[0]), 900.0);
    assert!(saves.load(Ordering::SeqCst) >= 4);
}

#[test]
fn test_engine_clock_buffer_afk_record_time_and_repair() {
    let dir = test_tempdir();
    let stats = Arc::new(StatsStore::open(dir.path().join("stats.db")));
    let env = MockEnv::new();
    let log = Arc::new(Mutex::new(MockRpcLog {
        updates: Vec::new(),
        clears: 0,
        fail_on_image: None,
        always_error: None,
    }));

    let mut eng = Engine::with_backends(
        String::new(),
        default_engine_templates(),
        json!({}),
        json!({}),
        Some(Arc::clone(&stats)),
        Some(60.0),
        true,
        env.clone(),
        Arc::new(MockRpcConnector { log }),
    );
    eng.games.push(json!({
        "title": "TestVN",
        "original": "TestVN",
        "vndb_id": "v100",
        "exe": "C:\\VN\\test.exe",
        "total_seconds": 0.0,
    }));

    env.set_proc(10, 1, "test.exe", Some("C:\\VN\\test.exe"));
    env.state.lock().unwrap().fg_pid = Some(10);
    env.state.lock().unwrap().idle_seconds = 0.0;

    // t=1000: starts Reading
    eng.tick_at(1000.0);
    assert_eq!(eng.status.as_deref(), Some("Reading"));

    // t=1003: 3s elapsed -> live_total = 3.0, pending = 3.0, stats.db still 0
    eng.sample_clock(Some(1003.0));
    assert!((eng.live_total(Some(1003.0)) - 3.0).abs() < 0.01);
    assert!((eng.pending_seconds(Some(1003.0)).0 - 3.0).abs() < 0.01);
    assert_eq!(stats.sum_seconds("TestVN", "v100").unwrap(), 0.0);

    // Pause at t=1003 -> 3s banked into total_seconds + 5s _stat_buffer (still < 5s -> not in stats.db yet)
    env.state.lock().unwrap().fg_pid = Some(9999);
    eng.tick_at(1003.0);
    assert_eq!(eng.status.as_deref(), Some("Paused"));
    assert!((eng.games[0]["total_seconds"].as_f64().unwrap() - 3.0).abs() < 0.01);
    assert!((eng.live_total(Some(1003.0)) - 3.0).abs() < 0.01);
    assert!((eng.pending_seconds(Some(1003.0)).0 - 3.0).abs() < 0.01);
    assert_eq!(stats.sum_seconds("TestVN", "v100").unwrap(), 0.0);

    // Resume Reading at t=1005 -> read until t=1009 (4s) -> flush_open_segment -> 3+4=7s >= 5s -> flushes to stats.db!
    env.state.lock().unwrap().fg_pid = Some(10);
    eng.tick_at(1005.0);
    assert_eq!(eng.status.as_deref(), Some("Reading"));
    eng.flush_open_segment(Some(1009.0));
    assert!((eng.games[0]["total_seconds"].as_f64().unwrap() - 7.0).abs() < 0.01);
    assert!((stats.sum_seconds("TestVN", "v100").unwrap() - 7.0).abs() < 0.01);

    // AFK subtraction: reading continues from t=1009..t=1079 (70s), user idle for 65s -> only 5s added!
    env.state.lock().unwrap().idle_seconds = 65.0;
    eng.tick_at(1079.0);
    assert_eq!(eng.status.as_deref(), Some("Idle"));
    assert!(
        (eng.games[0]["total_seconds"].as_f64().unwrap() - 12.0).abs() < 0.01,
        "AFK time must be subtracted: expected 12.0, got {}",
        eng.games[0]["total_seconds"]
    );
    assert!((stats.sum_seconds("TestVN", "v100").unwrap() - 12.0).abs() < 0.01);

    // record_time = false stops all clock accumulation and removes timer from preview
    env.state.lock().unwrap().idle_seconds = 0.0;
    eng.set_record_time(false);
    eng.tick_at(1100.0);
    eng.tick_at(1120.0);
    assert!((eng.games[0]["total_seconds"].as_f64().unwrap() - 12.0).abs() < 0.01);
    assert!(eng.preview.as_ref().unwrap().start.is_none());

    // Repair leaked totals in both directions
    eng.games.push(json!({
        "title": "StatsAhead",
        "original": "StatsAhead",
        "vndb_id": "v200",
        "exe": "C:\\VN\\a.exe",
        "total_seconds": 100.0,
    }));
    stats.add("v200", "StatsAhead", "a.exe", 1000, 1102, 102.5, 0.0);

    eng.games.push(json!({
        "title": "TotalAhead",
        "original": "TotalAhead",
        "vndb_id": "v201",
        "exe": "C:\\VN\\b.exe",
        "total_seconds": 53.0,
    }));
    stats.add("v201", "TotalAhead", "b.exe", 1000, 1050, 50.0, 0.0);

    eng.games.push(json!({
        "title": "PreStatsLegacy",
        "original": "PreStatsLegacy",
        "vndb_id": "v202",
        "exe": "C:\\VN\\c.exe",
        "total_seconds": 36000.0,
    }));
    stats.add("v202", "PreStatsLegacy", "c.exe", 1000, 1020, 20.0, 0.0);

    // Same identity across executables must not recover the missing 3s twice.
    let alias = eng.games[2].clone();
    eng.games.push(alias);
    stats.add("v999", "TotalAhead", "other.exe", 1000, 1040, 40.0, 0.0);
    assert!(eng.repair_leaked_totals(5.0));
    assert!((eng.games[1]["total_seconds"].as_f64().unwrap() - 102.5).abs() < 0.01);
    assert!((eng.games[2]["total_seconds"].as_f64().unwrap() - 53.0).abs() < 0.01);
    assert!((stats.sum_seconds("TotalAhead", "v201").unwrap() - 53.0).abs() < 0.01);
    assert_eq!(stats.sum_seconds("TotalAhead", "v999"), Some(40.0));
    // Gap > 5s must NEVER be touched or reduced
    assert!((eng.games[3]["total_seconds"].as_f64().unwrap() - 36000.0).abs() < 0.01);
    assert!((stats.sum_seconds("PreStatsLegacy", "v202").unwrap() - 20.0).abs() < 0.01);
}

#[test]
fn test_engine_session_memory_grace_missing_grace_and_handover() {
    let env = MockEnv::new();
    let log = Arc::new(Mutex::new(MockRpcLog {
        updates: Vec::new(),
        clears: 0,
        fail_on_image: None,
        always_error: None,
    }));
    let mut eng = Engine::with_backends(
        String::new(),
        default_engine_templates(),
        json!({}),
        json!({}),
        None,
        Some(300.0),
        true,
        env.clone(),
        Arc::new(MockRpcConnector { log }),
    );
    eng.games = vec![
        json!({ "title": "GameA", "original": "GameA", "vndb_id": "v1", "exe": "C:\\A\\a.exe", "total_seconds": 0.0 }),
        json!({ "title": "GameB", "original": "GameB", "vndb_id": "v2", "exe": "C:\\B\\b.exe", "total_seconds": 0.0 }),
        // Same folder as GameA -> handover target
        json!({ "title": "GameA", "original": "GameA", "vndb_id": "v1", "exe": "C:\\A\\engine.exe", "total_seconds": 0.0 }),
        json!({ "title": "EmuVN", "emulator": "vita3k", "emulator_title_id": "PCSG00181", "exe": "C:\\Emu\\Vita3K.exe", "total_seconds": 0.0 }),
    ];

    assert!(same_game(&eng.games[0], &eng.games[2]));
    assert!(!same_game(&eng.games[0], &eng.games[1]));

    // Both GameA and GameB running; focus GameA for 10s
    env.set_proc(10, 1, "a.exe", Some("C:\\A\\a.exe"));
    env.set_proc(20, 1, "b.exe", Some("C:\\B\\b.exe"));
    env.state.lock().unwrap().fg_pid = Some(10);
    eng.tick_at(2000.0);
    eng.tick_at(2010.0);
    assert!((eng.session_seconds - 10.0).abs() < 0.01);

    // Switch focus to GameB for 5s -> GameA stays remembered
    env.state.lock().unwrap().fg_pid = Some(20);
    eng.tick_at(2010.0);
    eng.tick_at(2015.0);
    assert!((eng.session_seconds - 5.0).abs() < 0.01);

    // Switch back to GameA -> GameA continues at 10s!
    env.state.lock().unwrap().fg_pid = Some(10);
    eng.tick_at(2015.0);
    assert!((eng.session_seconds - 10.0).abs() < 0.01);

    // Handover: GameA (a.exe) exits and C:\A\engine.exe takes over -> session continues at 10s!
    env.clear_procs();
    env.set_proc(30, 1, "engine.exe", Some("C:\\A\\engine.exe"));
    env.state.lock().unwrap().fg_pid = Some(30);
    eng.invalidate_scan_cache();
    eng.tick_at(2020.0);
    assert!(
        (eng.session_seconds - 15.0).abs() < 0.01,
        "handover must carry accumulated session (10+5=15), got {}",
        eng.session_seconds
    );

    // Missing grace (PC = 2.0s): disappears at t=2025, still present at t=2026 (< 2.0s), clears at t=2027.5
    env.clear_procs();
    eng.invalidate_scan_cache();
    eng.tick_at(2025.0);
    assert!(eng.active_game().is_some());
    assert!(!eng.state_snapshot().clock_running);
    assert!((eng.session_seconds - 20.0).abs() < 0.01);
    eng.tick_at(2025.0 + MISSING_GRACE - 0.5);
    assert!(eng.active_game().is_some());
    eng.tick_at(2025.0 + MISSING_GRACE + 0.1);
    assert!(eng.active_game().is_none());

    // Reopen within SESSION_GRACE (8.0s) -> session continues!
    env.set_proc(31, 1, "engine.exe", Some("C:\\A\\engine.exe"));
    env.state.lock().unwrap().fg_pid = Some(31);
    eng.invalidate_scan_cache();
    eng.tick_at(2030.0);
    assert!(
        (eng.session_seconds - 20.0).abs() < 0.01,
        "reopen within SESSION_GRACE must preserve session, got {}",
        eng.session_seconds
    );

    // Close and wait past SESSION_GRACE -> session resets to 0!
    env.clear_procs();
    eng.invalidate_scan_cache();
    eng.tick_at(2040.0);
    eng.tick_at(2043.0);
    assert!(eng.active_game().is_none());
    env.set_proc(32, 1, "engine.exe", Some("C:\\A\\engine.exe"));
    env.state.lock().unwrap().fg_pid = Some(32);
    eng.invalidate_scan_cache();
    eng.tick_at(2043.0 + SESSION_GRACE + 1.0);
    assert!((eng.session_seconds - 0.0).abs() < 0.01);

    // Emulator missing grace is 0.5s
    env.clear_procs();
    eng.invalidate_scan_cache();
    eng.tick_at(2100.0);
    eng.tick_at(2103.0);
    env.set_proc(40, 1, "vita3k.exe", Some("C:\\Emu\\Vita3K.exe"));
    {
        let mut st = env.state.lock().unwrap();
        st.fg_pid = Some(40);
        st.fg_title = "VN (PCSG00181)".to_string();
        st.visible_titles
            .insert(40, vec!["VN (PCSG00181)".to_string()]);
    }
    eng.invalidate_scan_cache();
    eng.tick_at(2110.0);
    assert!(eng.active_game().is_some());

    // Close Vita3K game window -> clears after EMULATOR_MISSING_GRACE (0.5s)
    env.state.lock().unwrap().visible_titles.clear();
    eng.tick_at(2111.0);
    assert!(eng.active_game().is_some());
    eng.tick_at(2111.0 + EMULATOR_MISSING_GRACE + 0.1);
    assert!(eng.active_game().is_none());
}

#[test]
fn paused_exit_drains_short_tail_before_session_expiry() {
    let dir = test_tempdir();
    let path = dir.path().join("stats.db");
    let stats = Arc::new(StatsStore::open(&path));
    let env = MockEnv::new();
    let log = Arc::new(Mutex::new(MockRpcLog {
        updates: Vec::new(), clears: 0, fail_on_image: None, always_error: None,
    }));
    let mut eng = Engine::with_backends(
        String::new(), default_engine_templates(), json!({}), json!({}),
        Some(stats.clone()), Some(60.0), true, env.clone(), Arc::new(MockRpcConnector { log }),
    );
    eng.games.push(json!({"title":"Mono","exe":"C:\\VN\\MONOMONO_cn.exe"}));
    let saved = dir.path().join("games.json");
    eng.on_save = Some(Arc::new(move |games| {
        std::fs::write(&saved, serde_json::to_vec(games).unwrap()).unwrap();
    }));
    env.set_proc(10, 1, "MONOMONO_cn.exe", Some("C:\\VN\\MONOMONO_cn.exe"));
    env.state.lock().unwrap().fg_pid = Some(10);
    eng.tick_at(1000.0);
    env.state.lock().unwrap().fg_pid = Some(9999);
    eng.tick_at(1002.5);
    assert_eq!(eng.status.as_deref(), Some("Paused"));
    env.clear_procs();
    eng.invalidate_scan_cache();
    eng.tick_at(1003.0);
    let reader = StatsStore::open(&path);
    // The grace period is for handover. Storage must not wait for it.
    assert!(eng.active_game().is_some());
    assert_eq!(eng.state_snapshot().stats_revision, 1);
    assert_eq!(reader.sum_seconds("Mono", ""), Some(2.5));
    eng.tick_at(1005.1);
    assert_eq!(reader.sum_seconds("Mono", ""), Some(2.5));
    let games: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.path().join("games.json")).unwrap()).unwrap();
    assert_eq!(games[0]["total_seconds"], 2.5);
    eng.tick_at(1013.7);
    eng.rpc.set_last_error("rpc: unavailable".into());
    assert!(eng.state_snapshot().last_error.is_empty());
    assert!(!eng.state_snapshot().rpc_error.is_empty());
    eng.close();
    assert_eq!(reader.sum_seconds("Mono", ""), Some(2.5));
}


#[test]
fn confirmed_exit_stops_reading_before_handover_grace_and_reopens_cleanly() {
    let dir = test_tempdir();
    let path = dir.path().join("stats.db");
    let stats = Arc::new(StatsStore::open(&path));
    let env = MockEnv::new();
    let log = Arc::new(Mutex::new(MockRpcLog {
        updates: Vec::new(), clears: 0, fail_on_image: None, always_error: None,
    }));
    let mut eng = Engine::with_backends(
        String::new(), default_engine_templates(), json!({}), json!({}),
        Some(stats.clone()), Some(60.0), true, env.clone(), Arc::new(MockRpcConnector { log }),
    );
    let exe = r"C:\VN\clock.exe";
    eng.games.push(json!({"title":"Clock","exe":exe}));
    env.set_proc(10, 1, "clock.exe", Some(exe));
    env.state.lock().unwrap().fg_pid = Some(10);
    eng.tick_at(1000.0);
    env.clear_procs();
    eng.tick_at(1001.25);
    let reader = StatsStore::open(&path);
    assert_eq!(reader.sum_seconds("Clock", ""), Some(1.25));
    let snap = eng.state_snapshot();
    assert!(snap.game.is_some() && !snap.clock_running);
    assert_eq!((snap.session_seconds, snap.total_seconds, snap.pending_seconds), (1.25, 1.25, 0.0));
    env.set_proc(11, 1, "clock.exe", Some(exe));
    env.state.lock().unwrap().fg_pid = Some(11);
    eng.tick_at(1001.75);
    assert_eq!(eng.session_seconds, 1.25);
    env.clear_procs();
    eng.tick_at(1003.0);
    eng.tick_at(1005.1);
    eng.close();
    assert_eq!(reader.sum_seconds("Clock", ""), Some(2.5));
    assert_eq!(eng.games[0]["total_seconds"], 2.5);
}

#[test]
fn failed_insert_retries_without_losing_or_duplicating_closed_game() {
    let dir = test_tempdir();
    let path = dir.path().join("stats.db");
    let stats = Arc::new(StatsStore::open(&path));
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER unavailable BEFORE INSERT ON sessions
        BEGIN SELECT RAISE(FAIL, 'transient failure'); END;").unwrap();
    let env = MockEnv::new();
    let log = Arc::new(Mutex::new(MockRpcLog {
        updates: Vec::new(), clears: 0, fail_on_image: None, always_error: None,
    }));
    let mut engine = Engine::with_backends(
        String::new(), default_engine_templates(), json!({}), json!({}),
        Some(stats.clone()), Some(60.0), true, env.clone(), Arc::new(MockRpcConnector { log }),
    );
    engine.games.push(json!({"title":"Retry","exe":"C:\\VN\\test.exe"}));
    env.set_proc(10, 1, "test.exe", Some("C:\\VN\\test.exe"));
    env.state.lock().unwrap().fg_pid = Some(10);
    engine.tick_at(1000.0);
    engine.flush_open_segment(Some(1001.5));
    assert!(stats.try_seconds_by_game().unwrap().is_empty());
    db.execute_batch("DROP TRIGGER unavailable").unwrap();
    engine.tick_at(1002.0);
    engine.tick_at(1002.5);
    assert_eq!(stats.sum_seconds("Retry", ""), Some(1.5));
    let row = db.query_row("SELECT COUNT(*), start_ts, end_ts FROM sessions", [],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))).unwrap();
    assert_eq!(row, (1, 1000, 1001));
    engine.flush(1002.5);
    engine.close();
    assert_eq!(stats.sum_seconds("Retry", ""), Some(2.5));
}

#[cfg(windows)]
#[test]
fn native_exit_waiter_commits_before_the_next_poll() {
    use hygger_presence_lib::{engine::EngineService, store};
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Instant;

    let dir = test_tempdir();
    let db = dir.path().join("stats.db");
    let file = dir.path().join("games.json");
    let stats = Arc::new(StatsStore::open(&db));
    let reader = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    // A real child blocked on stdin gives us a controlled process exit without a visible window.
    let mut child = Command::new("sort.exe").creation_flags(0x08000000)
        .stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let env = MockEnv::new();
    let exe = r"C:\Fixture\exit-test.exe";
    env.set_proc(child.id(), 1, "exit-test.exe", Some(exe));
    env.state.lock().unwrap().fg_pid = Some(child.id());
    let log = Arc::new(Mutex::new(MockRpcLog {
        updates: Vec::new(), clears: 0, fail_on_image: None, always_error: None,
    }));
    let mut eng = Engine::with_backends(
        String::new(), default_engine_templates(), json!({}), json!({}),
        Some(stats), Some(60.0), true, env.clone(), Arc::new(MockRpcConnector { log }),
    );
    eng.games.push(json!({"title":"Exit test","exe":exe}));
    store::save_games_to(&file, &eng.games).unwrap();
    let dest = file.clone();
    let (saved, committed) = mpsc::channel();
    eng.on_save = Some(Arc::new(move |games| {
        store::save_games_to(&dest, games).unwrap();
        let _ = saved.send(Instant::now());
    }));
    let svc = EngineService::new(eng);
    let (tx, rx) = mpsc::channel();
    svc.start(move |snap| { let _ = tx.send(snap); });
    assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().clock_running);
    std::thread::sleep(Duration::from_millis(100));
    let exited = svc.engine.call(move |_| {
        drop(child.stdin.take());
        child.wait().unwrap();
        let exited = Instant::now();
        env.clear_procs();
        exited
    });
    let elapsed = committed.recv_timeout(Duration::from_secs(3)).unwrap().duration_since(exited);
    let seconds: f64 = reader.query_row("SELECT SUM(seconds) FROM sessions", [], |row| row.get(0)).unwrap();
    let games = store::load_games_from(&file);
    svc.stop();
    assert!(seconds > 0.0);
    assert!((games[0]["total_seconds"].as_f64().unwrap() - seconds).abs() < 1e-6);
    eprintln!("Native waiter to SQLite + JSON persistence after child wait: {elapsed:?}");
    assert!(elapsed < Duration::from_millis(800));
}

#[test]
fn test_detector_folder_only_entry_never_matches_parent_siblings_and_preserves_5_tier() {
    let tmp = test_tempdir();
    let parent_lib = tmp.path().join("LibraryRoot");
    let backlog_dir = parent_lib.join("BacklogVN");
    let sibling_dir = parent_lib.join("SiblingVN");
    fs::create_dir_all(&backlog_dir).unwrap();
    fs::create_dir_all(&sibling_dir).unwrap();

    let backlog_exe = backlog_dir.join("backlog_game.exe");
    let sibling_exe = sibling_dir.join("sibling_game.exe");
    let root_sibling_exe = parent_lib.join("other_in_root.exe");
    fs::write(&backlog_exe, b"MZ").unwrap();
    fs::write(&sibling_exe, b"MZ").unwrap();
    fs::write(&root_sibling_exe, b"MZ").unwrap();

    let env = MockEnv::new();
    {
        let mut st = env.state.lock().unwrap();
        // Populate folder hints for both parent_lib and backlog_dir to ensure folder-only NEVER triggers tier 60
        st.folder_exes.insert(
            parent_lib.to_string_lossy().to_lowercase(),
            HashSet::from([
                "other_in_root.exe".to_string(),
                "sibling_game.exe".to_string(),
                "backlog_game.exe".to_string(),
            ]),
        );
        st.folder_exes.insert(
            backlog_dir.to_string_lossy().to_lowercase(),
            HashSet::from(["backlog_game.exe".to_string()]),
        );
        st.folder_exes.insert(
            sibling_dir.to_string_lossy().to_lowercase(),
            HashSet::from(["sibling_game.exe".to_string(), "sibling_helper.exe".to_string()]),
        );
    }

    let mut det = Detector::new(env.clone());
    let games = vec![
        // Folder-only shelf entry (no .exe chosen yet)
        json!({
            "title": "Backlog VN",
            "exe": backlog_dir.to_string_lossy(),
            "vndb_id": "v9001",
            "manual": true
        }),
        // Normal .exe sibling entry in the same parent library folder
        json!({
            "title": "Sibling VN",
            "exe": sibling_exe.to_string_lossy(),
            "vndb_id": "v9002",
            "manual": true
        }),
    ];

    // 1. game_folder() resolves folder-only path to the directory itself (NOT parent_lib!)
    assert_eq!(det.game_folder(&games[0]), Some(backlog_dir.clone()));
    assert_eq!(det.game_folder(&games[1]), Some(sibling_dir.clone()));

    // 2. Running an unrelated sibling .exe in parent_lib must NEVER match the folder-only entry!
    env.set_proc(
        501,
        1,
        "other_in_root.exe",
        Some(&root_sibling_exe.to_string_lossy()),
    );
    assert!(det.find_active_game(&games).is_none());
    assert!(det.get_game_pids(&games, 0).is_empty());
    assert!(!det.pid_matches_game(&games, 501, 0));

    // 3. Running an .exe inside the folder-only entry's own dir also stays idle until user selects an .exe
    env.clear_procs();
    env.set_proc(
        502,
        1,
        "backlog_game.exe",
        Some(&backlog_exe.to_string_lossy()),
    );
    assert!(det.find_active_game(&games).is_none());
    assert!(det.get_game_pids(&games, 0).is_empty());

    // 4. Existing 5-tier .exe matching on the sibling game works untouched (tier 100 exact + tier 60 folder)
    env.clear_procs();
    env.set_proc(
        503,
        1,
        "sibling_game.exe",
        Some(&sibling_exe.to_string_lossy()),
    );
    assert_eq!(det.find_active_game(&games), Some((1, HashSet::from([503]))));

    // Tier 60 exclusive folder fallback on sibling game still works (not broken by folder-only sibling!)
    env.clear_procs();
    let sibling_helper = sibling_dir.join("sibling_helper.exe");
    env.set_proc(
        504,
        1,
        "sibling_helper.exe",
        Some(&sibling_helper.to_string_lossy()),
    );
    assert_eq!(det.find_active_game(&games), Some((1, HashSet::from([504]))));
}

#[test]
fn checkpoints_reopen_exactly_and_keep_the_afk_tail_reversible() {
    use hygger_presence_lib::store;
    let dir = test_tempdir();
    let file = dir.path().join("games.json");
    let database = dir.path().join("stats.db");
    let stats = Arc::new(StatsStore::open(&database));
    let env = MockEnv::new();
    let log = Arc::new(Mutex::new(MockRpcLog {
        updates: vec![], clears: 0, fail_on_image: None, always_error: None,
    }));
    let mut eng = Engine::with_backends(
        String::new(), default_engine_templates(), json!({}), json!({}),
        Some(stats.clone()), Some(120.0), true, env.clone(), Arc::new(MockRpcConnector { log }),
    );
    let exe = r"C:\Fixture\bgi.exe";
    eng.games.push(json!({"title":"BGI","exe":exe,"total_seconds":0.0}));
    env.set_proc(10, 1, "bgi.exe", Some(exe));
    env.state.lock().unwrap().fg_pid = Some(10);
    let dest = file.clone();
    let saves = Arc::new(AtomicUsize::new(0));
    let counter = saves.clone();
    eng.on_save = Some(Arc::new(move |games| {
        store::save_games_to(&dest, games).unwrap();
        counter.fetch_add(1, Ordering::Relaxed);
    }));
    let reader = rusqlite::Connection::open(&database).unwrap();
    let version = || reader.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0)).unwrap();
    let durable = |expected: f64, rows: i64| {
        let fresh = rusqlite::Connection::open(&database).unwrap();
        let totals = fresh.query_row("SELECT SUM(seconds), COUNT(*) FROM sessions", [],
            |r| Ok((r.get::<_, f64>(0)?, r.get::<_, i64>(1)?))).unwrap();
        assert_eq!(totals, (expected, rows));
        assert_eq!(store::load_games_from(&file)[0]["total_seconds"], expected);
    };
    eng.tick_at(1000.0);
    eng.tick_at(1059.99);
    assert_eq!(saves.load(Ordering::Relaxed), 0);
    for t in [1060.0, 1120.25] {
        eng.tick_at(t);
        assert_eq!((eng.session_seconds, eng.total_seconds), (t - 1000.0, t - 1000.0));
        assert_eq!(eng.preview.as_ref().unwrap().start, Some(1000));
        durable(t - 1000.0, if t == 1060.0 { 1 } else { 2 });
    }
    // Last input was at 1130.5. Both pending deadlines lie inside the idle window.
    env.state.lock().unwrap().idle_seconds = 49.75;
    eng.tick_at(1180.25);
    durable(130.5, 3);
    assert_eq!(eng.session_seconds, 180.25);
    assert_eq!(eng.pending_seconds(Some(1180.25)).0, 49.75);
    env.state.lock().unwrap().idle_seconds = 109.75;
    eng.tick_at(1240.25);
    env.state.lock().unwrap().idle_seconds = 120.0;
    eng.tick_at(1250.5);
    assert_eq!(eng.status.as_deref(), Some("Idle"));
    assert_eq!((eng.session_seconds, eng.total_seconds), (130.5, 130.5));
    let before = version();
    for t in 1251..1400 { eng.tick_at(t as f64); }
    env.state.lock().unwrap().fg_pid = Some(9999);
    for t in 1400..1590 { eng.tick_at(t as f64); }
    assert_eq!(eng.status.as_deref(), Some("Paused"));
    assert_eq!(version(), before);
    assert_eq!(saves.load(Ordering::Relaxed), 3);
    eng.set_record_time(false);
    env.state.lock().unwrap().idle_seconds = 0.0;
    env.state.lock().unwrap().fg_pid = Some(10);
    for t in 1590..1700 { eng.tick_at(t as f64); }
    env.clear_procs();
    eng.tick_at(1701.0);
    for t in 1702..1800 { eng.tick_at(t as f64); }
    assert_eq!(version(), before);
    durable(130.5, 3);
    eng.set_record_time(true);
    env.set_proc(10, 1, "bgi.exe", Some(exe));
    eng.tick_at(1810.0);
    eng.tick_at(1870.0);
    eng.tick_at(1880.0);
    assert!(eng.total_seconds >= eng.session_seconds);
    drop(eng); // No close/flush. Discard the uncommitted ten-second tail.
    drop(stats);
    durable(190.5, 4);
}

#[test]
fn test_engine_stop_counting_finished_games_default_suppression_presence_and_mid_session_toggles() {
    use hygger_presence_lib::texthook::config::TextHookSettings;
    use hygger_presence_lib::texthook::TextHookService;

    let dir = test_tempdir();
    let database = dir.path().join("stats.db");
    let stats = Arc::new(StatsStore::open(&database));
    let env = MockEnv::new();
    let rpc_log = Arc::new(Mutex::new(MockRpcLog {
        updates: vec![],
        clears: 0,
        fail_on_image: None,
        always_error: None,
    }));
    let mut eng = Engine::with_backends(
        "test-client".to_string(),
        default_engine_templates(),
        json!({}),
        json!({}),
        Some(stats.clone()),
        Some(300.0),
        true,
        env.clone(),
        Arc::new(MockRpcConnector { log: rpc_log.clone() }),
    );

    let exe = r"C:\Fixture\finished_vn.exe";
    eng.games.push(json!({
        "title": "Finished VN",
        "original": "Finished VN",
        "exe": exe,
        "vndb_id": "v9001",
        "vndb_labels": ["Finished"],
        "total_seconds": 3600.0
    }));
    env.set_proc(42, 1, "finished_vn.exe", Some(exe));
    env.state.lock().unwrap().fg_pid = Some(42);

    // 1. Default OFF: Finished game counts time normally and pushes Discord Presence.
    assert!(!eng.stop_counting_finished_games);
    eng.tick_at(1000.0);
    assert!(eng.state_snapshot().clock_running);
    assert!(!eng.state_snapshot().time_suppressed_finished);
    eng.tick_at(1030.0);
    assert!((eng.session_seconds - 30.0).abs() < 1e-6);
    assert!((eng.total_seconds - 3630.0).abs() < 1e-6);
    // Flush via switch to Paused so DB records the 30s baseline.
    env.state.lock().unwrap().fg_pid = Some(9999);
    eng.tick_at(1030.0);
    assert_eq!(stats.total("1970-01-01", "2099-12-31"), (30.0, 1));
    assert!(eng.presence_enabled);

    // 2. Enable "Stop counting time for Finished games":
    //    - Records 0 playtime, 0 60s checkpoints, 0 DB ticks/writes.
    //    - Preserves total >= session invariant.
    //    - Leaves Discord Presence eligibility 100% controlled by presence_enabled!
    eng.set_stop_counting_finished_games_at(true, 1040.0);
    let reader = rusqlite::Connection::open(&database).unwrap();
    let db_ver = || {
        reader
            .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let ver_before = db_ver();

    env.state.lock().unwrap().fg_pid = Some(42);
    for t in [1050.0, 1110.0, 1170.0, 1230.0, 1300.0] {
        eng.tick_at(t);
        let snap = eng.state_snapshot();
        assert!(!snap.clock_running);
        assert!(snap.time_suppressed_finished);
        assert!(snap.record_time); // Global Record Time toggle stays untouched!
        assert!(snap.presence_enabled); // Presence toggle stays untouched!
        assert!(snap.total_seconds >= snap.session_seconds);
        assert!((snap.total_seconds - 3630.0).abs() < 1e-6);
        assert_eq!(snap.pending_seconds, 0.0);
    }
    assert_eq!(db_ver(), ver_before, "0 DB writes while Finished game is suppressed");
    assert_eq!(stats.total("1970-01-01", "2099-12-31"), (30.0, 1));
    // Verify Discord Presence still received active push while suppressed when presence_enabled == true!
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert!(
        !rpc_log.lock().unwrap().updates.is_empty(),
        "Discord Presence must stay active when Presence is ON even if Finished time is suppressed"
    );

    // Verify TextHookService does NOT accumulate hook_reading_seconds when suppressed.
    let hook = TextHookService::with_dirs(
        dir.path().join("hook"),
        dir.path().to_path_buf(),
        TextHookSettings { enabled: true, ..Default::default() },
    );
    let snap_suppressed = eng.state_snapshot();
    hook.on_engine_status_change(
        snap_suppressed.status.as_deref(),
        snap_suppressed.record_time && !snap_suppressed.time_suppressed_finished,
        snap_suppressed.idle_seconds,
        0.0,
    );
    assert_eq!(hook.snapshot().analytics.hook_reading_seconds, 0.0);

    // 3. Unmark Finished mid-session -> resumes counting cleanly!
    let mut unmarked = eng.games.clone();
    unmarked[0]["vndb_labels"] = json!(["Playing"]);
    eng.update_games_at(unmarked, 1310.0);
    assert!(!eng.state_snapshot().time_suppressed_finished);
    assert!(eng.state_snapshot().clock_running);
    eng.tick_at(1355.0); // +45s active reading!
    assert!((eng.total_seconds - 3675.0).abs() < 1e-6);

    // 4. Mark Finished mid-session while actively reading -> flushes accrued +45s cleanly & stops!
    let mut marked_again = eng.games.clone();
    marked_again[0]["vndb_labels"] = json!(["Finished"]);
    eng.update_games_at(marked_again, 1355.0);
    assert!(eng.state_snapshot().time_suppressed_finished);
    assert!(!eng.state_snapshot().clock_running);
    assert_eq!(stats.total("1970-01-01", "2099-12-31"), (75.0, 2)); // 30s + 45s cleanly banked!
    let ver_after_mark = db_ver();
    eng.tick_at(1500.0); // +145s later: still 0 additional time & 0 DB writes!
    assert!((eng.total_seconds - 3675.0).abs() < 1e-6);
    assert_eq!(db_ver(), ver_after_mark);

    // 5. Turn setting OFF mid-session -> resumes counting cleanly!
    eng.set_stop_counting_finished_games_at(false, 1510.0);
    assert!(!eng.state_snapshot().time_suppressed_finished);
    assert!(eng.state_snapshot().clock_running);
    eng.tick_at(1530.0); // +20s!
    assert!((eng.total_seconds - 3695.0).abs() < 1e-6);

    // 6. Turn setting ON mid-session -> flushes the +20s cleanly & pauses again!
    eng.set_stop_counting_finished_games_at(true, 1530.0);
    assert!(eng.state_snapshot().time_suppressed_finished);
    assert!(!eng.state_snapshot().clock_running);
    assert_eq!(stats.total("1970-01-01", "2099-12-31"), (95.0, 3)); // 30 + 45 + 20 = 95s!

    // 7. Toggling global record_time OFF -> ON while Finished-suppressed must keep effective_record_time == false
    //    (covers Tray Menu toggle_record_time & manual texthook_attach_active_cmd paths).
    eng.set_record_time(false);
    eng.set_record_time(true);
    let snap_after_toggle = eng.state_snapshot();
    assert!(snap_after_toggle.record_time);
    assert!(snap_after_toggle.time_suppressed_finished);
    assert!(!eng.effective_record_time());
    assert!(!(snap_after_toggle.record_time && !snap_after_toggle.time_suppressed_finished));

    // 8. Same-game launcher -> child PID handover changes tracked_pids_sig & breaks structural_eq
    //    so lib.rs last_hook_dispatch re-dispatches Text Hook to the new child PID immediately.
    eng.set_stop_counting_finished_games_at(false, 1540.0);
    eng.tick_at(1541.0);
    let diff_pid1 = eng.state_snapshot().diff_key();
    eng.tick_at(1542.0);
    let diff_same_pid = eng.state_snapshot().diff_key();
    assert!(
        diff_pid1.structural_eq(&diff_same_pid),
        "steady-state same-PID reading ticks must remain structurally equal"
    );

    env.clear_procs();
    env.set_proc(43, 1, "finished_vn.exe", Some(exe));
    env.state.lock().unwrap().fg_pid = Some(43);
    eng.invalidate_scan_cache();
    eng.tick_at(1543.0);
    let diff_pid2 = eng.state_snapshot().diff_key();
    assert_ne!(diff_pid1.tracked_pids_sig, diff_pid2.tracked_pids_sig);
    assert!(
        !diff_pid1.structural_eq(&diff_pid2),
        "PID handover under the same GameKey must trigger structural diff & hook re-dispatch"
    );
    eng.close();
}
