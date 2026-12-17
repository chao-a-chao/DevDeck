//! POSIX process-tree manager replacing the Win32 Job Object backend on macOS/Linux.
//!
//! Design mapping from Windows:
//! - Win32 Job Object -> POSIX session/process group (`setsid()` before exec, `pgid == root pid`)
//! - `TerminateJobObject` -> `kill(-pgid, SIGKILL)`
//! - `CTRL_C_EVENT` -> `kill(-pgid, SIGINT)`
//! - IOCP `ACTIVE_PROCESS_ZERO` -> dedicated waiter thread that reaps the root child and polls
//!   `kill(-pgid, 0)` until the entire group disappears, then fires `zero_rx`.
//! - Named pipes -> anonymous pipes pumped by reader threads into async channels.

use crate::env_win::{ResolvedCommand, WinEnvMap};
use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// Must be called on the very first line of `main.rs`. Windows uses this hook for the
/// isolated `--internal-ctrl-c` helper; on POSIX signals are delivered natively via `killpg`.
pub fn run_internal_ctrl_c_if_requested() -> Option<i32> {
    None
}

/// Async pipe reader with the same surface as the Windows `NamedPipeServer` used by
/// `ProcessManager::spawn_pipe_reader` (`connect()` + `read()`).
pub struct ProcessPipe {
    rx: mpsc::Receiver<std::io::Result<Vec<u8>>>,
}

impl ProcessPipe {
    pub async fn connect(&mut self) -> Result<(), ()> {
        Ok(())
    }

    pub async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.rx.recv().await {
            Some(Ok(chunk)) => {
                let n = chunk.len().min(buf.len());
                buf[..n].copy_from_slice(&chunk[..n]);
                Ok(n)
            }
            Some(Err(e)) => Err(e),
            None => Ok(0),
        }
    }
}

fn spawn_pipe_pump<R: Read + Send + 'static>(mut reader: R) -> ProcessPipe {
    let (tx, rx) = mpsc::channel::<std::io::Result<Vec<u8>>>(64);
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.blocking_send(Ok(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    break;
                }
            }
        }
    });
    ProcessPipe { rx }
}

/// Returns true while at least one process (including zombies not yet reaped by their parent)
/// still exists in process group `pgid`.
fn process_group_alive(pgid: i32) -> bool {
    if pgid <= 0 {
        return false;
    }
    let res = unsafe { libc::kill(-pgid, 0) };
    if res == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Represents a live POSIX process group holding a managed process tree.
#[derive(Debug)]
pub struct ManagedJob {
    pgid: i32,
    root_pid: u32,
    root_exit: Arc<Mutex<Option<i32>>>,
    terminated: AtomicBool,
}

pub struct SpawnedJobProcess {
    pub job: Arc<ManagedJob>,
    pub root_pid: u32,
    pub stdout_pipe: ProcessPipe,
    pub stderr_pipe: ProcessPipe,
    pub zero_rx: oneshot::Receiver<()>,
}

impl Drop for ManagedJob {
    fn drop(&mut self) {
        // Parity with JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: never leak orphaned trees.
        if !self.terminated.load(Ordering::Acquire) {
            unsafe {
                libc::kill(-self.pgid, libc::SIGKILL);
            }
        }
    }
}

impl ManagedJob {
    pub fn root_pid(&self) -> u32 {
        self.root_pid
    }

    /// All PIDs currently inside this process group (exact process-tree membership).
    pub fn query_active_pids(&self) -> Vec<u32> {
        crate::sys_macos::pids_in_group(self.pgid as u32)
    }

    /// Query active `(pid, create_time)` tuples for safe termination targeting.
    pub fn query_active_pids_with_create_time(&self) -> Vec<(u32, u64)> {
        self.query_active_pids()
            .into_iter()
            .map(|pid| (pid, crate::sys_macos::process_start_time_us(pid)))
            .collect()
    }

    /// Exit code of the initial root process (None while still running).
    pub fn query_root_exit_code(&self) -> Option<i32> {
        *self.root_exit.lock().unwrap()
    }

    /// Tier 2 graceful stop: deliver `SIGINT` to the whole process group (Ctrl+C semantics).
    pub fn send_graceful_ctrl_c(&self) {
        if !process_group_alive(self.pgid) {
            return;
        }
        unsafe {
            libc::kill(-self.pgid, libc::SIGINT);
        }
    }

    /// Tier 3 kernel-level fallback: `SIGKILL` every process in the group immediately.
    pub fn terminate_tree(&self) -> Result<(), String> {
        self.terminated.store(true, Ordering::Release);
        let res = unsafe { libc::kill(-self.pgid, libc::SIGKILL) };
        if res == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            Ok(())
        } else {
            Err(format!("killpg(SIGKILL) 失败: {}", err))
        }
    }
}

