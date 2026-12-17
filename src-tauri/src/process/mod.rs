#[cfg(windows)]
pub mod job_win;
#[cfg(unix)]
pub mod job_unix;
pub mod log_buffer;

#[cfg(windows)]
pub use job_win::{
    run_internal_ctrl_c_if_requested, spawn_detached_no_window, spawn_in_job, ManagedJob,
    ProcessPipe,
};
#[cfg(unix)]
pub use job_unix::{
    run_internal_ctrl_c_if_requested, spawn_detached_no_window, spawn_in_job, ManagedJob,
    ProcessPipe,
};

use crate::config::{AppSettings, ConfigStore, ProjectConfig, ProjectGroup, UiState, WorkspaceConfig};
use crate::env_win::{
    build_fresh_project_env, resolve_command, resolve_editor_command,
    resolve_editor_command_for_target,
};
#[cfg(unix)]
use crate::env_win::detect_installed_ides;
use crate::git::{
    commit_staged, create_and_switch_branch, discard_file_changes, fetch_remote,
    get_head_commit_message, inspect_commit_files, inspect_file_diff, inspect_git_snapshot,
    inspect_git_summary, list_branches, list_stashes, pull_current_branch, push_current_branch,
    resolve_repo_file_path, resolve_repo_root, reveal_file_in_explorer, stage_files, stash_drop,
    stash_pop_or_apply, stash_push, switch_branch, undo_last_commit, unstage_files,
    GitActionResult, GitBranchInfo, GitCommitFilesResult, GitDiffResult, GitSnapshot,
    GitStashEntry, GitSummary, GitUndoCommitResult,
};
use crate::ports::{
    elect_primary_port, kill_process_safe, list_listening_ports, precheck_port_conflict,
    rewrite_local_access_url, scan_raw_tcp_listeners, ManagedProjectOwnership, PortBinding,
    PortConflict, PortInfo,
};
use crate::process::log_buffer::{
    extract_line_insight, BuildProgress, BuildSignal, ConflictHint, LineDecoder, LogLine,
    LogStream, LogStreamPayload, ProjectLogBuffer,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter};
#[cfg(windows)]
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex, Notify, RwLock};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ProjectStatus {
    Stopped,
    Starting,
    Running,
    Stopping,
    Crashed,
}

