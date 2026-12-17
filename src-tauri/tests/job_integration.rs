#![cfg(windows)]
// Windows-only integration test: exercises Win32 Job Objects, named pipes and UAC-less `cmd.exe` wrappers.
// POSIX equivalents live in `src-tauri/src/process/job_unix.rs` unit tests.

use devdeck_lib::config::{ConfigStore, ProjectConfig, ProjectGroup, WorkspaceConfig};
use devdeck_lib::process::{ProcessManager, ProjectStatus, StartResult};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

fn devdeck_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_devdeck"))
}

#[cfg(windows)]
fn is_pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code: u32 = 0;
        let alive = GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE;
        let _ = CloseHandle(h);
        alive
    }
}

/// Verifies:
/// 1. `.cmd` wrapper in a directory WITH SPACES (`cmd.exe /d /s /c ""...""`)
/// 2. Multi-level process tree (`cmd.exe -> node.exe -> grandchild node.exe`) atomically trapped in Win32 Job Object
/// 3. Dual-stack `GetExtendedTcpTable` + Job PID intersection detects grandchild's listening port
/// 4. Overlapped named pipes decode UTF-8 + ANSI logs without blocking threads
/// 5. Real `devdeck.exe --internal-ctrl-c <pid> <create_time>` + IOCP ACTIVE_PROCESS_ZERO tears down ENTIRE tree with zero survivors
#[tokio::test]
async fn test_job_object_multilevel_cmd_space_path_port_detection_and_graceful_cleanup() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let proj_dir = tmp.path().join("my workspace dir").join("app with spaces");
    fs::create_dir_all(&proj_dir).unwrap();

    // Grandchild HTTP server listening on an ephemeral port and handling SIGINT gracefully
    let server_js = proj_dir.join("server.js");
    fs::write(
        &server_js,
        r#"
const http = require('http');
const server = http.createServer((req, res) => res.end('ok'));
server.listen(0, '127.0.0.1', () => {
  const port = server.address().port;
  console.log('\x1b[32m服务就绪\x1b[0m Local: http://0.0.0.0:' + port + '/');
});
process.on('SIGINT', () => {
  console.log('收到 SIGINT 优雅退出');
  server.close(() => process.exit(0));
  setTimeout(() => process.exit(0), 200);
});
"#,
    )
    .unwrap();

    // Parent wrapper spawns grandchild node.exe so tree is: cmd.exe -> node.exe (parent) -> node.exe (grandchild)
    let parent_js = proj_dir.join("parent.js");
    fs::write(
        &parent_js,
        r#"
const { spawn } = require('child_process');
const path = require('path');
const child = spawn(process.execPath, [path.join(__dirname, 'server.js')], { stdio: 'inherit' });
process.on('SIGINT', () => {
  child.kill('SIGINT');
});
child.on('exit', (code) => process.exit(code || 0));
"#,
    )
    .unwrap();

    // Batch script with spaces in its own filename!
    let wrapper_cmd = proj_dir.join("start dev.cmd");
    fs::write(&wrapper_cmd, "@echo off\r\nnode \"%~dp0parent.js\" %*\r\n").unwrap();

    let store = ConfigStore::with_dir(cfg_dir);
    let mut cfg = WorkspaceConfig::default();
    cfg.projects.push(ProjectConfig {
        id: "prj_tree".into(),
        name: "tree-test".into(),
        cwd: proj_dir.to_string_lossy().to_string(),
        command: wrapper_cmd.to_string_lossy().to_string(),
        args: vec!["--tag".into(), "a&b".into()],
        stop_command: None,
        stop_timeout_ms: 4000,
        extra_paths: vec![],
        env: BTreeMap::new(),
        expected_port: None,
        auto_open_browser: false,
    });
    store.save_config(&cfg).unwrap();

    let pm = ProcessManager::new(store);
    pm.set_ctrl_c_helper_override(Some(devdeck_bin()));

    let res = pm.start_project("prj_tree", false).await.unwrap();
    assert!(matches!(res, StartResult::Started { .. }));

    // Wait up to 8s for grandchild to bind its TCP port and be detected by dual-stack scan + Job PID intersection
    let mut detected_port = None;
    let mut recorded_pids: Vec<u32> = Vec::new();

    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        pm.refresh_managed_project_ports().await;
        let pids = pm.get_project_job_pids("prj_tree");
        if pids.len() > recorded_pids.len() {
            recorded_pids = pids;
        }
        let snap = pm.get_workspace_snapshot().await;
        let st = snap.states.get("prj_tree").unwrap();
        if let Some(p) = st.primary_port {
            detected_port = Some(p);
            break;
        }
    }

    assert!(
        detected_port.is_some(),
        "Expected Job PID intersection + dual-stack LISTEN scan to detect grandchild port; logs={:?}",
        pm.get_logs_snapshot("prj_tree")
    );
    assert!(
        recorded_pids.len() >= 2,
        "Expected multi-level process tree (cmd + node + grandchild) in Job Object, got pids={:?}",
        recorded_pids
    );

    // Check UTF-8 Chinese log capture and 0.0.0.0 -> localhost rewrite
    let snap_running = pm.get_workspace_snapshot().await;
    let st_running = snap_running.states.get("prj_tree").unwrap();
    assert_eq!(st_running.status, ProjectStatus::Running);
    assert!(
        st_running
            .access_url
            .as_deref()
            .unwrap_or("")
            .starts_with("http://localhost:"),
        "Expected 0.0.0.0 to be rewritten to localhost, got {:?}",
        st_running.access_url
    );
    let logs = pm.get_logs_snapshot("prj_tree");
    assert!(
        logs.iter().any(|l| l.text.contains("服务就绪")),
        "Expected UTF-8 Chinese text in captured Overlapped pipe logs: {:?}",
        logs
    );

    // Graceful stop via real `devdeck.exe --internal-ctrl-c <pid> <create_time>` + IOCP ACTIVE_PROCESS_ZERO
    pm.stop_project("prj_tree").await.unwrap();

    let snap_stopped = pm.get_workspace_snapshot().await;
    let st_stopped = snap_stopped.states.get("prj_tree").unwrap();
    assert_eq!(st_stopped.status, ProjectStatus::Stopped);
    assert!(pm.get_project_job_pids("prj_tree").is_empty());

    // Confirm ZERO zombie processes remain from the entire multi-level tree!
    tokio::time::sleep(Duration::from_millis(150)).await;
    for pid in recorded_pids {
        assert!(
            !is_pid_alive(pid),
            "Zombie survivor process detected after Job Object cleanup: PID {}",
            pid
        );
    }
}

