pub mod config;
pub mod env_win;
pub mod git;
pub mod ports;
pub mod process;
pub mod scanner;
#[cfg(unix)]
pub mod sys_macos;
pub mod terminal;
pub mod tray;

use crate::config::{ConfigStore, UiState, WindowGeometry, WorkspaceConfig};
use crate::env_win::{DetectedIde, DetectedJdk};
use crate::git::{
    GitActionResult, GitBranchInfo, GitCommitFilesResult, GitDiffResult, GitSnapshot,
    GitStashEntry, GitSummary, GitUndoCommitResult,
};
use crate::ports::PortInfo;
use crate::process::log_buffer::LogStreamPayload;
use crate::process::{ProcessManager, StartResult, StopGroupResult, WorkspaceSnapshot};
use crate::scanner::ScannedProject;
use crate::terminal::{
    TerminalHostStatus, TerminalLaunchRequest, TerminalManager, TerminalSessionInfo,
    TerminalStreamPayload,
};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tauri::ipc::Channel;
use tauri::window::Color;
use tauri::{
    AppHandle, Emitter, Manager, State, Theme, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};

pub struct AppState {
    pub pm: Arc<ProcessManager>,
    pub terminals: Arc<TerminalManager>,
    pub is_quitting: AtomicBool,
    pub quit_in_progress: AtomicBool,
    pub window_building: AtomicBool,
    pub window_ready_pending: AtomicBool,
    pub pending_maximize: AtomicBool,
    pub window_build_gen: AtomicU64,
    pub minimize_to_tray: AtomicBool,
    pub release_webview_on_tray: AtomicBool,
}

impl AppState {
    pub fn sync_tray_flags(&self, cfg: &WorkspaceConfig) {
        self.minimize_to_tray
            .store(cfg.settings.minimize_to_tray, Ordering::Release);
        self.release_webview_on_tray
            .store(cfg.settings.release_webview_on_tray, Ordering::Release);
    }
}

// ============================================================================
// IPC Commands (100% aligned with DESIGN.md Section 6)
// ============================================================================

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformInfo {
    /// "macos" | "windows" | "linux"
    pub os: String,
    pub arch: String,
    pub is_macos: bool,
    pub is_windows: bool,
    pub default_shell: String,
    pub path_separator: String,
}

#[tauri::command]
fn get_platform_info() -> PlatformInfo {
    let os = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        std::env::consts::ARCH
    };
    PlatformInfo {
        os: os.to_string(),
        arch: arch.to_string(),
        is_macos: cfg!(target_os = "macos"),
        is_windows: cfg!(target_os = "windows"),
        default_shell: if cfg!(target_os = "macos") {
            "zsh".to_string()
        } else if cfg!(target_os = "windows") {
            "powershell".to_string()
        } else {
            "bash".to_string()
        },
        path_separator: if cfg!(target_os = "windows") {
            ";".to_string()
        } else {
            ":".to_string()
        },
    }
}

#[tauri::command]
async fn get_workspace_snapshot(state: State<'_, AppState>) -> Result<WorkspaceSnapshot, String> {
    Ok(state.pm.get_workspace_snapshot().await)
}

#[tauri::command]
async fn save_workspace_config(
    app: AppHandle,
    state: State<'_, AppState>,
    mut config: WorkspaceConfig,
) -> Result<(), String> {
    config.settings.theme = crate::config::normalize_theme(&config.settings.theme);
    let prev_cfg = state.pm.get_config().await;
    let groups_changed = prev_cfg.groups != config.groups;
    let next_project_ids: std::collections::HashSet<&str> =
        config.projects.iter().map(|p| p.id.as_str()).collect();
    let removed_project_ids: Vec<String> = prev_cfg
        .projects
        .iter()
        .filter(|p| !next_project_ids.contains(p.id.as_str()))
        .map(|p| p.id.clone())
        .collect();
    state.sync_tray_flags(&config);
    state.pm.save_workspace_config(config.clone()).await?;
    for removed_id in &removed_project_ids {
        state.terminals.kill_terminal(removed_id);
    }
    apply_window_theme_now(&app, &config.settings.theme);
    if groups_changed {
        tray::refresh_tray_menu(&app, &config);
    } else {
        state.pm.sync_tray_tooltip(&app);
    }
    Ok(())
}

