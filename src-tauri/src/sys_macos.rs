//! Thin macOS (Darwin) system bindings built on libproc / libc.
//!
//! These bindings replace the Windows-only Win32 APIs (Job Object queries,
//! `GetExtendedTcpTable`, `QueryFullProcessImageNameW`, `GetProcessTimes`)
//! with the native macOS equivalents:
//! - `proc_listallpids` / `proc_pidinfo(PROC_PIDTBSDINFO)` for process metadata & PGID membership
//! - `proc_pidinfo(PROC_PIDLISTFDS)` + `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)` for TCP LISTEN sockets
//! - `proc_pidpath` for executable paths
//!
//! Struct offsets below are taken from `<sys/proc_info.h>` (macOS SDK) and verified
//! against `offsetof`/`sizeof` on arm64. They are part of the stable libproc ABI.

#![cfg(unix)]

use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

const PROC_PIDTBSDINFO: i32 = 3;
const PROC_PIDLISTFDS: i32 = 1;
const PROC_PIDFDSOCKETINFO: i32 = 3;
const PROX_FDTYPE_SOCKET: u32 = 2;

const SOCKINFO_TCP: i32 = 2;
const TSI_S_LISTEN: i32 = 1;
const INI_IPV4: u8 = 1;

const SOCKET_FDINFO_SIZE: usize = 792;
const OFF_SOI_FAMILY: usize = 184;
const OFF_SOI_KIND: usize = 256;
const OFF_INSI_LPORT: usize = 268;
const OFF_INSI_VFLAG: usize = 288;
const OFF_INSI_LADDR: usize = 312;
const OFF_TCPSI_STATE: usize = 344;

const BSDINFO_SIZE: usize = 136;
const OFF_PBI_PID: usize = 12;
const OFF_PBI_PPID: usize = 16;
const OFF_PBI_COMM: usize = 48;
const OFF_PBI_PGID: usize = 100;
const OFF_PBI_START_SEC: usize = 120;
const OFF_PBI_START_USEC: usize = 128;

extern "C" {
    fn proc_listallpids(buffer: *mut libc::c_void, buffersize: libc::c_int) -> libc::c_int;
    fn proc_pidinfo(
        pid: libc::c_int,
        flavor: libc::c_int,
        arg: u64,
        buffer: *mut libc::c_void,
        buffersize: libc::c_int,
    ) -> libc::c_int;
    fn proc_pidfdinfo(
        pid: libc::c_int,
        fd: libc::c_int,
        flavor: libc::c_int,
        buffer: *mut libc::c_void,
        buffersize: libc::c_int,
    ) -> libc::c_int;
    fn proc_pidpath(pid: libc::c_int, buffer: *mut libc::c_void, buffersize: u32) -> libc::c_int;
}

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64(buf: &[u8], off: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&buf[off..off + 8]);
    u64::from_ne_bytes(b)
}

fn read_cstr(buf: &[u8], off: usize, max: usize) -> String {
    let slice = &buf[off..(off + max).min(buf.len())];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).to_string()
}

/// Process metadata mirroring `struct proc_bsdinfo`.
#[derive(Debug, Clone, Default)]
pub struct BsdInfo {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub comm: String,
    /// Process start time in microseconds since the Unix epoch (0 if unavailable).
    pub start_time_us: u64,
}

pub fn bsd_info(pid: u32) -> Option<BsdInfo> {
    if pid == 0 {
        return None;
    }
    let mut buf = [0u8; BSDINFO_SIZE];
    let ret = unsafe {
        proc_pidinfo(
            pid as libc::c_int,
            PROC_PIDTBSDINFO,
            0,
            buf.as_mut_ptr() as *mut libc::c_void,
            BSDINFO_SIZE as libc::c_int,
        )
    };
    if ret <= 0 {
        return None;
    }
    Some(BsdInfo {
        pid: read_u32(&buf, OFF_PBI_PID),
        ppid: read_u32(&buf, OFF_PBI_PPID),
        pgid: read_u32(&buf, OFF_PBI_PGID),
        comm: read_cstr(&buf, OFF_PBI_COMM, 16),
        start_time_us: read_u64(&buf, OFF_PBI_START_SEC)
            .wrapping_mul(1_000_000)
            .wrapping_add(read_u64(&buf, OFF_PBI_START_USEC)),
    })
}

/// Enumerate every PID visible to the current user via `proc_listallpids`.
pub fn all_pids() -> Vec<u32> {
    // Upper bound estimate: 4096 PIDs is plenty; retry with a larger buffer if needed.
    let mut cap: usize = 4096;
    for _ in 0..4 {
        let mut buf: Vec<u32> = vec![0; cap];
        let bytes = (cap * std::mem::size_of::<u32>()) as libc::c_int;
        let ret = unsafe {
            proc_listallpids(buf.as_mut_ptr() as *mut libc::c_void, bytes)
        };
        if ret <= 0 {
            return Vec::new();
        }
        let count = ret as usize;
        let max_entries = bytes as usize / std::mem::size_of::<u32>();
        if count < max_entries {
            buf.truncate(count);
            buf.retain(|&p| p != 0);
            return buf;
        }
        cap *= 2;
    }
    Vec::new()
}

/// All PIDs currently belonging to process group `pgid`.
pub fn pids_in_group(pgid: u32) -> Vec<u32> {
    if pgid == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for pid in all_pids() {
        if let Some(info) = bsd_info(pid) {
            if info.pgid == pgid && info.pid != 0 {
                out.push(info.pid);
            }
        }
    }
    out
}

/// Process start timestamp (microseconds since epoch) used as anti-PID-reuse token.
pub fn process_start_time_us(pid: u32) -> u64 {
    bsd_info(pid).map(|i| i.start_time_us).unwrap_or(0)
}