/// Verifies:
/// 1. Multi-group shared service protection during `stop_group`
/// 2. Concurrent `HANDLE_LIST` isolation (stopping Project A while Project B runs does not leak handles or block EOF)
#[tokio::test]
async fn test_shared_service_group_protection_and_concurrent_handle_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&work_dir).unwrap();

    let keepalive_js = work_dir.join("keepalive.js");
    fs::write(
        &keepalive_js,
        r#"
console.log('worker started: ' + process.argv[2]);
process.on('SIGINT', () => process.exit(0));
setInterval(() => {}, 60000);
"#,
    )
    .unwrap();

    let make_proj = |id: &str, name: &str| ProjectConfig {
        id: id.into(),
        name: name.into(),
        cwd: work_dir.to_string_lossy().to_string(),
        command: "node".into(),
        args: vec![keepalive_js.to_string_lossy().to_string(), name.into()],
        stop_command: None,
        stop_timeout_ms: 3000,
        extra_paths: vec![],
        env: BTreeMap::new(),
        expected_port: None,
        auto_open_browser: false,
    };

    let store = ConfigStore::with_dir(cfg_dir);
    let cfg = WorkspaceConfig {
        projects: vec![
            make_proj("api", "api-server"),
            make_proj("web_a", "admin-web"),
            make_proj("web_b", "miniapp-bff"),
        ],
        groups: vec![
            ProjectGroup {
                id: "grp_a".into(),
                name: "电商联调".into(),
                project_ids: vec!["api".into(), "web_a".into()],
            },
            ProjectGroup {
                id: "grp_b".into(),
                name: "小程序联调".into(),
                project_ids: vec!["api".into(), "web_b".into()],
            },
        ],
        ..Default::default()
    };
    store.save_config(&cfg).unwrap();

    let pm = ProcessManager::new(store);
    pm.set_ctrl_c_helper_override(Some(devdeck_bin()));

    // Start Group A and Group B (api-server must be reused without restarting!)
    pm.start_group("grp_a").await.unwrap();
    pm.start_group("grp_b").await.unwrap();

    let snap1 = pm.get_workspace_snapshot().await;
    assert!(snap1.states["api"].status.is_active());
    assert!(snap1.states["web_a"].status.is_active());
    assert!(snap1.states["web_b"].status.is_active());

    // Stop Group A: `web_a` must stop cleanly, `api` MUST be skipped because Group B (`web_b`) is still active!
    let stop_a = pm.stop_group("grp_a").await.unwrap();
    assert_eq!(stop_a.stopped_ids, vec!["web_a"]);
    assert_eq!(stop_a.skipped_shared.len(), 1);
    assert_eq!(stop_a.skipped_shared[0].project_id, "api");
    assert_eq!(stop_a.skipped_shared[0].active_groups, vec!["小程序联调"]);

    let snap2 = pm.get_workspace_snapshot().await;
    assert_eq!(snap2.states["web_a"].status, ProjectStatus::Stopped);
    assert!(snap2.states["api"].status.is_active());
    assert!(snap2.states["web_b"].status.is_active());

    // Stop Group B: now no other active group depends on `api`, so BOTH `web_b` and `api` stop cleanly!
    let stop_b = pm.stop_group("grp_b").await.unwrap();
    assert_eq!(stop_b.stopped_ids, vec!["web_b", "api"]);
    assert!(stop_b.skipped_shared.is_empty());

    let snap3 = pm.get_workspace_snapshot().await;
    assert_eq!(snap3.states["api"].status, ProjectStatus::Stopped);
    assert_eq!(snap3.states["web_b"].status, ProjectStatus::Stopped);
}

