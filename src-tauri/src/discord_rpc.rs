//! Hygger Presence - Native Windows Discord IPC Named Pipe client & supervisor.
//!
//! 1:1 port of the Discord RPC layer in `hp2/engine.py` using native Windows overlapped
//! named pipe I/O (`\\.\pipe\discord-ipc-0..9`) with time-boxed reads/writes, stall
//! detection (`RPC_STALL = 8.0s`), rate-limit backoff (60s / 3s), async socket close,
//! and bad-custom-image fallback to VNDB cover.

use crate::core::debug_log;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const RPC_CALL_TIMEOUT: f64 = 10.0;
pub const RPC_STALL: f64 = 8.0;
pub const MIN_PUSH_INTERVAL: f64 = 0.8;

pub const OP_HANDSHAKE: u32 = 0;
pub const OP_FRAME: u32 = 1;
pub const OP_CLOSE: u32 = 2;
pub const OP_PING: u32 = 3;
pub const OP_PONG: u32 = 4;

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn clip_text(value: &str, limit: usize) -> String {
    let text = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = text.chars().count();
    if count <= limit {
        return text;
    }
    if limit == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(limit - 1).collect();
    out.push('\u{2026}');
    out
}

// ====================== ACTIVITY PAYLOAD & IPC FRAMING ======================

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityButton {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityPayload {
    pub name: Option<String>,
    pub details: Option<String>,
    pub state: Option<String>,
    pub start: Option<i64>,
    pub large_image: Option<String>,
    pub large_text: Option<String>,
    pub small_image: Option<String>,
    pub small_text: Option<String>,
    pub buttons: Vec<ActivityButton>,
}

pub fn encode_frame(opcode: u32, payload: &Value) -> Result<Vec<u8>, String> {
    let body = serde_json::to_vec(payload).map_err(|e| format!("ipc serialize error: {e}"))?;
    let len = u32::try_from(body.len()).map_err(|_| "ipc payload too large".to_string())?;
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&opcode.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

pub fn decode_frame_header(header: [u8; 8]) -> (u32, u32) {
    let op = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    (op, len)
}

pub fn build_handshake_payload(client_id: &str) -> Value {
    json!({
        "v": 1,
        "client_id": client_id,
    })
}

/// Build Discord IPC `SET_ACTIVITY` JSON matching `pypresence` payload shape.
/// Passing `activity = None` produces a CLEAR payload (`"activity": null`).
pub fn build_set_activity_payload(
    pid: u32,
    activity: Option<&ActivityPayload>,
    nonce: &str,
) -> Value {
    let activity_val = match activity {
        None => Value::Null,
        Some(act) => {
            let mut obj = Map::new();
            if let Some(ref name) = act.name {
                let clipped = clip_text(name, 128);
                if !clipped.is_empty() {
                    obj.insert("name".to_string(), Value::String(clipped));
                }
            }
            if let Some(ref details) = act.details {
                let clipped = clip_text(details, 128);
                if !clipped.is_empty() {
                    obj.insert("details".to_string(), Value::String(clipped));
                }
            }
            if let Some(ref state) = act.state {
                let clipped = clip_text(state, 128);
                if !clipped.is_empty() {
                    obj.insert("state".to_string(), Value::String(clipped));
                }
            }
            if let Some(start) = act.start {
                obj.insert("timestamps".to_string(), json!({ "start": start }));
            }

            let mut assets = Map::new();
            if let Some(ref li) = act.large_image {
                if !li.is_empty() {
                    assets.insert("large_image".to_string(), Value::String(li.clone()));
                }
            }
            if let Some(ref lt) = act.large_text {
                let clipped = clip_text(lt, 128);
                if !clipped.is_empty() {
                    assets.insert("large_text".to_string(), Value::String(clipped));
                }
            }
            if let Some(ref si) = act.small_image {
                if !si.is_empty() {
                    assets.insert("small_image".to_string(), Value::String(si.clone()));
                }
            }
            if let Some(ref st) = act.small_text {
                let clipped = clip_text(st, 128);
                if !clipped.is_empty() {
                    assets.insert("small_text".to_string(), Value::String(clipped));
                }
            }
            if !assets.is_empty() {
                obj.insert("assets".to_string(), Value::Object(assets));
            }

            let btns: Vec<Value> = act
                .buttons
                .iter()
                .take(2)
                .filter(|b| b.url.starts_with("http://") || b.url.starts_with("https://"))
                .map(|b| {
                    json!({
                        "label": clip_text(&b.label, 32),
                        "url": b.url,
                    })
                })
                .collect();
            if !btns.is_empty() {
                obj.insert("buttons".to_string(), Value::Array(btns));
            }

            Value::Object(obj)
        }
    };

    json!({
        "cmd": "SET_ACTIVITY",
        "args": {
            "pid": pid,
            "activity": activity_val,
        },
        "nonce": nonce,
    })
}

pub fn parse_ipc_response(opcode: u32, body: &[u8]) -> Result<Value, String> {
    if opcode == OP_CLOSE {
        let msg = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| "Discord closed the IPC pipe".to_string());
        return Err(msg);
    }
    let val: Value =
        serde_json::from_slice(body).map_err(|e| format!("invalid Discord IPC JSON: {e}"))?;
    if val.get("evt").and_then(Value::as_str) == Some("ERROR") {
        let code = val
            .get("data")
            .and_then(|d| d.get("code"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let msg = val
            .get("data")
            .and_then(|d| d.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("Discord IPC error");
        return Err(format!("Discord error ({code}): {msg}"));
    }
    Ok(val)
}

// ====================== TRANSPORT TRAIT ======================

pub trait RpcConnection: Send {
    fn is_alive(&self) -> bool;
    fn update(&mut self, payload: &ActivityPayload) -> Result<(), String>;
    fn clear(&mut self) -> Result<(), String>;
    fn close(self: Box<Self>);
}

pub trait RpcConnector: Send + Sync {
    fn connect(&self, client_id: &str) -> Result<Box<dyn RpcConnection>, String>;
}

// ====================== WINDOWS NAMED PIPE IMPLEMENTATION ======================

#[cfg(windows)]
mod win_pipe {
    use super::*;
    use std::ffi::c_void;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY,
        HANDLE, WAIT_OBJECT_0,
    };
    use windows::Win32::Storage::FileSystem::{
        ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, SECURITY_IDENTIFICATION,
    };
    use windows::Win32::System::Pipes::{PeekNamedPipe, WaitNamedPipeW};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

    fn next_nonce() -> String {
        let n = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let ts = unix_now() as u64;
        format!("hp-{ts}-{n}")
    }

    pub struct WindowsDiscordPipe {
        handle_raw: isize,
        pid: u32,
        timeout_ms: u32,
    }

    impl WindowsDiscordPipe {
        fn handle(&self) -> HANDLE {
            HANDLE(self.handle_raw as *mut c_void)
        }

        fn open_any_pipe(client_id: &str, timeout_ms: u32) -> Result<Self, String> {
            let handshake = build_handshake_payload(client_id);
            let mut failures = Vec::new();
            for idx in 0..10 {
                let path = format!(r"\\.\pipe\discord-ipc-{idx}");
                let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
                for attempt in 0..2 {
                    use std::os::windows::{fs::OpenOptionsExt, io::IntoRawHandle};
                    let res = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .share_mode(0)
                        .custom_flags(FILE_FLAG_OVERLAPPED.0)
                        .security_qos_flags(SECURITY_IDENTIFICATION.0)
                        .open(&path);
                    match res {
                        Ok(file) => {
                            let h = HANDLE(file.into_raw_handle());
                            let pipe = Self { handle_raw: h.0 as isize, pid: std::process::id(), timeout_ms };
                            match pipe.send_and_recv(OP_HANDSHAKE, &handshake) {
                                Ok(reply) if reply["evt"] == "READY" => {
                                    debug_log(&format!("Discord IPC ready on {path}"));
                                    return Ok(pipe);
                                }
                                Ok(_) => failures.push(format!("{path}: expected READY")),
                                Err(e) => failures.push(format!("{path}: {e}")),
                            }
                            break;
                        }
                        Err(e) => {
                            let err = e.raw_os_error().unwrap_or_default() as u32;
                            if err == ERROR_PIPE_BUSY.0 && attempt == 0 {
                                unsafe {
                                    let _ = WaitNamedPipeW(PCWSTR(wide.as_ptr()), 500);
                                }
                                continue;
                            }
                            if err == 5 {
                                failures.push(format!("{path}: {e} (check that the app and Discord are running at the same Windows integrity level)"));
                            } else if err != ERROR_FILE_NOT_FOUND.0 {
                                failures.push(format!("{path}: {e}"));
                            }
                            break;
                        }

                    }
                }
            }
            Err(if failures.is_empty() {
                "Discord IPC unavailable (checked discord-ipc-0 through 9)".to_string()
            } else { failures.join(" | ") })
        }

        fn write_all(&self, data: &[u8]) -> Result<(), String> {
            let h = self.handle();
            let mut offset = 0;
            let deadline = Instant::now() + Duration::from_millis(self.timeout_ms as u64);

            while offset < data.len() {
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .ok_or_else(|| "Discord IPC write timed out".to_string())?;
                let wait_ms = remaining.as_millis().min(u32::MAX as u128).max(1) as u32;

                let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
                    .map_err(|e| format!("CreateEventW failed: {e}"))?;
                let mut ov = OVERLAPPED::default();
                ov.hEvent = event;

                let mut written: u32 = 0;
                // Win32 overlapped I/O requires lpNumberOfBytesWritten = NULL; always
                // collect the transferred count via GetOverlappedResult.
                let res = unsafe {
                    WriteFile(h, Some(&data[offset..]), None, Some(&mut ov))
                };
                if let Err(e) = res {
                    if e.code() == ERROR_IO_PENDING.to_hresult() {
                        let wait = unsafe { WaitForSingleObject(event, wait_ms) };
                        if wait != WAIT_OBJECT_0 {
                            unsafe {
                                let _ = CancelIoEx(h, Some(&ov));
                                let mut drained: u32 = 0;
                                let _ = GetOverlappedResult(h, &ov, &mut drained, true);
                                let _ = CloseHandle(event);
                            }
                            return Err("Discord IPC write timed out".to_string());
                        }
                        let ok = unsafe { GetOverlappedResult(h, &ov, &mut written, false) };
                        unsafe {
                            let _ = CloseHandle(event);
                        }
                        ok.map_err(|ge| format!("Discord IPC write failed: {ge}"))?;
                    } else {
                        unsafe {
                            let _ = CloseHandle(event);
                        }
                        return Err(format!("Discord IPC write failed: {e}"));
                    }
                } else {
                    let ok = unsafe { GetOverlappedResult(h, &ov, &mut written, false) };
                    unsafe {
                        let _ = CloseHandle(event);
                    }
                    ok.map_err(|ge| format!("Discord IPC write failed: {ge}"))?;
                }

                if written == 0 {
                    return Err("Discord IPC pipe closed during write".to_string());
                }
                offset += written as usize;
            }
            Ok(())
        }

        fn read_exact(&self, buf: &mut [u8]) -> Result<(), String> {
            let h = self.handle();
            let mut offset = 0;
            let deadline = Instant::now() + Duration::from_millis(self.timeout_ms as u64);

            while offset < buf.len() {
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .ok_or_else(|| "Discord IPC read timed out".to_string())?;
                let wait_ms = remaining.as_millis().min(u32::MAX as u128).max(1) as u32;

                let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
                    .map_err(|e| format!("CreateEventW failed: {e}"))?;
                let mut ov = OVERLAPPED::default();
                ov.hEvent = event;

                let mut read_n: u32 = 0;
                // Win32 overlapped I/O requires lpNumberOfBytesRead = NULL; always
                // collect the transferred count via GetOverlappedResult.
                let res = unsafe {
                    ReadFile(h, Some(&mut buf[offset..]), None, Some(&mut ov))
                };
                if let Err(e) = res {
                    if e.code() == ERROR_IO_PENDING.to_hresult() {
                        let wait = unsafe { WaitForSingleObject(event, wait_ms) };
                        if wait != WAIT_OBJECT_0 {
                            unsafe {
                                let _ = CancelIoEx(h, Some(&ov));
                                let mut drained: u32 = 0;
                                let _ = GetOverlappedResult(h, &ov, &mut drained, true);
                                let _ = CloseHandle(event);
                            }
                            return Err("Discord IPC read timed out".to_string());
                        }
                        let ok = unsafe { GetOverlappedResult(h, &ov, &mut read_n, false) };
                        unsafe {
                            let _ = CloseHandle(event);
                        }
                        ok.map_err(|ge| format!("Discord IPC read failed: {ge}"))?;
                    } else {
                        unsafe {
                            let _ = CloseHandle(event);
                        }
                        return Err(format!("Discord IPC read failed: {e}"));
                    }
                } else {
                    let ok = unsafe { GetOverlappedResult(h, &ov, &mut read_n, false) };
                    unsafe {
                        let _ = CloseHandle(event);
                    }
                    ok.map_err(|ge| format!("Discord IPC read failed: {ge}"))?;
                }

                if read_n == 0 {
                    return Err("Discord IPC pipe closed during read".to_string());
                }
                offset += read_n as usize;
            }
            Ok(())
        }

        fn read_frame(&self) -> Result<(u32, Vec<u8>), String> {
            let mut header = [0u8; 8];
            self.read_exact(&mut header)?;
            let (op, len) = decode_frame_header(header);
            if len > 4 * 1024 * 1024 {
                return Err(format!("Discord IPC frame too large: {len}"));
            }
            let mut body = vec![0u8; len as usize];
            if len > 0 {
                self.read_exact(&mut body)?;
            }
            Ok((op, body))
        }

        fn send_and_recv(&self, op: u32, payload: &Value) -> Result<Value, String> {
            let frame = encode_frame(op, payload)?;
            self.write_all(&frame)?;
            for _ in 0..8 {
                let (resp_op, body) = self.read_frame()?;
                if resp_op == OP_PING {
                    let pong_body: Value =
                        serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                    if let Ok(pong) = encode_frame(OP_PONG, &pong_body) {
                        let _ = self.write_all(&pong);
                    }
                    continue;
                }
                let response = parse_ipc_response(resp_op, &body)?;
                if resp_op != OP_FRAME { continue; }
                if op == OP_FRAME && (response["nonce"] != payload["nonce"]
                    || response["cmd"] != payload["cmd"]) {
                    // Discord may send an unsolicited dispatch before the reply.
                    continue;
                }
                return Ok(response);
            }
            Err("Discord IPC did not answer after repeated pings".to_string())
        }

        pub fn connect(client_id: &str, timeout_ms: u32) -> Result<Self, String> {
            if client_id.trim().is_empty() {
                return Err("empty Discord client_id".to_string());
            }
            Self::open_any_pipe(client_id, timeout_ms)
        }
    }

    impl RpcConnection for WindowsDiscordPipe {
        fn is_alive(&self) -> bool {
            if self.handle_raw == 0 {
                return false;
            }
            let mut avail: u32 = 0;
            unsafe { PeekNamedPipe(self.handle(), None, 0, None, Some(&mut avail), None).is_ok() }
        }

        fn update(&mut self, payload: &ActivityPayload) -> Result<(), String> {
            let nonce = next_nonce();
            let req = build_set_activity_payload(self.pid, Some(payload), &nonce);
            self.send_and_recv(OP_FRAME, &req).map(|_| debug_log("Discord acknowledged SET_ACTIVITY"))
        }

        fn clear(&mut self) -> Result<(), String> {
            let nonce = next_nonce();
            let req = build_set_activity_payload(self.pid, None, &nonce);
            self.send_and_recv(OP_FRAME, &req).map(|_| debug_log("Discord acknowledged clear"))
        }

        fn close(mut self: Box<Self>) {
            if self.handle_raw != 0 {
                let h = self.handle();
                self.handle_raw = 0;
                unsafe {
                    let _ = CancelIoEx(h, None);
                    let _ = CloseHandle(h);
                }
            }
        }
    }

    impl Drop for WindowsDiscordPipe {
        fn drop(&mut self) {
            if self.handle_raw != 0 {
                let h = self.handle();
                self.handle_raw = 0;
                unsafe {
                    let _ = CancelIoEx(h, None);
                    let _ = CloseHandle(h);
                }
            }
        }
    }

    #[derive(Debug, Default, Clone)]
    pub struct WindowsPipeConnector;

    impl RpcConnector for WindowsPipeConnector {
        fn connect(&self, client_id: &str) -> Result<Box<dyn RpcConnection>, String> {
            let pipe =
                WindowsDiscordPipe::connect(client_id, (RPC_CALL_TIMEOUT * 1000.0) as u32)?;
            Ok(Box::new(pipe))
        }
    }
}

#[cfg(windows)]
pub type DefaultRpcConnector = win_pipe::WindowsPipeConnector;

#[cfg(not(windows))]
#[derive(Debug, Default, Clone)]
pub struct DefaultRpcConnector;

#[cfg(not(windows))]
impl RpcConnector for DefaultRpcConnector {
    fn connect(&self, _client_id: &str) -> Result<Box<dyn RpcConnection>, String> {
        Err("Discord named pipe IPC is only supported on Windows".to_string())
    }
}

// ====================== RPC SUPERVISOR ======================

#[derive(Debug, Clone)]
pub enum RpcAction {
    None,
    Clear,
    Disable,
    Push {
        payload: ActivityPayload,
        cover: Option<String>,
        token: u64,
    },
}

#[derive(Debug, Clone, Default)]
pub struct RpcSharedState {
    pub client_id: String,
    pub card_shown: bool,
    pub last_sent: f64,
    pub next_push_at: f64,
    pub last_error: String,
    pub connected: bool,
    /// Incremented whenever the supervisor clears or drops the connection so
    /// `Engine` invalidates `_pushed_identity` / `_pushed_status`.
    pub state_invalidation_gen: u64,
    pub status_invalidation_gen: u64,
}

struct SupervisorSlot {
    desired: RpcAction,
    reset_requested: bool,
}

fn close_connection_async(conn: Box<dyn RpcConnection>) {
    let _ = std::thread::Builder::new()
        .name("hp-rpc-close".to_string())
        .spawn(move || {
            conn.close();
        });
}

/// Non-blocking Discord RPC supervisor matching `hp2/engine.py:530-736,1466-1512`.
/// Owns the connection on a dedicated `"hp-rpc"` thread, holds only the latest desired action
/// (never a growing queue), enforces `RPC_STALL`, backoff (60s rate limit / 3s error),
/// 2-failure hard reset, and bad-custom-image fallback to the VNDB cover.
pub struct RpcSupervisor {
    connector: Arc<dyn RpcConnector>,
    shared: Arc<Mutex<RpcSharedState>>,
    slot: Arc<(Mutex<SupervisorSlot>, Condvar)>,
    stop: Arc<AtomicBool>,
    push_token: Arc<AtomicU64>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl RpcSupervisor {
    pub fn new(client_id: String, connector: Arc<dyn RpcConnector>) -> Self {
        let shared = Arc::new(Mutex::new(RpcSharedState {
            client_id,
            ..Default::default()
        }));
        Self {
            connector,
            shared,
            slot: Arc::new((
                Mutex::new(SupervisorSlot {
                    desired: RpcAction::None,
                    reset_requested: false,
                }),
                Condvar::new(),
            )),
            stop: Arc::new(AtomicBool::new(false)),
            push_token: Arc::new(AtomicU64::new(0)),
            worker: Mutex::new(None),
        }
    }

    pub fn with_default_connector(client_id: String) -> Self {
        Self::new(client_id, Arc::new(DefaultRpcConnector::default()))
    }

    pub fn set_client_id(&self, client_id: String) {
        let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if st.client_id != client_id {
            st.client_id = client_id;
            drop(st);
            self.reset_presence();
        }
    }

    pub fn snapshot(&self) -> RpcSharedState {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_last_sent(&self, ts: f64) {
        let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        st.last_sent = ts;
    }

    pub fn set_last_error(&self, msg: String) {
        let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        st.last_error = msg;
    }

    fn ensure_worker_started(&self) {
        let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        let need_spawn = match guard.as_ref() {
            None => true,
            Some(handle) => handle.is_finished(),
        };
        if !need_spawn {
            return;
        }
        self.stop.store(false, Ordering::SeqCst);
        let connector = Arc::clone(&self.connector);
        let shared = Arc::clone(&self.shared);
        let slot = Arc::clone(&self.slot);
        let stop = Arc::clone(&self.stop);
        let push_token = Arc::clone(&self.push_token);

        if let Ok(handle) = std::thread::Builder::new()
            .name("hp-rpc".to_string())
            .spawn(move || {
                supervisor_loop(connector, shared, slot, stop, push_token);
            })
        {
            *guard = Some(handle);
        }
    }

    pub fn submit_push(&self, payload: ActivityPayload, cover: Option<String>) -> u64 {
        let token = self.push_token.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let (lock, cvar) = &*self.slot;
            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
            s.desired = RpcAction::Push {
                payload,
                cover,
                token,
            };
            cvar.notify_one();
        }
        self.ensure_worker_started();
        token
    }

    pub fn submit_clear(&self) {
        self.push_token.fetch_add(1, Ordering::SeqCst);
        {
            let (lock, cvar) = &*self.slot;
            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
            s.desired = RpcAction::Clear;
            cvar.notify_one();
        }
        self.ensure_worker_started();
    }

    pub fn submit_disable(&self) {
        self.push_token.fetch_add(1, Ordering::SeqCst);
        {
            let (lock, cvar) = &*self.slot;
            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
            s.desired = RpcAction::Disable;
            cvar.notify_one();
        }
        self.ensure_worker_started();
    }

    pub fn wake(&self) {
        let (lock, cvar) = &*self.slot;
        let _s = lock.lock().unwrap_or_else(|e| e.into_inner());
        cvar.notify_one();
    }

    pub fn reset_presence(&self) {
        {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            st.next_push_at = 0.0;
            st.last_sent = 0.0;
            st.last_error.clear();
            st.card_shown = false;
            st.connected = false;
            st.state_invalidation_gen = st.state_invalidation_gen.wrapping_add(1);
            st.status_invalidation_gen = st.status_invalidation_gen.wrapping_add(1);
        }
        {
            let (lock, cvar) = &*self.slot;
            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
            s.reset_requested = true;
            cvar.notify_one();
        }
        self.ensure_worker_started();
    }

    pub fn close(&self) {
        self.submit_clear();
        self.stop.store(true, Ordering::SeqCst);
        self.wake();
        let handle = self
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(h) = handle {
            // A non-responsive Discord client must not hold the main window open.
            let deadline = Instant::now() + Duration::from_millis(500);
            while !h.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if !h.is_finished() { return; }
            let _ = h.join();
        }
    }
}

fn supervisor_loop(
    connector: Arc<dyn RpcConnector>,
    shared: Arc<Mutex<RpcSharedState>>,
    slot: Arc<(Mutex<SupervisorSlot>, Condvar)>,
    stop: Arc<AtomicBool>,
    push_token: Arc<AtomicU64>,
) {
    let mut rpc: Option<Box<dyn RpcConnection>> = None;
    let mut retry_count: u32 = 0;

    let hard_reset = |rpc: &mut Option<Box<dyn RpcConnection>>,
                      shared: &Arc<Mutex<RpcSharedState>>| {
        if let Some(conn) = rpc.take() {
            close_connection_async(conn);
        }
        let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
        st.next_push_at = 0.0;
        st.connected = false;
        st.state_invalidation_gen = st.state_invalidation_gen.wrapping_add(1);
    };

    let mark_dead = |rpc: &mut Option<Box<dyn RpcConnection>>,
                     shared: &Arc<Mutex<RpcSharedState>>,
                     error: &str| {
        debug_log(&format!("rpc marked dead: {error}"));
        let lowered = error.to_lowercase();
        let backoff = if lowered.contains("rate") { 60.0 } else { 3.0 };
        if let Some(conn) = rpc.take() {
            close_connection_async(conn);
        }
        let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
        st.last_error = format!("rpc: {error}");
        st.next_push_at = unix_now() + backoff;
        st.card_shown = false;
        st.last_sent = 0.0;
        st.connected = false;
        st.state_invalidation_gen = st.state_invalidation_gen.wrapping_add(1);
        st.status_invalidation_gen = st.status_invalidation_gen.wrapping_add(1);
    };

    let ensure_connected = |rpc: &mut Option<Box<dyn RpcConnection>>,
                            connector: &Arc<dyn RpcConnector>,
                            shared: &Arc<Mutex<RpcSharedState>>|
     -> Result<(), String> {
        if let Some(ref conn) = rpc {
            if !conn.is_alive() {
                debug_log("rpc socket is closed, reconnecting");
                if let Some(dead) = rpc.take() {
                    close_connection_async(dead);
                }
                let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                st.connected = false;
            }
        }
        if rpc.is_some() {
            return Ok(());
        }
        let client_id = shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .client_id
            .clone();
        if client_id.trim().is_empty() {
            return Err("empty client_id".to_string());
        }
        match connector.connect(&client_id) {
            Ok(conn) => {
                *rpc = Some(conn);
                let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                st.connected = true;
                Ok(())
            }
            Err(err) => {
                let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                st.last_error = err.clone();
                st.connected = false;
                Err(err)
            }
        }
    };

    loop {
        let (action, do_reset) = {
            let (lock, cvar) = &*slot;
            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(s.desired, RpcAction::None) && !s.reset_requested {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                s = cvar.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            let r = s.reset_requested;
            s.reset_requested = false;
            let a = std::mem::replace(&mut s.desired, RpcAction::None);
            (a, r)
        };

        if do_reset {
            retry_count = 0;
            hard_reset(&mut rpc, &shared);
        }

        if matches!(action, RpcAction::None) {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            continue;
        }

        if let RpcAction::Push { .. } = &action {
            let next_at = shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .next_push_at;
            if unix_now() < next_at && !stop.load(Ordering::SeqCst) {
                // Respect rate-limit backoff while keeping the payload queued
                let (lock, _) = &*slot;
                let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(s.desired, RpcAction::None) {
                    s.desired = action;
                }
                drop(s);
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }
            if retry_count >= 2 {
                retry_count = 0;
                hard_reset(&mut rpc, &shared);
                let (lock, _) = &*slot;
                let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(s.desired, RpcAction::None) {
                    s.desired = action;
                }
                continue;
            }
        }

        let started = Instant::now();
        let outcome: Result<(), (String, bool)> = match action.clone() {
            RpcAction::None => Ok(()),
            RpcAction::Clear | RpcAction::Disable => {
                if !rpc.as_ref().is_some_and(|conn| conn.is_alive()) {
                    // Activities belong to the original pipe. A new connection
                    // cannot clear an old one and would just delay detection.
                    if let Some(dead) = rpc.take() {
                        close_connection_async(dead);
                    }
                    let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                    st.card_shown = false;
                    st.connected = false;
                    st.last_sent = 0.0;
                    st.status_invalidation_gen = st.status_invalidation_gen.wrapping_add(1);
                    Ok(())
                } else if let Some(ref mut conn) = rpc {
                    match conn.clear() {
                        Ok(()) => {
                            let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                            st.card_shown = false;
                            st.last_error.clear();
                            st.state_invalidation_gen =
                                st.state_invalidation_gen.wrapping_add(1);
                            st.status_invalidation_gen =
                                st.status_invalidation_gen.wrapping_add(1);
                            Ok(())
                        }
                        Err(err) => {
                            let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                            st.last_error = format!("rpc: clear failed: {err}");
                            st.card_shown = false;
                            st.last_sent = 0.0;
                            st.status_invalidation_gen = st.status_invalidation_gen.wrapping_add(1);
                            st.connected = false;
                            drop(st);
                            if let Some(dead) = rpc.take() {
                                close_connection_async(dead);
                            }
                            Ok(())
                        }
                    }
                } else {
                    Ok(())
                }
            }
            RpcAction::Push {
                mut payload,
                cover,
                token,
            } => {
                debug_log(&format!(
                    "push start state={:?}",
                    payload.state.as_deref()
                ));
                if token < push_token.load(Ordering::SeqCst) {
                    Ok(())
                } else if let Err(err) = ensure_connected(&mut rpc, &connector, &shared) {
                    Err((err, true))
                } else if token < push_token.load(Ordering::SeqCst) {
                    Ok(())
                } else if let Some(ref mut conn) = rpc {
                    let first_res = conn.update(&payload);
                    let final_res = match first_res {
                        Ok(()) => Ok(()),
                        Err(first_err) => {
                            let fallback_cover = cover.as_deref().filter(|c| !c.is_empty());
                            if let Some(cov) = fallback_cover {
                                if payload.large_image.as_deref() != Some(cov) {
                                    payload.large_image = Some(cov.to_string());
                                    match conn.update(&payload) {
                                        Ok(()) => {
                                            debug_log(
                                                "large image fell back to the VNDB cover",
                                            );
                                            Ok(())
                                        }
                                        Err(e2) => Err(e2),
                                    }
                                } else {
                                    Err(first_err)
                                }
                            } else {
                                Err(first_err)
                            }
                        }
                    };
                    match final_res {
                        Ok(()) => {
                            let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                            st.last_sent = unix_now();
                            st.card_shown = true;
                            st.next_push_at = 0.0;
                            st.last_error.clear();
                            retry_count = 0;
                            Ok(())
                        }
                        Err(err) => {
                            let lowered = err.to_lowercase();
                            if lowered.contains("rate") {
                                Err((err, true))
                            } else {
                                debug_log(&format!("update failed: {err}"));
                                {
                                    let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                                    st.last_error = format!("rpc: {err}");
                                    st.next_push_at = unix_now() + MIN_PUSH_INTERVAL;
                                    st.connected = false;
                                    st.status_invalidation_gen =
                                        st.status_invalidation_gen.wrapping_add(1);
                                }
                                if let Some(dead) = rpc.take() {
                                    close_connection_async(dead);
                                }
                                Err((err, false))
                            }
                        }
                    }
                } else {
                    Ok(())
                }
            }
        };

        let elapsed = started.elapsed().as_secs_f64();
        let action_name = match &action {
            RpcAction::Push { .. } => "push",
            RpcAction::Clear => "clear",
            RpcAction::Disable => "disable",
            RpcAction::None => "none",
        };
        if matches!(action, RpcAction::Push { .. }) {
            debug_log(&format!("push done in {:.0} ms", elapsed * 1000.0));
        }

        if elapsed > RPC_STALL {
            let msg = format!("rpc {action_name} stalled for {elapsed:.1}s - reconnecting");
            debug_log(&msg);
            mark_dead(&mut rpc, &shared, &format!("rpc stalled for {elapsed:.1}s"));
            if let RpcAction::Push { .. } = action {
                retry_count += 1;
                let (lock, _) = &*slot;
                let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(s.desired, RpcAction::None) {
                    s.desired = action;
                }
            }
        } else {
            if elapsed > 1.0 {
                debug_log(&format!("rpc {action_name} took {elapsed:.1}s"));
            }
            if let Err((err, mark_dead_flag)) = outcome {
                if mark_dead_flag {
                    mark_dead(&mut rpc, &shared, &err);
                }
                if let RpcAction::Push { .. } = action {
                    retry_count += 1;
                    if mark_dead_flag {
                        let (lock, _) = &*slot;
                        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
                        if matches!(s.desired, RpcAction::None) {
                            s.desired = action;
                        }
                    }
                }
            }
        }

        if stop.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    if let Some(conn) = rpc.take() {
        conn.close();
    }
    let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
    st.connected = false;
}
