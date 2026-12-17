use crate::env_win::{ResolvedCommand, WinEnvMap};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::oneshot;

/// Must be called on the VERY FIRST LINE of `main.rs` before single-instance / Tauri init.
/// Handles `DevDeck.exe --internal-ctrl-c <pid> <create_time>` to safely deliver `CTRL_C_EVENT`
/// to an isolated console process without contaminating GUI console state or hitting reused PIDs.
#[cfg(windows)]
pub fn run_internal_ctrl_c_if_requested() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 4 && args[1] == "--internal-ctrl-c" {
        let Ok(pid) = args[2].parse::<u32>() else {
            return Some(2);
        };
        let Ok(expected_create_time) = args[3].parse::<u64>() else {
            return Some(2);
        };
        return Some(execute_internal_ctrl_c(pid, expected_create_time));
    }
    None
}

#[cfg(not(windows))]
pub fn run_internal_ctrl_c_if_requested() -> Option<i32> {
    None
}

#[cfg(windows)]
fn execute_internal_ctrl_c(pid: u32, expected_create_time: u64) -> i32 {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Console::{
        AttachConsole, FreeConsole, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler, CTRL_C_EVENT,
    };
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    unsafe {
        // Anti PID-reuse TOCTOU verification before touching target console
        if expected_create_time != 0 {
            let Ok(h_proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return 1;
            };
            let mut creation = FILETIME::default();
            let mut exit = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            let ok = GetProcessTimes(h_proc, &mut creation, &mut exit, &mut kernel, &mut user).is_ok();
            let _ = CloseHandle(h_proc);
            if !ok {
                return 1;
            }
            let actual = ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64);
            if actual != expected_create_time {
                return 3; // PID was reused; abort immediately!
            }
        }

        let _ = FreeConsole();
        if AttachConsole(pid).is_err() {
            return 1;
        }
        // Ignore CTRL_C inside this helper process itself while broadcasting to the attached console
        let _ = SetConsoleCtrlHandler(None, true);
        let sent = GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0).is_ok();
        std::thread::sleep(std::time::Duration::from_millis(15));
        let _ = FreeConsole();
        if sent { 0 } else { 1 }
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
    use uuid::Uuid;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_CANCELLED, ERROR_INSUFFICIENT_BUFFER, FILETIME, HANDLE,
        INVALID_HANDLE_VALUE, TRUE,
    };
    use windows::Win32::Security::SECURITY_ATTRIBUTES;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::System::IO::{CreateIoCompletionPort, GetQueuedCompletionStatus};
    use windows::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectAssociateCompletionPortInformation,
        JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
        JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows::Win32::System::SystemServices::JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO;
    use windows::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess, GetProcessTimes,
        InitializeProcThreadAttributeList, OpenProcess, UpdateProcThreadAttribute,
        WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, DETACHED_PROCESS,
        EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROC_THREAD_ATTRIBUTE_JOB_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
    };
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

    const STILL_ACTIVE: u32 = 259;

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// Global shared IOCP reactor listening for `JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO` across all Jobs.
    /// Uses a single lightweight OS thread regardless of how many projects are running.
    struct SharedJobIocp {
        iocp_raw: usize,
        next_key: AtomicUsize,
        waiters: Arc<Mutex<HashMap<usize, oneshot::Sender<()>>>>,
    }

    impl SharedJobIocp {
        fn global() -> &'static Self {
            static INSTANCE: OnceLock<SharedJobIocp> = OnceLock::new();
            INSTANCE.get_or_init(|| {
                let iocp = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, 1) }
                    .expect("CreateIoCompletionPort for Job Objects failed");
                let iocp_raw = iocp.0 as usize;
                let waiters: Arc<Mutex<HashMap<usize, oneshot::Sender<()>>>> =
                    Arc::new(Mutex::new(HashMap::new()));
                let waiters_bg = waiters.clone();

                std::thread::Builder::new()
                    .name("devdeck-job-iocp".into())
                    .spawn(move || {
                        let port = HANDLE(iocp_raw as *mut c_void);
                        loop {
                            let mut msg_id: u32 = 0;
                            let mut key: usize = 0;
                            let mut overlapped: *mut windows::Win32::System::IO::OVERLAPPED =
                                std::ptr::null_mut();
                            let ok = unsafe {
                                GetQueuedCompletionStatus(
                                    port,
                                    &mut msg_id,
                                    &mut key,
                                    &mut overlapped,
                                    INFINITE,
                                )
                            };
                            if ok.is_ok() && msg_id == JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO {
                                let sender = waiters_bg.lock().unwrap().remove(&key);
                                if let Some(tx) = sender {
                                    let _ = tx.send(());
                                }
                            }
                        }
                    })
                    .expect("Failed to spawn job IOCP monitor thread");

                Self {
                    iocp_raw,
                    next_key: AtomicUsize::new(1),
                    waiters,
                }
            })
        }

        fn register_job(&self, job: HANDLE) -> Result<(usize, oneshot::Receiver<()>), String> {
            let key = self.next_key.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = oneshot::channel();
            self.waiters.lock().unwrap().insert(key, tx);

            let assoc = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
                CompletionKey: key as *mut c_void,
                CompletionPort: HANDLE(self.iocp_raw as *mut c_void),
            };
            let res = unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectAssociateCompletionPortInformation,
                    &assoc as *const _ as *const c_void,
                    std::mem::size_of::<JOBOBJECT_ASSOCIATE_COMPLETION_PORT>() as u32,
                )
            };
            if let Err(e) = res {
                self.waiters.lock().unwrap().remove(&key);
                return Err(format!("关联 Job Object IOCP 失败: {}", e));
            }
            Ok((key, rx))
        }

        fn unregister_key(&self, key: usize) {
            self.waiters.lock().unwrap().remove(&key);
        }
    }

    #[derive(Debug)]
    struct OwnedHandle(usize);

    impl OwnedHandle {
        fn new(h: HANDLE) -> Self {
            Self(h.0 as usize)
        }

        fn raw(&self) -> HANDLE {
            HANDLE(self.0 as *mut c_void)
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if self.0 != 0 && self.0 != INVALID_HANDLE_VALUE.0 as usize {
                unsafe {
                    let _ = CloseHandle(HANDLE(self.0 as *mut c_void));
                }
            }
        }
    }

    /// Named pipe handle carrying one of the managed process's output streams.
    pub type ProcessPipe = NamedPipeServer;

    /// Represents a live Win32 Job Object holding a managed process tree.
    #[derive(Debug)]
    pub struct ManagedJob {
        job: OwnedHandle,
        root_proc: OwnedHandle,
        root_pid: u32,
        iocp_key: usize,
        ctrl_c_helper_override: Option<PathBuf>,
    }

    pub struct SpawnedJobProcess {
        pub job: Arc<ManagedJob>,
        pub root_pid: u32,
        pub stdout_pipe: NamedPipeServer,
        pub stderr_pipe: NamedPipeServer,
        pub zero_rx: oneshot::Receiver<()>,
    }

    impl Drop for ManagedJob {
        fn drop(&mut self) {
            SharedJobIocp::global().unregister_key(self.iocp_key);
        }
    }

    impl ManagedJob {
        pub fn root_pid(&self) -> u32 {
            self.root_pid
        }

        /// Query all active PIDs currently inside this Win32 Job Object (exact process-tree membership).
        pub fn query_active_pids(&self) -> Vec<u32> {
            let mut cap = 64usize;
            for _ in 0..4 {
                let header_size = std::mem::size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
                let bytes_len = header_size + cap * std::mem::size_of::<usize>();
                let mut buf = vec![0u8; bytes_len];
                let mut ret_len: u32 = 0;

                let res = unsafe {
                    QueryInformationJobObject(
                        self.job.raw(),
                        JobObjectBasicProcessIdList,
                        buf.as_mut_ptr() as *mut c_void,
                        bytes_len as u32,
                        Some(&mut ret_len),
                    )
                };

                match res {
                    Ok(()) => {
                        let list = unsafe { &*(buf.as_ptr() as *const JOBOBJECT_BASIC_PROCESS_ID_LIST) };
                        let count = list.NumberOfProcessIdsInList as usize;
                        let assigned = list.NumberOfAssignedProcesses as usize;
                        if assigned > count {
                            cap = assigned + 16;
                            continue;
                        }
                        let ptr = list.ProcessIdList.as_ptr();
                        let mut pids = Vec::with_capacity(count);
                        for i in 0..count {
                            let pid = unsafe { *ptr.add(i) } as u32;
                            if pid != 0 {
                                pids.push(pid);
                            }
                        }
                        return pids;
                    }
                    Err(err) if err.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {
                        cap *= 2;
                        continue;
                    }
                    Err(_) => return Vec::new(),
                }
            }
            Vec::new()
        }

        /// Query active `(pid, create_time)` tuples for safe `--internal-ctrl-c` targeting.
        pub fn query_active_pids_with_create_time(&self) -> Vec<(u32, u64)> {
            self.query_active_pids()
                .into_iter()
                .map(|pid| (pid, query_process_create_time(pid)))
                .collect()
        }

        /// Query exit code of the initial root process (returns `None` if still running).
        pub fn query_root_exit_code(&self) -> Option<i32> {
            let mut code: u32 = 0;
            let ok = unsafe { GetExitCodeProcess(self.root_proc.raw(), &mut code) }.is_ok();
            if ok && code != STILL_ACTIVE {
                Some(code as i32)
            } else {
                None
            }
        }

        /// Tier 2 graceful stop: send isolated `CTRL_C_EVENT` via `DevDeck.exe --internal-ctrl-c <pid> <create_time>`
        /// with `DETACHED_PROCESS | CREATE_NO_WINDOW` (outside the target Job Object).
        pub fn send_graceful_ctrl_c(&self) {
            let helper_exe = self
                .ctrl_c_helper_override
                .clone()
                .or_else(|| std::env::current_exe().ok());
            let Some(helper_exe) = helper_exe else {
                return;
            };

            let targets = self.query_active_pids_with_create_time();
            if targets.is_empty() {
                return;
            }

            // Send Ctrl+C to active processes inside this Job (all share this Job's hidden console,
            // so targeting root first then any child that created its own console covers all cases).
            let mut ordered = targets;
            ordered.sort_by_key(|(pid, _)| if *pid == self.root_pid { 0 } else { 1 });

            // Invoke helper for root (and up to 4 distinct PIDs in case of sub-consoles)
            for (pid, create_time) in ordered.into_iter().take(4) {
                let _ = spawn_ctrl_c_helper(&helper_exe, pid, create_time);
            }
        }

        /// Tier 3 kernel-level fallback: terminate every process in the Job tree immediately.
        pub fn terminate_tree(&self) -> Result<(), String> {
            unsafe { TerminateJobObject(self.job.raw(), 1) }
                .map_err(|e| format!("TerminateJobObject 失败: {}", e))
        }
    }

    pub fn query_process_create_time(pid: u32) -> u64 {
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return 0;
            };
            let mut creation = FILETIME::default();
            let mut exit = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            let ct = if GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user).is_ok() {
                ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64)
            } else {
                0
            };
            let _ = CloseHandle(h);
            ct
        }
    }

    fn spawn_ctrl_c_helper(helper_exe: &Path, pid: u32, create_time: u64) -> Result<(), String> {
        let app_w = to_wide_null(&helper_exe.to_string_lossy());
        let cmd_str = format!(
            "\"{}\" --internal-ctrl-c {} {}",
            helper_exe.to_string_lossy(),
            pid,
            create_time
        );
        let mut cmd_w = to_wide_null(&cmd_str);

        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();

        unsafe {
            CreateProcessW(
                PCWSTR(app_w.as_ptr()),
                PWSTR(cmd_w.as_mut_ptr()),
                None,
                None,
                false,
                DETACHED_PROCESS | CREATE_NO_WINDOW,
                None,
                PCWSTR::null(),
                &si,
                &mut pi,
            )
            .map_err(|e| format!("拉起 --internal-ctrl-c 辅助进程失败: {}", e))?;

            let _ = CloseHandle(pi.hThread);
            // Helper finishes in ~15-30ms; cap wait at 800ms
            let _ = WaitForSingleObject(pi.hProcess, 800);
            let _ = CloseHandle(pi.hProcess);
        }
        Ok(())
    }

    /// Spawn a managed process tree atomically inside a new Win32 Job Object using:
    /// - `PROC_THREAD_ATTRIBUTE_JOB_LIST` (zero escape window before main thread starts)
    /// - `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (strict whitelist `[hNul, hStdoutWrite, hStderrWrite]`)
    /// - `CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT`
    ///   (NEVER passes `CREATE_NEW_PROCESS_GROUP` so `CTRL_C_EVENT` works reliably)
    /// - Overlapped Tokio `NamedPipeServer` for zero-blocking-thread async stdout/stderr capture
    pub fn spawn_in_job(
        resolved: &ResolvedCommand,
        cwd: &Path,
        env: &WinEnvMap,
        ctrl_c_helper_override: Option<PathBuf>,
    ) -> Result<SpawnedJobProcess, String> {
        // 1. Create Job Object with KILL_ON_JOB_CLOSE and bind to shared IOCP
        let job_raw = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|e| format!("CreateJobObjectW 失败: {}", e))?;
        let job_owned = OwnedHandle::new(job_raw);

        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                job_owned.raw(),
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(|e| format!("设置 JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE 失败: {}", e))?;

        let (iocp_key, zero_rx) = SharedJobIocp::global().register_job(job_owned.raw())?;

        // 2. Create Overlapped async named pipes for stdout & stderr + NUL for stdin
        let uid = Uuid::new_v4();
        let stdout_pipe_name = format!(r"\\.\pipe\devdeck-out-{}", uid);
        let stderr_pipe_name = format!(r"\\.\pipe\devdeck-err-{}", uid);

        let stdout_server = ServerOptions::new()
            .first_pipe_instance(true)
            .access_inbound(true)
            .access_outbound(false)
            .in_buffer_size(65_536)
            .create(&stdout_pipe_name)
            .map_err(|e| {
                SharedJobIocp::global().unregister_key(iocp_key);
                format!("创建 stdout Overlapped 命名管道失败: {}", e)
            })?;

        let stderr_server = ServerOptions::new()
            .first_pipe_instance(true)
            .access_inbound(true)
            .access_outbound(false)
            .in_buffer_size(65_536)
            .create(&stderr_pipe_name)
            .map_err(|e| {
                SharedJobIocp::global().unregister_key(iocp_key);
                format!("创建 stderr Overlapped 命名管道失败: {}", e)
            })?;

        let inheritable_sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: TRUE,
        };

        let open_child_write = |pipe_name: &str| -> Result<OwnedHandle, String> {
            let wide = to_wide_null(pipe_name);
            let h = unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    FILE_GENERIC_WRITE.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    Some(&inheritable_sa),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                )
            }
            .map_err(|e| format!("打开管道写端 {} 失败: {}", pipe_name, e))?;
            Ok(OwnedHandle::new(h))
        };

        let h_stdout_write = match open_child_write(&stdout_pipe_name) {
            Ok(h) => h,
            Err(e) => {
                SharedJobIocp::global().unregister_key(iocp_key);
                return Err(e);
            }
        };
        let h_stderr_write = match open_child_write(&stderr_pipe_name) {
            Ok(h) => h,
            Err(e) => {
                SharedJobIocp::global().unregister_key(iocp_key);
                return Err(e);
            }
        };

        // Bind child stdin strictly to NUL device so batch scripts never hang on `(Y/N)?`
        let nul_wide = to_wide_null(r"\\.\NUL");
        let h_nul = match unsafe {
            CreateFileW(
                PCWSTR(nul_wide.as_ptr()),
                FILE_GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                Some(&inheritable_sa),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        } {
            Ok(h) => OwnedHandle::new(h),
            Err(e) => {
                SharedJobIocp::global().unregister_key(iocp_key);
                return Err(format!("打开 NUL 设备失败: {}", e));
            }
        };

        // 3. Build LPPROC_THREAD_ATTRIBUTE_LIST with JOB_LIST + HANDLE_LIST
        let mut attr_size: usize = 0;
        unsafe {
            let _ = InitializeProcThreadAttributeList(
                LPPROC_THREAD_ATTRIBUTE_LIST::default(),
                2,
                0,
                &mut attr_size,
            );
        }
        let mut attr_buf = vec![0u64; attr_size.div_ceil(8)];
        let attr_list = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr() as *mut c_void);

        if let Err(e) = unsafe { InitializeProcThreadAttributeList(attr_list, 2, 0, &mut attr_size) } {
            SharedJobIocp::global().unregister_key(iocp_key);
            return Err(format!("InitializeProcThreadAttributeList 失败: {}", e));
        }

        // Keep backing storage alive on stack until AFTER CreateProcessW + DeleteProcThreadAttributeList
        let mut job_list_handles = [job_owned.raw()];
        let mut inherit_handles = [h_nul.raw(), h_stdout_write.raw(), h_stderr_write.raw()];

        let upd_job = unsafe {
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                Some(job_list_handles.as_mut_ptr() as *const c_void),
                std::mem::size_of_val(&job_list_handles),
                None,
                None,
            )
        };
        if let Err(e) = upd_job {
            unsafe { DeleteProcThreadAttributeList(attr_list) };
            SharedJobIocp::global().unregister_key(iocp_key);
            return Err(format!("设置 PROC_THREAD_ATTRIBUTE_JOB_LIST 失败: {}", e));
        }

        let upd_handles = unsafe {
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(inherit_handles.as_mut_ptr() as *const c_void),
                std::mem::size_of_val(&inherit_handles),
                None,
                None,
            )
        };
        if let Err(e) = upd_handles {
            unsafe { DeleteProcThreadAttributeList(attr_list) };
            SharedJobIocp::global().unregister_key(iocp_key);
            return Err(format!("设置 PROC_THREAD_ATTRIBUTE_HANDLE_LIST 失败: {}", e));
        }

        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = h_nul.raw();
        si.StartupInfo.hStdOutput = h_stdout_write.raw();
        si.StartupInfo.hStdError = h_stderr_write.raw();
        si.lpAttributeList = attr_list;

        let app_w = to_wide_null(&resolved.application.to_string_lossy());
        let mut cmd_w = to_wide_null(&resolved.command_line);
        let cwd_w = to_wide_null(&cwd.to_string_lossy());
        let env_block = env.to_utf16_env_block();

        let mut pi = PROCESS_INFORMATION::default();
        let create_res = unsafe {
            CreateProcessW(
                PCWSTR(app_w.as_ptr()),
                PWSTR(cmd_w.as_mut_ptr()),
                None,
                None,
                true, // Inherit ONLY handles whitelisted in PROC_THREAD_ATTRIBUTE_HANDLE_LIST
                CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                Some(env_block.as_ptr() as *const c_void),
                PCWSTR(cwd_w.as_ptr()),
                &si.StartupInfo,
                &mut pi,
            )
        };

        // Clean up attribute list and close parent copies of child stdio handles immediately!
        unsafe { DeleteProcThreadAttributeList(attr_list) };
        drop(h_nul);
        drop(h_stdout_write);
        drop(h_stderr_write);

        if let Err(e) = create_res {
            SharedJobIocp::global().unregister_key(iocp_key);
            return Err(format!(
                "启动进程失败 ({}): {}",
                resolved.resolved_path.display(),
                e
            ));
        }

        unsafe {
            let _ = CloseHandle(pi.hThread);
        }

        let job = Arc::new(ManagedJob {
            job: job_owned,
            root_proc: OwnedHandle::new(pi.hProcess),
            root_pid: pi.dwProcessId,
            iocp_key,
            ctrl_c_helper_override,
        });

        Ok(SpawnedJobProcess {
            job,
            root_pid: pi.dwProcessId,
            stdout_pipe: stdout_server,
            stderr_pipe: stderr_server,
            zero_rx,
        })
    }

    /// Launch a detached external GUI tool (like VS Code / Cursor / Antigravity IDE / Explorer).
    /// Applies `CREATE_NO_WINDOW` ONLY for `.cmd`/`.bat` batch wrappers so `cmd.exe` never flashes
    /// a black console window while direct GUI `.exe` apps launch with standard desktop window flags.
    pub fn spawn_detached_no_window(
        resolved: &ResolvedCommand,
        cwd: &Path,
        env: &WinEnvMap,
    ) -> Result<(), String> {
        let app_w = to_wide_null(&resolved.application.to_string_lossy());
        let mut cmd_w = to_wide_null(&resolved.command_line);
        let cwd_w = to_wide_null(&cwd.to_string_lossy());
        let env_block = env.to_utf16_env_block();

        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let creation_flags = if resolved.is_batch {
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT
        } else {
            CREATE_UNICODE_ENVIRONMENT
        };

        unsafe {
            CreateProcessW(
                PCWSTR(app_w.as_ptr()),
                PWSTR(cmd_w.as_mut_ptr()),
                None,
                None,
                false,
                creation_flags,
                Some(env_block.as_ptr() as *const c_void),
                PCWSTR(cwd_w.as_ptr()),
                &si,
                &mut pi,
            )
            .map_err(|e| format!("启动外部程序 {} 失败: {}", resolved.resolved_path.display(), e))?;

            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
        Ok(())
    }

    /// Launch an external GUI IDE elevated as Windows Administrator via standard Shell `runas` UAC.
    /// Uses `SW_HIDE` for `.cmd`/`.bat` wrappers so elevated `cmd.exe` does not flash a black console,
    /// and `SW_SHOWNORMAL` for direct GUI `.exe` applications.
    pub fn spawn_elevated_detached(resolved: &ResolvedCommand, cwd: &Path) -> Result<(), String> {
        struct ComGuard(bool);
        impl Drop for ComGuard {
            fn drop(&mut self) {
                if self.0 {
                    unsafe { CoUninitialize() };
                }
            }
        }

        let com_ok = unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok()
        };
        let _com_guard = ComGuard(com_ok);

        let verb_w = to_wide_null("runas");
        let file_w = to_wide_null(&resolved.application.to_string_lossy());
        let params_w = to_wide_null(&resolved.parameters);
        let cwd_w = to_wide_null(&cwd.to_string_lossy());

        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: PCWSTR(verb_w.as_ptr()),
            lpFile: PCWSTR(file_w.as_ptr()),
            lpParameters: if resolved.parameters.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(params_w.as_ptr())
            },
            lpDirectory: PCWSTR(cwd_w.as_ptr()),
            nShow: if resolved.is_batch {
                SW_HIDE.0
            } else {
                SW_SHOWNORMAL.0
            },
            ..Default::default()
        };

        unsafe { ShellExecuteExW(&mut sei) }.map_err(|err| {
            if err.code() == ERROR_CANCELLED.to_hresult() {
                "已取消系统管理员权限授权（UAC）".to_string()
            } else {
                format!(
                    "以管理员权限启动 {} 失败: {}",
                    resolved.resolved_path.display(),
                    err
                )
            }
        })
    }
}

#[cfg(windows)]
pub use win_impl::{
    query_process_create_time, spawn_detached_no_window, spawn_elevated_detached, spawn_in_job,
    ManagedJob, ProcessPipe, SpawnedJobProcess,
};
