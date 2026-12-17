use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PortBinding {
    pub port: u16,
    pub bind_addr: String,
    pub ip_version: String, // "IPv4" | "IPv6"
    pub pid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortInfo {
    pub port: u16,
    pub bind_addr: String,
    pub ip_version: String,
    pub pid: u32,
    pub create_time: u64,
    pub process_name: String,
    pub process_path: String,
    /// "managed" | "docker_wsl" | "system" | "user"
    pub category: String,
    pub is_dev_port: bool,
    pub can_kill: bool,
    pub protection_reason: Option<String>,
    pub managed_project_id: Option<String>,
    pub managed_project_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortConflict {
    /// "process" | "winnat_reserved"
    pub kind: String,
    pub port: u16,
    pub pid: Option<u32>,
    pub create_time: Option<u64>,
    pub process_name: Option<String>,
    pub process_path: Option<String>,
    pub category: String,
    pub can_kill: bool,
    pub managed_project_id: Option<String>,
    pub managed_project_name: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct RawTcpListener {
    pub port: u16,
    pub addr: IpAddr,
    pub pid: u32,
}

#[derive(Debug, Clone)]
pub struct ProcessMeta {
    pub name: String,
    pub path: String,
    pub create_time: u64,
}

#[derive(Debug, Clone)]
pub struct ManagedProjectOwnership {
    pub project_id: String,
    pub project_name: String,
}

#[cfg(windows)]
const DOCKER_WSL_HOSTS: &[&str] = &[
    "com.docker.backend.exe",
    "wslrelay.exe",
    "vpnkit.exe",
    "vmwp.exe",
    "vmmem",
    "vmmemwsl",
    "dockerd.exe",
    "docker-proxy.exe",
];

#[cfg(unix)]
const DOCKER_WSL_HOSTS: &[&str] = &[
    "com.docker.backend",
    "com.docker.vpnkit",
    "vpnkit",
    "docker",
    "dockerd",
    "docker-proxy",
    "qemu-system-aarch64",
    "qemu-system-x86_64",
];

#[cfg(windows)]
const SYSTEM_PROTECTED_PROCS: &[&str] = &[
    "system",
    "system idle process",
    "svchost.exe",
    "lsass.exe",
    "services.exe",
    "wininit.exe",
    "csrss.exe",
    "smss.exe",
    "spoolsv.exe",
    "searchindexer.exe",
    "msdtc.exe",
    "winlogon.exe",
    "dwm.exe",
];

#[cfg(unix)]
const SYSTEM_PROTECTED_PROCS: &[&str] = &[
    "launchd",
    "kernel_task",
    "windowserver",
    "loginwindow",
    "syslogd",
    "opendirectoryd",
    "configd",
    "powerd",
    "mds",
    "mds_stores",
    "notifyd",
    "diskarbitrationd",
    "watchdogd",
];

pub fn is_docker_wsl_host(process_name: &str) -> bool {
    let lower = process_name.to_ascii_lowercase();
    DOCKER_WSL_HOSTS.iter().any(|&h| h == lower)
}

pub fn is_system_protected_process(pid: u32, process_name: &str) -> bool {
    #[cfg(windows)]
    if pid == 0 || pid == 4 {
        return true;
    }
    #[cfg(unix)]
    if pid <= 1 {
        return true;
    }
    let lower = process_name.to_ascii_lowercase();
    SYSTEM_PROTECTED_PROCS.iter().any(|&s| s == lower)
}

pub fn is_common_dev_port(port: u16, configured_expected_ports: &HashSet<u16>) -> bool {
    if configured_expected_ports.contains(&port) {
        return true;
    }
    matches!(
        port,
        80 | 443
            | 1080
            | 1420..=1435
            | 2375..=2376
            | 3000..=9999
            | 11211
            | 14270
            | 15672
            | 27017
    )
}

/// Primary business port election (DESIGN.md 3.1):
/// 1. Exact match with `expected_port`
/// 2. Exact match with `log_url_port`
/// 3. First listening port excluding debug ports (9229, 5005) and dynamic ephemeral ports (49152..=65535)
/// 4. Fallback to first binding
pub fn elect_primary_port(
    bindings: &[PortBinding],
    expected_port: Option<u16>,
    log_url_port: Option<u16>,
) -> Option<u16> {
    if bindings.is_empty() {
        return None;
    }

    if let Some(exp) = expected_port {
        if bindings.iter().any(|b| b.port == exp) {
            return Some(exp);
        }
    }

    if let Some(log_p) = log_url_port {
        if bindings.iter().any(|b| b.port == log_p) {
            return Some(log_p);
        }
    }

    if let Some(b) = bindings
        .iter()
        .find(|b| b.port != 9229 && b.port != 5005 && b.port < 49152)
    {
        return Some(b.port);
    }

    bindings.first().map(|b| b.port)
}

/// Rewrite wildcard bind addresses (`0.0.0.0`, `[::]`) into `localhost` for safe local browser navigation.
pub fn rewrite_local_access_url(raw_url: &str) -> String {
    raw_url
        .replace("://0.0.0.0", "://localhost")
        .replace("://[::]", "://localhost")
        .replace("://[0:0:0:0:0:0:0:0]", "://localhost")
}

/// Inspect dual-stack IPv4 & IPv6 TCP `LISTEN` table via Win32 `GetExtendedTcpTable`
/// with `TCP_TABLE_OWNER_PID_LISTENER` (~1–3ms, zero external process spawn).
#[cfg(windows)]
pub fn scan_raw_tcp_listeners() -> Vec<RawTcpListener> {
    use std::ffi::c_void;
    use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};

    let mut out = Vec::new();

    // IPv4 LISTEN table
    unsafe {
        let mut size: u32 = 0;
        let _ = GetExtendedTcpTable(
            None,
            &mut size,
            false,
            AF_INET.0 as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        );
        if size > 0 {
            let mut buf = vec![0u8; size as usize + 1024];
            let mut buf_size = buf.len() as u32;
            let mut status = GetExtendedTcpTable(
                Some(buf.as_mut_ptr() as *mut c_void),
                &mut buf_size,
                false,
                AF_INET.0 as u32,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            );
            if status == ERROR_INSUFFICIENT_BUFFER.0 {
                buf.resize(buf_size as usize + 1024, 0);
                buf_size = buf.len() as u32;
                status = GetExtendedTcpTable(
                    Some(buf.as_mut_ptr() as *mut c_void),
                    &mut buf_size,
                    false,
                    AF_INET.0 as u32,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                );
            }
            if status == NO_ERROR.0 && buf.len() >= std::mem::size_of::<MIB_TCPTABLE_OWNER_PID>() {
                let table = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
                let count = table.dwNumEntries as usize;
                let rows_ptr = table.table.as_ptr();
                let max_rows = (buf.len() - 4) / std::mem::size_of::<MIB_TCPROW_OWNER_PID>();
                for i in 0..count.min(max_rows) {
                    let row = &*rows_ptr.add(i);
                    let port = u16::from_be(row.dwLocalPort as u16);
                    let addr = IpAddr::V4(Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()));
                    out.push(RawTcpListener {
                        port,
                        addr,
                        pid: row.dwOwningPid,
                    });
                }
            }
        }
    }

    // IPv6 LISTEN table
    unsafe {
        let mut size: u32 = 0;
        let _ = GetExtendedTcpTable(
            None,
            &mut size,
            false,
            AF_INET6.0 as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        );
        if size > 0 {
            let mut buf = vec![0u8; size as usize + 1024];
            let mut buf_size = buf.len() as u32;
            let mut status = GetExtendedTcpTable(
                Some(buf.as_mut_ptr() as *mut c_void),
                &mut buf_size,
                false,
                AF_INET6.0 as u32,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            );
            if status == ERROR_INSUFFICIENT_BUFFER.0 {
                buf.resize(buf_size as usize + 1024, 0);
                buf_size = buf.len() as u32;
                status = GetExtendedTcpTable(
                    Some(buf.as_mut_ptr() as *mut c_void),
                    &mut buf_size,
                    false,
                    AF_INET6.0 as u32,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                );
            }
            if status == NO_ERROR.0 && buf.len() >= std::mem::size_of::<MIB_TCP6TABLE_OWNER_PID>() {
                let table = &*(buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID);
                let count = table.dwNumEntries as usize;
                let rows_ptr = table.table.as_ptr();
                let max_rows = (buf.len() - 4) / std::mem::size_of::<MIB_TCP6ROW_OWNER_PID>();
                for i in 0..count.min(max_rows) {
                    let row = &*rows_ptr.add(i);
                    let port = u16::from_be(row.dwLocalPort as u16);
                    let addr = IpAddr::V6(Ipv6Addr::from(row.ucLocalAddr));
                    out.push(RawTcpListener {
                        port,
                        addr,
                        pid: row.dwOwningPid,
                    });
                }
            }
        }
    }

    out
}

/// macOS native TCP LISTEN scan via libproc (fast path), with `lsof` as a fallback.
#[cfg(unix)]
pub fn scan_raw_tcp_listeners() -> Vec<RawTcpListener> {
    let native = match crate::sys_macos::list_tcp_listeners() {
        Some(list) => list,
        None => crate::sys_macos::list_tcp_listeners_via_lsof(),
    };
    native
        .into_iter()
        .map(|s| RawTcpListener {
            port: s.port,
            addr: s.addr,
            pid: s.pid,
        })
        .collect()
}

/// Query executable name, full path, and creation FILETIME using low-privilege `PROCESS_QUERY_LIMITED_INFORMATION`.
#[cfg(windows)]
pub fn query_process_meta(pid: u32) -> ProcessMeta {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return ProcessMeta {
            name: "System Idle Process".into(),
            path: String::new(),
            create_time: 0,
        };
    }
    if pid == 4 {
        return ProcessMeta {
            name: "System".into(),
            path: String::new(),
            create_time: 0,
        };
    }

    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return ProcessMeta {
                name: format!("PID {}", pid),
                path: String::new(),
                create_time: 0,
            };
        };

        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let path = if QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
        {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        };

        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let create_time =
            if GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user).is_ok() {
                ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64)
            } else {
                0
            };

        let _ = CloseHandle(handle);

        let name = if !path.is_empty() {
            std::path::Path::new(&path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
                .to_string()
        } else {
            format!("PID {}", pid)
        };

        ProcessMeta {
            name,
            path,
            create_time,
        }
    }
}