/// Verifies `--internal-ctrl-c <pid> <create_time>` runs BEFORE single-instance lock
/// and rejects mismatched `create_time` (anti PID-reuse TOCTOU protection) with exit code 3.
#[test]
fn test_internal_ctrl_c_rejects_mismatched_create_time() {
    let my_pid = std::process::id();
    let status = Command::new(devdeck_bin())
        .args(["--internal-ctrl-c", &my_pid.to_string(), "123456789"])
        .status()
        .unwrap();
    assert_eq!(
        status.code(),
        Some(3),
        "Expected exit code 3 when process creation time mismatches (PID reuse guard)"
    );
}

/// Verifies:
/// 1. 2ms dual-stack pre-check catches an occupied expectedPort and returns `StartResult::Conflict`
/// 2. `skip_precheck = true` allows launching on an alternate port and flags `port_shifted = true`
/// 3. `kill_process_safe` blocks managed project PIDs, system PID 4, own PID, and mismatched create_time
/// 4. Tier-1 custom `stopCommand` executes cleanly before Job teardown
#[tokio::test]
async fn test_precheck_conflict_port_shift_stop_command_and_safe_kill_guards() {
    use devdeck_lib::config::StopCommand;
    use std::net::TcpListener;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&work_dir).unwrap();

    // Occupy an ephemeral port with a real listener inside this test process
    let blocker = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let occupied_port = blocker.local_addr().unwrap().port();

    // Server tries requested port, shifts to ephemeral port if busy
    let shift_js = work_dir.join("shift_server.js");
    fs::write(
        &shift_js,
        r#"
const http = require('http');
const server = http.createServer((req, res) => res.end('ok'));
server.listen(0, '127.0.0.1', () => {
  console.log('READY http://127.0.0.1:' + server.address().port);
});
process.on('SIGINT', () => server.close(() => process.exit(0)));
"#,
    )
    .unwrap();

    let stop_marker = work_dir.join("stop_cmd_ran.txt");
    let stop_script = work_dir.join("custom_stop.js");
    fs::write(
        &stop_script,
        format!(
            "require('fs').writeFileSync({}, 'stopped-cleanly'); console.log('custom stop done');",
            serde_json::to_string(&stop_marker.to_string_lossy().to_string()).unwrap()
        ),
    )
    .unwrap();

    let store = ConfigStore::with_dir(cfg_dir);
    let mut cfg = WorkspaceConfig::default();
    cfg.projects.push(ProjectConfig {
        id: "prj_shift".into(),
        name: "shift-web".into(),
        cwd: work_dir.to_string_lossy().to_string(),
        command: "node".into(),
        args: vec![shift_js.to_string_lossy().to_string()],
        stop_command: Some(StopCommand {
            program: "node".into(),
            args: vec![stop_script.to_string_lossy().to_string()],
            timeout_ms: 5000,
        }),
        stop_timeout_ms: 3000,
        extra_paths: vec![],
        env: BTreeMap::new(),
        expected_port: Some(occupied_port),
        auto_open_browser: false,
    });
    store.save_config(&cfg).unwrap();

    let pm = ProcessManager::new(store);
    pm.set_ctrl_c_helper_override(Some(devdeck_bin()));

    // 1. Pre-check must catch conflict on `occupied_port`
    let first = pm.start_project("prj_shift", false).await.unwrap();
    match first {
        StartResult::Conflict { conflict, .. } => {
            assert_eq!(conflict.port, occupied_port);
            assert_eq!(conflict.pid, Some(std::process::id()));
        }
        other => panic!("Expected StartResult::Conflict, got {:?}", other),
    }

    // 2. Skip pre-check -> launches on another port and sets `port_shifted = true`
    let second = pm.start_project("prj_shift", true).await.unwrap();
    assert!(matches!(second, StartResult::Started { .. }));

    let mut shifted = false;
    let mut child_pid = None;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(150)).await;
        pm.refresh_managed_project_ports().await;
        let snap = pm.get_workspace_snapshot().await;
        let st = &snap.states["prj_shift"];
        if st.primary_port.is_some() {
            shifted = st.port_shifted;
            child_pid = st.pid;
            break;
        }
    }
    assert!(shifted, "Expected port_shifted = true when actual port differs from expectedPort");

    // 3. Safe-kill guardrails must block managed project PID, own PID, and System PID 4
    let managed_pid = child_pid.expect("running project must have PID");
    assert!(pm.kill_process_safe(managed_pid, 0).await.is_err());
    assert!(pm.kill_process_safe(std::process::id(), 0).await.is_err());
    assert!(pm.kill_process_safe(4, 0).await.is_err());

    // 4. Stopping executes Tier-1 `stopCommand` before tearing down the Job
    pm.stop_project("prj_shift").await.unwrap();
    assert!(
        stop_marker.exists(),
        "Expected Tier-1 custom stopCommand to execute during graceful shutdown"
    );

    drop(blocker);
}