impl ProjectStatus {
    pub fn is_active(self) -> bool {
        matches!(self, ProjectStatus::Starting | ProjectStatus::Running)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRuntimeState {
    pub id: String,
    pub status: ProjectStatus,
    pub pid: Option<u32>,
    pub started_at_ms: Option<u64>,
    pub last_exit_code: Option<i32>,
    pub actual_ports: Vec<PortBinding>,
    pub primary_port: Option<u16>,
    pub access_url: Option<String>,
    pub lan_reachable: bool,
    pub port_shifted: bool,
    pub pending_conflict: Option<PortConflict>,
    pub log_line_count: usize,
    pub build_progress: Option<BuildProgress>,
}

impl ProjectRuntimeState {
    pub fn stopped(id: String) -> Self {
        Self {
            id,
            status: ProjectStatus::Stopped,
            pid: None,
            started_at_ms: None,
            last_exit_code: None,
            actual_ports: Vec::new(),
            primary_port: None,
            access_url: None,
            lan_reachable: false,
            port_shifted: false,
            pending_conflict: None,
            log_line_count: 0,
            build_progress: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSnapshot {
    pub config: WorkspaceConfig,
    pub ui_state: UiState,
    pub states: HashMap<String, ProjectRuntimeState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum StartResult {
    Started {
        state: ProjectRuntimeState,
    },
    AlreadyRunning {
        state: ProjectRuntimeState,
    },
    Conflict {
        conflict: PortConflict,
        state: ProjectRuntimeState,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedSharedProject {
    pub project_id: String,
    pub project_name: String,
    pub active_groups: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopGroupResult {
    pub group_id: String,
    pub stopped_ids: Vec<String>,
    pub skipped_shared: Vec<SkippedSharedProject>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToastNoticeEvent {
    pub kind: String, // "info" | "warn" | "error" | "success"
    pub title: String,
    pub message: String,
}

struct ActiveLogSubscription {
    project_id: String,
    channel: Channel<LogStreamPayload>,
    pending_lines: Vec<LogLine>,
    pending_replace: Option<LogLine>,
    pending_clear: bool,
}

struct ProjectEntry {
    /// Per-project exclusive async mutex guarding state transitions (`start`/`stop`/`restart`).
    op_lock: Arc<Mutex<()>>,
    state: ProjectRuntimeState,
    job: Option<Arc<ManagedJob>>,
    /// Broadcast signal notified when Job IOCP reports `ACTIVE_PROCESS_ZERO`.
    zero_notify: Option<Arc<Notify>>,
    zero_reached: Arc<AtomicBool>,
    log_buffer: ProjectLogBuffer,
    log_detected_url: Option<String>,
    log_detected_port: Option<u16>,
    log_detected_scheme: Option<String>,
    browser_opened_this_run: bool,
    allow_auto_open_this_run: bool,
    browser_open_scheduled_ready: bool,
    browser_open_scheduled_settle: bool,
    is_frontend_like: bool,
    initial_build_completed: bool,
    build_awaiting_completion: bool,
    build_saw_explicit_ready: bool,
    build_100_fallback_armed: bool,
    build_last_progress_emit: Option<Instant>,
    stop_requested: bool,
    run_generation: u64,
}

impl ProjectEntry {
    fn new(id: String, max_lines: usize, max_bytes: usize) -> Self {
        Self {
            op_lock: Arc::new(Mutex::new(())),
            state: ProjectRuntimeState::stopped(id),
            job: None,
            zero_notify: None,
            zero_reached: Arc::new(AtomicBool::new(true)),
            log_buffer: ProjectLogBuffer::new(max_lines, max_bytes),
            log_detected_url: None,
            log_detected_port: None,
            log_detected_scheme: None,
            browser_opened_this_run: false,
            allow_auto_open_this_run: false,
            browser_open_scheduled_ready: false,
            browser_open_scheduled_settle: false,
            is_frontend_like: false,
            initial_build_completed: false,
            build_awaiting_completion: false,
            build_saw_explicit_ready: false,
            build_100_fallback_armed: false,
            build_last_progress_emit: None,
            stop_requested: false,
            run_generation: 0,
        }
    }
}

pub struct ProcessManager {
    config_store: ConfigStore,
    config: RwLock<WorkspaceConfig>,
    ui_state: RwLock<UiState>,
    io_lock: Mutex<()>,
    entries: StdMutex<HashMap<String, ProjectEntry>>,
    active_log_sub: StdMutex<Option<ActiveLogSubscription>>,
    log_flush_notify: Arc<Notify>,
    group_tokens: StdMutex<HashMap<String, (u64, CancellationToken)>>,
    group_token_gen: AtomicU64,
    is_window_open: Arc<AtomicBool>,
    port_poll_notify: Arc<Notify>,
    app_handle: StdMutex<Option<AppHandle>>,
    last_tray_counts: StdMutex<Option<(usize, usize)>>,
    ctrl_c_helper_override: StdMutex<Option<PathBuf>>,
    /// Per-repository exclusive async lock serializing all Git write/network mutations.
    git_repo_locks: StdMutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
}

impl ProcessManager {
    pub fn new(config_store: ConfigStore) -> Arc<Self> {
        let config = config_store.load_config();
        let ui_state = config_store.load_ui_state();

        let mut entries = HashMap::new();
        for p in &config.projects {
            entries.insert(
                p.id.clone(),
                ProjectEntry::new(
                    p.id.clone(),
                    config.settings.max_log_lines,
                    config.settings.max_log_bytes_per_project,
                ),
            );
        }

        Arc::new(Self {
            config_store,
            config: RwLock::new(config),
            ui_state: RwLock::new(ui_state),
            io_lock: Mutex::new(()),
            entries: StdMutex::new(entries),
            active_log_sub: StdMutex::new(None),
            log_flush_notify: Arc::new(Notify::new()),
            group_tokens: StdMutex::new(HashMap::new()),
            group_token_gen: AtomicU64::new(0),
            is_window_open: Arc::new(AtomicBool::new(false)),
            port_poll_notify: Arc::new(Notify::new()),
            app_handle: StdMutex::new(None),
            last_tray_counts: StdMutex::new(None),
            ctrl_c_helper_override: StdMutex::new(None),
            git_repo_locks: StdMutex::new(HashMap::new()),
        })
    }

    pub fn attach_app_handle(self: &Arc<Self>, app: AppHandle) {
        *self.app_handle.lock().unwrap() = Some(app);
        self.spawn_background_loops();
    }

    pub fn set_ctrl_c_helper_override(&self, path: Option<PathBuf>) {
        *self.ctrl_c_helper_override.lock().unwrap() = path;
    }

    pub fn spawn_background_loops(self: &Arc<Self>) {
        // 1. On-demand 50ms batched log flusher (0% CPU when no active channel or no incoming logs)
        let pm_log = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            loop {
                pm_log.log_flush_notify.notified().await;
                // Coalesce burst writes for 50ms unless already >=100 lines queued
                let should_sleep = {
                    let guard = pm_log.active_log_sub.lock().unwrap();
                    guard
                        .as_ref()
                        .map(|s| s.pending_lines.len() < 100 && !s.pending_clear)
                        .unwrap_or(false)
                };
                if should_sleep {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                pm_log.flush_active_log_channel();
            }
        });

        // 2. Adaptive port poller: sleeps indefinitely (true 0% CPU) when window is closed or no active projects
        let pm_port = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            loop {
                let window_open = pm_port.is_window_open.load(Ordering::Acquire);
                let has_active = pm_port.has_any_active_projects();

                if !window_open || !has_active {
                    pm_port.port_poll_notify.notified().await;
                    continue;
                }

                pm_port.refresh_managed_project_ports().await;

                let fast_cadence = pm_port.has_any_starting_projects();
                let interval = if fast_cadence {
                    Duration::from_millis(250)
                } else {
                    Duration::from_millis(600)
                };
                tokio::select! {
                    _ = tokio::time::sleep(interval) => {}
                    _ = pm_port.port_poll_notify.notified() => {}
                }
            }
        });
    }

    pub fn set_window_open(&self, open: bool) {
        self.is_window_open.store(open, Ordering::Release);
        if !open {
            // Release active log channel immediately on WebView2 destruction
            self.unsubscribe_project_logs();
        } else {
            self.port_poll_notify.notify_one();
        }
    }

    pub fn config_store(&self) -> &ConfigStore {
        &self.config_store
    }

    pub async fn get_config(&self) -> WorkspaceConfig {
        self.config.read().await.clone()
    }

    pub async fn get_ui_state(&self) -> UiState {
        self.ui_state.read().await.clone()
    }

    pub async fn save_ui_state(&self, ui_state: UiState) -> Result<(), String> {
        let _io_guard = self.io_lock.lock().await;
        *self.ui_state.write().await = ui_state.clone();
        let store = self.config_store.clone();
        tokio::task::spawn_blocking(move || store.save_ui_state(&ui_state))
            .await
            .map_err(|e| format!("保存界面状态任务异常: {}", e))?
    }

    pub async fn update_window_geometry(&self, geo: crate::config::WindowGeometry) {
        if !geo.is_valid() {
            return;
        }
        let _io_guard = self.io_lock.lock().await;
        let snapshot = {
            let mut st = self.ui_state.write().await;
            if geo.maximized {
                if let Some(prev) = st.window.as_ref().filter(|g| g.is_valid()) {
                    st.window = Some(crate::config::WindowGeometry {
                        maximized: true,
                        ..prev.clone()
                    });
                } else {
                    st.window = Some(geo);
                }
            } else {
                st.window = Some(geo);
            }
            st.clone()
        };
        let store = self.config_store.clone();
        let _ = tokio::task::spawn_blocking(move || store.save_ui_state(&snapshot)).await;
    }

    pub async fn get_workspace_snapshot(self: &Arc<Self>) -> WorkspaceSnapshot {
        // Trigger an immediate fresh port scan if any projects are active so rebuilt window gets instant accurate state
        if self.has_any_active_projects() {
            self.refresh_managed_project_ports().await;
        }
        let config = self.config.read().await.clone();
        let ui_state = self.ui_state.read().await.clone();
        let states = {
            let guard = self.entries.lock().unwrap();
            guard
                .iter()
                .map(|(k, v)| (k.clone(), v.state.clone()))
                .collect()
        };
        WorkspaceSnapshot {
            config,
            ui_state,
            states,
        }
    }

    /// Save config atomically, sync auto-start registry, update log caps,
    /// and gracefully stop + clean up any deleted running projects.
    pub async fn save_workspace_config(
        self: &Arc<Self>,
        mut new_config: WorkspaceConfig,
    ) -> Result<(), String> {
        new_config.settings.theme = crate::config::normalize_theme(&new_config.settings.theme);
        let old_config = self.config.read().await.clone();
        let old_ids: HashSet<String> = old_config.projects.iter().map(|p| p.id.clone()).collect();
        let new_ids: HashSet<String> = new_config.projects.iter().map(|p| p.id.clone()).collect();
        let removed_ids: Vec<String> = old_ids.difference(&new_ids).cloned().collect();

        let old_group_ids: HashSet<String> = old_config.groups.iter().map(|g| g.id.clone()).collect();
        let new_group_ids: HashSet<String> = new_config.groups.iter().map(|g| g.id.clone()).collect();
        let removed_group_ids: Vec<String> = old_group_ids.difference(&new_group_ids).cloned().collect();

        let toggle_autostart =
            if old_config.settings.auto_start_on_boot != new_config.settings.auto_start_on_boot {
                Some(new_config.settings.auto_start_on_boot)
            } else {
                None
            };

        // Persist config.json atomically (and sync registry if needed) off the async worker pool
        {
            let _io_guard = self.io_lock.lock().await;
            let store = self.config_store.clone();
            let cfg_for_disk = new_config.clone();
            tokio::task::spawn_blocking(move || -> Result<(), String> {
                if let Some(enabled) = toggle_autostart {
                    crate::config::sync_auto_start_registry(enabled)?;
                }
                store.save_config(&cfg_for_disk)
            })
            .await
            .map_err(|e| format!("保存配置任务异常: {}", e))??;
        }

        // Cancel any in-flight orchestrations for deleted groups
        if !removed_group_ids.is_empty() {
            let mut map = self.group_tokens.lock().unwrap();
            for gid in &removed_group_ids {
                if let Some((_, tok)) = map.remove(gid) {
                    tok.cancel();
                }
            }
        }

        // Gracefully stop any deleted running projects before removing entries
        for removed_id in &removed_ids {
            let _ = self.stop_project(removed_id).await;
        }

        // Synchronize in-memory project entries & log limits
        {
            let mut entries = self.entries.lock().unwrap();
            for removed_id in &removed_ids {
                entries.remove(removed_id);
            }
            for p in &new_config.projects {
                entries
                    .entry(p.id.clone())
                    .and_modify(|e| {
                        e.log_buffer.update_limits(
                            new_config.settings.max_log_lines,
                            new_config.settings.max_log_bytes_per_project,
                        );
                    })
                    .or_insert_with(|| {
                        ProjectEntry::new(
                            p.id.clone(),
                            new_config.settings.max_log_lines,
                            new_config.settings.max_log_bytes_per_project,
                        )
                    });
            }
        }

        *self.config.write().await = new_config;
        self.emit_config_changed();
        Ok(())
    }

    pub fn count_active_projects(&self) -> (usize, usize) {
        let guard = self.entries.lock().unwrap();
        let total = guard.len();
        let running = guard.values().filter(|e| e.state.status.is_active()).count();
        (running, total)
    }

    pub fn has_any_active_projects(&self) -> bool {
        let guard = self.entries.lock().unwrap();
        guard.values().any(|e| e.state.status.is_active())
    }

    fn has_any_starting_projects(&self) -> bool {
        let guard = self.entries.lock().unwrap();
        guard
            .values()
            .any(|e| e.state.status == ProjectStatus::Starting)
    }

    fn snapshot_active_jobs_with_names(
        &self,
        names: &HashMap<String, String>,
    ) -> Vec<(String, String, Arc<ManagedJob>)> {
        let guard = self.entries.lock().unwrap();
        guard
            .iter()
            .filter_map(|(id, e)| {
                if e.state.status.is_active() || e.state.status == ProjectStatus::Stopping {
                    e.job.as_ref().map(|j| {
                        let pname = names.get(id).cloned().unwrap_or_else(|| id.clone());
                        (id.clone(), pname, Arc::clone(j))
                    })
                } else {
                    None
                }
            })
            .collect()
    }

    fn build_managed_pid_map_sync(
        jobs: Vec<(String, String, Arc<ManagedJob>)>,
    ) -> HashMap<u32, ManagedProjectOwnership> {
        let mut map = HashMap::new();
        for (id, pname, job) in jobs {
            for pid in job.query_active_pids() {
                map.insert(
                    pid,
                    ManagedProjectOwnership {
                        project_id: id.clone(),
                        project_name: pname.clone(),
                    },
                );
            }
        }
        map
    }

    /// Build PID -> ManagedProjectOwnership map across all running Jobs via Win32 `QueryInformationJobObject`.
    pub async fn collect_managed_pid_map(&self) -> HashMap<u32, ManagedProjectOwnership> {
        let names: HashMap<String, String> = {
            let cfg = self.config.read().await;
            cfg.projects
                .iter()
                .map(|p| (p.id.clone(), p.name.clone()))
                .collect()
        };
        let jobs = self.snapshot_active_jobs_with_names(&names);
        if jobs.is_empty() {
            return HashMap::new();
        }
        tokio::task::spawn_blocking(move || Self::build_managed_pid_map_sync(jobs))
            .await
            .unwrap_or_default()
    }

    pub async fn list_listening_ports(&self, only_dev: bool) -> Vec<PortInfo> {
        let (names, expected_ports): (HashMap<String, String>, HashSet<u16>) = {
            let cfg = self.config.read().await;
            let names = cfg
                .projects
                .iter()
                .map(|p| (p.id.clone(), p.name.clone()))
                .collect();
            let exp = cfg.projects.iter().filter_map(|p| p.expected_port).collect();
            (names, exp)
        };
        let jobs = self.snapshot_active_jobs_with_names(&names);
        tokio::task::spawn_blocking(move || {
            let managed = Self::build_managed_pid_map_sync(jobs);
            list_listening_ports(only_dev, &managed, &expected_ports)
        })
        .await
        .unwrap_or_default()
    }

    pub async fn kill_process_safe(&self, pid: u32, create_time: u64) -> Result<(), String> {
        let names: HashMap<String, String> = {
            let cfg = self.config.read().await;
            cfg.projects
                .iter()
                .map(|p| (p.id.clone(), p.name.clone()))
                .collect()
        };
        let jobs = self.snapshot_active_jobs_with_names(&names);
        tokio::task::spawn_blocking(move || {
            let managed = Self::build_managed_pid_map_sync(jobs);
            kill_process_safe(pid, create_time, &managed)
        })
        .await
        .map_err(|e| format!("安全终止进程任务异常: {}", e))?
    }

    pub async fn start_project(
        self: &Arc<Self>,
        project_id: &str,
        skip_precheck: bool,
    ) -> Result<StartResult, String> {
        let (project_cfg, settings) = self.read_project_and_settings(project_id).await?;
        let op_lock = self.ensure_entry_lock(project_id, &settings);
        let _guard = op_lock.lock().await;
        self.start_project_locked(project_id, project_cfg, settings, skip_precheck, false)
            .await
    }

    pub async fn restart_project(
        self: &Arc<Self>,
        project_id: &str,
    ) -> Result<StartResult, String> {
        let (initial_cfg, initial_settings) = self.read_project_and_settings(project_id).await?;
        let op_lock = self.ensure_entry_lock(project_id, &initial_settings);
        let _guard = op_lock.lock().await;

        self.stop_project_locked(project_id, Some(&initial_cfg), &initial_settings)
            .await?;
        // Hold exclusive per-project op_lock across socket-release settle window so concurrent
        // stop/start/restart commands cannot race into a lock-free gap.
        tokio::time::sleep(Duration::from_millis(120)).await;

        let (latest_cfg, latest_settings) = self.read_project_and_settings(project_id).await?;
        self.start_project_locked(project_id, latest_cfg, latest_settings, false, true)
            .await
    }

    async fn read_project_and_settings(
        &self,
        project_id: &str,
    ) -> Result<(ProjectConfig, AppSettings), String> {
        let cfg = self.config.read().await;
        let p = cfg
            .projects
            .iter()
            .find(|p| p.id == project_id)
            .cloned()
            .ok_or_else(|| format!("未找到项目 {}", project_id))?;
        Ok((p, cfg.settings.clone()))
    }

    async fn start_project_locked(
        self: &Arc<Self>,
        project_id: &str,
        project_cfg: ProjectConfig,
        settings: AppSettings,
        skip_precheck: bool,
        is_restart: bool,
    ) -> Result<StartResult, String> {
        // Check current state under caller's exclusive op_lock
        {
            let entries = self.entries.lock().unwrap();
            if let Some(entry) = entries.get(project_id) {
                if entry.state.status.is_active() {
                    return Ok(StartResult::AlreadyRunning {
                        state: entry.state.clone(),
                    });
                }
            }
        }

        // Fast 2ms dual-stack port pre-check (includes WinNAT 10013 check) offloaded to blocking pool
        if !skip_precheck {
            if let Some(expected_port) = project_cfg.expected_port {
                let managed_map = self.collect_managed_pid_map().await;
                let maybe_conflict = tokio::task::spawn_blocking(move || {
                    precheck_port_conflict(expected_port, &managed_map)
                })
                .await
                .ok()
                .flatten();
                if let Some(conflict) = maybe_conflict {
                    let state = {
                        let mut entries = self.entries.lock().unwrap();
                        let entry = entries.get_mut(project_id).unwrap();
                        entry.state.pending_conflict = Some(conflict.clone());
                        entry.state.clone()
                    };
                    self.push_system_log(
                        project_id,
                        format!("⚠ 启动前端口预检拦截：{}", conflict.message),
                    );
                    self.emit_project_state(&state);
                    return Ok(StartResult::Conflict { conflict, state });
                }
            }
        }

        // Validate cwd, refresh registry environment & resolve command off the async worker pool
        let cfg_for_resolve = project_cfg.clone();
        let inject_env = settings.inject_fullstack_env;
        let (cwd, fresh_env, resolved) = tokio::task::spawn_blocking(move || {
            let cwd = PathBuf::from(&cfg_for_resolve.cwd);
            if !cwd.is_dir() {
                return Err(format!("项目目录不存在: {}", cwd.display()));
            }
            let fresh_env = build_fresh_project_env(
                &cfg_for_resolve.extra_paths,
                &cfg_for_resolve.env,
                inject_env,
            );
            let resolved = resolve_command(
                &cfg_for_resolve.command,
                &cfg_for_resolve.args,
                &cwd,
                &fresh_env,
            )?;
            Ok((cwd, fresh_env, resolved))
        })
        .await
        .map_err(|e| format!("解析启动环境任务异常: {}", e))??;

        let is_frontend_like = is_likely_frontend_dev_command(&project_cfg);

        // Transition to Starting
        let generation = {
            let mut entries = self.entries.lock().unwrap();
            let entry = entries.get_mut(project_id).unwrap();
            entry.run_generation += 1;
            entry.stop_requested = false;
            entry.log_detected_url = None;
            entry.log_detected_port = None;
            entry.log_detected_scheme = None;
            entry.browser_opened_this_run = false;
            entry.allow_auto_open_this_run = project_cfg.auto_open_browser && !is_restart;
            entry.browser_open_scheduled_ready = false;
            entry.browser_open_scheduled_settle = false;
            entry.is_frontend_like = is_frontend_like;
            entry.initial_build_completed = false;
            entry.build_awaiting_completion = false;
            entry.build_saw_explicit_ready = false;
            entry.build_100_fallback_armed = false;
            entry.build_last_progress_emit = None;
            entry.state.status = ProjectStatus::Starting;
            entry.state.started_at_ms = Some(now_epoch_ms());
            entry.state.last_exit_code = None;
            entry.state.actual_ports.clear();
            entry.state.primary_port = None;
            entry.state.access_url = None;
            entry.state.lan_reachable = false;
            entry.state.port_shifted = false;
            entry.state.pending_conflict = None;
            entry.state.build_progress = if is_frontend_like {
                Some(BuildProgress {
                    phase: "building".into(),
                    percent: None,
                    stage: "正在启动前端开发服务...".into(),
                    detail: None,
                })
            } else {
                None
            };
            entry.run_generation
        };

        self.push_system_log(
            project_id,
            format!(
                "▶ 启动命令: {} {}",
                project_cfg.command,
                project_cfg.args.join(" ")
            ),
        );

        let helper_override = self.ctrl_c_helper_override.lock().unwrap().clone();
        let spawn_res = tokio::task::spawn_blocking(move || {
            spawn_in_job(&resolved, &cwd, &fresh_env, helper_override)
        })
        .await
        .map_err(|e| format!("拉起进程任务异常: {}", e))?;

        let spawned = match spawn_res {
            Ok(s) => s,
            Err(err) => {
                let state = {
                    let mut entries = self.entries.lock().unwrap();
                    let entry = entries.get_mut(project_id).unwrap();
                    entry.state.status = ProjectStatus::Crashed;
                    entry.state.clone()
                };
                self.push_system_log(project_id, format!("✖ 启动失败: {}", err));
                self.emit_project_state(&state);
                return Err(err);
            }
        };

        let zero_notify = Arc::new(Notify::new());
        let zero_reached = Arc::new(AtomicBool::new(false));

        let started_state = {
            let mut entries = self.entries.lock().unwrap();
            let entry = entries.get_mut(project_id).unwrap();
            entry.job = Some(Arc::clone(&spawned.job));
            entry.zero_notify = Some(Arc::clone(&zero_notify));
            entry.zero_reached = Arc::clone(&zero_reached);
            entry.state.pid = Some(spawned.root_pid);
            entry.state.clone()
        };
        self.emit_project_state(&started_state);
        self.port_poll_notify.notify_one();

        // Spawn async Overlapped named pipe readers for stdout & stderr
        self.spawn_pipe_reader(
            project_id.to_string(),
            generation,
            LogStream::Stdout,
            spawned.stdout_pipe,
        );
        self.spawn_pipe_reader(
            project_id.to_string(),
            generation,
            LogStream::Stderr,
            spawned.stderr_pipe,
        );

        // Spawn IOCP ACTIVE_PROCESS_ZERO watcher + Starting->Running timer
        let pm_watch = Arc::clone(self);
        let pid_str = project_id.to_string();
        let job_arc = Arc::clone(&spawned.job);
        let zero_rx = spawned.zero_rx;
        tokio::spawn(async move {
            // Transition Starting -> Running after 1200ms for non-frontend workers, or 4000ms
            // fallback for frontend-like commands that never emit bundler/port signals.
            let mut zero_rx = zero_rx;
            let promote_delay = if is_frontend_like {
                Duration::from_millis(4000)
            } else {
                Duration::from_millis(1200)
            };
            let promote_sleep = tokio::time::sleep(promote_delay);
            tokio::pin!(promote_sleep);

            let exited_early = tokio::select! {
                _ = &mut zero_rx => true,
                _ = &mut promote_sleep => {
                    pm_watch.promote_starting_to_running(&pid_str, generation);
                    false
                }
            };

            if !exited_early {
                let _ = zero_rx.await;
            }

            // Job tree is now completely empty (ACTIVE_PROCESS_ZERO)!
            zero_reached.store(true, Ordering::Release);
            zero_notify.notify_waiters();

            let exit_code = job_arc.query_root_exit_code();
            pm_watch.handle_job_exited(&pid_str, generation, exit_code);
        });

        Ok(StartResult::Started {
            state: started_state,
        })
    }

    fn promote_starting_to_running(&self, project_id: &str, generation: u64) {
        let updated = {
            let mut entries = self.entries.lock().unwrap();
            if let Some(entry) = entries.get_mut(project_id) {
                if entry.run_generation == generation
                    && entry.state.status == ProjectStatus::Starting
                    && !entry.build_awaiting_completion
                    && !entry
                        .state
                        .build_progress
                        .as_ref()
                        .is_some_and(|b| b.phase == "error")
                {
                    entry.state.status = ProjectStatus::Running;
                    // If a frontend-like command ran as a pure non-bundler worker without emitting
                    // any build progress, dismiss the indeterminate startup bar cleanly.
                    if entry
                        .state
                        .build_progress
                        .as_ref()
                        .map(|b| b.phase == "building" && b.percent.is_none())
                        .unwrap_or(false)
                    {
                        entry.state.build_progress = None;
                    }
                    Some(entry.state.clone())
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(st) = updated {
            self.emit_project_state(&st);
        }
    }

    fn handle_job_exited(&self, project_id: &str, generation: u64, exit_code: Option<i32>) {
        let updated = {
            let mut entries = self.entries.lock().unwrap();
            let Some(entry) = entries.get_mut(project_id) else {
                return;
            };
            if entry.run_generation != generation {
                return;
            }

            let was_stopped_intentionally =
                entry.stop_requested || entry.state.status == ProjectStatus::Stopping;
            let new_status = if was_stopped_intentionally || exit_code == Some(0) {
                ProjectStatus::Stopped
            } else {
                ProjectStatus::Crashed
            };

            let crashed_while_building = new_status == ProjectStatus::Crashed
                && entry
                    .state
                    .build_progress
                    .as_ref()
                    .map(|b| b.phase == "building" || b.phase == "error")
                    .unwrap_or(false);

            entry.state.status = new_status;
            entry.state.pid = None;
            entry.state.started_at_ms = None;
            entry.state.last_exit_code = exit_code;
            entry.state.actual_ports.clear();
            entry.state.primary_port = None;
            entry.state.access_url = None;
            entry.state.lan_reachable = false;
            entry.state.port_shifted = false;
            entry.build_awaiting_completion = false;
            entry.build_100_fallback_armed = false;
            entry.browser_open_scheduled_ready = false;
            entry.browser_open_scheduled_settle = false;
            entry.state.build_progress = if crashed_while_building {
                Some(BuildProgress {
                    phase: "error".into(),
                    percent: entry.state.build_progress.as_ref().and_then(|b| b.percent),
                    stage: "启动异常退出，请查看下方报错日志".into(),
                    detail: exit_code.map(|c| format!("退出码 {}", c)),
                })
            } else {
                None
            };
            entry.job = None;
            Some((entry.state.clone(), new_status))
        };

        if let Some((state, new_status)) = updated {
            let msg = match (new_status, exit_code) {
                (ProjectStatus::Stopped, Some(code)) => format!("■ 进程树已退出（退出码 {}）", code),
                (ProjectStatus::Stopped, None) => "■ 进程树已停止".into(),
                (ProjectStatus::Crashed, Some(code)) => {
                    format!("✖ 进程异常退出（退出码 {}）", code)
                }
                (ProjectStatus::Crashed, None) => "✖ 进程异常中止".into(),
                _ => "■ 进程结束".into(),
            };
            self.push_system_log(project_id, msg);
            self.emit_project_state(&state);
        }
    }

    fn spawn_pipe_reader(
        self: &Arc<Self>,
        project_id: String,
        generation: u64,
        stream: LogStream,
        mut pipe: ProcessPipe,
    ) {
        let pm = Arc::clone(self);
        tokio::spawn(async move {
            // Ensure named pipe server recognizes the already-opened client handle
            if pipe.connect().await.is_err() {
                // Pipe may already be connected or closed; continue to read
            }

            let mut decoder = LineDecoder::new();
            let mut buf = [0u8; 8192];

            loop {
                if decoder.has_pending_data() {
                    tokio::select! {
                        read_res = pipe.read(&mut buf) => {
                            match read_res {
                                Ok(0) => break,
                                Ok(n) => {
                                    let events = decoder.push_bytes(&buf[..n]);
                                    for ev in events {
                                        pm.ingest_log_event(&project_id, generation, stream, ev.text, ev.replace_last);
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_millis(80)) => {
                            if let Some(ev) = decoder.flush_progress_timeout() {
                                pm.ingest_log_event(&project_id, generation, stream, ev.text, ev.replace_last);
                            }
                        }
                    }
                } else {
                    match pipe.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => {
                            let events = decoder.push_bytes(&buf[..n]);
                            for ev in events {
                                pm.ingest_log_event(
                                    &project_id,
                                    generation,
                                    stream,
                                    ev.text,
                                    ev.replace_last,
                                );
                            }
                        }
                        Err(_) => break,
                    }
                }
            }

            if let Some(ev) = decoder.finish() {
                pm.ingest_log_event(
                    &project_id,
                    generation,
                    stream,
                    ev.text,
                    ev.replace_last,
                );
            }
        });
    }

    fn ingest_log_event(
        self: &Arc<Self>,
        project_id: &str,
        generation: u64,
        stream: LogStream,
        text: String,
        replace_last: bool,
    ) {
        let insight = if stream == LogStream::System {
            Default::default()
        } else {
            extract_line_insight(&text)
        };

        let mut state_to_emit: Option<ProjectRuntimeState> = None;
        let mut wake_port_scan = false;
        let mut schedule_open_delay: Option<(u64, bool)> = None;
        let mut arm_100_fallback = false;
        let mut recorded_line: Option<(LogLine, bool)> = None;

        {
            let mut entries = self.entries.lock().unwrap();
            let Some(entry) = entries.get_mut(project_id) else {
                return;
            };

            // Only store non-suppressed lines in the ring buffer (absorbs noisy [webpack.Progress] spam)
            if !insight.suppress_log {
                let (line, was_replaced) = entry.log_buffer.record_line(stream, text, replace_last);
                entry.state.log_line_count = entry.log_buffer.len();
                recorded_line = Some((line, was_replaced));
            }

            if entry.run_generation == generation && entry.state.status.is_active() {
                if let Some(build_sig) = insight.build_signal {
                    match build_sig {
                        BuildSignal::Started { stage } => {
                            let was_building = entry
                                .state
                                .build_progress
                                .as_ref()
                                .map(|b| b.phase == "building")
                                .unwrap_or(false);
                            entry.build_awaiting_completion = true;
                            entry.build_saw_explicit_ready = false;
                            entry.build_100_fallback_armed = false;
                            let mut reverted_to_starting = false;
                            if !entry.initial_build_completed
                                && entry.state.status == ProjectStatus::Running
                            {
                                entry.state.status = ProjectStatus::Starting;
                                reverted_to_starting = true;
                            }
                            if !was_building
                                || entry
                                    .state
                                    .build_progress
                                    .as_ref()
                                    .and_then(|b| b.percent)
                                    .is_none()
                            {
                                entry.state.build_progress = Some(BuildProgress {
                                    phase: "building".into(),
                                    percent: None,
                                    stage,
                                    detail: None,
                                });
                                state_to_emit = Some(entry.state.clone());
                            } else if reverted_to_starting {
                                state_to_emit = Some(entry.state.clone());
                            }
                        }
                        BuildSignal::Progress {
                            percent,
                            stage,
                            detail,
                        } => {
                            entry.build_awaiting_completion = true;
                            entry.build_saw_explicit_ready = false;
                            let mut reverted_to_starting = false;
                            if !entry.initial_build_completed
                                && entry.state.status == ProjectStatus::Running
                            {
                                entry.state.status = ProjectStatus::Starting;
                                reverted_to_starting = true;
                            }

                            // Hold visual fill at 99% on raw 100% progress tick until `DONE` / fallback
                            // confirms compilation actually succeeded without errors.
                            let display_pct = if percent >= 100 { 99 } else { percent };
                            let next_prog = BuildProgress {
                                phase: "building".into(),
                                percent: Some(display_pct),
                                stage,
                                detail,
                            };

                            let changed = entry.state.build_progress.as_ref() != Some(&next_prog);
                            if changed || reverted_to_starting {
                                let now = Instant::now();
                                let should_emit = reverted_to_starting
                                    || entry
                                        .build_last_progress_emit
                                        .map(|prev| {
                                            now.duration_since(prev) >= Duration::from_millis(70)
                                        })
                                        .unwrap_or(true)
                                    || display_pct == 99
                                    || entry
                                        .state
                                        .build_progress
                                        .as_ref()
                                        .map(|b| b.phase != "building")
                                        .unwrap_or(true);
                                entry.state.build_progress = Some(next_prog);
                                if should_emit {
                                    entry.build_last_progress_emit = Some(now);
                                    state_to_emit = Some(entry.state.clone());
                                }
                            }

                            if percent >= 100 && !entry.build_100_fallback_armed {
                                entry.build_100_fallback_armed = true;
                                arm_100_fallback = true;
                            }
                        }
                        BuildSignal::Completed { detail } => {
                            entry.initial_build_completed = true;
                            entry.build_awaiting_completion = false;
                            entry.build_saw_explicit_ready = true;
                            entry.build_100_fallback_armed = false;
                            entry.build_last_progress_emit = Some(Instant::now());
                            entry.state.build_progress = Some(BuildProgress {
                                phase: "ready".into(),
                                percent: Some(100),
                                stage: "启动完成，服务已就绪".into(),
                                detail,
                            });
                            if entry.state.status == ProjectStatus::Starting {
                                entry.state.status = ProjectStatus::Running;
                            }
                            wake_port_scan = true;
                            state_to_emit = Some(entry.state.clone());

                            if entry.allow_auto_open_this_run
                                && !entry.browser_opened_this_run
                                && !entry.browser_open_scheduled_ready
                            {
                                entry.browser_open_scheduled_ready = true;
                                schedule_open_delay = Some((180, true));
                            }
                        }
                        BuildSignal::Failed { detail } => {
                            entry.build_awaiting_completion = false;
                            entry.build_100_fallback_armed = false;
                            entry.build_last_progress_emit = Some(Instant::now());
                            entry.state.build_progress = Some(BuildProgress {
                                phase: "error".into(),
                                percent: entry
                                    .state
                                    .build_progress
                                    .as_ref()
                                    .and_then(|b| b.percent),
                                stage: "编译失败，请查看下方错误日志".into(),
                                detail,
                            });
                            state_to_emit = Some(entry.state.clone());
                        }
                    }
                }

                if let Some(url) = insight.detected_url {
                    let rewritten = rewrite_local_access_url(&url);
                    let changed = entry.log_detected_url.as_deref() != Some(&rewritten);
                    entry.log_detected_url = Some(rewritten.clone());
                    if let Some(p) = insight.detected_port {
                        entry.log_detected_port = Some(p);
                    }
                    if let Some(s) = insight.detected_scheme {
                        entry.log_detected_scheme = Some(s);
                    }
                    if entry.state.access_url.is_none() || changed {
                        entry.state.access_url = Some(rewritten);
                        if entry.state.primary_port.is_none() {
                            entry.state.primary_port = entry.log_detected_port;
                        }
                    }
                    let has_build_error = entry
                        .state
                        .build_progress
                        .as_ref()
                        .is_some_and(|b| b.phase == "error");
                    if entry.state.status == ProjectStatus::Starting
                        && !entry.build_awaiting_completion
                        && !has_build_error
                        && (!entry.is_frontend_like || entry.build_saw_explicit_ready)
                    {
                        entry.state.status = ProjectStatus::Running;
                    }

                    // Only open browser when build is NOT actively compiling and NOT in error state!
                    if entry.allow_auto_open_this_run
                        && !entry.browser_opened_this_run
                        && !entry.build_awaiting_completion
                        && !has_build_error
                    {
                        if entry.build_saw_explicit_ready {
                            if !entry.browser_open_scheduled_ready {
                                entry.browser_open_scheduled_ready = true;
                                schedule_open_delay = Some((150, true));
                            }
                        } else if !entry.browser_open_scheduled_settle {
                            entry.browser_open_scheduled_settle = true;
                            let delay = if entry.is_frontend_like { 1500 } else { 200 };
                            schedule_open_delay = Some((delay, false));
                        }
                    }

                    wake_port_scan = true;
                    state_to_emit = Some(entry.state.clone());
                }

                if let Some(hint) = insight.conflict_hint {
                    let conflict = match hint {
                        ConflictHint::WinNatReserved(p) => PortConflict {
                            kind: "winnat_reserved".into(),
                            port: p.unwrap_or(0),
                            pid: None,
                            create_time: None,
                            process_name: None,
                            process_path: None,
                            category: "winnat".into(),
                            can_kill: false,
                            managed_project_id: None,
                            managed_project_name: None,
                            message: format!(
                                "检测到 WinNAT / Hyper-V 系统保留端口冲突（EACCES / OS error 10013{}），请更换端口或以管理员重启 winnat 服务",
                                p.map(|x| format!(" · :{}", x)).unwrap_or_default()
                            ),
                        },
                        ConflictHint::AddressInUse(p) => PortConflict {
                            kind: "process".into(),
                            port: p.unwrap_or(0),
                            pid: None,
                            create_time: None,
                            process_name: None,
                            process_path: None,
                            category: "user".into(),
                            can_kill: false,
                            managed_project_id: None,
                            managed_project_name: None,
                            message: format!(
                                "日志检测到端口已被占用（EADDRINUSE{}），可前往「端口监控」查看并释放占用进程",
                                p.map(|x| format!(" · :{}", x)).unwrap_or_default()
                            ),
                        },
                    };
                    entry.state.pending_conflict = Some(conflict);
                    state_to_emit = Some(entry.state.clone());
                }
            }
        }

        if let Some((line, was_replaced)) = recorded_line {
            self.queue_log_for_active_sub(project_id, line, was_replaced);
        }

        if wake_port_scan {
            self.port_poll_notify.notify_one();
        }
        if let Some(st) = state_to_emit {
            self.emit_project_state(&st);
        }
        if arm_100_fallback {
            self.schedule_build_100_fallback(project_id.to_string(), generation);
        }
        if let Some((delay_ms, is_ready)) = schedule_open_delay {
            self.schedule_auto_open_browser(project_id.to_string(), generation, delay_ms, is_ready);
        }
    }

    fn schedule_build_100_fallback(self: &Arc<Self>, project_id: String, generation: u64) {
        let pm = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let (state_to_emit, should_open) = {
                let mut entries = pm.entries.lock().unwrap();
                let Some(entry) = entries.get_mut(&project_id) else {
                    return;
                };
                if entry.run_generation != generation
                    || !entry.state.status.is_active()
                    || !entry.build_awaiting_completion
                    || !entry.build_100_fallback_armed
                {
                    return;
                }
                entry.initial_build_completed = true;
                entry.build_awaiting_completion = false;
                entry.build_saw_explicit_ready = true;
                entry.build_100_fallback_armed = false;
                entry.state.build_progress = Some(BuildProgress {
                    phase: "ready".into(),
                    percent: Some(100),
                    stage: "启动完成，服务已就绪".into(),
                    detail: None,
                });
                if entry.state.status == ProjectStatus::Starting {
                    entry.state.status = ProjectStatus::Running;
                }
                let should_open = entry.allow_auto_open_this_run
                    && !entry.browser_opened_this_run
                    && !entry.browser_open_scheduled_ready;
                if should_open {
                    entry.browser_open_scheduled_ready = true;
                }
                (entry.state.clone(), should_open)
            };
            pm.emit_project_state(&state_to_emit);
            if should_open {
                pm.schedule_auto_open_browser(project_id, generation, 150, true);
            }
        });
    }

    fn schedule_auto_open_browser(
        self: &Arc<Self>,
        project_id: String,
        generation: u64,
        delay_ms: u64,
        is_explicit_ready: bool,
    ) {
        let pm = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;

            // If explicit ready fired before URL/port was polled, run one fresh port check first
            let needs_port_check = {
                let entries = pm.entries.lock().unwrap();
                entries
                    .get(&project_id)
                    .map(|e| {
                        e.run_generation == generation
                            && e.state.status.is_active()
                            && !e.build_awaiting_completion
                            && !e.browser_opened_this_run
                            && e.state.access_url.is_none()
                    })
                    .unwrap_or(false)
            };
            if needs_port_check {
                pm.refresh_managed_project_ports().await;
            }

            let mut state_to_emit: Option<ProjectRuntimeState> = None;
            let url_to_open = {
                let mut entries = pm.entries.lock().unwrap();
                let Some(entry) = entries.get_mut(&project_id) else {
                    return;
                };
                if is_explicit_ready {
                    entry.browser_open_scheduled_ready = false;
                } else {
                    entry.browser_open_scheduled_settle = false;
                }

                if entry.run_generation != generation
                    || !entry.state.status.is_active()
                    || !entry.allow_auto_open_this_run
                    || entry.browser_opened_this_run
                {
                    return;
                }

                // Abort quietly if a bundler started compiling during the settle window or failed!
                if entry.build_awaiting_completion {
                    return;
                }
                if entry
                    .state
                    .build_progress
                    .as_ref()
                    .map(|b| b.phase == "error")
                    .unwrap_or(false)
                {
                    return;
                }

                let Some(url) = entry.state.access_url.clone() else {
                    return;
                };

                entry.browser_opened_this_run = true;

                // Settle indeterminate startup bar -> 100% ready for non-bundler servers
                if entry.state.status == ProjectStatus::Starting {
                    entry.state.status = ProjectStatus::Running;
                    state_to_emit = Some(entry.state.clone());
                }
                if entry
                    .state
                    .build_progress
                    .as_ref()
                    .map(|b| b.phase == "building")
                    .unwrap_or(false)
                {
                    entry.state.build_progress = Some(BuildProgress {
                        phase: "ready".into(),
                        percent: Some(100),
                        stage: "启动完成，服务已就绪".into(),
                        detail: None,
                    });
                    state_to_emit = Some(entry.state.clone());
                }

                Some(url)
            };

            if let Some(st) = state_to_emit {
                pm.emit_project_state(&st);
            }
            if let Some(url) = url_to_open {
                pm.open_url_in_browser(&url);
            }
        });
    }

    pub fn push_system_log(&self, project_id: &str, text: String) {
        let recorded = {
            let mut entries = self.entries.lock().unwrap();
            let Some(entry) = entries.get_mut(project_id) else {
                return;
            };
            let (line, was_replaced, _) = entry.log_buffer.record(LogStream::System, text, false);
            entry.state.log_line_count = entry.log_buffer.len();
            (line, was_replaced)
        };
        self.queue_log_for_active_sub(project_id, recorded.0, recorded.1);
    }

    fn queue_log_for_active_sub(&self, project_id: &str, line: LogLine, was_replaced: bool) {
        let should_notify = {
            let mut guard = self.active_log_sub.lock().unwrap();
            if let Some(sub) = guard.as_mut() {
                if sub.project_id == project_id {
                    if was_replaced {
                        if let Some(last) = sub.pending_lines.last_mut() {
                            if last.seq == line.seq {
                                *last = line;
                            } else {
                                sub.pending_replace = Some(line);
                            }
                        } else {
                            sub.pending_replace = Some(line);
                        }
                    } else {
                        sub.pending_lines.push(line);
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if should_notify {
            self.log_flush_notify.notify_one();
        }
    }

    fn flush_active_log_channel(&self) {
        let mut drop_sub = false;
        {
            let mut guard = self.active_log_sub.lock().unwrap();
            if let Some(sub) = guard.as_mut() {
                if sub.pending_clear {
                    sub.pending_clear = false;
                    if sub.channel.send(LogStreamPayload::Clear).is_err() {
                        drop_sub = true;
                    }
                }
                if !drop_sub {
                    if let Some(rep) = sub.pending_replace.take() {
                        if sub
                            .channel
                            .send(LogStreamPayload::ReplaceLine { line: rep })
                            .is_err()
                        {
                            drop_sub = true;
                        }
                    }
                }
                if !drop_sub && !sub.pending_lines.is_empty() {
                    let batch = std::mem::take(&mut sub.pending_lines);
                    if sub
                        .channel
                        .send(LogStreamPayload::Append { lines: batch })
                        .is_err()
                    {
                        drop_sub = true;
                    }
                }
            }
            if drop_sub {
                *guard = None;
            }
        }
    }

    /// Subscribe to a single active project's log stream; automatically releases any previous channel.
    pub fn subscribe_project_logs(
        &self,
        project_id: String,
        on_log: Channel<LogStreamPayload>,
    ) -> Result<(), String> {
        let snapshot = {
            let entries = self.entries.lock().unwrap();
            entries
                .get(&project_id)
                .map(|e| e.log_buffer.snapshot())
                .unwrap_or_else(|| (Vec::new(), 0))
        };

        // Send initial full snapshot before activating incremental updates
        on_log
            .send(LogStreamPayload::Snapshot {
                lines: snapshot.0,
                latest_seq: snapshot.1,
            })
            .map_err(|e| format!("推送日志快照失败: {}", e))?;

        let mut guard = self.active_log_sub.lock().unwrap();
        *guard = Some(ActiveLogSubscription {
            project_id,
            channel: on_log,
            pending_lines: Vec::new(),
            pending_replace: None,
            pending_clear: false,
        });
        Ok(())
    }

    pub fn unsubscribe_project_logs(&self) {
        let mut guard = self.active_log_sub.lock().unwrap();
        *guard = None;
    }

    pub fn clear_project_logs(&self, project_id: &str) {
        {
            let mut entries = self.entries.lock().unwrap();
            if let Some(entry) = entries.get_mut(project_id) {
                entry.log_buffer.clear();
                entry.state.log_line_count = 0;
            }
        }
        let notify = {
            let mut guard = self.active_log_sub.lock().unwrap();
            if let Some(sub) = guard.as_mut() {
                if sub.project_id == project_id {
                    sub.pending_lines.clear();
                    sub.pending_replace = None;
                    sub.pending_clear = true;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if notify {
            self.log_flush_notify.notify_one();
        }
    }

    /// Three-tier graceful stop:
    /// 1. Custom structured `stopCommand` (under independent timeout & temporary Job)
    /// 2. Isolated `--internal-ctrl-c <pid> <create_time>` (anti PID-reuse)
    /// 3. Wait for IOCP `ACTIVE_PROCESS_ZERO`; fallback `TerminateJobObject` after `stopTimeoutMs`
    pub async fn stop_project(self: &Arc<Self>, project_id: &str) -> Result<(), String> {
        let (project_cfg, settings) = {
            let cfg = self.config.read().await;
            let p = cfg.projects.iter().find(|p| p.id == project_id).cloned();
            (p, cfg.settings.clone())
        };

        let op_lock = self.ensure_entry_lock(project_id, &settings);
        let _guard = op_lock.lock().await;
        self.stop_project_locked(project_id, project_cfg.as_ref(), &settings)
            .await
    }

    async fn stop_project_locked(
        self: &Arc<Self>,
        project_id: &str,
        project_cfg: Option<&ProjectConfig>,
        settings: &AppSettings,
    ) -> Result<(), String> {
        let (job, zero_notify, zero_reached, stopping_state) = {
            let mut entries = self.entries.lock().unwrap();
            let Some(entry) = entries.get_mut(project_id) else {
                return Ok(());
            };
            if entry.state.status == ProjectStatus::Stopped
                || entry.state.status == ProjectStatus::Crashed
            {
                entry.state.pending_conflict = None;
                return Ok(());
            }
            entry.stop_requested = true;
            entry.build_awaiting_completion = false;
            entry.build_100_fallback_armed = false;
            entry.browser_open_scheduled_ready = false;
            entry.browser_open_scheduled_settle = false;
            entry.state.status = ProjectStatus::Stopping;
            entry.state.pending_conflict = None;
            entry.state.build_progress = None;
            (
                entry.job.clone(),
                entry.zero_notify.clone(),
                Arc::clone(&entry.zero_reached),
                entry.state.clone(),
            )
        };

        self.emit_project_state(&stopping_state);
        self.push_system_log(project_id, "■ 正在优雅停止服务进程树...".into());

        // Tier 1: Execute structured custom `stopCommand` if configured (e.g., `docker compose stop`)
        if let Some(cfg) = project_cfg {
            if let Some(ref stop_cmd) = cfg.stop_command {
                self.run_custom_stop_command(project_id, cfg, stop_cmd, settings.inject_fullstack_env)
                    .await;
            }
        }

        let Some(job) = job else {
            return Ok(());
        };

        let stop_timeout_ms = project_cfg
            .as_ref()
            .map(|c| c.stop_timeout_ms)
            .unwrap_or(5_000)
            .max(500);

        // Tier 2: Send isolated CTRL_C_EVENT if processes are still alive in the Job
        if !zero_reached.load(Ordering::Acquire) {
            let job_for_ctrl = Arc::clone(&job);
            let _ = tokio::task::spawn_blocking(move || {
                job_for_ctrl.send_graceful_ctrl_c();
            })
            .await;
        }

        // Tier 3: Wait for IOCP ACTIVE_PROCESS_ZERO up to stopTimeoutMs, else TerminateJobObject
        if !zero_reached.load(Ordering::Acquire) {
            if let Some(ref notify) = zero_notify {
                let wait_res = tokio::time::timeout(
                    Duration::from_millis(stop_timeout_ms),
                    wait_until_zero(&zero_reached, notify),
                )
                .await;

                if wait_res.is_err() && !zero_reached.load(Ordering::Acquire) {
                    self.push_system_log(
                        project_id,
                        format!(
                            "⚠ 优雅退出超过 {}ms 仍有存活子进程，执行内核级 TerminateJobObject 兜底清理",
                            stop_timeout_ms
                        ),
                    );
                    let _ = job.terminate_tree();
                    let _ = tokio::time::timeout(
                        Duration::from_millis(2500),
                        wait_until_zero(&zero_reached, notify),
                    )
                    .await;
                }
            }
        }

        // Ensure final Stopped state even if IOCP already fired
        let final_state = {
            let mut entries = self.entries.lock().unwrap();
            if let Some(entry) = entries.get_mut(project_id) {
                if entry.state.status != ProjectStatus::Stopped {
                    entry.state.status = ProjectStatus::Stopped;
                    entry.state.pid = None;
                    entry.state.started_at_ms = None;
                    entry.state.actual_ports.clear();
                    entry.state.primary_port = None;
                    entry.state.access_url = None;
                    entry.state.lan_reachable = false;
                    entry.state.port_shifted = false;
                    entry.state.build_progress = None;
                    entry.job = None;
                }
                Some(entry.state.clone())
            } else {
                None
            }
        };
        if let Some(st) = final_state {
            self.emit_project_state(&st);
        }
        Ok(())
    }

    async fn run_custom_stop_command(
        self: &Arc<Self>,
        project_id: &str,
        project_cfg: &ProjectConfig,
        stop_cmd: &crate::config::StopCommand,
        inject_fullstack_env: bool,
    ) {
        self.push_system_log(
            project_id,
            format!(
                "⏹ 执行自定义停止命令: {} {} (超时 {}ms)",
                stop_cmd.program,
                stop_cmd.args.join(" "),
                stop_cmd.timeout_ms
            ),
        );

        let cwd = PathBuf::from(&project_cfg.cwd);
        let extra_paths = project_cfg.extra_paths.clone();
        let proj_env = project_cfg.env.clone();
        let stop_prog = stop_cmd.program.clone();
        let stop_args = stop_cmd.args.clone();
        let helper_override = self.ctrl_c_helper_override.lock().unwrap().clone();

        let spawn_outcome = tokio::task::spawn_blocking(move || {
            let env = build_fresh_project_env(&extra_paths, &proj_env, inject_fullstack_env);
            let resolved = resolve_command(&stop_prog, &stop_args, &cwd, &env)
                .map_err(|e| format!("⚠ 解析自定义停止命令失败: {}", e))?;
            spawn_in_job(&resolved, &cwd, &env, helper_override)
                .map_err(|e| format!("⚠ 执行自定义停止命令失败: {}", e))
        })
        .await;

        let spawned = match spawn_outcome {
            Ok(Ok(s)) => s,
            Ok(Err(msg)) => {
                self.push_system_log(project_id, msg);
                return;
            }
            Err(e) => {
                self.push_system_log(project_id, format!("⚠ 停止命令线程异常: {}", e));
                return;
            }
        };

        // Drain stopCommand stdout/stderr into project logs
        let pm1 = Arc::clone(self);
        let pid1 = project_id.to_string();
        let mut out_pipe = spawned.stdout_pipe;
        tokio::spawn(async move {
            let _ = out_pipe.connect().await;
            let mut dec = LineDecoder::new();
            let mut b = [0u8; 4096];
            while let Ok(n) = out_pipe.read(&mut b).await {
                if n == 0 {
                    break;
                }
                for ev in dec.push_bytes(&b[..n]) {
                    pm1.push_system_log(&pid1, format!("[stop] {}", ev.text));
                }
            }
        });
        let pm2 = Arc::clone(self);
        let pid2 = project_id.to_string();
        let mut err_pipe = spawned.stderr_pipe;
        tokio::spawn(async move {
            let _ = err_pipe.connect().await;
            let mut dec = LineDecoder::new();
            let mut b = [0u8; 4096];
            while let Ok(n) = err_pipe.read(&mut b).await {
                if n == 0 {
                    break;
                }
                for ev in dec.push_bytes(&b[..n]) {
                    pm2.push_system_log(&pid2, format!("[stop] {}", ev.text));
                }
            }
        });

        let timeout = Duration::from_millis(stop_cmd.timeout_ms.max(1000));
        if tokio::time::timeout(timeout, spawned.zero_rx)
            .await
            .is_err()
        {
            self.push_system_log(
                project_id,
                format!(
                    "⚠ 自定义停止命令超过 {}ms 未完成，已强制终止停止辅助任务",
                    stop_cmd.timeout_ms
                ),
            );
            let _ = spawned.job.terminate_tree();
        }
    }

    /// Group launch orchestration (`start_group`):
    /// - Supports CancellationToken & conflict/crash circuit breaker
    /// - Reuses already-running shared services without restarting them
    /// - Starts all projects in group order immediately without waiting for port readiness.
    pub async fn start_group(self: &Arc<Self>, group_id: &str) -> Result<(), String> {
        let group: ProjectGroup = {
            let cfg = self.config.read().await;
            cfg.groups
                .iter()
                .find(|g| g.id == group_id)
                .cloned()
                .ok_or_else(|| format!("未找到分组 {}", group_id))?
        };

        let token_id = self.group_token_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let token = CancellationToken::new();
        {
            let mut map = self.group_tokens.lock().unwrap();
            if let Some((_, old)) = map.insert(group_id.to_string(), (token_id, token.clone())) {
                old.cancel();
            }
        }

        let projects_map: HashMap<String, ProjectConfig> = {
            let cfg = self.config.read().await;
            cfg.projects
                .iter()
                .map(|p| (p.id.clone(), p.clone()))
                .collect()
        };

        for pid in &group.project_ids {
            if token.is_cancelled() {
                break;
            }
            let Some(pcfg) = projects_map.get(pid) else {
                continue;
            };

            // Reuse already running shared service without restart
            let already_active = {
                let entries = self.entries.lock().unwrap();
                entries
                    .get(pid)
                    .map(|e| e.state.status.is_active())
                    .unwrap_or(false)
            };

            if already_active {
                self.push_system_log(
                    pid,
                    format!("↻ 分组「{}」启动：共享服务已在运行，直接复用", group.name),
                );
                continue;
            }

            match self.start_project(pid, false).await {
                Ok(StartResult::Conflict { conflict, .. }) => {
                    self.emit_toast(
                        "warn",
                        format!("分组「{}」启动已中止", group.name),
                        format!("项目「{}」端口冲突：{}", pcfg.name, conflict.message),
                    );
                    break;
                }
                Ok(StartResult::Started { .. }) | Ok(StartResult::AlreadyRunning { .. }) => {}
                Err(err) => {
                    self.emit_toast(
                        "error",
                        format!("分组「{}」启动中止", group.name),
                        format!("项目「{}」启动失败：{}", pcfg.name, err),
                    );
                    break;
                }
            }
        }

        // Remove our token unconditionally if it is still the active generation for this group
        {
            let mut map = self.group_tokens.lock().unwrap();
            if map.get(group_id).is_some_and(|(id, _)| *id == token_id) {
                map.remove(group_id);
            }
        }

        Ok(())
    }

    /// Reverse-order graceful group stop with multi-group shared-service protection.
    pub async fn stop_group(self: &Arc<Self>, group_id: &str) -> Result<StopGroupResult, String> {
        // Cancel any in-flight start_group orchestration for this group
        if let Some((_, tok)) = self.group_tokens.lock().unwrap().remove(group_id) {
            tok.cancel();
        }

        let cfg = self.config.read().await.clone();
        let group = cfg
            .groups
            .iter()
            .find(|g| g.id == group_id)
            .cloned()
            .ok_or_else(|| format!("未找到分组 {}", group_id))?;

        let name_map: HashMap<String, String> = cfg
            .projects
            .iter()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();

        let mut stopped_ids = Vec::new();
        let mut skipped_shared = Vec::new();

        // Reverse order: stop frontend/upper layers first, backend/base infra last
        for pid in group.project_ids.iter().rev() {
            let is_running = {
                let entries = self.entries.lock().unwrap();
                entries
                    .get(pid)
                    .map(|e| e.state.status.is_active())
                    .unwrap_or(false)
            };
            if !is_running {
                continue;
            }

            // Shared service protection: check if any OTHER group containing `pid`
            // still has other actively running services!
            let active_other_groups: Vec<String> = {
                let entries = self.entries.lock().unwrap();
                cfg.groups
                    .iter()
                    .filter(|other| other.id != group.id && other.project_ids.contains(pid))
                    .filter(|other| {
                        other.project_ids.iter().any(|other_pid| {
                            other_pid != pid
                                && entries
                                    .get(other_pid)
                                    .map(|e| e.state.status.is_active())
                                    .unwrap_or(false)
                        })
                    })
                    .map(|other| other.name.clone())
                    .collect()
            };

            if !active_other_groups.is_empty() {
                let pname = name_map.get(pid).cloned().unwrap_or_else(|| pid.clone());
                let groups_label = active_other_groups
                    .iter()
                    .map(|g| format!("『{}』", g))
                    .collect::<Vec<_>>()
                    .join("、");
                self.push_system_log(
                    pid,
                    format!(
                        "ℹ 已跳过共享服务 {}（{}分组仍在运行中）",
                        pname, groups_label
                    ),
                );
                skipped_shared.push(SkippedSharedProject {
                    project_id: pid.clone(),
                    project_name: pname,
                    active_groups: active_other_groups,
                });
                continue;
            }

            let _ = self.stop_project(pid).await;
            stopped_ids.push(pid.clone());
        }

        if !skipped_shared.is_empty() {
            let summary = skipped_shared
                .iter()
                .map(|s| {
                    let gs = s
                        .active_groups
                        .iter()
                        .map(|g| format!("『{}』", g))
                        .collect::<Vec<_>>()
                        .join("、");
                    format!("已跳过共享服务 {}（{}分组仍在运行中）", s.project_name, gs)
                })
                .collect::<Vec<_>>()
                .join("；");
            self.emit_toast("info", "共享服务保护已生效".into(), summary);
        }

        Ok(StopGroupResult {
            group_id: group_id.to_string(),
            stopped_ids,
            skipped_shared,
        })
    }

    /// Gracefully stop ALL running projects in parallel (including `docker compose` stopCommand)
    /// before DevDeck exits.
    pub async fn stop_all_projects_gracefully(self: &Arc<Self>) {
        // Cancel all running group orchestrations
        {
            let mut map = self.group_tokens.lock().unwrap();
            for (_, (_, tok)) in map.drain() {
                tok.cancel();
            }
        }

        let active_ids: Vec<String> = {
            let entries = self.entries.lock().unwrap();
            entries
                .iter()
                .filter(|(_, e)| {
                    e.state.status.is_active() || e.state.status == ProjectStatus::Stopping
                })
                .map(|(id, _)| id.clone())
                .collect()
        };

        let mut join_set = JoinSet::new();
        for id in active_ids {
            let pm = Arc::clone(self);
            join_set.spawn(async move {
                let _ = pm.stop_project(&id).await;
            });
        }
        while join_set.join_next().await.is_some() {}
    }

    /// Scan system dual-stack LISTEN table ONCE and intersect with every active project's Job PIDs.
    pub async fn refresh_managed_project_ports(self: &Arc<Self>) {
        let active_jobs: Vec<(String, Arc<ManagedJob>, Option<u16>)> = {
            let cfg = self.config.read().await;
            let exp_map: HashMap<String, Option<u16>> = cfg
                .projects
                .iter()
                .map(|p| (p.id.clone(), p.expected_port))
                .collect();
            let entries = self.entries.lock().unwrap();
            entries
                .iter()
                .filter_map(|(id, e)| {
                    if e.state.status.is_active() {
                        e.job
                            .as_ref()
                            .map(|j| (id.clone(), Arc::clone(j), exp_map.get(id).copied().flatten()))
                    } else {
                        None
                    }
                })
                .collect()
        };

        if active_jobs.is_empty() {
            return;
        }

        let Ok((listeners, job_snapshots)) = tokio::task::spawn_blocking(move || {
            let listeners = scan_raw_tcp_listeners();
            let snapshots: Vec<(String, HashSet<u32>, Option<u16>)> = active_jobs
                .into_iter()
                .map(|(project_id, job, expected_port)| {
                    let pid_set: HashSet<u32> = job.query_active_pids().into_iter().collect();
                    (project_id, pid_set, expected_port)
                })
                .collect();
            (listeners, snapshots)
        })
        .await
        else {
            return;
        };

        let mut states_to_emit: Vec<ProjectRuntimeState> = Vec::new();
        let mut opens_to_schedule: Vec<(String, u64, u64, bool)> = Vec::new();

        for (project_id, pid_set, expected_port) in job_snapshots {
            let mut bindings: Vec<PortBinding> = listeners
                .iter()
                .filter(|l| pid_set.contains(&l.pid))
                .map(|l| PortBinding {
                    port: l.port,
                    bind_addr: l.addr.to_string(),
                    ip_version: if l.addr.is_ipv4() {
                        "IPv4".into()
                    } else {
                        "IPv6".into()
                    },
                    pid: l.pid,
                })
                .collect();
            bindings.sort_by(|a, b| a.port.cmp(&b.port).then_with(|| a.ip_version.cmp(&b.ip_version)));
            bindings.dedup();

            let mut entries = self.entries.lock().unwrap();
            let Some(entry) = entries.get_mut(&project_id) else {
                continue;
            };
            if !entry.state.status.is_active() {
                continue;
            }

            let primary = elect_primary_port(&bindings, expected_port, entry.log_detected_port);
            let effective_primary = primary.or(entry.log_detected_port);

            let lan_reachable = effective_primary
                .map(|p| {
                    bindings.iter().any(|b| {
                        b.port == p
                            && (b.bind_addr == "0.0.0.0"
                                || b.bind_addr == "::"
                                || (!b.bind_addr.starts_with("127.") && b.bind_addr != "::1"))
                    })
                })
                .unwrap_or(false);

            let access_url = match effective_primary {
                Some(p) => {
                    if let Some(ref log_url) = entry.log_detected_url {
                        if entry.log_detected_port == Some(p) {
                            Some(rewrite_local_access_url(log_url))
                        } else {
                            let scheme = entry
                                .log_detected_scheme
                                .as_deref()
                                .unwrap_or("http");
                            Some(format!("{}://localhost:{}", scheme, p))
                        }
                    } else {
                        Some(format!("http://localhost:{}", p))
                    }
                }
                None => entry.log_detected_url.clone(),
            };

            let port_shifted = match (expected_port, effective_primary) {
                (Some(exp), Some(act)) => exp != act,
                _ => false,
            };

            let mut changed = false;
            if entry.state.actual_ports != bindings {
                entry.state.actual_ports = bindings;
                changed = true;
            }
            if entry.state.primary_port != effective_primary {
                entry.state.primary_port = effective_primary;
                changed = true;
            }
            if entry.state.access_url != access_url {
                entry.state.access_url = access_url.clone();
                changed = true;
            }
            if entry.state.lan_reachable != lan_reachable {
                entry.state.lan_reachable = lan_reachable;
                changed = true;
            }
            if entry.state.port_shifted != port_shifted {
                entry.state.port_shifted = port_shifted;
                changed = true;
            }
            let has_build_error = entry
                .state
                .build_progress
                .as_ref()
                .is_some_and(|b| b.phase == "error");
            if entry.state.status == ProjectStatus::Starting
                && effective_primary.is_some()
                && !entry.build_awaiting_completion
                && !has_build_error
                && (!entry.is_frontend_like || entry.build_saw_explicit_ready)
            {
                entry.state.status = ProjectStatus::Running;
                changed = true;
            }

            // Never open the browser prematurely when a bundler (e.g. webpack-dev-server) binds
            // its TCP port BEFORE finishing compilation, nor repeatedly spawn timers on build error!
            if entry.allow_auto_open_this_run
                && !entry.browser_opened_this_run
                && !entry.build_awaiting_completion
                && !has_build_error
                && access_url.is_some()
            {
                if entry.build_saw_explicit_ready {
                    if !entry.browser_open_scheduled_ready {
                        entry.browser_open_scheduled_ready = true;
                        opens_to_schedule.push((
                            project_id.clone(),
                            entry.run_generation,
                            150,
                            true,
                        ));
                    }
                } else if !entry.browser_open_scheduled_settle {
                    entry.browser_open_scheduled_settle = true;
                    opens_to_schedule.push((
                        project_id.clone(),
                        entry.run_generation,
                        1500,
                        false,
                    ));
                }
            }

            if changed {
                states_to_emit.push(entry.state.clone());
            }
        }

        for st in states_to_emit {
            self.emit_project_state(&st);
        }
        for (pid, gen, delay_ms, is_ready) in opens_to_schedule {
            self.schedule_auto_open_browser(pid, gen, delay_ms, is_ready);
        }
    }

    /// Open a managed project directory in the configured global IDE (normal user privileges, no UAC).
    pub async fn open_in_editor(&self, project_id: &str) -> Result<(), String> {
        let (cwd, editor_cmd, extra_paths) = {
            let cfg = self.config.read().await;
            let proj = cfg
                .projects
                .iter()
                .find(|p| p.id == project_id)
                .ok_or_else(|| format!("未找到项目 {}", project_id))?;
            (
                PathBuf::from(&proj.cwd),
                cfg.settings.default_editor.clone(),
                proj.extra_paths.clone(),
            )
        };

        let fallback_editor: Option<String> = tokio::task::spawn_blocking(
            move || -> Result<Option<String>, String> {
                if !cwd.is_dir() {
                    return Err(format!("项目目录不存在: {}", cwd.display()));
                }
                let mut env = build_fresh_project_env(&extra_paths, &Default::default(), false);
                // Strip Electron/VS Code launcher variables so direct GUI `.exe` IDEs never start in headless Node mode
                env.remove("ELECTRON_RUN_AS_NODE");
                env.remove("VSCODE_DEV");

                #[cfg(unix)]
                let (resolved, fallback) = match resolve_editor_command(&editor_cmd, &cwd, &env) {
                    Ok(r) => (r, None),
                    Err(first_err) => {
                        // The stored default (e.g. legacy "code") may not be installed; auto-pick a
                        // locally detected IDE instead of failing outright.
                        let detected = detect_installed_ides();
                        let mut picked = None;
                        for ide in &detected {
                            if ide.path == editor_cmd {
                                continue;
                            }
                            if let Ok(r) = resolve_editor_command(&ide.path, &cwd, &env) {
                                picked = Some((r, ide.path.clone()));
                                break;
                            }
                        }
                        match picked {
                            Some((r, path)) => (r, Some(path)),
                            None => {
                                let hint = if detected.is_empty() {
                                    "本机未检测到常用 IDE，请点击右上角「设置」手动填写 IDE 地址（如 /Applications/Visual Studio Code.app）。"
                                        .to_string()
                                } else {
                                    format!(
                                        "已检测到本机 IDE：{}。请点击右上角「设置」选择对应 IDE（或点击「探测本机」自动填入）。",
                                        detected
                                            .iter()
                                            .map(|i| format!("{} ({})", i.name, i.path))
                                            .collect::<Vec<_>>()
                                            .join("、")
                                    )
                                };
                                return Err(format!("{} {}", first_err, hint));
                            }
                        }
                    }
                };

                #[cfg(windows)]
                let (resolved, fallback) = {
                    let r = resolve_editor_command(&editor_cmd, &cwd, &env)?;
                    (r, None::<String>)
                };

                spawn_detached_no_window(&resolved, &cwd, &env)?;
                Ok(fallback)
            },
        )
        .await
        .map_err(|e| format!("启动编辑器任务异常: {}", e))??;

        // Persist the auto-detected IDE so the settings modal and later opens stay consistent.
        if let Some(new_editor) = fallback_editor {
            let snapshot = {
                let mut cfg = self.config.write().await;
                cfg.settings.default_editor = new_editor;
                cfg.clone()
            };
            let _ = self.config_store.save_config(&snapshot);
        }
        Ok(())
    }

    /// Open a managed project directory in the system file manager (Explorer / Finder).
    pub async fn open_in_explorer(&self, project_id: &str) -> Result<(), String> {
        let cwd = {
            let cfg = self.config.read().await;
            let proj = cfg
                .projects
                .iter()
                .find(|p| p.id == project_id)
                .ok_or_else(|| format!("未找到项目 {}", project_id))?;
            PathBuf::from(&proj.cwd)
        };

        tokio::task::spawn_blocking(move || {
            if !cwd.is_dir() {
                return Err(format!("项目目录不存在: {}", cwd.display()));
            }
            let env = build_fresh_project_env(&[], &Default::default(), false);
            #[cfg(windows)]
            let opener = "explorer.exe";
            #[cfg(unix)]
            let opener = "open";
            let resolved =
                resolve_command(opener, &[cwd.to_string_lossy().to_string()], &cwd, &env)?;
            spawn_detached_no_window(&resolved, &cwd, &env)
        })
        .await
        .map_err(|e| format!("打开文件管理器任务异常: {}", e))?
    }

    /// Lightweight read-only Git summary for the project header pill.
    pub async fn get_project_git_summary(&self, project_id: &str) -> Result<GitSummary, String> {
        let (cwd, extra_paths, project_env) = self.load_project_fs_context(project_id).await?;
        tokio::task::spawn_blocking(move || inspect_git_summary(&cwd, &extra_paths, &project_env))
            .await
            .map_err(|e| format!("读取 Git 摘要任务异常: {}", e))
    }

    /// Full read-only Git snapshot (changed files + commit graph) for the active project.
    pub async fn get_project_git_snapshot(
        &self,
        project_id: &str,
        all_branches: bool,
        max_commits: Option<usize>,
    ) -> Result<GitSnapshot, String> {
        let (cwd, extra_paths, project_env) = self.load_project_fs_context(project_id).await?;
        tokio::task::spawn_blocking(move || {
            inspect_git_snapshot(&cwd, &extra_paths, &project_env, all_branches, max_commits)
        })
        .await
        .map_err(|e| format!("读取 Git 状态树任务异常: {}", e))
    }

    /// Read-only list of changed file names (no diff body) for a single historical commit.
    pub async fn get_git_commit_files(
        &self,
        project_id: &str,
        commit_hash: &str,
    ) -> Result<GitCommitFilesResult, String> {
        let (cwd, extra_paths, project_env) = self.load_project_fs_context(project_id).await?;
        let hash = commit_hash.to_string();
        tokio::task::spawn_blocking(move || {
            inspect_commit_files(&cwd, &extra_paths, &project_env, &hash)
        })
        .await
        .map_err(|e| format!("读取提交文件列表任务异常: {}", e))?
    }

    /// Open a Git-tracked or changed file in the user's configured IDE (normal user privileges, no UAC).
    pub async fn open_git_file_in_editor(
        &self,
        project_id: &str,
        repo_rel_path: &str,
    ) -> Result<(), String> {
        let (cwd, editor_cmd, extra_paths, project_env) = {
            let cfg = self.config.read().await;
            let proj = cfg
                .projects
                .iter()
                .find(|p| p.id == project_id)
                .ok_or_else(|| format!("未找到项目 {}", project_id))?;
            (
                PathBuf::from(&proj.cwd),
                cfg.settings.default_editor.clone(),
                proj.extra_paths.clone(),
                proj.env.clone(),
            )
        };
        let rel = repo_rel_path.to_string();

        tokio::task::spawn_blocking(move || {
            let (_repo_root, target) = resolve_repo_file_path(&cwd, &extra_paths, &project_env, &rel)?;
            if !target.is_file() {
                return Err("该文件在磁盘上不存在或已被删除，无法在 IDE 中打开".into());
            }
            let mut env = build_fresh_project_env(&extra_paths, &Default::default(), false);
            env.remove("ELECTRON_RUN_AS_NODE");
            env.remove("VSCODE_DEV");
            let resolved = resolve_editor_command_for_target(&editor_cmd, &cwd, &target, &env)?;
            spawn_detached_no_window(&resolved, &cwd, &env)
        })
        .await
        .map_err(|e| format!("打开文件任务异常: {}", e))?
    }

    /// Reveal a Git-changed file in Windows Explorer (`/select`), falling back to parent folder if deleted.
    pub async fn reveal_git_file_in_explorer(
        &self,
        project_id: &str,
        repo_rel_path: &str,
    ) -> Result<(), String> {
        let (cwd, extra_paths, project_env) = self.load_project_fs_context(project_id).await?;
        let rel = repo_rel_path.to_string();

        tokio::task::spawn_blocking(move || {
            let (repo_root, target) =
                resolve_repo_file_path(&cwd, &extra_paths, &project_env, &rel)?;
            reveal_file_in_explorer(&repo_root, &target)
        })
        .await
        .map_err(|e| format!("在资源管理器定位文件异常: {}", e))?
    }

    async fn run_git_write_op<T, F>(&self, project_id: &str, op: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce(
                PathBuf,
                Vec<String>,
                std::collections::BTreeMap<String, String>,
            ) -> Result<T, String>
            + Send
            + 'static,
    {
        let (cwd, extra_paths, project_env) = self.load_project_fs_context(project_id).await?;
        let cwd_probe = cwd.clone();
        let extra_probe = extra_paths.clone();
        let env_probe = project_env.clone();
        let repo_root = tokio::task::spawn_blocking(move || {
            resolve_repo_root(&cwd_probe, &extra_probe, &env_probe)
        })
        .await
        .map_err(|e| format!("解析 Git 仓库根目录异常: {}", e))??;

        let repo_lock = {
            let mut map = self.git_repo_locks.lock().unwrap();
            map.entry(repo_root)
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };

        let _guard = repo_lock.lock().await;
        tokio::task::spawn_blocking(move || op(cwd, extra_paths, project_env))
            .await
            .map_err(|e| format!("执行 Git 操作任务异常: {}", e))?
    }

    pub async fn git_stage_files(
        &self,
        project_id: &str,
        paths: Vec<String>,
        all_in_scope: bool,
        only_subdir: bool,
    ) -> Result<GitActionResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            stage_files(&cwd, &extra_paths, &project_env, &paths, all_in_scope, only_subdir)
        })
        .await
    }

    pub async fn git_unstage_files(
        &self,
        project_id: &str,
        paths: Vec<String>,
        all_in_scope: bool,
        only_subdir: bool,
    ) -> Result<GitActionResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            unstage_files(&cwd, &extra_paths, &project_env, &paths, all_in_scope, only_subdir)
        })
        .await
    }

    pub async fn git_discard_files(
        &self,
        project_id: &str,
        paths: Vec<String>,
    ) -> Result<GitActionResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            discard_file_changes(&cwd, &extra_paths, &project_env, &paths)
        })
        .await
    }

    pub async fn git_get_head_commit_message(&self, project_id: &str) -> Result<String, String> {
        let (cwd, extra_paths, project_env) = self.load_project_fs_context(project_id).await?;
        tokio::task::spawn_blocking(move || {
            get_head_commit_message(&cwd, &extra_paths, &project_env)
        })
        .await
        .map_err(|e| format!("读取上次提交说明异常: {}", e))?
    }

    pub async fn git_commit(
        &self,
        project_id: &str,
        message: String,
        amend: bool,
        stage_all_if_empty: bool,
        only_subdir: bool,
    ) -> Result<GitActionResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            commit_staged(
                &cwd,
                &extra_paths,
                &project_env,
                &message,
                amend,
                stage_all_if_empty,
                only_subdir,
            )
        })
        .await
    }

    pub async fn git_undo_last_commit(
        &self,
        project_id: &str,
    ) -> Result<GitUndoCommitResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            undo_last_commit(&cwd, &extra_paths, &project_env)
        })
        .await
    }

    pub async fn git_push(&self, project_id: &str) -> Result<GitActionResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            push_current_branch(&cwd, &extra_paths, &project_env)
        })
        .await
    }

    pub async fn git_pull(&self, project_id: &str) -> Result<GitActionResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            pull_current_branch(&cwd, &extra_paths, &project_env)
        })
        .await
    }

    pub async fn git_fetch(&self, project_id: &str) -> Result<GitActionResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            fetch_remote(&cwd, &extra_paths, &project_env)
        })
        .await
    }

    pub async fn get_git_file_diff(
        &self,
        project_id: &str,
        repo_rel_path: &str,
        mode: &str,
        commit_hash: Option<String>,
    ) -> Result<GitDiffResult, String> {
        let (cwd, extra_paths, project_env) = self.load_project_fs_context(project_id).await?;
        let rel = repo_rel_path.to_string();
        let mode_owned = mode.to_string();
        tokio::task::spawn_blocking(move || {
            inspect_file_diff(
                &cwd,
                &extra_paths,
                &project_env,
                &rel,
                &mode_owned,
                commit_hash.as_deref(),
            )
        })
        .await
        .map_err(|e| format!("读取文件 Diff 异常: {}", e))?
    }

    pub async fn git_list_branches(
        &self,
        project_id: &str,
    ) -> Result<Vec<GitBranchInfo>, String> {
        let (cwd, extra_paths, project_env) = self.load_project_fs_context(project_id).await?;
        tokio::task::spawn_blocking(move || list_branches(&cwd, &extra_paths, &project_env))
            .await
            .map_err(|e| format!("读取分支列表异常: {}", e))?
    }

    pub async fn git_switch_branch(
        &self,
        project_id: &str,
        branch_name: String,
        is_remote: bool,
    ) -> Result<GitActionResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            switch_branch(&cwd, &extra_paths, &project_env, &branch_name, is_remote)
        })
        .await
    }

    pub async fn git_create_branch(
        &self,
        project_id: &str,
        new_branch: String,
    ) -> Result<GitActionResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            create_and_switch_branch(&cwd, &extra_paths, &project_env, &new_branch)
        })
        .await
    }

    pub async fn git_list_stashes(
        &self,
        project_id: &str,
    ) -> Result<Vec<GitStashEntry>, String> {
        let (cwd, extra_paths, project_env) = self.load_project_fs_context(project_id).await?;
        tokio::task::spawn_blocking(move || list_stashes(&cwd, &extra_paths, &project_env))
            .await
            .map_err(|e| format!("读取 Stash 列表异常: {}", e))?
    }

    pub async fn git_stash_push(
        &self,
        project_id: &str,
        message: Option<String>,
        include_untracked: bool,
    ) -> Result<GitActionResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            stash_push(
                &cwd,
                &extra_paths,
                &project_env,
                message.as_deref(),
                include_untracked,
            )
        })
        .await
    }

    pub async fn git_stash_pop_or_apply(
        &self,
        project_id: &str,
        stash_ref: String,
        drop_after: bool,
    ) -> Result<GitActionResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            stash_pop_or_apply(&cwd, &extra_paths, &project_env, &stash_ref, drop_after)
        })
        .await
    }

    pub async fn git_stash_drop(
        &self,
        project_id: &str,
        stash_ref: String,
    ) -> Result<GitActionResult, String> {
        self.run_git_write_op(project_id, move |cwd, extra_paths, project_env| {
            stash_drop(&cwd, &extra_paths, &project_env, &stash_ref)
        })
        .await
    }

    pub(crate) async fn load_project_fs_context(
        &self,
        project_id: &str,
    ) -> Result<(PathBuf, Vec<String>, std::collections::BTreeMap<String, String>), String> {
        let cfg = self.config.read().await;
        let proj = cfg
            .projects
            .iter()
            .find(|p| p.id == project_id)
            .ok_or_else(|| format!("未找到项目 {}", project_id))?;
        Ok((
            PathBuf::from(&proj.cwd),
            proj.extra_paths.clone(),
            proj.env.clone(),
        ))
    }

    fn ensure_entry_lock(
        &self,
        project_id: &str,
        settings: &crate::config::AppSettings,
    ) -> Arc<Mutex<()>> {
        let mut entries = self.entries.lock().unwrap();
        let entry = entries
            .entry(project_id.to_string())
            .or_insert_with(|| {
                ProjectEntry::new(
                    project_id.to_string(),
                    settings.max_log_lines,
                    settings.max_log_bytes_per_project,
                )
            });
        Arc::clone(&entry.op_lock)
    }

    /// Update system tray tooltip only when `(running, total)` actually changed to avoid
    /// redundant synchronous `Shell_NotifyIconW` Explorer IPC stalls on the Win32 UI thread.
    pub fn sync_tray_tooltip(&self, app: &AppHandle) {
        let counts = self.count_active_projects();
        {
            let mut last = self.last_tray_counts.lock().unwrap();
            if *last == Some(counts) {
                return;
            }
            *last = Some(counts);
        }
        if let Some(tray) = app.tray_by_id(crate::tray::TRAY_ID) {
            let _ = tray.set_tooltip(Some(&format!(
                "DevDeck · 运行中 {} / {} · 单击托盘秒级唤醒",
                counts.0, counts.1
            )));
        }
    }

    fn emit_project_state(&self, state: &ProjectRuntimeState) {
        let maybe_app = self.app_handle.lock().unwrap().clone();
        if let Some(app) = maybe_app {
            let _ = app.emit("project-state-changed", state);
            self.sync_tray_tooltip(&app);
        }
    }

    fn emit_config_changed(&self) {
        if let Some(app) = self.app_handle.lock().unwrap().as_ref() {
            let _ = app.emit("workspace-config-changed", ());
        }
    }

    pub fn emit_toast(&self, kind: &str, title: String, message: String) {
        if let Some(app) = self.app_handle.lock().unwrap().as_ref() {
            let _ = app.emit(
                "devdeck-toast",
                ToastNoticeEvent {
                    kind: kind.to_string(),
                    title,
                    message,
                },
            );
        }
    }

    fn open_url_in_browser(&self, url: &str) {
        if let Some(app) = self.app_handle.lock().unwrap().as_ref() {
            use tauri_plugin_opener::OpenerExt;
            let _ = app.opener().open_url(url, None::<&str>);
        }
    }

    /// Helper for integration tests to inspect captured log lines directly.
    pub fn get_logs_snapshot(&self, project_id: &str) -> Vec<LogLine> {
        let entries = self.entries.lock().unwrap();
        entries
            .get(project_id)
            .map(|e| e.log_buffer.snapshot().0)
            .unwrap_or_default()
    }

    /// Helper for integration tests to inspect live Job PIDs of a project.
    pub fn get_project_job_pids(&self, project_id: &str) -> Vec<u32> {
        let entries = self.entries.lock().unwrap();
        entries
            .get(project_id)
            .and_then(|e| e.job.as_ref())
            .map(|j| j.query_active_pids())
            .unwrap_or_default()
    }

    /// Helper for integration tests to inspect whether auto-open browser has triggered in this run.
    pub fn was_browser_opened(&self, project_id: &str) -> bool {
        let entries = self.entries.lock().unwrap();
        entries
            .get(project_id)
            .map(|e| e.browser_opened_this_run)
            .unwrap_or(false)
    }

    /// Helper for integration tests to verify `group_tokens` leaves zero leaked tokens after orchestration.
    pub fn active_group_token_count(&self) -> usize {
        self.group_tokens.lock().unwrap().len()
    }
}