/// macOS process metadata via `proc_pidpath` + `proc_pidinfo(PROC_PIDTBSDINFO)`.
#[cfg(unix)]
pub fn query_process_meta(pid: u32) -> ProcessMeta {
    if pid == 0 {
        return ProcessMeta {
            name: "kernel_task".into(),
            path: String::new(),
            create_time: 0,
        };
    }
    let path = crate::sys_macos::process_path(pid);
    let create_time = crate::sys_macos::process_start_time_us(pid);
    let name = if !path.is_empty() {
        std::path::Path::new(&path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string()
    } else {
        crate::sys_macos::bsd_info(pid)
            .map(|i| i.comm)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("PID {}", pid))
    };
    ProcessMeta {
        name,
        path,
        create_time,
    }
}

/// Build enriched listening port list with managed-project ownership and triple kill protection metadata.
pub fn list_listening_ports(
    only_dev: bool,
    managed_pid_map: &HashMap<u32, ManagedProjectOwnership>,
    configured_expected_ports: &HashSet<u16>,
) -> Vec<PortInfo> {
    let raw = scan_raw_tcp_listeners();
    let mut meta_cache: HashMap<u32, ProcessMeta> = HashMap::new();
    let mut seen: HashSet<(u16, String, u32)> = HashSet::new();
    let mut items: Vec<PortInfo> = Vec::with_capacity(raw.len());

    for entry in raw {
        let addr_str = entry.addr.to_string();
        if !seen.insert((entry.port, addr_str.clone(), entry.pid)) {
            continue;
        }

        let managed = managed_pid_map.get(&entry.pid);
        let is_dev_port =
            managed.is_some() || is_common_dev_port(entry.port, configured_expected_ports);

        if only_dev && !is_dev_port {
            continue;
        }

        let meta = meta_cache
            .entry(entry.pid)
            .or_insert_with(|| query_process_meta(entry.pid))
            .clone();

        let (category, can_kill, protection_reason) = if let Some(owner) = managed {
            (
                "managed".to_string(),
                false,
                Some(format!(
                    "属于工作台受管项目「{}」，请使用优雅停止而非强杀叶子进程",
                    owner.project_name
                )),
            )
        } else if is_docker_wsl_host(&meta.name) {
            (
                "docker_wsl".to_string(),
                false,
                Some("Docker / WSL2 宿主转发进程，禁止直接强杀（请停止对应容器或 WSL 服务）".into()),
            )
        } else if is_system_protected_process(entry.pid, &meta.name) {
            (
                "system".to_string(),
                false,
                Some("系统核心服务进程，受保护禁止强杀".into()),
            )
        } else {
            ("user".to_string(), true, None)
        };

        items.push(PortInfo {
            port: entry.port,
            bind_addr: addr_str,
            ip_version: match entry.addr {
                IpAddr::V4(_) => "IPv4".into(),
                IpAddr::V6(_) => "IPv6".into(),
            },
            pid: entry.pid,
            create_time: meta.create_time,
            process_name: meta.name,
            process_path: meta.path,
            category,
            is_dev_port,
            can_kill,
            protection_reason,
            managed_project_id: managed.map(|m| m.project_id.clone()),
            managed_project_name: managed.map(|m| m.project_name.clone()),
        });
    }

    // Sort: managed first -> dev ports ascending -> others ascending
    items.sort_by(|a, b| {
        let rank = |p: &PortInfo| -> u8 {
            if p.category == "managed" {
                0
            } else if p.is_dev_port {
                1
            } else {
                2
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.port.cmp(&b.port))
            .then_with(|| a.ip_version.cmp(&b.ip_version))
    });

    items
}

/// Fast (<2ms) dual-stack pre-start conflict check + WinNAT/Hyper-V excluded range detection (WSAEACCES 10013).
pub fn precheck_port_conflict(
    port: u16,
    managed_pid_map: &HashMap<u32, ManagedProjectOwnership>,
) -> Option<PortConflict> {
    let listeners = scan_raw_tcp_listeners();
    if let Some(hit) = listeners.into_iter().find(|r| r.port == port) {
        let meta = query_process_meta(hit.pid);
        let managed = managed_pid_map.get(&hit.pid);

        let (category, can_kill, message) = if let Some(owner) = managed {
            (
                "managed".to_string(),
                false,
                format!(
                    "端口 {} 已被工作台受管项目「{}」(PID: {}) 占用，建议先优雅停止该项目或忽略顺延",
                    port, owner.project_name, hit.pid
                ),
            )
        } else if is_docker_wsl_host(&meta.name) {
            (
                "docker_wsl".to_string(),
                false,
                format!(
                    "端口 {} 被 Docker / WSL 宿主转发进程 {} (PID: {}) 占用，请停止对应容器或选择忽略顺延",
                    port, meta.name, hit.pid
                ),
            )
        } else if is_system_protected_process(hit.pid, &meta.name) {
            (
                "system".to_string(),
                false,
                format!(
                    "端口 {} 被系统核心进程 {} (PID: {}) 占用，禁止强杀",
                    port, meta.name, hit.pid
                ),
            )
        } else {
            (
                "user".to_string(),
                true,
                format!(
                    "端口 {} 被 {} (PID: {}) 占用",
                    port, meta.name, hit.pid
                ),
            )
        };

        return Some(PortConflict {
            kind: "process".into(),
            port,
            pid: Some(hit.pid),
            create_time: Some(meta.create_time),
            process_name: Some(meta.name),
            process_path: Some(meta.path),
            category,
            can_kill,
            managed_project_id: managed.map(|m| m.project_id.clone()),
            managed_project_name: managed.map(|m| m.project_name.clone()),
            message,
        });
    }

    // No TCP listener found — probe ephemeral bind on 127.0.0.1 & [::1] to catch WinNAT / Hyper-V
    // excluded port ranges (`WSAEACCES = 10013`) in <0.5ms.
    #[cfg(windows)]
    for addr in [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ] {
        match TcpListener::bind(addr) {
            Ok(listener) => {
                drop(listener);
            }
            Err(err) => {
                let raw_code = err.raw_os_error();
                if raw_code == Some(10013) || err.kind() == std::io::ErrorKind::PermissionDenied {
                    return Some(PortConflict {
                        kind: "winnat_reserved".into(),
                        port,
                        pid: None,
                        create_time: None,
                        process_name: None,
                        process_path: None,
                        category: "winnat".into(),
                        can_kill: false,
                        managed_project_id: None,
                        managed_project_name: None,
                        message: format!(
                            "端口 {} 已被 Windows Hyper-V / WSL2 / WinNAT 系统保留（OS error 10013），请更换端口或以管理员身份重启 winnat 服务（net stop winnat && net start winnat）",
                            port
                        ),
                    });
                }
            }
        }
    }

    // macOS: privileged ports (<1024) require root; report a non-killable reservation conflict.
    #[cfg(unix)]
    if port < 1024 {
        for addr in [
            SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
        ] {
            match TcpListener::bind(addr) {
                Ok(listener) => {
                    drop(listener);
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                    return Some(PortConflict {
                        kind: "winnat_reserved".into(),
                        port,
                        pid: None,
                        create_time: None,
                        process_name: None,
                        process_path: None,
                        category: "system".into(),
                        can_kill: false,
                        managed_project_id: None,
                        managed_project_name: None,
                        message: format!(
                            "端口 {} 属于 macOS 特权端口（<1024），普通用户无权监听，请改用 1024 以上端口",
                            port
                        ),
                    });
                }
                Err(_) => {}
            }
        }
    }

    None
}

/// Safe external process termination with triple guardrails:
/// 1. Reject Docker / WSL host relays & system core processes
/// 2. Reject DevDeck managed project PIDs (must stop project gracefully)
/// 3. Verify `GetProcessTimes` creation timestamp before `TerminateProcess` (anti PID-reuse TOCTOU)
#[cfg(windows)]
pub fn kill_process_safe(
    pid: u32,
    expected_create_time: u64,
    managed_pid_map: &HashMap<u32, ManagedProjectOwnership>,
) -> Result<(), String> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, FILETIME, GetLastError};
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, GetProcessTimes, OpenProcess, TerminateProcess, WaitForSingleObject,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };

    if pid == 0 || pid == 4 {
        return Err("禁止终止 Windows 核心系统进程".into());
    }
    if pid == unsafe { GetCurrentProcessId() } {
        return Err("禁止终止 DevDeck 自身进程".into());
    }

    if let Some(owner) = managed_pid_map.get(&pid) {
        return Err(format!(
            "PID {} 归属于工作台受管项目「{}」，请直接在工作台优雅停止该项目",
            pid, owner.project_name
        ));
    }

    let meta = query_process_meta(pid);
    if is_docker_wsl_host(&meta.name) {
        return Err(format!(
            "进程 {} (PID: {}) 为 Docker / WSL2 宿主转发进程，已拦截强杀以防破坏容器网络，请停止对应容器",
            meta.name, pid
        ));
    }
    if is_system_protected_process(pid, &meta.name) {
        return Err(format!(
            "进程 {} (PID: {}) 为受保护系统核心进程，禁止强杀",
            meta.name, pid
        ));
    }

    unsafe {
        // Verify creation time before requesting terminate
        let query_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(|_| {
            let code = GetLastError().0;
            if code == ERROR_ACCESS_DENIED.0 {
                format!(
                    "权限不足（ERROR_ACCESS_DENIED）：无法访问进程 {} (PID: {})，该进程可能是 Windows 系统服务或管理员进程",
                    meta.name, pid
                )
            } else {
                format!("进程 PID {} 已退出或不存在（错误码 {}）", pid, code)
            }
        })?;

        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let times_ok =
            GetProcessTimes(query_handle, &mut creation, &mut exit, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(query_handle);

        if times_ok && expected_create_time != 0 {
            let actual = ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64);
            if actual != expected_create_time {
                return Err(format!(
                    "PID {} 的进程创建时间不匹配（PID 已被新进程复用），已自动取消强杀防止误杀",
                    pid
                ));
            }
        }

        let term_handle =
            OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                .map_err(|_| {
                    let code = GetLastError().0;
                    if code == ERROR_ACCESS_DENIED.0 {
                        format!(
                            "权限不足（ERROR_ACCESS_DENIED / 5）：无法终止 {} (PID: {})。该进程可能运行为 Windows 系统服务（如 mysqld）或管理员权限，请在服务管理器停止或以管理员身份运行 DevDeck",
                            meta.name, pid
                        )
                    } else {
                        format!("打开目标进程 {} (PID: {}) 失败（错误码 {}）", meta.name, pid, code)
                    }
                })?;

        // Final TOCTOU creation-time re-check on the exact termination handle
        let mut c2 = FILETIME::default();
        let mut e2 = FILETIME::default();
        let mut k2 = FILETIME::default();
        let mut u2 = FILETIME::default();
        if expected_create_time != 0
            && GetProcessTimes(term_handle, &mut c2, &mut e2, &mut k2, &mut u2).is_ok()
        {
            let actual2 = ((c2.dwHighDateTime as u64) << 32) | (c2.dwLowDateTime as u64);
            if actual2 != expected_create_time {
                let _ = CloseHandle(term_handle);
                return Err(format!(
                    "PID {} 在终止瞬间发生复用，已拦截终止操作",
                    pid
                ));
            }
        }

        let term_res = TerminateProcess(term_handle, 1);
        if term_res.is_ok() {
            let _ = WaitForSingleObject(term_handle, 3000);
        }
        let _ = CloseHandle(term_handle);

        term_res.map_err(|e| format!("终止进程 {} (PID: {}) 失败: {}", meta.name, pid, e))
    }
}