/// Verifies `start_group` launches all projects in order immediately without blocking
/// on backend port LISTEN readiness.
#[tokio::test]
async fn test_start_group_launches_projects_immediately_without_waiting_for_port() {
    use std::net::TcpListener;
    use std::time::Instant;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&work_dir).unwrap();

    let free_port = {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        l.local_addr().unwrap().port()
    };

    let backend_js = work_dir.join("backend.js");
    fs::write(
        &backend_js,
        format!(
            r#"
const http = require('http');
const server = http.createServer((req, res) => res.end('api'));
setTimeout(() => {{
  server.listen({}, '127.0.0.1', () => console.log('API READY http://127.0.0.1:{}'));
}}, 800);
process.on('SIGINT', () => server.close(() => process.exit(0)));
"#,
            free_port, free_port
        ),
    )
    .unwrap();

    let frontend_js = work_dir.join("frontend.js");
    fs::write(
        &frontend_js,
        r#"
console.log('FRONTEND STARTED');
process.on('SIGINT', () => process.exit(0));
setInterval(() => {}, 60000);
"#,
    )
    .unwrap();

    let store = ConfigStore::with_dir(cfg_dir);
    let cfg = WorkspaceConfig {
        projects: vec![
            ProjectConfig {
                id: "be".into(),
                name: "api".into(),
                cwd: work_dir.to_string_lossy().to_string(),
                command: "node".into(),
                args: vec![backend_js.to_string_lossy().to_string()],
                stop_command: None,
                stop_timeout_ms: 3000,
                extra_paths: vec![],
                env: BTreeMap::new(),
                expected_port: Some(free_port),
                auto_open_browser: false,
            },
            ProjectConfig {
                id: "fe".into(),
                name: "web".into(),
                cwd: work_dir.to_string_lossy().to_string(),
                command: "node".into(),
                args: vec![frontend_js.to_string_lossy().to_string()],
                stop_command: None,
                stop_timeout_ms: 3000,
                extra_paths: vec![],
                env: BTreeMap::new(),
                expected_port: None,
                auto_open_browser: false,
            },
        ],
        groups: vec![ProjectGroup {
            id: "grp_ready".into(),
            name: "一键启动测试".into(),
            project_ids: vec!["be".into(), "fe".into()],
        }],
        ..Default::default()
    };
    store.save_config(&cfg).unwrap();

    let pm = ProcessManager::new(store);
    pm.set_ctrl_c_helper_override(Some(devdeck_bin()));

    let t0 = Instant::now();
    pm.start_group("grp_ready").await.unwrap();
    let elapsed = t0.elapsed();

    // Must launch both projects immediately without waiting for backend's 800ms delayed LISTEN
    assert!(
        elapsed < Duration::from_secs(3),
        "Expected start_group to launch projects immediately without port wait, took {:?}",
        elapsed
    );

    let snap = pm.get_workspace_snapshot().await;
    assert!(snap.states["be"].status.is_active());
    assert!(snap.states["fe"].status.is_active());

    pm.stop_all_projects_gracefully().await;
    let snap_after = pm.get_workspace_snapshot().await;
    assert_eq!(snap_after.states["be"].status, ProjectStatus::Stopped);
    assert_eq!(snap_after.states["fe"].status, ProjectStatus::Stopped);
}

