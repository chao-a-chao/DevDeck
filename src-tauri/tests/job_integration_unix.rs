#![cfg(unix)]
//! POSIX integration tests mirroring `job_integration.rs` (Windows):
//! - Shell wrapper script with spaces in path
//! - Multi-level process tree (`sh` -> `node` -> grandchild `node`) contained in one POSIX process group
//! - libproc (or `lsof`) TCP LISTEN scan intersected with managed process-group PIDs detects the grandchild port
//! - Anonymous pipes decode UTF-8 logs and rewrite `0.0.0.0` -> `localhost`
//! - Graceful SIGINT + SIGKILL teardown leaves zero survivors

use devdeck_lib::config::{ConfigStore, ProjectConfig, WorkspaceConfig};
use devdeck_lib::process::{ProcessManager, ProjectStatus, StartResult};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

fn devdeck_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_devdeck"))
}

fn is_pid_alive(pid: u32) -> bool {
    // `kill(pid, 0)` succeeds for zombies too, so also consult `ps` state.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc != 0 {
        return false;
    }
    match Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
    {
        Ok(out) => {
            let stat = String::from_utf8_lossy(&out.stdout);
            let s = stat.trim();
            !s.is_empty() && !s.starts_with('Z')
        }
        Err(_) => true,
    }
}

#[tokio::test]
async fn test_process_group_multilevel_shell_space_path_port_detection_and_graceful_cleanup() {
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

    // Parent wrapper spawns grandchild node so the tree is: sh -> node (parent) -> node (grandchild)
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

    // Shell wrapper with spaces in its own filename
    let wrapper_sh = proj_dir.join("start dev.sh");
    fs::write(
        &wrapper_sh,
        "#!/bin/sh\nexec node \"$(dirname \"$0\")/parent.js\" \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&wrapper_sh, fs::Permissions::from_mode(0o755)).unwrap();

    let store = ConfigStore::with_dir(cfg_dir);
    let mut cfg = WorkspaceConfig::default();
    cfg.projects.push(ProjectConfig {
        id: "prj_tree".into(),
        name: "tree-test".into(),
        cwd: proj_dir.to_string_lossy().to_string(),
        command: wrapper_sh.to_string_lossy().to_string(),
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

    // Wait up to 8s for the grandchild to bind its TCP port and be detected via libproc/lsof + pgid intersection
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
        "Expected pgid intersection + TCP LISTEN scan to detect grandchild port; logs={:?}",
        pm.get_logs_snapshot("prj_tree")
    );
    assert!(
        recorded_pids.len() >= 2,
        "Expected multi-level process tree (sh + node + grandchild) in process group, got pids={:?}",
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
        "Expected UTF-8 Chinese text in captured pipe logs: {:?}",
        logs
    );

    // Graceful stop: SIGINT to the whole process group, escalating to SIGKILL if needed
    pm.stop_project("prj_tree").await.unwrap();

    let snap_stopped = pm.get_workspace_snapshot().await;
    let st_stopped = snap_stopped.states.get("prj_tree").unwrap();
    assert_eq!(st_stopped.status, ProjectStatus::Stopped);
    assert!(pm.get_project_job_pids("prj_tree").is_empty());

    // Confirm ZERO survivors remain from the entire multi-level tree
    let mut survivors = Vec::new();
    for _ in 0..20 {
        survivors = recorded_pids
            .iter()
            .copied()
            .filter(|pid| is_pid_alive(*pid))
            .collect();
        if survivors.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        survivors.is_empty(),
        "Zombie survivor processes detected after process-group cleanup: {:?}",
        survivors
    );
}