/// Safe external process termination on macOS with the same triple guardrails:
/// 1. Reject Docker host relays & protected system processes
/// 2. Reject DevDeck managed project PIDs (must stop project gracefully)
/// 3. Verify process start timestamp before signalling (anti PID-reuse TOCTOU)
/// Sends `SIGTERM`, waits up to 3s, then escalates to `SIGKILL`.
#[cfg(unix)]
pub fn kill_process_safe(
    pid: u32,
    expected_create_time: u64,
    managed_pid_map: &HashMap<u32, ManagedProjectOwnership>,
) -> Result<(), String> {
    use std::time::{Duration, Instant};

    if pid <= 1 {
        return Err("禁止终止系统核心进程".into());
    }
    if pid == std::process::id() {
        return Err("禁止终止 DevDeck 自身进程".into());
    }
    if let Some(owner) = managed_pid_map.get(&pid) {
        return Err(format!(
            "PID {} 归属于工作台受管项目「{}」，请直接在工作台优雅停止该项目",
            pid, owner.project_name
        ));
    }

    let meta = query_process_meta(pid);
    if is_docker_wsl_host(&meta.name) {
        return Err(format!(
            "进程 {} (PID: {}) 为 Docker 宿主转发进程，已拦截强杀以防破坏容器网络，请停止对应容器",
            meta.name, pid
        ));
    }
    if is_system_protected_process(pid, &meta.name) {
        return Err(format!(
            "进程 {} (PID: {}) 为受保护系统核心进程，禁止强杀",
            meta.name, pid
        ));
    }
    if meta.path.is_empty() && meta.create_time == 0 {
        return Err(format!("进程 PID {} 已退出或不存在", pid));
    }
    if expected_create_time != 0
        && meta.create_time != 0
        && meta.create_time != expected_create_time
    {
        return Err(format!(
            "PID {} 的进程创建时间不匹配（PID 已被新进程复用），已自动取消强杀防止误杀",
            pid
        ));
    }

    let term_res = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    if term_res != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EPERM) {
            return Err(format!(
                "权限不足：无法终止 {} (PID: {})。该进程可能由其他用户或系统以更高权限运行",
                meta.name, pid
            ));
        }
        return Err(format!("终止进程 {} (PID: {}) 失败: {}", meta.name, pid, err));
    }

    let deadline = Instant::now() + Duration::from_millis(3000);
    while Instant::now() < deadline {
        let alive = unsafe { libc::kill(pid as i32, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        if !alive {
            return Ok(());
        }
        if expected_create_time != 0 {
            let now = crate::sys_macos::process_start_time_us(pid);
            if now != 0 && now != expected_create_time {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }

    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
    std::thread::sleep(Duration::from_millis(150));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dual_stack_tcp_listener_scan_detects_real_ephemeral_ports() {
        // Bind a real IPv4 listener and verify GetExtendedTcpTable detects it with our PID
        let v4 = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let v4_port = v4.local_addr().unwrap().port();
        let v6 = TcpListener::bind(("::1", 0)).ok();
        let v6_port = v6.as_ref().map(|l| l.local_addr().unwrap().port());

        let my_pid = std::process::id();
        let listeners = scan_raw_tcp_listeners();

        assert!(
            listeners
                .iter()
                .any(|l| l.port == v4_port && l.pid == my_pid && l.addr.is_ipv4()),
            "Dual-stack scan must detect IPv4 listener on port {} owned by pid {}",
            v4_port,
            my_pid
        );

        if let Some(p6) = v6_port {
            assert!(
                listeners
                    .iter()
                    .any(|l| l.port == p6 && l.pid == my_pid && l.addr.is_ipv6()),
                "Dual-stack scan must detect IPv6 listener on port {} owned by pid {}",
                p6,
                my_pid
            );
        }

        drop(v4);
        drop(v6);
    }

    #[test]
    fn test_primary_port_election_priority() {
        let bindings = vec![
            PortBinding {
                port: 54321,
                bind_addr: "127.0.0.1".into(),
                ip_version: "IPv4".into(),
                pid: 100,
            },
            PortBinding {
                port: 9229,
                bind_addr: "127.0.0.1".into(),
                ip_version: "IPv4".into(),
                pid: 100,
            },
            PortBinding {
                port: 5005,
                bind_addr: "127.0.0.1".into(),
                ip_version: "IPv4".into(),
                pid: 100,
            },
            PortBinding {
                port: 5174,
                bind_addr: "0.0.0.0".into(),
                ip_version: "IPv4".into(),
                pid: 100,
            },
            PortBinding {
                port: 8080,
                bind_addr: "0.0.0.0".into(),
                ip_version: "IPv4".into(),
                pid: 100,
            },
        ];

        // 1. expectedPort exact hit wins
        assert_eq!(elect_primary_port(&bindings, Some(8080), Some(5174)), Some(8080));
        // 2. logUrlPort wins when expectedPort shifted
        assert_eq!(elect_primary_port(&bindings, Some(5173), Some(5174)), Some(5174));
        // 3. Otherwise skips ephemeral (>=49152) and debug ports (9229, 5005)
        assert_eq!(elect_primary_port(&bindings, None, None), Some(5174));
    }

    #[test]
    fn test_protection_classification_and_url_rewrite() {
        #[cfg(windows)]
        {
            assert!(is_docker_wsl_host("com.docker.backend.exe"));
            assert!(is_docker_wsl_host("wslrelay.exe"));
            assert!(is_docker_wsl_host("vpnkit.exe"));
            assert!(is_docker_wsl_host("vmwp.exe"));
            assert!(!is_docker_wsl_host("node.exe"));
        }
        #[cfg(unix)]
        {
            assert!(is_docker_wsl_host("com.docker.backend"));
            assert!(is_docker_wsl_host("com.docker.vpnkit"));
            assert!(is_docker_wsl_host("vpnkit"));
            assert!(is_docker_wsl_host("docker-proxy"));
            assert!(!is_docker_wsl_host("node"));
        }

        assert_eq!(
            rewrite_local_access_url("http://0.0.0.0:5173/app"),
            "http://localhost:5173/app"
        );
        assert_eq!(
            rewrite_local_access_url("http://[::]:8080/"),
            "http://localhost:8080/"
        );
    }
}