#[tauri::command]
async fn set_window_theme(app: AppHandle, theme: String) -> Result<(), String> {
    apply_window_theme_now(&app, &theme);
    Ok(())
}

#[tauri::command]
async fn save_ui_state(state: State<'_, AppState>, ui_state: UiState) -> Result<(), String> {
    // Preserve persisted window geometry if the frontend doesn't pass it
    let mut merged = ui_state;
    if merged.window.is_none() {
        merged.window = state.pm.get_ui_state().await.window;
    }
    state.pm.save_ui_state(merged).await
}

#[tauri::command]
async fn scan_project_dir(path: String) -> Result<ScannedProject, String> {
    tokio::task::spawn_blocking(move || scanner::scan_project_dir(Path::new(&path)))
        .await
        .map_err(|e| format!("扫描目录任务异常: {}", e))?
}

#[tauri::command]
async fn start_project(
    state: State<'_, AppState>,
    id: String,
    skip_precheck: bool,
) -> Result<StartResult, String> {
    state.pm.start_project(&id, skip_precheck).await
}

#[tauri::command]
async fn stop_project(
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    state.pm.stop_project(&id).await
}

#[tauri::command]
async fn restart_project(
    state: State<'_, AppState>,
    id: String,
) -> Result<StartResult, String> {
    state.pm.restart_project(&id).await
}

#[tauri::command]
async fn start_group(
    state: State<'_, AppState>,
    group_id: String,
) -> Result<(), String> {
    state.pm.start_group(&group_id).await
}

#[tauri::command]
async fn stop_group(
    state: State<'_, AppState>,
    group_id: String,
) -> Result<StopGroupResult, String> {
    state.pm.stop_group(&group_id).await
}

#[tauri::command]
async fn subscribe_project_logs(
    state: State<'_, AppState>,
    id: String,
    on_log: Channel<LogStreamPayload>,
) -> Result<(), String> {
    let pm = Arc::clone(&state.pm);
    tokio::task::spawn_blocking(move || pm.subscribe_project_logs(id, on_log))
        .await
        .map_err(|e| format!("订阅日志流任务异常: {}", e))?
}

#[tauri::command]
async fn unsubscribe_project_logs(state: State<'_, AppState>) -> Result<(), String> {
    state.pm.unsubscribe_project_logs();
    Ok(())
}

#[tauri::command]
async fn clear_project_logs(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.pm.clear_project_logs(&id);
    Ok(())
}

#[tauri::command]
async fn reveal_main_window(app: AppHandle) -> Result<(), String> {
    reveal_main_window_now(&app);
    Ok(())
}

#[tauri::command]
async fn list_listening_ports(
    state: State<'_, AppState>,
    only_dev: bool,
) -> Result<Vec<PortInfo>, String> {
    Ok(state.pm.list_listening_ports(only_dev).await)
}

#[tauri::command]
async fn kill_process_safe(
    state: State<'_, AppState>,
    pid: u32,
    create_time: u64,
) -> Result<(), String> {
    state.pm.kill_process_safe(pid, create_time).await
}

#[tauri::command]
async fn open_in_editor(state: State<'_, AppState>, project_id: String) -> Result<(), String> {
    state.pm.open_in_editor(&project_id).await
}

#[tauri::command]
async fn detect_installed_ides() -> Result<Vec<DetectedIde>, String> {
    tokio::task::spawn_blocking(crate::env_win::detect_installed_ides)
        .await
        .map_err(|e| format!("探测本机 IDE 任务异常: {}", e))
}

#[tauri::command]
async fn detect_installed_jdks() -> Result<Vec<DetectedJdk>, String> {
    tokio::task::spawn_blocking(crate::env_win::detect_installed_jdks)
        .await
        .map_err(|e| format!("探测本机 JDK 任务异常: {}", e))
}

#[tauri::command]
async fn open_in_explorer(state: State<'_, AppState>, project_id: String) -> Result<(), String> {
    state.pm.open_in_explorer(&project_id).await
}