/// Verifies:
/// 1. Webpack dev server binding its TCP port and printing Loopback URL BEFORE compilation finishes
///    does NOT prematurely auto-open the browser.
/// 2. Repetitive `<s> [webpack.Progress] XX% ...` lines are absorbed into structured `build_progress`
///    and suppressed from flooding the log viewport.
/// 3. Once `DONE  Compiled successfully` arrives, `build_progress` reaches 100% (`ready`),
///    status promotes to `Running`, and browser auto-open fires cleanly AFTER build completion.
#[tokio::test]
async fn test_webpack_progress_suppression_and_browser_opens_only_after_compile_done() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&work_dir).unwrap();

    let finish_flag = work_dir.join("finish.flag");
    let mock_webpack = work_dir.join("mock_webpack_dev.js");
    fs::write(
        &mock_webpack,
        r#"
const fs = require('fs');
const path = require('path');
const http = require('http');
const finishFlag = path.join(__dirname, 'finish.flag');
const server = http.createServer((req, res) => res.end('ok'));
server.listen(0, '127.0.0.1', () => {
  const port = server.address().port;
  console.log(' INFO  Starting development server...');
  console.log('<i> [webpack-dev-server] Project is running at:');
  console.log('<i> [webpack-dev-server] Loopback: http://localhost:' + port + '/');

  // Emit initial progress immediately so building state is deterministically observable on slow CI VMs
  console.error('<s> [webpack.Progress] 14% building 100/1100 modules 6 active D:\\work\\app\\src\\main.ts');
  console.error('<s> [webpack.Progress] 26% building 250/1100 modules 12 active D:\\work\\app\\node_modules\\echarts\\lib\\component\\brush.js');

  let step = 3;
  const startedAt = Date.now();
  const timer = setInterval(() => {
    if (fs.existsSync(finishFlag) || Date.now() - startedAt > 15000) {
      clearInterval(timer);
      console.error('<s> [webpack.Progress] 100%');
      console.log(' DONE  Compiled successfully in 1100ms');
      console.log('  App running at:');
      console.log('  - Local:   http://localhost:' + port + '/');
      return;
    }
    step += 1;
    const pct = Math.min(94, 26 + step * 3);
    console.error(
      '<s> [webpack.Progress] ' + pct + '% building ' + (step * 50) + '/1100 modules 12 active D:\\work\\app\\node_modules\\echarts\\lib\\component\\brush.js'
    );
  }, 50);
});
process.on('SIGINT', () => server.close(() => process.exit(0)));
"#,
    )
    .unwrap();

    let store = ConfigStore::with_dir(cfg_dir);
    let mut cfg = WorkspaceConfig::default();
    cfg.projects.push(ProjectConfig {
        id: "prj_webpack".into(),
        name: "mock-vue-web".into(),
        cwd: work_dir.to_string_lossy().to_string(),
        command: "node".into(),
        args: vec![mock_webpack.to_string_lossy().to_string()],
        stop_command: None,
        stop_timeout_ms: 3000,
        extra_paths: vec![],
        env: BTreeMap::new(),
        expected_port: None,
        auto_open_browser: true,
    });
    store.save_config(&cfg).unwrap();

    let pm = ProcessManager::new(store);
    pm.set_ctrl_c_helper_override(Some(devdeck_bin()));

    pm.start_project("prj_webpack", false).await.unwrap();

    // Poll up to 10s (accommodates cold node.exe startup on loaded CI VMs) until building progress >= 20%
    let mut observed_building = false;
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        pm.refresh_managed_project_ports().await;
        let snap = pm.get_workspace_snapshot().await;
        let st = &snap.states["prj_webpack"];
        if let Some(ref bp) = st.build_progress {
            if bp.phase == "building" && bp.percent.unwrap_or(0) >= 20 {
                observed_building = true;
                assert_eq!(
                    st.status,
                    ProjectStatus::Starting,
                    "Status must remain Starting while webpack is compiling"
                );
                assert!(
                    !pm.was_browser_opened("prj_webpack"),
                    "Browser MUST NOT open while webpack is still compiling!"
                );
                break;
            }
        }
    }
    assert!(
        observed_building,
        "Expected to observe structured building progress during webpack compilation; logs={:?}",
        pm.get_logs_snapshot("prj_webpack")
    );

    // Stay in active compilation briefly and verify port scan + settle never open browser early
    tokio::time::sleep(Duration::from_millis(250)).await;
    pm.refresh_managed_project_ports().await;
    let snap_mid = pm.get_workspace_snapshot().await;
    assert_eq!(snap_mid.states["prj_webpack"].status, ProjectStatus::Starting);
    assert!(
        !pm.was_browser_opened("prj_webpack"),
        "Browser must remain suppressed while compilation is still in progress"
    );

    // Signal mock webpack to finish compiling cleanly
    fs::write(&finish_flag, "done").unwrap();

    // Wait up to 10s for compilation to complete and post-ready auto-open settle (~180ms) to trigger
    let mut opened_after_ready = false;
    for _ in 0..125 {
        tokio::time::sleep(Duration::from_millis(80)).await;
        pm.refresh_managed_project_ports().await;
        let snap = pm.get_workspace_snapshot().await;
        let st = &snap.states["prj_webpack"];
        if st.status == ProjectStatus::Running
            && st
                .build_progress
                .as_ref()
                .map(|b| b.phase == "ready" && b.percent == Some(100))
                .unwrap_or(false)
            && pm.was_browser_opened("prj_webpack")
        {
            opened_after_ready = true;
            break;
        }
    }
    assert!(
        opened_after_ready,
        "Expected status=Running, build_progress=ready(100%), and browser opened AFTER compile completion; state={:?}",
        pm.get_workspace_snapshot().await.states.get("prj_webpack")
    );

    // Verify zero [webpack.Progress] spam lines flooded the log buffer while meaningful banners remain!
    let logs = pm.get_logs_snapshot("prj_webpack");
    assert!(
        !logs.iter().any(|l| l.text.contains("[webpack.Progress]")),
        "Noisy [webpack.Progress] lines must be absorbed into progress bar, not logged: {:?}",
        logs
    );
    assert!(
        logs.iter().any(|l| l.text.contains("Compiled successfully")),
        "Completion banner must remain visible in logs: {:?}",
        logs
    );

    pm.stop_project("prj_webpack").await.unwrap();
}