/// Process creation timestamp (microseconds since epoch), 0 when unavailable.
pub fn query_process_create_time(pid: u32) -> u64 {
    crate::sys_macos::process_start_time_us(pid)
}

fn configure_child_command(cmd: &mut Command, cwd: &Path, env: &WinEnvMap) {
    cmd.current_dir(cwd);
    cmd.env_clear();
    for (k, v) in env.iter() {
        cmd.env(k, v);
    }
    if env.get("LANG").is_none() {
        cmd.env("LANG", "en_US.UTF-8");
    }
    // Put the child in its own session & process group so the entire tree can be signalled
    // atomically via `kill(-pgid, ...)` and is detached from DevDeck's controlling terminal.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

pub fn spawn_in_job(
    resolved: &ResolvedCommand,
    cwd: &Path,
    env: &WinEnvMap,
    _ctrl_c_helper_override: Option<PathBuf>,
) -> Result<SpawnedJobProcess, String> {
    let mut cmd = Command::new(&resolved.application);
    cmd.args(&resolved.args);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_child_command(&mut cmd, cwd, env);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动进程失败 ({}): {}", resolved.application.display(), e))?;
    let root_pid = child.id();
    let pgid = root_pid as i32;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "无法获取 stdout 管道".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "无法获取 stderr 管道".to_string())?;

    let stdout_pipe = spawn_pipe_pump(stdout);
    let stderr_pipe = spawn_pipe_pump(stderr);

    let root_exit: Arc<Mutex<Option<i32>>> = Arc::new(Mutex::new(None));
    let (zero_tx, zero_rx) = oneshot::channel::<()>();
    let root_exit_watcher = Arc::clone(&root_exit);

    std::thread::spawn(move || {
        let code = reap_root_child(child);
        *root_exit_watcher.lock().unwrap() = Some(code);
        // Wait until every process in the group has exited (mirrors ACTIVE_PROCESS_ZERO).
        while process_group_alive(pgid) {
            std::thread::sleep(Duration::from_millis(60));
        }
        let _ = zero_tx.send(());
    });

    let job = Arc::new(ManagedJob {
        pgid,
        root_pid,
        root_exit,
        terminated: AtomicBool::new(false),
    });

    Ok(SpawnedJobProcess {
        job,
        root_pid,
        stdout_pipe,
        stderr_pipe,
        zero_rx,
    })
}

fn reap_root_child(mut child: Child) -> i32 {
    match child.wait() {
        Ok(status) => {
            if let Some(code) = status.code() {
                code
            } else if let Some(sig) = status.signal() {
                128 + sig
            } else {
                -1
            }
        }
        Err(_) => -1,
    }
}

/// Spawn a short-lived detached GUI helper (IDE, Finder reveal, `open`) without blocking.
pub fn spawn_detached_no_window(
    resolved: &ResolvedCommand,
    cwd: &Path,
    env: &WinEnvMap,
) -> Result<(), String> {
    let mut cmd = Command::new(&resolved.application);
    cmd.args(&resolved.args);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.current_dir(cwd);
    cmd.env_clear();
    for (k, v) in env.iter() {
        cmd.env(k, v);
    }
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动外部程序失败 ({}): {}", resolved.application.display(), e))?;
    // Reap in the background so no zombie accumulates over long-running sessions.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// macOS has no UAC; "elevated" launches simply run as the current user (detached).
pub fn spawn_elevated_detached(resolved: &ResolvedCommand, cwd: &Path) -> Result<(), String> {
    let env = crate::env_win::build_fresh_project_env(&[], &Default::default(), false);
    spawn_detached_no_window(resolved, cwd, &env)
}