/// Full executable path for `pid` via `proc_pidpath` (empty string on failure).
pub fn process_path(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let ret = unsafe {
        proc_pidpath(
            pid as libc::c_int,
            buf.as_mut_ptr() as *mut libc::c_void,
            buf.len() as u32,
        )
    };
    if ret <= 0 {
        return String::new();
    }
    let cstr = unsafe { CStr::from_ptr(buf.as_ptr() as *const libc::c_char) };
    cstr.to_string_lossy().to_string()
}

/// A raw TCP LISTEN socket discovered via libproc.
#[derive(Debug, Clone)]
pub struct RawTcpSocket {
    pub port: u16,
    pub addr: IpAddr,
    pub pid: u32,
}

/// Fast native TCP LISTEN scan (`proc_pidinfo` + `proc_pidfdinfo`) for all processes.
/// Returns `None` if the kernel calls fail (caller may fall back to `lsof`).
pub fn list_tcp_listeners() -> Option<Vec<RawTcpSocket>> {
    let pids = all_pids();
    if pids.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    let fd_size = std::mem::size_of::<FdInfo>() as libc::c_int;

    for pid in pids {
        // First query the fd table size for this pid
        let mut fds: Vec<FdInfo> = vec![FdInfo::default(); 256];
        let mut ret = unsafe {
            proc_pidinfo(
                pid as libc::c_int,
                PROC_PIDLISTFDS,
                0,
                fds.as_mut_ptr() as *mut libc::c_void,
                (fds.len() * std::mem::size_of::<FdInfo>()) as libc::c_int,
            )
        };
        if ret <= 0 {
            continue;
        }
        let mut count = (ret as usize) / fd_size as usize;
        if count >= fds.len() {
            // fd table may be larger than buffer; grow once and retry
            fds = vec![FdInfo::default(); 1024];
            ret = unsafe {
                proc_pidinfo(
                    pid as libc::c_int,
                    PROC_PIDLISTFDS,
                    0,
                    fds.as_mut_ptr() as *mut libc::c_void,
                    (fds.len() * std::mem::size_of::<FdInfo>()) as libc::c_int,
                )
            };
            if ret <= 0 {
                continue;
            }
            count = (ret as usize) / fd_size as usize;
        }

        for fd in fds.iter().take(count) {
            if fd.proc_fdtype != PROX_FDTYPE_SOCKET {
                continue;
            }
            let mut sock = [0u8; SOCKET_FDINFO_SIZE];
            let r = unsafe {
                proc_pidfdinfo(
                    pid as libc::c_int,
                    fd.proc_fd,
                    PROC_PIDFDSOCKETINFO,
                    sock.as_mut_ptr() as *mut libc::c_void,
                    SOCKET_FDINFO_SIZE as libc::c_int,
                )
            };
            if r as usize != SOCKET_FDINFO_SIZE {
                continue;
            }
            let family = read_u32(&sock, OFF_SOI_FAMILY) as i32;
            let kind = read_u32(&sock, OFF_SOI_KIND) as i32;
            if kind != SOCKINFO_TCP || (family != libc::AF_INET && family != libc::AF_INET6) {
                continue;
            }
            let state = read_u32(&sock, OFF_TCPSI_STATE) as i32;
            if state != TSI_S_LISTEN {
                continue;
            }
            let lport_raw = read_u32(&sock, OFF_INSI_LPORT) as u16;
            let port = u16::from_be(lport_raw);
            if port == 0 {
                continue;
            }
            let vflag = sock[OFF_INSI_VFLAG];
            let addr = if vflag == INI_IPV4 || family == libc::AF_INET {
                let a = &sock[OFF_INSI_LADDR + 12..OFF_INSI_LADDR + 16];
                IpAddr::V4(Ipv4Addr::new(a[0], a[1], a[2], a[3]))
            } else {
                let mut octets = [0u8; 16];
                octets.copy_from_slice(&sock[OFF_INSI_LADDR..OFF_INSI_LADDR + 16]);
                IpAddr::V6(Ipv6Addr::from(octets))
            };
            out.push(RawTcpSocket { port, addr, pid });
        }
    }
    Some(out)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FdInfo {
    proc_fd: i32,
    proc_fdtype: u32,
}

/// Return the list of TCP LISTEN sockets via `/usr/sbin/lsof` (fallback path).
pub fn list_tcp_listeners_via_lsof() -> Vec<RawTcpSocket> {
    use std::process::Command;
    let lsof = if std::path::Path::new("/usr/sbin/lsof").exists() {
        "/usr/sbin/lsof"
    } else {
        "lsof"
    };
    let output = match Command::new(lsof)
        .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpcn"])
        .output()
    {
        Ok(o) => o,
        Err(_) => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut out = Vec::new();
    let mut cur_pid: u32 = 0;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix('p') {
            cur_pid = rest.trim().parse::<u32>().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix('n') {
            if cur_pid == 0 {
                continue;
            }
            let Some((addr_part, port_part)) = rest.rsplit_once(':') else {
                continue;
            };
            let Ok(port) = port_part.parse::<u16>() else {
                continue;
            };
            let addr = parse_lsof_addr(addr_part);
            out.push(RawTcpSocket {
                port,
                addr,
                pid: cur_pid,
            });
        }
    }
    out
}

fn parse_lsof_addr(raw: &str) -> IpAddr {
    let s = raw.trim();
    if s == "*" || s.is_empty() {
        return IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    }
    if let Some(inner) = s.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        return inner
            .parse::<Ipv6Addr>()
            .map(IpAddr::V6)
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    }
    s.parse::<IpAddr>()
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
}