/// Verifies:
/// 1. `start_group` cleans up its `CancellationToken` from `group_tokens` upon normal completion.
/// 2. A custom `node custom_loader.js` command (not matching known bundler filenames) that binds a
///    port first and emits bundler progress later reverts prematurely promoted `Running` back to
///    `Starting` until compilation finishes, and does not open browser on `Failed to compile`.
/// 3. `restart_project` holds per-project `op_lock` across the 120ms settle window so a concurrent
///    `stop_project` issued during restart leaves the project `Stopped` (never resurrected).
#[tokio::test]
async fn test_restart_lock_atomicity_group_token_cleanup_and_late_bundler_revert() {
    use std::sync::Arc;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&work_dir).unwrap();

    let emit_error_flag = work_dir.join("emit_error.flag");
    // Custom script name intentionally contains no bundler keyword (`custom_loader.js`)
    let custom_loader = work_dir.join("custom_loader.js");
    fs::write(
        &custom_loader,
        r#"
const fs = require('fs');
const path = require('path');
const http = require('http');
const emitErrorFlag = path.join(__dirname, 'emit_error.flag');
const server = http.createServer((req, res) => res.end('dev'));
server.listen(0, '127.0.0.1', () => {
  const port = server.address().port;
  console.log('Listening on http://127.0.0.1:' + port + '/');
  // Emit late bundler progress well within the 200ms non-frontend settle window (50ms << 200ms)
  // so it deterministically arrives after URL-triggered Running promotion and cancels auto-open.
  setTimeout(() => {
    console.error('<s> [webpack.Progress] 35% building 100/300 modules 5 active app.js');
    const startedAt = Date.now();
    const waitErr = setInterval(() => {
      if (fs.existsSync(emitErrorFlag) || Date.now() - startedAt > 15000) {
        clearInterval(waitErr);
        console.log(' ERROR  Failed to compile with 1 error');
      }
    }, 30);
  }, 50);
});
process.on('SIGINT', () => server.close(() => process.exit(0)));
"#,
    )
    .unwrap();

    let store = ConfigStore::with_dir(cfg_dir);
    let cfg = WorkspaceConfig {
        projects: vec![ProjectConfig {
            id: "prj_custom".into(),
            name: "custom-dev".into(),
            cwd: work_dir.to_string_lossy().to_string(),
            command: "node".into(),
            args: vec![custom_loader.to_string_lossy().to_string()],
            stop_command: None,
            stop_timeout_ms: 3000,
            extra_paths: vec![],
            env: BTreeMap::new(),
            expected_port: None,
            auto_open_browser: true,
        }],
        groups: vec![ProjectGroup {
            id: "grp_single".into(),
            name: "单项目组".into(),
            project_ids: vec!["prj_custom".into()],
        }],
        ..Default::default()
    };
    store.save_config(&cfg).unwrap();

    let pm = ProcessManager::new(store);
    pm.set_ctrl_c_helper_override(Some(devdeck_bin()));

    // 1. start_group normal completion must remove its CancellationToken
    pm.start_group("grp_single").await.unwrap();
    assert_eq!(
        pm.active_group_token_count(),
        0,
        "Completed start_group must not leak CancellationToken in group_tokens"
    );

    // 2. Port binds immediately (-> Running), then at ~50ms progress arrives (-> reverts to Starting!),
    //    and holds in building state until we signal compile failure (-> phase=error, browser NEVER opens).
    let mut saw_reverted_starting = false;
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        pm.refresh_managed_project_ports().await;
        let snap = pm.get_workspace_snapshot().await;
        let st = &snap.states["prj_custom"];
        if st
            .build_progress
            .as_ref()
            .is_some_and(|b| b.phase == "building" && b.percent == Some(35))
        {
            assert_eq!(
                st.status,
                ProjectStatus::Starting,
                "Late initial bundler progress must revert premature Running back to Starting"
            );
            saw_reverted_starting = true;
            break;
        }
    }
    assert!(
        saw_reverted_starting,
        "Expected to observe 35% building state; state={:?}",
        pm.get_workspace_snapshot().await.states.get("prj_custom")
    );

    // Trigger compile failure deterministically and wait up to 10s for phase=error
    fs::write(&emit_error_flag, "fail").unwrap();
    let mut saw_error_phase = false;
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        pm.refresh_managed_project_ports().await;
        let snap = pm.get_workspace_snapshot().await;
        let st = &snap.states["prj_custom"];
        if st.build_progress.as_ref().is_some_and(|b| b.phase == "error") {
            saw_error_phase = true;
            break;
        }
    }
    assert!(
        saw_error_phase,
        "Expected phase=error after compile failure; state={:?}",
        pm.get_workspace_snapshot().await.states.get("prj_custom")
    );
    // Sleep past the 200ms settle window to confirm auto-open never fires after compile error
    tokio::time::sleep(Duration::from_millis(260)).await;
    assert!(
        !pm.was_browser_opened("prj_custom"),
        "Browser must not auto-open when build phase is error"
    );

    // 3. Concurrent stop_project issued mid-restart (during the 120ms settle window) must wait
    //    for restart_project's op_lock and stop the restarted service cleanly.
    let pm_restart = Arc::clone(&pm);
    let restart_task = tokio::spawn(async move { pm_restart.restart_project("prj_custom").await });
    // Wait until restart_task has deterministically acquired op_lock and transitioned out of Starting/Running
    let mut restart_entered_stop = false;
    for _ in 0..400 {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let st = pm.get_workspace_snapshot().await.states["prj_custom"].status;
        if matches!(st, ProjectStatus::Stopping | ProjectStatus::Stopped) {
            restart_entered_stop = true;
            break;
        }
    }
    assert!(
        restart_entered_stop,
        "Expected restart_project to enter Stopping/Stopped while holding op_lock"
    );

    pm.stop_project("prj_custom").await.unwrap();
    let restart_res = restart_task.await.unwrap().unwrap();
    assert!(matches!(restart_res, StartResult::Started { .. }));
    assert!(
        !pm.was_browser_opened("prj_custom"),
        "Restart must never trigger auto_open_browser"
    );

    let final_snap = pm.get_workspace_snapshot().await;
    assert_eq!(
        final_snap.states["prj_custom"].status,
        ProjectStatus::Stopped,
        "stop_project issued during restart settle window must leave project Stopped"
    );
}