#[tauri::command]
async fn get_project_git_summary(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<GitSummary, String> {
    state.pm.get_project_git_summary(&project_id).await
}

#[tauri::command]
async fn get_project_git_snapshot(
    state: State<'_, AppState>,
    project_id: String,
    all_branches: bool,
    max_commits: Option<usize>,
) -> Result<GitSnapshot, String> {
    state
        .pm
        .get_project_git_snapshot(&project_id, all_branches, max_commits)
        .await
}

#[tauri::command]
async fn get_git_commit_files(
    state: State<'_, AppState>,
    project_id: String,
    commit_hash: String,
) -> Result<GitCommitFilesResult, String> {
    state
        .pm
        .get_git_commit_files(&project_id, &commit_hash)
        .await
}

#[tauri::command]
async fn open_git_file_in_editor(
    state: State<'_, AppState>,
    project_id: String,
    repo_rel_path: String,
) -> Result<(), String> {
    state
        .pm
        .open_git_file_in_editor(&project_id, &repo_rel_path)
        .await
}

#[tauri::command]
async fn reveal_git_file_in_explorer(
    state: State<'_, AppState>,
    project_id: String,
    repo_rel_path: String,
) -> Result<(), String> {
    state
        .pm
        .reveal_git_file_in_explorer(&project_id, &repo_rel_path)
        .await
}

#[tauri::command]
async fn git_stage_files(
    state: State<'_, AppState>,
    project_id: String,
    paths: Vec<String>,
    all_in_scope: bool,
    only_subdir: bool,
) -> Result<GitActionResult, String> {
    state
        .pm
        .git_stage_files(&project_id, paths, all_in_scope, only_subdir)
        .await
}

#[tauri::command]
async fn git_unstage_files(
    state: State<'_, AppState>,
    project_id: String,
    paths: Vec<String>,
    all_in_scope: bool,
    only_subdir: bool,
) -> Result<GitActionResult, String> {
    state
        .pm
        .git_unstage_files(&project_id, paths, all_in_scope, only_subdir)
        .await
}

#[tauri::command]
async fn git_discard_files(
    state: State<'_, AppState>,
    project_id: String,
    paths: Vec<String>,
) -> Result<GitActionResult, String> {
    state.pm.git_discard_files(&project_id, paths).await
}

#[tauri::command]
async fn git_get_head_commit_message(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<String, String> {
    state.pm.git_get_head_commit_message(&project_id).await
}

#[tauri::command]
async fn git_commit(
    state: State<'_, AppState>,
    project_id: String,
    message: String,
    amend: bool,
    stage_all_if_empty: bool,
    only_subdir: bool,
) -> Result<GitActionResult, String> {
    state
        .pm
        .git_commit(&project_id, message, amend, stage_all_if_empty, only_subdir)
        .await
}

#[tauri::command]
async fn git_undo_last_commit(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<GitUndoCommitResult, String> {
    state.pm.git_undo_last_commit(&project_id).await
}

#[tauri::command]
async fn git_push(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<GitActionResult, String> {
    state.pm.git_push(&project_id).await
}

#[tauri::command]
async fn git_pull(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<GitActionResult, String> {
    state.pm.git_pull(&project_id).await
}

#[tauri::command]
async fn git_fetch(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<GitActionResult, String> {
    state.pm.git_fetch(&project_id).await
}

#[tauri::command]
async fn get_git_file_diff(
    state: State<'_, AppState>,
    project_id: String,
    repo_rel_path: String,
    mode: String,
    commit_hash: Option<String>,
) -> Result<GitDiffResult, String> {
    state
        .pm
        .get_git_file_diff(&project_id, &repo_rel_path, &mode, commit_hash)
        .await
}

#[tauri::command]
async fn git_list_branches(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<Vec<GitBranchInfo>, String> {
    state.pm.git_list_branches(&project_id).await
}

#[tauri::command]
async fn git_switch_branch(
    state: State<'_, AppState>,
    project_id: String,
    branch_name: String,
    is_remote: bool,
) -> Result<GitActionResult, String> {
    state
        .pm
        .git_switch_branch(&project_id, branch_name, is_remote)
        .await
}

#[tauri::command]
async fn git_create_branch(
    state: State<'_, AppState>,
    project_id: String,
    new_branch: String,
) -> Result<GitActionResult, String> {
    state.pm.git_create_branch(&project_id, new_branch).await
}

#[tauri::command]
async fn git_list_stashes(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<Vec<GitStashEntry>, String> {
    state.pm.git_list_stashes(&project_id).await
}

#[tauri::command]
async fn git_stash_push(
    state: State<'_, AppState>,
    project_id: String,
    message: Option<String>,
    include_untracked: bool,
) -> Result<GitActionResult, String> {
    state
        .pm
        .git_stash_push(&project_id, message, include_untracked)
        .await
}

#[tauri::command]
async fn git_stash_pop_or_apply(
    state: State<'_, AppState>,
    project_id: String,
    stash_ref: String,
    drop_after: bool,
) -> Result<GitActionResult, String> {
    state
        .pm
        .git_stash_pop_or_apply(&project_id, stash_ref, drop_after)
        .await
}

#[tauri::command]
async fn git_stash_drop(
    state: State<'_, AppState>,
    project_id: String,
    stash_ref: String,
) -> Result<GitActionResult, String> {
    state.pm.git_stash_drop(&project_id, stash_ref).await
}

#[tauri::command]
async fn get_terminal_host_status(
    state: State<'_, AppState>,
    project_id: Option<String>,
) -> Result<TerminalHostStatus, String> {
    let cwd = if let Some(pid) = project_id.as_deref() {
        state
            .pm
            .load_project_fs_context(pid)
            .await
            .ok()
            .map(|(c, _, _)| c)
    } else {
        None
    };
    let terminals = Arc::clone(&state.terminals);
    tokio::task::spawn_blocking(move || terminals.get_host_status(cwd.as_deref()))
        .await
        .map_err(|e| format!("查询管理员终端状态异常: {}", e))
}

#[tauri::command]
async fn start_or_attach_terminal(
    state: State<'_, AppState>,
    project_id: String,
    shell: String,
    cols: u16,
    rows: u16,
    force_restart: bool,
    on_event: Channel<TerminalStreamPayload>,
) -> Result<TerminalSessionInfo, String> {
    let (cwd, extra_paths, project_env) = state.pm.load_project_fs_context(&project_id).await?;
    state
        .terminals
        .start_or_attach_terminal(
            TerminalLaunchRequest {
                project_id,
                cwd,
                shell,
                cols,
                rows,
                force_restart,
                extra_paths,
                project_env,
            },
            on_event,
        )
        .await
}

#[tauri::command]
async fn detach_terminal_stream(state: State<'_, AppState>) -> Result<(), String> {
    state.terminals.detach_subscriber();
    Ok(())
}

#[tauri::command]
async fn write_terminal_input(
    state: State<'_, AppState>,
    project_id: String,
    data: String,
) -> Result<(), String> {
    state.terminals.write_input(&project_id, &data)
}

#[tauri::command]
async fn resize_terminal(
    state: State<'_, AppState>,
    project_id: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    state.terminals.resize_terminal(&project_id, cols, rows)
}

#[tauri::command]
async fn clear_terminal_buffer(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<(), String> {
    state.terminals.clear_terminal_buffer(&project_id);
    Ok(())
}

#[tauri::command]
async fn kill_terminal(state: State<'_, AppState>, project_id: String) -> Result<(), String> {
    state.terminals.kill_terminal(&project_id);
    Ok(())
}

// ============================================================================
// Main Window Creation / Async Rebuild + Logical DPI Geometry Persistence
// ============================================================================

/// Capture current logical-pixel window geometry (Iron Law #5: never persist physical pixels or -32000).
pub fn capture_logical_geometry(win: &WebviewWindow) -> Option<WindowGeometry> {
    if win.is_minimized().unwrap_or(false) {
        return None;
    }
    let scale = win.scale_factor().unwrap_or(1.0);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let maximized = win.is_maximized().unwrap_or(false);
    let inner_phys = win.inner_size().ok()?;
    let pos_phys = win.outer_position().ok()?;
    let inner_log = inner_phys.to_logical::<f64>(scale);
    let pos_log = pos_phys.to_logical::<f64>(scale);

    let geo = WindowGeometry {
        x: pos_log.x,
        y: pos_log.y,
        width: inner_log.width,
        height: inner_log.height,
        maximized,
    };
    if geo.is_valid() {
        Some(geo)
    } else {
        None
    }
}

/// Validate saved logical coordinates against currently attached monitors so disconnected screens
/// never place the rebuilt window off-screen.
fn is_geometry_on_any_monitor(app: &AppHandle, geo: &WindowGeometry) -> bool {
    let Ok(monitors) = app.available_monitors() else {
        return true;
    };
    if monitors.is_empty() {
        return true;
    }
    monitors.iter().any(|m| {
        let scale = m.scale_factor();
        let pos = m.position().to_logical::<f64>(scale);
        let size = m.size().to_logical::<f64>(scale);
        let right = pos.x + size.width;
        let bottom = pos.y + size.height;
        let win_right = geo.x + geo.width;
        let win_bottom = geo.y + geo.height;
        // Require meaningful overlap (at least 100px visible)
        win_right > pos.x + 100.0
            && geo.x < right - 100.0
            && win_bottom > pos.y + 80.0
            && geo.y < bottom - 80.0
    })
}

/// Reveal the off-screen hydrated WebView2 window atomically so Windows DWM plays its
/// open animation only AFTER the first rendered frame is committed (zero blank flash / frame drop).
pub fn reveal_main_window_now(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state
        .window_ready_pending
        .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    let should_maximize = state.pending_maximize.swap(false, Ordering::AcqRel);
    if let Some(win) = app.get_webview_window("main") {
        if should_maximize {
            let _ = win.maximize();
            let _ = win.show();
        } else {
            let _ = win.show();
        }
        let _ = win.set_focus();
        state.pm.set_window_open(true);
    }
}

/// Map persisted theme ID to native Win32/WebView2 theme and first-frame background color
/// to eliminate dark/light flashes during initial boot and tray-wake window reconstruction.
pub fn window_appearance_for_theme(theme: &str) -> (Theme, Color) {
    let normalized = crate::config::normalize_theme(theme);
    match normalized.as_str() {
        "warm-oat" => (Theme::Light, Color(252, 251, 249, 255)),
        "cloud-blue" | "dusty-rose" | "pale-sage" => (Theme::Light, Color(255, 255, 255, 255)),
        _ => (Theme::Dark, Color(15, 15, 18, 255)),
    }
}

fn apply_window_theme_now(app: &AppHandle, theme: &str) {
    if let Some(win) = app.get_webview_window("main") {
        let (native_theme, bg_color) = window_appearance_for_theme(theme);
        let _ = win.set_theme(Some(native_theme));
        let _ = win.set_background_color(Some(bg_color));
    }
}

/// Iron Law #1 & #5: Asynchronously show existing main window or rebuild a fresh WebView2 window
/// guarded by `AtomicBool` against re-entrant clicks.
pub async fn show_or_rebuild_main_window(app: &AppHandle) {
    let state = app.state::<AppState>();

    if let Some(existing) = app.get_webview_window("main") {
        if state.window_ready_pending.load(Ordering::Acquire) {
            return;
        }
        state.pm.set_window_open(true);
        let _ = existing.unminimize();
        let _ = existing.show();
        let _ = existing.set_focus();
        let _ = app.emit("main-window-woken", ());
        return;
    }

    if state
        .window_building
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    struct BuildGuard<'a>(&'a AtomicBool);
    impl Drop for BuildGuard<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let _guard = BuildGuard(&state.window_building);

    let saved_geo = state.pm.get_ui_state().await.window;
    let valid_geo = saved_geo.filter(|g| g.is_valid() && is_geometry_on_any_monitor(app, g));

    let (w, h, pos, maximized) = match valid_geo {
        Some(g) => (g.width, g.height, Some((g.x, g.y)), g.maximized),
        None => (1240.0, 800.0, None, false),
    };

    let theme_id = crate::config::normalize_theme(&state.pm.get_config().await.settings.theme);
    let (native_theme, bg_color) = window_appearance_for_theme(&theme_id);
    let init_theme_script = format!(
        "(function(t){{var a=function(){{if(document.documentElement){{document.documentElement.dataset.theme=t;return true;}}return false;}};if(!a()){{var o=new MutationObserver(function(){{if(a())o.disconnect();}});o.observe(document,{{childList:true}});document.addEventListener('DOMContentLoaded',a,{{once:true}});}}}})({:?});",
        theme_id
    );

    let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("DevDeck")
        .inner_size(w, h)
        .min_inner_size(920.0, 600.0)
        .shadow(true)
        .theme(Some(native_theme))
        .background_color(bg_color)
        .initialization_script(&init_theme_script)
        .visible(false);

    // macOS: keep native traffic lights overlaid on the custom chrome (titleBarStyle Overlay),
    // so users get standard close/minimize/zoom controls with native fullscreen gestures.
    #[cfg(target_os = "macos")]
    {
        builder = builder
            .decorations(true)
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true);
    }
    #[cfg(not(target_os = "macos"))]
    {
        builder = builder.decorations(false);
    }

    if let Some((x, y)) = pos {
        builder = builder.position(x, y);
    } else {
        builder = builder.center();
    }

    let gen = state.window_build_gen.fetch_add(1, Ordering::AcqRel) + 1;
    state.pending_maximize.store(maximized, Ordering::Release);
    state.window_ready_pending.store(true, Ordering::Release);

    match builder.build() {
        Ok(win) => {
            attach_main_window_events(app.clone(), &win);
            state.pm.set_window_open(true);

            // Safety fallback: reveal automatically after 450ms if frontend handshake hasn't fired yet
            let app_watchdog = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(450)).await;
                let st = app_watchdog.state::<AppState>();
                if st.window_build_gen.load(Ordering::Acquire) == gen {
                    reveal_main_window_now(&app_watchdog);
                }
            });
        }
        Err(err) => {
            state.window_ready_pending.store(false, Ordering::Release);
            state.pending_maximize.store(false, Ordering::Release);
            eprintln!("[DevDeck] Failed to rebuild main window: {}", err);
        }
    }
}

fn attach_main_window_events(app: AppHandle, win: &WebviewWindow) {
    let win_clone = win.clone();
    win.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            // Persist logical pixels before hiding/destroying
            if let Some(geo) = capture_logical_geometry(&win_clone) {
                let app_save = app.clone();
                tauri::async_runtime::spawn(async move {
                    app_save.state::<AppState>().pm.update_window_geometry(geo).await;
                });
            }

            let state = app.state::<AppState>();
            let minimize_to_tray = state.minimize_to_tray.load(Ordering::Acquire);
            let release_webview = state.release_webview_on_tray.load(Ordering::Acquire);

            if minimize_to_tray {
                if release_webview {
                    // Allow window to destroy cleanly so WebView2 releases ~100MB RAM!
                    // `RunEvent::ExitRequested` keeps Rust core alive in tray (<10MB).
                    state.pm.set_window_open(false);
                } else {
                    api.prevent_close();
                    let _ = win_clone.hide();
                    state.pm.set_window_open(false);
                }
            } else {
                api.prevent_close();
                let app_quit = app.clone();
                tauri::async_runtime::spawn(async move {
                    tray::request_graceful_app_quit(&app_quit).await;
                });
            }
        }
        WindowEvent::Destroyed => {
            let state = app.state::<AppState>();
            state.window_ready_pending.store(false, Ordering::Release);
            state.pending_maximize.store(false, Ordering::Release);
            state.pm.set_window_open(false);
            state.terminals.detach_subscriber();
        }
        _ => {}
    });
}

// ============================================================================
// Tauri Application Entrypoint
// ============================================================================

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let start_minimized = std::env::args().any(|a| a == "--minimized");

    let config_store = ConfigStore::resolve_default();
    let initial_config = config_store.load_config();
    let pm = ProcessManager::new(config_store);
    let terminals = TerminalManager::new();

    let app_state = AppState {
        pm: Arc::clone(&pm),
        terminals: Arc::clone(&terminals),
        is_quitting: AtomicBool::new(false),
        quit_in_progress: AtomicBool::new(false),
        window_building: AtomicBool::new(false),
        window_ready_pending: AtomicBool::new(false),
        pending_maximize: AtomicBool::new(false),
        window_build_gen: AtomicU64::new(0),
        minimize_to_tray: AtomicBool::new(initial_config.settings.minimize_to_tray),
        release_webview_on_tray: AtomicBool::new(initial_config.settings.release_webview_on_tray),
    };

    let app = tauri::Builder::default()
        // Iron Law #4: Single instance lock wakes existing instance window on relaunch
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            let app_clone = app.clone();
            tauri::async_runtime::spawn(async move {
                show_or_rebuild_main_window(&app_clone).await;
            });
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            get_platform_info,
            get_workspace_snapshot,
            save_workspace_config,
            set_window_theme,
            save_ui_state,
            scan_project_dir,
            start_project,
            stop_project,
            restart_project,
            start_group,
            stop_group,
            subscribe_project_logs,
            unsubscribe_project_logs,
            clear_project_logs,
            reveal_main_window,
            list_listening_ports,
            kill_process_safe,
            open_in_editor,
            detect_installed_ides,
            detect_installed_jdks,
            open_in_explorer,
            get_project_git_summary,
            get_project_git_snapshot,
            get_git_commit_files,
            open_git_file_in_editor,
            reveal_git_file_in_explorer,
            git_stage_files,
            git_unstage_files,
            git_discard_files,
            git_get_head_commit_message,
            git_commit,
            git_undo_last_commit,
            git_push,
            git_pull,
            git_fetch,
            get_git_file_diff,
            git_list_branches,
            git_switch_branch,
            git_create_branch,
            git_list_stashes,
            git_stash_push,
            git_stash_pop_or_apply,
            git_stash_drop,
            get_terminal_host_status,
            start_or_attach_terminal,
            detach_terminal_stream,
            write_terminal_input,
            resize_terminal,
            clear_terminal_buffer,
            kill_terminal,
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let state = app.state::<AppState>();
            state.pm.attach_app_handle(handle.clone());

            // macOS requires a standard application menu for Cmd+C / Cmd+V / Cmd+A / Cmd+Z
            // clipboard shortcuts inside WKWebView text inputs.
            #[cfg(target_os = "macos")]
            {
                let menu = tauri::menu::Menu::default(app.handle())?;
                app.set_menu(menu)?;
            }

            tray::setup_system_tray(&handle, &initial_config)?;

            // When launched with `--minimized` (auto-start on boot), skip creating WebView2
            // and enter ultra-lightweight (<10MB) tray mode directly.
            if !start_minimized {
                let handle_win = handle.clone();
                tauri::async_runtime::spawn(async move {
                    show_or_rebuild_main_window(&handle_win).await;
                });
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building DevDeck Tauri application");

    // Iron Law #2: Intercept ExitRequested so destroying the only window keeps the tray daemon alive.
    // On macOS, Cmd+Q arrives as ExitRequested { code: None }: route it through the same graceful
    // quit confirmation + process-tree shutdown used by the tray "退出 DevDeck" action.
    app.run(|app_handle, event| match event {
        tauri::RunEvent::ExitRequested { api, code, .. } => {
            let state = app_handle.state::<AppState>();
            if !state.is_quitting.load(Ordering::Acquire) {
                api.prevent_exit();
                #[cfg(target_os = "macos")]
                if code.is_none() {
                    let app_quit = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        tray::request_graceful_app_quit(&app_quit).await;
                    });
                }
                #[cfg(not(target_os = "macos"))]
                let _ = code;
            }
        }
        // macOS Dock icon click: rebuild / reveal the main window if none is visible.
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen {
            has_visible_windows,
            ..
        } => {
            if !has_visible_windows {
                let app_wake = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    show_or_rebuild_main_window(&app_wake).await;
                });
            }
        }
        _ => {}
    });
}
