//! Embedded Administrator Terminal Manager + Single-UAC Elevated Helper Host.
//!
//! Architecture:
//! - Every interactive terminal session is GUARANTEED to run with Windows Administrator privileges
//!   (never silently downgrades to standard user).
//! - If DevDeck itself is already elevated, ConPTY sessions run directly in-process (0 UAC prompts).
//! - Otherwise, on the user's first explicit terminal launch, DevDeck requests ONE standard UAC
//!   consent (`runas`) to spawn a single hidden elevated host (`DevDeck.exe --internal-admin-pty`)
//!   connected over two local-only Named Pipes with mutual PID verification + 256-bit token handshake.
//! - All projects multiplex over that single elevated host and automatically terminate if DevDeck exits.

#[cfg(windows)]
pub mod conpty_win;
#[cfg(unix)]
pub mod pty_unix;

#[cfg(windows)]
use crate::terminal::conpty_win::{
    is_current_process_elevated, list_available_shells, ConPtySession, ConPtySpawnOptions,
    ShellInfo,
};
#[cfg(unix)]
use crate::terminal::pty_unix::{
    is_current_process_elevated, list_available_shells, ConPtySession, ConPtySpawnOptions,
    ShellInfo,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
#[cfg(windows)]
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex as StdMutex};
use tauri::ipc::Channel;
#[cfg(windows)]
use uuid::Uuid;

const MAX_REPLAY_BYTES: usize = 128 * 1024;
#[cfg(any(windows, test))]
const FRAME_CONTROL_JSON: u8 = 1;
#[cfg(any(windows, test))]
const FRAME_RAW_DATA: u8 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalHostStatus {
    /// True if DevDeck itself is running elevated OR the elevated PTY helper is connected and ready.
    pub elevated_ready: bool,
    /// True if the main DevDeck process itself already has Administrator privileges.
    pub process_elevated: bool,
    /// Active running session project IDs.
    pub active_session_ids: Vec<String>,
    pub available_shells: Vec<ShellInfo>,
}

