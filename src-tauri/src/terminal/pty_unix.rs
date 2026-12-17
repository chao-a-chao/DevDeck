//! POSIX pseudo-terminal backend (macOS) replacing Windows ConPTY + UAC helper host.
//!
//! macOS has no UAC/elevation equivalent: interactive terminals simply run as the current
//! user in a native PTY (`openpty` + `setsid` + `TIOCSCTTY`). The session protocol, replay
//! buffer and xterm.js frontend remain identical to the Windows implementation.

use crate::env_win::{build_fresh_project_env, WinEnvMap};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellInfo {
    pub id: String,
    pub label: String,
    pub available: bool,
}

/// Spawn parameters for a new POSIX PTY session (mirrors `conpty_win::ConPtySpawnOptions`).
pub struct ConPtySpawnOptions<'a> {
    pub cwd: &'a Path,
    pub shell: &'a str,
    pub cols: u16,
    pub rows: u16,
    pub extra_paths: &'a [String],
    pub project_env: &'a BTreeMap<String, String>,
}

/// No UAC on macOS: the terminal always runs directly as the current user.
pub fn is_current_process_elevated() -> bool {
    true
}

fn find_shell_bin(id: &str) -> Option<PathBuf> {
    let candidates: &[&str] = match id {
        "zsh" => &["/bin/zsh", "/usr/local/bin/zsh", "/opt/homebrew/bin/zsh"],
        "bash" => &["/bin/bash", "/opt/homebrew/bin/bash", "/usr/local/bin/bash"],
        "fish" => &["/opt/homebrew/bin/fish", "/usr/local/bin/fish", "/usr/bin/fish"],
        "sh" => &["/bin/sh"],
        _ => &[],
    };
    for c in candidates {
        let p = Path::new(c);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

pub fn list_available_shells(_cwd: &Path) -> Vec<ShellInfo> {
    let specs: &[(&str, &str)] = &[
        ("zsh", "Zsh"),
        ("bash", "Bash"),
        ("fish", "Fish"),
        ("sh", "sh"),
    ];
    let mut shells: Vec<ShellInfo> = Vec::new();
    for (id, label) in specs {
        if find_shell_bin(id).is_some() {
            shells.push(ShellInfo {
                id: (*id).to_string(),
                label: (*label).to_string(),
                available: true,
            });
        }
    }
    if shells.is_empty() {
        shells.push(ShellInfo {
            id: "zsh".into(),
            label: "Zsh".into(),
            available: true,
        });
    }
    shells
}

fn build_shell_command(
    shell: &str,
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
) -> Result<(PathBuf, Vec<String>, WinEnvMap), String> {
    let mut env = build_fresh_project_env(extra_paths, project_env, true);
    env.insert("TERM".into(), "xterm-256color".into());
    env.insert("COLORTERM".into(), "truecolor".into());
    env.insert("DEVDECK_TERMINAL".into(), "1".into());
    env.remove("ELECTRON_RUN_AS_NODE");
    env.remove("VSCODE_DEV");
    if env.get("LANG").is_none() {
        env.insert("LANG".into(), "en_US.UTF-8".into());
    }

    let requested = shell.trim().to_ascii_lowercase();
    let shell_id = if requested.is_empty() { "zsh" } else { requested.as_str() };

    let program = match find_shell_bin(shell_id) {
        Some(p) => p,
        None => {
            // Fall back to resolving an arbitrary executable name from the refreshed PATH
            let resolved = crate::env_win::resolve_command(shell, &[], cwd, &env)?;
            resolved.application
        }
    };

    // `-l` starts a login shell so /etc/zprofile & ~/.zprofile (path_helper, Homebrew) are loaded;
    // the PTY makes the shell interactive automatically.
    let args = vec!["-l".to_string()];
    Ok((program, args, env))
}

/// A live POSIX PTY session.
pub struct ConPtySession {
    master_fd: Arc<AtomicI32>,
    pid: u32,
    closed: Arc<AtomicBool>,
    write_lock: Mutex<()>,
}

impl ConPtySession {
    pub fn spawn<FOut, FExit>(
        opts: ConPtySpawnOptions<'_>,
        on_output: FOut,
        on_exit: FExit,
    ) -> Result<Arc<Self>, String>
    where
        FOut: Fn(&[u8]) + Send + 'static,
        FExit: FnOnce(Option<i32>) + Send + 'static,
    {
        let ConPtySpawnOptions {
            cwd,
            shell,
            cols,
            rows,
            extra_paths,
            project_env,
        } = opts;
        if !cwd.is_dir() {
            return Err(format!("项目目录不存在: {}", cwd.display()));
        }

        let (program, args, env) = build_shell_command(shell, cwd, extra_paths, project_env)?;

        let mut master: libc::c_int = -1;
        let mut slave: libc::c_int = -1;
        let mut ws = libc::winsize {
            ws_row: rows.clamp(5, 200),
            ws_col: cols.clamp(20, 400),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            )
        };
        if rc != 0 || master < 0 || slave < 0 {
            return Err(format!(
                "创建 PTY 失败: {}",
                std::io::Error::last_os_error()
            ));
        }

        let mut cmd = Command::new(&program);
        cmd.args(&args);
        cmd.current_dir(cwd);
        cmd.env_clear();
        for (k, v) in env.iter() {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let slave_fd = slave;
        let master_fd_for_child = master;
        unsafe {
            cmd.pre_exec(move || {
                // New session so the shell becomes session leader and its pgid == pid,
                // allowing kill(-pid, ...) to terminate the whole terminal process tree.
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(slave_fd, libc::TIOCSCTTY as libc::c_ulong, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::dup2(slave_fd, 0) == -1
                    || libc::dup2(slave_fd, 1) == -1
                    || libc::dup2(slave_fd, 2) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                if slave_fd > 2 {
                    libc::close(slave_fd);
                }
                if master_fd_for_child > 2 {
                    libc::close(master_fd_for_child);
                }
                Ok(())
            });
        }

        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                unsafe {
                    libc::close(master);
                    libc::close(slave);
                }
                return Err(format!(
                    "启动终端 shell 失败 ({}): {}",
                    program.display(),
                    e
                ));
            }
        };
        unsafe {
            libc::close(slave);
        }

        let pid = child.id();
        let master_fd = Arc::new(AtomicI32::new(master));
        let closed = Arc::new(AtomicBool::new(false));

        // Reader thread: drains PTY master output until EOF / close.
        {
            let master_fd = Arc::clone(&master_fd);
            let closed = Arc::clone(&closed);
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    if closed.load(Ordering::Acquire) {
                        break;
                    }
                    let fd = master_fd.load(Ordering::Acquire);
                    if fd < 0 {
                        break;
                    }
                    let mut pfd = libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let pr = unsafe { libc::poll(&mut pfd, 1, 200) };
                    if pr < 0 {
                        let e = std::io::Error::last_os_error();
                        if e.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    if pr == 0 {
                        continue;
                    }
                    let n = unsafe {
                        libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len())
                    };
                    if n > 0 {
                        on_output(&buf[..n as usize]);
                        continue;
                    }
                    if n < 0 {
                        let e = std::io::Error::last_os_error();
                        if e.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                    }
                    break;
                }
                let fd = master_fd.swap(-1, Ordering::AcqRel);
                if fd >= 0 {
                    unsafe {
                        libc::close(fd);
                    }
                }
            });
        }

        // Waiter thread: reaps the shell and reports exit code, then hangs up lingering children.
        {
            let closed = Arc::clone(&closed);
            let mut child = child;
            std::thread::spawn(move || {
                let code = match child.wait() {
                    Ok(status) => {
                        use std::os::unix::process::ExitStatusExt;
                        status
                            .code()
                            .or_else(|| status.signal().map(|s| 128 + s))
                    }
                    Err(_) => None,
                };
                // Ensure background children still attached to the PTY are terminated.
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGHUP);
                }
                closed.store(true, Ordering::Release);
                on_exit(code);
            });
        }

        Ok(Arc::new(Self {
            master_fd,
            pid,
            closed,
            write_lock: Mutex::new(()),
        }))
    }

    pub fn write(&self, data: &[u8]) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        let _guard = self.write_lock.lock().unwrap();
        let fd = self.master_fd.load(Ordering::Acquire);
        if fd < 0 || self.closed.load(Ordering::Acquire) {
            return Err("终端会话已关闭".into());
        }
        let mut offset = 0usize;
        while offset < data.len() {
            let n = unsafe {
                libc::write(
                    fd,
                    data[offset..].as_ptr() as *const libc::c_void,
                    data.len() - offset,
                )
            };
            if n > 0 {
                offset += n as usize;
                continue;
            }
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                if e.kind() == std::io::ErrorKind::WouldBlock {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                return Err(format!("写入终端失败: {}", e));
            }
            break;
        }
        Ok(())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        let fd = self.master_fd.load(Ordering::Acquire);
        if fd < 0 {
            return Ok(());
        }
        let ws = libc::winsize {
            ws_row: rows.clamp(5, 200),
            ws_col: cols.clamp(20, 400),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &ws as *const libc::winsize) };
        if rc != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                return Ok(());
            }
            return Err(format!("调整终端窗口大小失败: {}", e));
        }
        Ok(())
    }

    pub fn terminate(&self) {
        let pid = self.pid as i32;
        if pid <= 1 {
            return;
        }
        unsafe {
            libc::kill(-pid, libc::SIGHUP);
        }
        // Escalate to SIGKILL if any process in the session ignores SIGHUP.
        let closed = Arc::clone(&self.closed);
        std::thread::spawn(move || {
            for _ in 0..12 {
                std::thread::sleep(Duration::from_millis(50));
                let alive = unsafe { libc::kill(-pid, 0) } == 0
                    || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
                if !alive {
                    return;
                }
            }
            if !closed.load(Ordering::Acquire) {
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
            }
        });
    }
}

impl Drop for ConPtySession {
    fn drop(&mut self) {
        self.terminate();
    }
}