/// Heuristic check for frontend dev-server / bundler launch commands so the startup progress bar
/// appears immediately upon clicking Start (and auto-open waits for compile readiness).
fn is_likely_frontend_dev_command(cfg: &ProjectConfig) -> bool {
    let cmd_stem = std::path::Path::new(cfg.command.trim())
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(cfg.command.trim())
        .to_ascii_lowercase();

    const DIRECT_BUNDLERS: &[&str] = &[
        "vite",
        "webpack",
        "webpack-dev-server",
        "vue-cli-service",
        "next",
        "nuxt",
        "nuxi",
        "astro",
        "ng",
        "rspack",
        "rsbuild",
        "react-scripts",
        "umi",
        "craco",
        "taro",
        "parcel",
        "storybook",
    ];
    if DIRECT_BUNDLERS.iter().any(|&b| b == cmd_stem) {
        return true;
    }

    if matches!(cmd_stem.as_str(), "npm" | "pnpm" | "yarn" | "bun" | "npx") {
        let joined = cfg.args.join(" ").to_ascii_lowercase();
        if joined.contains("dev")
            || joined.contains("serve")
            || joined.contains("start")
            || joined.contains("vite")
            || joined.contains("webpack")
            || joined.contains("next")
            || joined.contains("nuxt")
            || joined.contains("storybook")
        {
            return true;
        }
    }

    if cmd_stem == "node" {
        let joined = cfg.args.join(" ").to_ascii_lowercase();
        if DIRECT_BUNDLERS.iter().any(|&b| joined.contains(b)) {
            return true;
        }
    }

    false
}

async fn wait_until_zero(flag: &AtomicBool, notify: &Notify) {
    loop {
        if flag.load(Ordering::Acquire) {
            return;
        }
        let notified = notify.notified();
        if flag.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