#[derive(Debug, Clone)]
pub struct TerminalLaunchRequest {
    pub project_id: String,
    pub cwd: PathBuf,
    pub shell: String,
    pub cols: u16,
    pub rows: u16,
    pub force_restart: bool,
    pub extra_paths: Vec<String>,
    pub project_env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSessionInfo {
    pub project_id: String,
    pub shell: String,
    pub running: bool,
    pub elevated: bool,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum TerminalStreamPayload {
    Snapshot {
        data: String,
        running: bool,
        exit_code: Option<i32>,
        shell: String,
        elevated: bool,
    },
    Data {
        data: String,
    },
    Exited {
        exit_code: Option<i32>,
    },
    Error {
        message: String,
    },
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum HostCommand {
    Spawn {
        session_id: String,
        generation: u64,
        cwd: String,
        shell: String,
        cols: u16,
        rows: u16,
        extra_paths: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Resize {
        session_id: String,
        cols: u16,
        rows: u16,
    },
    Kill {
        session_id: String,
    },
    Shutdown,
}

#[cfg(windows)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "ev", rename_all = "camelCase")]
enum HelperEvent {
    Ready {
        token: String,
        elevated: bool,
    },
    Exited {
        session_id: String,
        generation: u64,
        exit_code: Option<i32>,
    },
    Error {
        session_id: String,
        generation: u64,
        message: String,
    },
}

#[cfg(any(windows, test))]
fn encode_control_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, String> {
    let json = serde_json::to_vec(msg).map_err(|e| format!("序列化控制帧失败: {}", e))?;
    let mut frame = Vec::with_capacity(5 + json.len());
    frame.push(FRAME_CONTROL_JSON);
    frame.extend_from_slice(&(json.len() as u32).to_le_bytes());
    frame.extend_from_slice(&json);
    Ok(frame)
}

#[cfg(any(windows, test))]
fn encode_raw_frame(session_id: &str, data: &[u8]) -> Vec<u8> {
    let sid = session_id.as_bytes();
    let payload_len = 2 + sid.len() + data.len();
    let mut frame = Vec::with_capacity(5 + payload_len);
    frame.push(FRAME_RAW_DATA);
    frame.extend_from_slice(&(payload_len as u32).to_le_bytes());
    frame.extend_from_slice(&(sid.len() as u16).to_le_bytes());
    frame.extend_from_slice(sid);
    frame.extend_from_slice(data);
    frame
}

#[cfg(any(windows, test))]
fn decode_raw_payload(payload: &[u8]) -> Option<(String, &[u8])> {
    if payload.len() < 2 {
        return None;
    }
    let sid_len = u16::from_le_bytes([payload[0], payload[1]]) as usize;
    if payload.len() < 2 + sid_len {
        return None;
    }
    let sid = String::from_utf8_lossy(&payload[2..2 + sid_len]).to_string();
    Some((sid, &payload[2 + sid_len..]))
}

/// UTF-8 carry-over decoder so multi-byte Chinese characters split across ConPTY ReadFile chunks
/// never produce corrupted replacement characters (``).
fn decode_utf8_stream(carry: &mut Vec<u8>, incoming: &[u8]) -> String {
    let mut combined = Vec::with_capacity(carry.len() + incoming.len());
    combined.extend_from_slice(carry);
    combined.extend_from_slice(incoming);
    carry.clear();

    let mut out = String::new();
    let mut slice: &[u8] = &combined;

    loop {
        match std::str::from_utf8(slice) {
            Ok(valid) => {
                out.push_str(valid);
                break;
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to > 0 {
                    out.push_str(std::str::from_utf8(&slice[..valid_up_to]).unwrap_or(""));
                }
                match err.error_len() {
                    Some(bad_len) => {
                        out.push('\u{FFFD}');
                        slice = &slice[valid_up_to + bad_len..];
                    }
                    None => {
                        // Incomplete multi-byte sequence at chunk end: save for next chunk
                        carry.extend_from_slice(&slice[valid_up_to..]);
                        break;
                    }
                }
            }
        }
    }

    out
}

struct SessionBuffer {
    shell: String,
    running: bool,
    exit_code: Option<i32>,
    replay: VecDeque<u8>,
    utf8_carry: Vec<u8>,
    generation: u64,
}

impl SessionBuffer {
    fn new(shell: String, generation: u64) -> Self {
        Self {
            shell,
            running: true,
            exit_code: None,
            replay: VecDeque::with_capacity(8192),
            utf8_carry: Vec::new(),
            generation,
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) -> String {
        let text = decode_utf8_stream(&mut self.utf8_carry, bytes);
        let text_bytes = text.as_bytes();
        if text_bytes.len() >= MAX_REPLAY_BYTES {
            self.replay.clear();
            let start = find_utf8_char_boundary(text_bytes, text_bytes.len() - MAX_REPLAY_BYTES);
            self.replay.extend(&text_bytes[start..]);
        } else {
            self.replay.extend(text_bytes);
            if self.replay.len() > MAX_REPLAY_BYTES {
                let excess = self.replay.len() - MAX_REPLAY_BYTES;
                self.replay.drain(..excess);
                // Trim any leading UTF-8 continuation bytes (0b10xx_xxxx)
                while let Some(&b) = self.replay.front() {
                    if (b & 0b1100_0000) == 0b1000_0000 {
                        self.replay.pop_front();
                    } else {
                        break;
                    }
                }
            }
        }
        text
    }

    fn snapshot_text(&self) -> String {
        let (a, b) = self.replay.as_slices();
        let mut buf = Vec::with_capacity(a.len() + b.len());
        buf.extend_from_slice(a);
        buf.extend_from_slice(b);
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn clear_replay(&mut self) {
        self.replay.clear();
    }
}

fn find_utf8_char_boundary(bytes: &[u8], mut idx: usize) -> usize {
    while idx < bytes.len() && (bytes[idx] & 0b1100_0000) == 0b1000_0000 {
        idx += 1;
    }
    idx
}

struct ActiveSubscriber {
    project_id: String,
    channel: Channel<TerminalStreamPayload>,
}

enum BackendHost {
    DirectLocal(StdMutex<HashMap<String, Arc<ConPtySession>>>),
    #[cfg(windows)]
    ElevatedBridge(Arc<ElevatedBridgeClient>),
}

#[cfg(windows)]
struct ElevatedBridgeClient {
    cmd_pipe: StdMutex<Option<conpty_win::OwnedHandle>>,
    _helper_proc: conpty_win::OwnedHandle,
    alive: AtomicBool,
}

#[cfg(windows)]
impl ElevatedBridgeClient {
    fn send_frame(&self, frame: &[u8]) -> Result<(), String> {
        if !self.alive.load(Ordering::Acquire) {
            return Err("管理员终端宿主连接已断开，请重新启动终端".into());
        }
        let guard = self.cmd_pipe.lock().unwrap();
        let Some(ref pipe) = *guard else {
            return Err("管理员终端宿主连接已关闭".into());
        };
        conpty_win::overlapped_write_all(pipe, frame).map_err(|e| {
            self.alive.store(false, Ordering::Release);
            format!("发送管理员终端指令失败: {}", e)
        })
    }

    fn shutdown(&self) {
        if self.alive.swap(false, Ordering::AcqRel) {
            if let Ok(frame) = encode_control_frame(&HostCommand::Shutdown) {
                if let Some(ref pipe) = *self.cmd_pipe.lock().unwrap() {
                    let _ = conpty_win::overlapped_write_all(pipe, &frame);
                }
            }
        }
        let _ = self.cmd_pipe.lock().unwrap().take();
    }
}

pub struct TerminalManager {
    process_elevated: bool,
    host: StdMutex<Option<BackendHost>>,
    host_connect_lock: tokio::sync::Mutex<()>,
    sessions: StdMutex<HashMap<String, SessionBuffer>>,
    subscriber: StdMutex<Option<ActiveSubscriber>>,
    gen_counter: std::sync::atomic::AtomicU64,
}

impl TerminalManager {
    pub fn new() -> Arc<Self> {
        let process_elevated = is_current_process_elevated();
        let initial_host = if process_elevated {
            Some(BackendHost::DirectLocal(StdMutex::new(HashMap::new())))
        } else {
            None
        };
        Arc::new(Self {
            process_elevated,
            host: StdMutex::new(initial_host),
            host_connect_lock: tokio::sync::Mutex::new(()),
            sessions: StdMutex::new(HashMap::new()),
            subscriber: StdMutex::new(None),
            gen_counter: std::sync::atomic::AtomicU64::new(1),
        })
    }

    pub fn get_host_status(&self, cwd: Option<&std::path::Path>) -> TerminalHostStatus {
        let elevated_ready = self.is_host_ready();
        let active_session_ids: Vec<String> = {
            let map = self.sessions.lock().unwrap();
            map.iter()
                .filter(|(_, s)| s.running)
                .map(|(k, _)| k.clone())
                .collect()
        };
        let probe_dir = cwd
            .filter(|p| p.is_dir())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        TerminalHostStatus {
            elevated_ready,
            process_elevated: self.process_elevated,
            active_session_ids,
            available_shells: list_available_shells(&probe_dir),
        }
    }

    fn is_host_ready(&self) -> bool {
        let guard = self.host.lock().unwrap();
        match guard.as_ref() {
            Some(BackendHost::DirectLocal(_)) => true,
            #[cfg(windows)]
            Some(BackendHost::ElevatedBridge(client)) => client.alive.load(Ordering::Acquire),
            None => false,
        }
    }

    /// Ensure an Administrator-privileged ConPTY host is ready (triggers a single official UAC
    /// prompt if DevDeck itself is not elevated and no elevated host is active yet).
    async fn ensure_elevated_host(self: &Arc<Self>) -> Result<(), String> {
        if self.is_host_ready() {
            return Ok(());
        }

        let _lock = self.host_connect_lock.lock().await;
        if self.is_host_ready() {
            return Ok(());
        }

        if self.process_elevated {
            *self.host.lock().unwrap() =
                Some(BackendHost::DirectLocal(StdMutex::new(HashMap::new())));
            return Ok(());
        }

        #[cfg(windows)]
        {
            let tm = Arc::clone(self);
            let bridge = tokio::task::spawn_blocking(move || tm.connect_new_elevated_bridge())
                .await
                .map_err(|e| format!("启动管理员终端宿主任务异常: {}", e))??;

            *self.host.lock().unwrap() = Some(BackendHost::ElevatedBridge(bridge));
            return Ok(());
        }
        #[cfg(unix)]
        {
            *self.host.lock().unwrap() = Some(BackendHost::DirectLocal(StdMutex::new(HashMap::new())));
            Ok(())
        }
    }

    #[cfg(windows)]
    fn connect_new_elevated_bridge(self: &Arc<Self>) -> Result<Arc<ElevatedBridgeClient>, String> {
        let exe_path =
            std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {}", e))?;
        let pipe_base = format!(r"\\.\pipe\devdeck-admin-pty-{}", Uuid::new_v4().simple());
        let cmd_pipe_name = format!("{}-cmd", pipe_base);
        let evt_pipe_name = format!("{}-evt", pipe_base);
        let auth_token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let parent_pid = std::process::id();

        let cmd_pipe = conpty_win::create_secure_pipe_server(&cmd_pipe_name, true)?;
        let evt_pipe = conpty_win::create_secure_pipe_server(&evt_pipe_name, false)?;

        let (helper_proc, helper_pid) = conpty_win::spawn_elevated_pty_helper(
            &exe_path,
            &pipe_base,
            parent_pid,
            &auth_token,
        )?;

        conpty_win::wait_and_verify_pipe_client(&cmd_pipe, &helper_proc, helper_pid, 15_000)?;
        conpty_win::wait_and_verify_pipe_client(&evt_pipe, &helper_proc, helper_pid, 15_000)?;

        // Verify Ready handshake frame with matching 256-bit token and genuine elevation flag
        let (tag, payload) = read_overlapped_frame(&evt_pipe)?;
        if tag != FRAME_CONTROL_JSON {
            return Err("管理员终端握手协议错误".into());
        }
        let ev: HelperEvent =
            serde_json::from_slice(&payload).map_err(|e| format!("解析握手帧失败: {}", e))?;
        match ev {
            HelperEvent::Ready { token, elevated } if token == auth_token && elevated => {}
            HelperEvent::Ready { elevated: false, .. } => {
                return Err("终端宿主未获得管理员权限，已拒绝连接".into());
            }
            _ => {
                return Err("管理员终端安全令牌校验失败".into());
            }
        }

        let client = Arc::new(ElevatedBridgeClient {
            cmd_pipe: StdMutex::new(Some(cmd_pipe)),
            _helper_proc: helper_proc,
            alive: AtomicBool::new(true),
        });

        // Dedicated reader thread dispatches output & exit events from the elevated helper
        let tm_weak = Arc::downgrade(self);
        let client_for_reader = Arc::clone(&client);
        std::thread::spawn(move || {
            loop {
                match read_overlapped_frame(&evt_pipe) {
                    Ok((FRAME_RAW_DATA, payload)) => {
                        if let Some((sid, raw)) = decode_raw_payload(&payload) {
                            if let Some(tm) = tm_weak.upgrade() {
                                tm.on_session_output(&sid, None, raw);
                            }
                        }
                    }
                    Ok((FRAME_CONTROL_JSON, payload)) => {
                        if let Ok(ev) = serde_json::from_slice::<HelperEvent>(&payload) {
                            if let Some(tm) = tm_weak.upgrade() {
                                match ev {
                                    HelperEvent::Exited {
                                        session_id,
                                        generation,
                                        exit_code,
                                    } => tm.on_session_exited(&session_id, Some(generation), exit_code),
                                    HelperEvent::Error {
                                        session_id,
                                        generation,
                                        message,
                                    } => tm.on_session_error(&session_id, Some(generation), message),
                                    HelperEvent::Ready { .. } => {}
                                }
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }

            client_for_reader.alive.store(false, Ordering::Release);
            if let Some(tm) = tm_weak.upgrade() {
                tm.on_bridge_disconnected();
            }
        });

        Ok(client)
    }

    /// Start (or attach to an already-running) Administrator terminal for `req.project_id`.
    pub async fn start_or_attach_terminal(
        self: &Arc<Self>,
        req: TerminalLaunchRequest,
        on_event: Channel<TerminalStreamPayload>,
    ) -> Result<TerminalSessionInfo, String> {
        if !req.cwd.is_dir() {
            return Err(format!("项目目录不存在: {}", req.cwd.display()));
        }

        // First guarantee an elevated Admin host exists (single UAC consent if needed)
        self.ensure_elevated_host().await?;

        let project_id = req.project_id.clone();
        let shell = req.shell.clone();
        let cols = req.cols;
        let rows = req.rows;
        let force_restart = req.force_restart;

        // Check if an existing running session with the same shell can be reattached seamlessly
        let should_spawn = {
            let sessions = self.sessions.lock().unwrap();
            !matches!(
                sessions.get(&project_id),
                Some(buf) if !force_restart && buf.running && buf.shell == shell
            )
        };

        if should_spawn {
            self.kill_session_internal(&project_id);
            let gen = self.gen_counter.fetch_add(1, Ordering::AcqRel);
            {
                let mut sessions = self.sessions.lock().unwrap();
                sessions.insert(project_id.clone(), SessionBuffer::new(shell.clone(), gen));
            }
            {
                let mut sub = self.subscriber.lock().unwrap();
                *sub = Some(ActiveSubscriber {
                    project_id: project_id.clone(),
                    channel: on_event.clone(),
                });
            }

            let spawn_res = self.spawn_on_host(gen, &req);
            if let Err(err) = spawn_res {
                let mut sessions = self.sessions.lock().unwrap();
                if let Some(buf) = sessions.get_mut(&project_id) {
                    buf.running = false;
                }
                return Err(err);
            }

            let _ = on_event.send(TerminalStreamPayload::Snapshot {
                data: String::new(),
                running: true,
                exit_code: None,
                shell: shell.clone(),
                elevated: true,
            });
            return Ok(TerminalSessionInfo {
                project_id,
                shell,
                running: true,
                elevated: true,
                exit_code: None,
            });
        }

        // Re-attach to existing live session and replay buffered terminal output
        let (replay_text, running, exit_code, active_shell) = {
            let mut sub = self.subscriber.lock().unwrap();
            *sub = Some(ActiveSubscriber {
                project_id: project_id.clone(),
                channel: on_event.clone(),
            });
            let sessions = self.sessions.lock().unwrap();
            let buf = sessions
                .get(&project_id)
                .ok_or_else(|| "终端会话状态异常".to_string())?;
            (
                buf.snapshot_text(),
                buf.running,
                buf.exit_code,
                buf.shell.clone(),
            )
        };

        let _ = self.resize_terminal(&project_id, cols, rows);
        let _ = on_event.send(TerminalStreamPayload::Snapshot {
            data: replay_text,
            running,
            exit_code,
            shell: active_shell.clone(),
            elevated: true,
        });

        Ok(TerminalSessionInfo {
            project_id,
            shell: active_shell,
            running,
            elevated: true,
            exit_code,
        })
    }

    pub fn detach_subscriber(&self) {
        let mut sub = self.subscriber.lock().unwrap();
        *sub = None;
    }

    pub fn clear_terminal_buffer(&self, project_id: &str) {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(buf) = sessions.get_mut(project_id) {
            buf.clear_replay();
        }
    }

    fn spawn_on_host(
        self: &Arc<Self>,
        generation: u64,
        req: &TerminalLaunchRequest,
    ) -> Result<(), String> {
        let guard = self.host.lock().unwrap();
        match guard.as_ref() {
            Some(BackendHost::DirectLocal(local_map)) => {
                let tm_out = Arc::downgrade(self);
                let tm_exit = Arc::downgrade(self);
                let sid_out = req.project_id.clone();
                let sid_exit = req.project_id.clone();
                let session = ConPtySession::spawn(
                    ConPtySpawnOptions {
                        cwd: &req.cwd,
                        shell: &req.shell,
                        cols: req.cols,
                        rows: req.rows,
                        extra_paths: &req.extra_paths,
                        project_env: &req.project_env,
                    },
                    move |bytes| {
                        if let Some(tm) = tm_out.upgrade() {
                            tm.on_session_output(&sid_out, Some(generation), bytes);
                        }
                    },
                    move |code| {
                        if let Some(tm) = tm_exit.upgrade() {
                            tm.on_session_exited(&sid_exit, Some(generation), code);
                        }
                    },
                )?;
                local_map
                    .lock()
                    .unwrap()
                    .insert(req.project_id.clone(), session);
                Ok(())
            }
            #[cfg(windows)]
            Some(BackendHost::ElevatedBridge(client)) => {
                let cmd = HostCommand::Spawn {
                    session_id: req.project_id.clone(),
                    generation,
                    cwd: req.cwd.to_string_lossy().to_string(),
                    shell: req.shell.clone(),
                    cols: req.cols,
                    rows: req.rows,
                    extra_paths: req.extra_paths.clone(),
                    env: req.project_env.clone(),
                };
                let frame = encode_control_frame(&cmd)?;
                client.send_frame(&frame)
            }
            None => Err("管理员终端宿主未就绪".into()),
        }
    }

    pub fn write_input(&self, project_id: &str, data: &str) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        let guard = self.host.lock().unwrap();
        match guard.as_ref() {
            Some(BackendHost::DirectLocal(local_map)) => {
                let sess = local_map.lock().unwrap().get(project_id).cloned();
                if let Some(s) = sess {
                    s.write(data.as_bytes())
                } else {
                    Err("终端会话尚未启动或已退出".into())
                }
            }
            #[cfg(windows)]
            Some(BackendHost::ElevatedBridge(client)) => {
                let frame = encode_raw_frame(project_id, data.as_bytes());
                client.send_frame(&frame)
            }
            None => Err("管理员终端宿主未启动".into()),
        }
    }

    pub fn resize_terminal(&self, project_id: &str, cols: u16, rows: u16) -> Result<(), String> {
        let guard = self.host.lock().unwrap();
        match guard.as_ref() {
            Some(BackendHost::DirectLocal(local_map)) => {
                let sess = local_map.lock().unwrap().get(project_id).cloned();
                if let Some(s) = sess {
                    s.resize(cols, rows)
                } else {
                    Ok(())
                }
            }
            #[cfg(windows)]
            Some(BackendHost::ElevatedBridge(client)) => {
                let frame = encode_control_frame(&HostCommand::Resize {
                    session_id: project_id.to_string(),
                    cols,
                    rows,
                })?;
                client.send_frame(&frame)
            }
            None => Ok(()),
        }
    }

    pub fn kill_terminal(&self, project_id: &str) {
        self.kill_session_internal(project_id);
        let mut sessions = self.sessions.lock().unwrap();
        sessions.remove(project_id);
    }

    fn kill_session_internal(&self, project_id: &str) {
        let guard = self.host.lock().unwrap();
        match guard.as_ref() {
            Some(BackendHost::DirectLocal(local_map)) => {
                if let Some(sess) = local_map.lock().unwrap().remove(project_id) {
                    sess.terminate();
                }
            }
            #[cfg(windows)]
            Some(BackendHost::ElevatedBridge(client)) => {
                if let Ok(frame) = encode_control_frame(&HostCommand::Kill {
                    session_id: project_id.to_string(),
                }) {
                    let _ = client.send_frame(&frame);
                }
            }
            None => {}
        }
    }

    /// Gracefully terminate every active terminal session and shut down the elevated helper host.
    pub fn shutdown_all(&self) {
        let host = self.host.lock().unwrap().take();
        match host {
            Some(BackendHost::DirectLocal(local_map)) => {
                let all: Vec<Arc<ConPtySession>> =
                    local_map.lock().unwrap().drain().map(|(_, s)| s).collect();
                for s in all {
                    s.terminate();
                }
            }
            #[cfg(windows)]
            Some(BackendHost::ElevatedBridge(client)) => {
                client.shutdown();
            }
            None => {}
        }
        self.sessions.lock().unwrap().clear();
        *self.subscriber.lock().unwrap() = None;
    }

    fn on_session_output(&self, project_id: &str, expected_gen: Option<u64>, raw: &[u8]) {
        let text = {
            let mut sessions = self.sessions.lock().unwrap();
            let Some(buf) = sessions.get_mut(project_id) else {
                return;
            };
            if let Some(g) = expected_gen {
                if buf.generation != g {
                    return;
                }
            }
            buf.push_bytes(raw)
        };
        if text.is_empty() {
            return;
        }
        let sub = self.subscriber.lock().unwrap();
        if let Some(ref active) = *sub {
            if active.project_id == project_id {
                let _ = active.channel.send(TerminalStreamPayload::Data { data: text });
            }
        }
    }

    fn on_session_exited(
        &self,
        project_id: &str,
        expected_gen: Option<u64>,
        exit_code: Option<i32>,
    ) {
        {
            let mut sessions = self.sessions.lock().unwrap();
            if let Some(buf) = sessions.get_mut(project_id) {
                if let Some(g) = expected_gen {
                    if buf.generation != g {
                        return;
                    }
                }
                buf.running = false;
                buf.exit_code = exit_code;
            }
        }
        let sub = self.subscriber.lock().unwrap();
        if let Some(ref active) = *sub {
            if active.project_id == project_id {
                let _ = active
                    .channel
                    .send(TerminalStreamPayload::Exited { exit_code });
            }
        }
    }

    #[cfg(windows)]
    fn on_session_error(
        &self,
        project_id: &str,
        expected_gen: Option<u64>,
        message: String,
    ) {
        {
            let mut sessions = self.sessions.lock().unwrap();
            if let Some(buf) = sessions.get_mut(project_id) {
                if let Some(g) = expected_gen {
                    if buf.generation != g {
                        return;
                    }
                }
                buf.running = false;
            }
        }
        let sub = self.subscriber.lock().unwrap();
        if let Some(ref active) = *sub {
            if active.project_id == project_id {
                let _ = active
                    .channel
                    .send(TerminalStreamPayload::Error { message });
            }
        }
    }

    #[cfg(windows)]
    fn on_bridge_disconnected(&self) {
        {
            let mut sessions = self.sessions.lock().unwrap();
            for buf in sessions.values_mut() {
                buf.running = false;
            }
        }
        let sub = self.subscriber.lock().unwrap();
        if let Some(ref active) = *sub {
            let _ = active.channel.send(TerminalStreamPayload::Exited {
                exit_code: None,
            });
        }
    }
}

#[cfg(windows)]
fn read_overlapped_frame(pipe: &conpty_win::OwnedHandle) -> Result<(u8, Vec<u8>), String> {
    let mut header = [0u8; 5];
    conpty_win::overlapped_read_exact(pipe, &mut header)?;
    let tag = header[0];
    let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if len > 8 * 1024 * 1024 {
        return Err("管道帧长度超限".into());
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        conpty_win::overlapped_read_exact(pipe, &mut payload)?;
    }
    Ok((tag, payload))
}

#[cfg(windows)]
fn read_sync_frame(handle: windows::Win32::Foundation::HANDLE) -> Result<(u8, Vec<u8>), String> {
    let mut header = [0u8; 5];
    conpty_win::sync_read_exact(handle, &mut header)?;
    let tag = header[0];
    let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if len > 8 * 1024 * 1024 {
        return Err("管道帧长度超限".into());
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        conpty_win::sync_read_exact(handle, &mut payload)?;
    }
    Ok((tag, payload))
}

// ============================================================================
// Internal Elevated PTY Helper Entrypoint (`--internal-admin-pty`)
// Intercepted on line 1 of `main.rs` BEFORE `tauri-plugin-single-instance`!
// ============================================================================

#[cfg(windows)]
pub fn run_internal_admin_pty_if_requested() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) != Some("--internal-admin-pty") {
        return None;
    }

    if args.len() < 5 {
        return Some(2);
    }

    let pipe_base = args[2].clone();
    let Ok(parent_pid) = args[3].parse::<u32>() else {
        return Some(2);
    };
    let auth_token = args[4].clone();

    // Refuse to operate unless truly elevated as Windows Administrator
    if !is_current_process_elevated() {
        return Some(5);
    }

    let cmd_pipe_name = format!("{}-cmd", pipe_base);
    let evt_pipe_name = format!("{}-evt", pipe_base);

    let Ok(cmd_pipe) = conpty_win::open_and_verify_pipe_client(&cmd_pipe_name, false, parent_pid)
    else {
        return Some(3);
    };
    let Ok(evt_pipe) = conpty_win::open_and_verify_pipe_client(&evt_pipe_name, true, parent_pid)
    else {
        return Some(3);
    };

    let evt_writer = Arc::new(StdMutex::new(evt_pipe));
    let sessions: Arc<StdMutex<HashMap<String, Arc<ConPtySession>>>> =
        Arc::new(StdMutex::new(HashMap::new()));

    // Watch parent DevDeck process: if parent crashes/exits, immediately destroy all elevated shells
    let sessions_watchdog = Arc::clone(&sessions);
    conpty_win::spawn_parent_watchdog(parent_pid, move || {
        let all: Vec<Arc<ConPtySession>> = sessions_watchdog
            .lock()
            .unwrap()
            .drain()
            .map(|(_, s)| s)
            .collect();
        for s in all {
            s.terminate();
        }
        std::process::exit(0);
    });

    // Send authenticated Ready handshake
    if let Ok(frame) = encode_control_frame(&HelperEvent::Ready {
        token: auth_token,
        elevated: true,
    }) {
        let guard = evt_writer.lock().unwrap();
        if conpty_win::sync_write_all(guard.raw(), &frame).is_err() {
            return Some(4);
        }
    }

    let send_evt_frame = |writer: &Arc<StdMutex<conpty_win::OwnedHandle>>, frame: &[u8]| {
        let guard = writer.lock().unwrap();
        let _ = conpty_win::sync_write_all(guard.raw(), frame);
    };

    // Main command dispatch loop
    loop {
        match read_sync_frame(cmd_pipe.raw()) {
            Ok((FRAME_RAW_DATA, payload)) => {
                if let Some((sid, bytes)) = decode_raw_payload(&payload) {
                    let sess = sessions.lock().unwrap().get(&sid).cloned();
                    if let Some(s) = sess {
                        let _ = s.write(bytes);
                    }
                }
            }
            Ok((FRAME_CONTROL_JSON, payload)) => {
                let Ok(cmd) = serde_json::from_slice::<HostCommand>(&payload) else {
                    continue;
                };
                match cmd {
                    HostCommand::Spawn {
                        session_id,
                        generation,
                        cwd,
                        shell,
                        cols,
                        rows,
                        extra_paths,
                        env,
                    } => {
                        if let Some(old) = sessions.lock().unwrap().remove(&session_id) {
                            old.terminate();
                        }
                        let writer_out = Arc::clone(&evt_writer);
                        let writer_exit = Arc::clone(&evt_writer);
                        let sid_out = session_id.clone();
                        let sid_exit = session_id.clone();
                        let sessions_exit = Arc::clone(&sessions);

                        match ConPtySession::spawn(
                            ConPtySpawnOptions {
                                cwd: std::path::Path::new(&cwd),
                                shell: &shell,
                                cols,
                                rows,
                                extra_paths: &extra_paths,
                                project_env: &env,
                            },
                            move |bytes| {
                                let frame = encode_raw_frame(&sid_out, bytes);
                                let guard = writer_out.lock().unwrap();
                                let _ = conpty_win::sync_write_all(guard.raw(), &frame);
                            },
                            move |code| {
                                sessions_exit.lock().unwrap().remove(&sid_exit);
                                if let Ok(frame) = encode_control_frame(&HelperEvent::Exited {
                                    session_id: sid_exit,
                                    generation,
                                    exit_code: code,
                                }) {
                                    let guard = writer_exit.lock().unwrap();
                                    let _ = conpty_win::sync_write_all(guard.raw(), &frame);
                                }
                            },
                        ) {
                            Ok(sess) => {
                                sessions.lock().unwrap().insert(session_id, sess);
                            }
                            Err(message) => {
                                if let Ok(frame) = encode_control_frame(&HelperEvent::Error {
                                    session_id,
                                    generation,
                                    message,
                                }) {
                                    send_evt_frame(&evt_writer, &frame);
                                }
                            }
                        }
                    }
                    HostCommand::Resize {
                        session_id,
                        cols,
                        rows,
                    } => {
                        let sess = sessions.lock().unwrap().get(&session_id).cloned();
                        if let Some(s) = sess {
                            let _ = s.resize(cols, rows);
                        }
                    }
                    HostCommand::Kill { session_id } => {
                        if let Some(s) = sessions.lock().unwrap().remove(&session_id) {
                            s.terminate();
                        }
                    }
                    HostCommand::Shutdown => break,
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }

    let all: Vec<Arc<ConPtySession>> = sessions
        .lock()
        .unwrap()
        .drain()
        .map(|(_, s)| s)
        .collect();
    for s in all {
        s.terminate();
    }
    Some(0)
}

/// macOS/Linux has no elevated helper host process; nothing to intercept.
#[cfg(unix)]
pub fn run_internal_admin_pty_if_requested() -> Option<i32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_stream_decoder_handles_split_chinese_multibyte_chars() {
        let mut carry = Vec::new();
        let full = "管理员终端分支(main)".as_bytes();
        // Split right inside the 3-byte UTF-8 character '管'
        let part1 = decode_utf8_stream(&mut carry, &full[..2]);
        assert_eq!(part1, "");
        assert_eq!(carry.len(), 2);
        let part2 = decode_utf8_stream(&mut carry, &full[2..]);
        assert_eq!(part2, "管理员终端分支(main)");
        assert!(carry.is_empty());
    }

    #[test]
    fn encodes_and_decodes_raw_and_control_frames() {
        let raw = encode_raw_frame("prj_123", b"git status\r\n");
        assert_eq!(raw[0], FRAME_RAW_DATA);
        let payload_len = u32::from_le_bytes([raw[1], raw[2], raw[3], raw[4]]) as usize;
        let (sid, body) = decode_raw_payload(&raw[5..5 + payload_len]).unwrap();
        assert_eq!(sid, "prj_123");
        assert_eq!(body, b"git status\r\n");

        let ctrl = encode_control_frame(&HostCommand::Resize {
            session_id: "prj_1".into(),
            cols: 120,
            rows: 32,
        })
        .unwrap();
        assert_eq!(ctrl[0], FRAME_CONTROL_JSON);
    }

    #[cfg(windows)]
    #[test]
    fn conpty_spawns_cmd_executes_command_and_terminates_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let output = Arc::new(StdMutex::new(String::new()));
        let exited = Arc::new(AtomicBool::new(false));

        let out_clone = Arc::clone(&output);
        let exit_clone = Arc::clone(&exited);

        let sess = ConPtySession::spawn(
            ConPtySpawnOptions {
                cwd: tmp.path(),
                shell: "cmd",
                cols: 100,
                rows: 30,
                extra_paths: &[],
                project_env: &BTreeMap::new(),
            },
            move |bytes| {
                out_clone
                    .lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(bytes));
            },
            move |_| {
                exit_clone.store(true, Ordering::Release);
            },
        )
        .expect("spawn ConPTY cmd");

        sess.write(b"echo DEVDECK_CONPTY_OK\r\nexit\r\n")
            .expect("write cmd");

        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(6) {
            if output.lock().unwrap().contains("DEVDECK_CONPTY_OK")
                && exited.load(Ordering::Acquire)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }

        sess.terminate();
        let captured = output.lock().unwrap().clone();
        assert!(
            captured.contains("DEVDECK_CONPTY_OK"),
            "Expected DEVDECK_CONPTY_OK in ConPTY output, got: {:?}",
            captured
        );
        assert!(
            exited.load(Ordering::Acquire),
            "Expected ConPTY natural exit callback after `exit` command"
        );
    }

    #[test]
    fn clear_replay_empties_session_buffer_while_preserving_utf8_stream_continuity() {
        let mut buf = SessionBuffer::new("powershell".into(), 1);
        buf.push_bytes("PS D:\\work> npm test\r\nall good\r\n".as_bytes());
        assert!(buf.snapshot_text().contains("npm test"));
        buf.clear_replay();
        assert_eq!(buf.snapshot_text(), "");
        buf.push_bytes("PS D:\\work> ".as_bytes());
        assert_eq!(buf.snapshot_text(), "PS D:\\work> ");
    }

    #[cfg(unix)]
    #[test]
    fn pty_spawns_shell_executes_command_and_terminates_cleanly() {
        use std::sync::atomic::AtomicBool;
        let tmp = tempfile::tempdir().unwrap();
        let output = Arc::new(StdMutex::new(String::new()));
        let exited = Arc::new(AtomicBool::new(false));

        let out_clone = Arc::clone(&output);
        let exit_clone = Arc::clone(&exited);

        let sess = ConPtySession::spawn(
            ConPtySpawnOptions {
                cwd: tmp.path(),
                shell: "sh",
                cols: 100,
                rows: 30,
                extra_paths: &[],
                project_env: &BTreeMap::new(),
            },
            move |bytes| {
                out_clone
                    .lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(bytes));
            },
            move |_| {
                exit_clone.store(true, Ordering::Release);
            },
        )
        .expect("spawn PTY sh");

        sess.write(b"echo DEVDECK_PTY_OK\nexit\n")
            .expect("write to pty");

        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(6) {
            if output.lock().unwrap().contains("DEVDECK_PTY_OK")
                && exited.load(Ordering::Acquire)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }

        sess.terminate();
        let captured = output.lock().unwrap().clone();
        assert!(
            captured.contains("DEVDECK_PTY_OK"),
            "Expected DEVDECK_PTY_OK in PTY output, got: {:?}",
            captured
        );
        assert!(
            exited.load(Ordering::Acquire),
            "Expected PTY natural exit callback after `exit` command"
        );
    }
}
