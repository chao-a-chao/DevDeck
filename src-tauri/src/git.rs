use crate::env_win::{build_fresh_project_env, resolve_command, WinEnvMap};
#[cfg(windows)]
use crate::env_win::ResolvedCommand;
use crate::process::spawn_detached_no_window;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const GIT_READ_TIMEOUT: Duration = Duration::from_secs(5);
const GIT_WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const GIT_NETWORK_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_CHANGED_FILES: usize = 2000;
const MAX_COMMIT_FILES: usize = 500;
const DEFAULT_MAX_COMMITS: usize = 80;
const MAX_COMMITS_CAP: usize = 200;
const MAX_DIFF_BYTES: usize = 200 * 1024;
const MAX_DIFF_LINES: usize = 2000;
const GIT_PATH_CHUNK_SIZE: usize = 150;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitSummary {
    /// "ok" | "not_a_repo" | "git_not_found" | "error"
    pub availability: String,
    pub repo_root: Option<String>,
    /// Normalized forward-slash prefix with trailing `/` when project cwd is a Monorepo subdir, else `""`.
    pub subdir_prefix: String,
    pub head: Option<String>,
    pub head_oid: Option<String>,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub stash_count: u32,
    /// "merging" | "rebasing" | "cherry_picking" | "reverting" | "bisecting" | null
    pub repo_state: Option<String>,
    /// Number of changed files inside the current project cwd scope (equals `repo_changed_count` at repo root).
    pub changed_count: usize,
    /// Total number of changed files across the entire git repository.
    pub repo_changed_count: usize,
    /// Granular status counts inside the current project cwd scope.
    pub staged_count: usize,
    pub unstaged_count: usize,
    pub untracked_count: usize,
    pub conflicted_count: usize,
    /// Granular status counts across the entire git repository.
    pub repo_staged_count: usize,
    pub repo_unstaged_count: usize,
    pub repo_untracked_count: usize,
    pub repo_conflicted_count: usize,
    pub error: Option<String>,
}

impl GitSummary {
    fn unavailable(availability: &str, error: Option<String>) -> Self {
        Self {
            availability: availability.to_string(),
            repo_root: None,
            subdir_prefix: String::new(),
            head: None,
            head_oid: None,
            detached: false,
            upstream: None,
            ahead: 0,
            behind: 0,
            stash_count: 0,
            repo_state: None,
            changed_count: 0,
            repo_changed_count: 0,
            staged_count: 0,
            unstaged_count: 0,
            untracked_count: 0,
            conflicted_count: 0,
            repo_staged_count: 0,
            repo_unstaged_count: 0,
            repo_untracked_count: 0,
            repo_conflicted_count: 0,
            error,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitChangedFile {
    /// Repository-root-relative path using forward slashes.
    pub path: String,
    pub orig_path: Option<String>,
    pub index_status: String,
    pub worktree_status: String,
    /// "modified" | "added" | "deleted" | "renamed" | "conflicted" | "untracked"
    pub kind: String,
    pub staged: bool,
    pub unstaged: bool,
    pub in_project_subdir: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitRefBadge {
    /// "head" | "branch" | "remote" | "tag"
    pub kind: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitCommitNode {
    pub hash: String,
    pub short_hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub timestamp: i64,
    pub relative_time: String,
    pub subject: String,
    pub refs: Vec<GitRefBadge>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitSnapshot {
    pub summary: GitSummary,
    pub files: Vec<GitChangedFile>,
    pub files_truncated: bool,
    pub commits: Vec<GitCommitNode>,
    /// Full hashes of local commits reachable from HEAD that have not been pushed to upstream (`@{u}..HEAD`).
    pub unpushed_hashes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitCommitFile {
    pub path: String,
    pub orig_path: Option<String>,
    /// "M" | "A" | "D" | "R" | "C" | "T" | "U"
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitCommitFilesResult {
    pub commit_hash: String,
    pub files: Vec<GitCommitFile>,
    pub total_count: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitActionResult {
    pub summary: String,
    pub detail: Option<String>,
    pub commit_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitUndoCommitResult {
    pub undone_hash: String,
    pub restored_message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitDiffResult {
    pub path: String,
    /// "staged" | "unstaged" | "untracked" | "commit"
    pub mode: String,
    pub commit_hash: Option<String>,
    pub diff_text: String,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitBranchInfo {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub upstream: Option<String>,
    pub short_hash: String,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitStashEntry {
    pub index: usize,
    pub reference: String,
    pub message: String,
    pub relative_time: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitCmdMode {
    ReadOnly,
    LocalWrite,
    Network,
}

#[derive(Debug)]
struct GitOutput {
    exit_code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[derive(Debug)]
enum GitExecError {
    GitNotFound(String),
    Failed(String),
}

struct RepoContext {
    git_exe: PathBuf,
    env: WinEnvMap,
    repo_root: PathBuf,
    repo_root_display: String,
    subdir_prefix: String,
    repo_state: Option<String>,
}

fn run_git_cmd(
    git_exe: &Path,
    cwd: &Path,
    env: &WinEnvMap,
    args: &[&str],
) -> Result<GitOutput, GitExecError> {
    run_git_cmd_opts(git_exe, cwd, env, args, GitCmdMode::ReadOnly, None)
}

fn run_git_cmd_opts(
    git_exe: &Path,
    cwd: &Path,
    env: &WinEnvMap,
    args: &[&str],
    mode: GitCmdMode,
    stdin_bytes: Option<&[u8]>,
) -> Result<GitOutput, GitExecError> {
    let mut cmd = Command::new(git_exe);
    cmd.current_dir(cwd);
    if mode == GitCmdMode::ReadOnly {
        cmd.arg("--no-optional-locks");
    }
    cmd.arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    cmd.env_clear();
    for (k, v) in env.iter() {
        cmd.env(k, v);
    }
    if mode == GitCmdMode::ReadOnly {
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if mode != GitCmdMode::Network {
        cmd.env("GCM_INTERACTIVE", "never");
    }

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| GitExecError::Failed(format!("启动 git 失败: {}", e)))?;

    let stdin_handle = if let Some(payload) = stdin_bytes {
        let mut stdin_pipe = child
            .stdin
            .take()
            .ok_or_else(|| GitExecError::Failed("无法获取 git stdin 管道".into()))?;
        let owned = payload.to_vec();
        Some(std::thread::spawn(move || {
            let _ = stdin_pipe.write_all(&owned);
            let _ = stdin_pipe.flush();
        }))
    } else {
        None
    };

    let mut stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| GitExecError::Failed("无法获取 git stdout 管道".into()))?;
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| GitExecError::Failed("无法获取 git stderr 管道".into()))?;

    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });

    let timeout = match mode {
        GitCmdMode::ReadOnly => GIT_READ_TIMEOUT,
        GitCmdMode::LocalWrite => GIT_WRITE_TIMEOUT,
        GitCmdMode::Network => GIT_NETWORK_TIMEOUT,
    };

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = stdin_handle {
                        let _ = h.join();
                    }
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(GitExecError::Failed(format!(
                        "执行 git 命令超时（超过 {} 秒），请检查网络、凭据或仓库状态",
                        timeout.as_secs()
                    )));
                }
                std::thread::sleep(Duration::from_millis(12));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = stdin_handle {
                    let _ = h.join();
                }
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(GitExecError::Failed(format!("等待 git 进程异常: {}", e)));
            }
        }
    };

    if let Some(h) = stdin_handle {
        let _ = h.join();
    }
    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();

    Ok(GitOutput {
        exit_code: status.code().unwrap_or(-1),
        stdout,
        stderr,
    })
}

fn resolve_git_executable(cwd: &Path, env: &WinEnvMap) -> Result<PathBuf, GitExecError> {
    match resolve_command("git", &[], cwd, env) {
        Ok(resolved) => Ok(resolved.resolved_path),
        Err(msg) => Err(GitExecError::GitNotFound(msg)),
    }
}

fn detect_repo_state(git_dir: &Path) -> Option<String> {
    if git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists() {
        Some("rebasing".to_string())
    } else if git_dir.join("MERGE_HEAD").exists() {
        Some("merging".to_string())
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        Some("cherry_picking".to_string())
    } else if git_dir.join("REVERT_HEAD").exists() {
        Some("reverting".to_string())
    } else if git_dir.join("BISECT_LOG").exists() {
        Some("bisecting".to_string())
    } else {
        None
    }
}

fn probe_repo_context(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
) -> Result<RepoContext, Box<GitSummary>> {
    if !cwd.is_dir() {
        return Err(Box::new(GitSummary::unavailable(
            "error",
            Some(format!("项目目录不存在: {}", cwd.display())),
        )));
    }

    let env = build_fresh_project_env(extra_paths, project_env, false);
    let git_exe = match resolve_git_executable(cwd, &env) {
        Ok(p) => p,
        Err(GitExecError::GitNotFound(_)) => {
            return Err(Box::new(GitSummary::unavailable(
                "git_not_found",
                Some("未在系统 PATH 中检测到 git 可执行文件，请先安装 Git 或配置 extraPaths".into()),
            )));
        }
        Err(GitExecError::Failed(msg)) => {
            return Err(Box::new(GitSummary::unavailable("error", Some(msg))));
        }
    };

    let out = match run_git_cmd(
        &git_exe,
        cwd,
        &env,
        &["rev-parse", "--show-toplevel", "--show-prefix", "--git-dir"],
    ) {
        Ok(o) => o,
        Err(GitExecError::GitNotFound(m)) => {
            return Err(Box::new(GitSummary::unavailable("git_not_found", Some(m))));
        }
        Err(GitExecError::Failed(m)) => {
            return Err(Box::new(GitSummary::unavailable("error", Some(m))));
        }
    };

    if out.exit_code != 0 {
        let stderr_text = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let lower = stderr_text.to_ascii_lowercase();
        if lower.contains("not a git repository")
            || lower.contains("not in a git directory")
            || lower.contains("must be run in a work tree")
        {
            return Err(Box::new(GitSummary::unavailable("not_a_repo", None)));
        }
        return Err(Box::new(GitSummary::unavailable(
            "error",
            Some(if stderr_text.is_empty() {
                format!("git rev-parse 退出码 {}", out.exit_code)
            } else {
                stderr_text
            }),
        )));
    }

    let stdout_str = String::from_utf8_lossy(&out.stdout);
    let mut lines = stdout_str.split('\n').map(|l| l.trim_end_matches('\r'));
    let toplevel_raw = lines.next().unwrap_or("").trim();
    let prefix_raw = lines.next().unwrap_or("").trim();
    let git_dir_raw = lines.next().unwrap_or("").trim();

    if toplevel_raw.is_empty() {
        return Err(Box::new(GitSummary::unavailable("not_a_repo", None)));
    }

    let repo_root = PathBuf::from(toplevel_raw);
    let git_dir_path = if git_dir_raw.is_empty() {
        repo_root.join(".git")
    } else {
        let gd = PathBuf::from(git_dir_raw);
        if gd.is_absolute() {
            gd
        } else {
            cwd.join(gd)
        }
    };

    let mut subdir_prefix = prefix_raw.replace('\\', "/");
    if !subdir_prefix.is_empty() && !subdir_prefix.ends_with('/') {
        subdir_prefix.push('/');
    }

    let repo_state = detect_repo_state(&git_dir_path);

    Ok(RepoContext {
        git_exe,
        env,
        repo_root_display: toplevel_raw.to_string(),
        repo_root,
        subdir_prefix,
        repo_state,
    })
}

fn path_in_subdir(repo_rel_path: &str, subdir_prefix: &str) -> bool {
    if subdir_prefix.is_empty() {
        return true;
    }
    if repo_rel_path.starts_with(subdir_prefix) {
        return true;
    }
    #[cfg(windows)]
    {
        if repo_rel_path.len() >= subdir_prefix.len()
            && repo_rel_path.is_char_boundary(subdir_prefix.len())
            && repo_rel_path[..subdir_prefix.len()].eq_ignore_ascii_case(subdir_prefix)
        {
            return true;
        }
    }
    false
}

fn classify_xy_kind(x: char, y: char) -> &'static str {
    if x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D') {
        "conflicted"
    } else if x == 'R' || y == 'R' || x == 'C' || y == 'C' {
        "renamed"
    } else if y == 'D' || (x == 'D' && y == '.') {
        "deleted"
    } else if x == 'A' {
        "added"
    } else {
        "modified"
    }
}

pub(crate) struct ParsedStatus {
    pub head: Option<String>,
    pub head_oid: Option<String>,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub stash_count: u32,
    pub files: Vec<GitChangedFile>,
    pub changed_count: usize,
    pub repo_changed_count: usize,
    pub staged_count: usize,
    pub unstaged_count: usize,
    pub untracked_count: usize,
    pub conflicted_count: usize,
    pub repo_staged_count: usize,
    pub repo_unstaged_count: usize,
    pub repo_untracked_count: usize,
    pub repo_conflicted_count: usize,
    pub files_truncated: bool,
}

/// Parse `git status --porcelain=v2 --branch --show-stash -z -uall` output losslessly.
pub(crate) fn parse_porcelain_v2_z(
    raw: &[u8],
    subdir_prefix: &str,
    collect_files: bool,
    file_cap: usize,
) -> ParsedStatus {
    let mut head: Option<String> = None;
    let mut head_oid: Option<String> = None;
    let mut detached = false;
    let mut upstream: Option<String> = None;
    let mut ahead: u32 = 0;
    let mut behind: u32 = 0;
    let mut stash_count: u32 = 0;
    let mut files: Vec<GitChangedFile> = Vec::new();
    let mut changed_count: usize = 0;
    let mut repo_changed_count: usize = 0;
    let mut staged_count: usize = 0;
    let mut unstaged_count: usize = 0;
    let mut untracked_count: usize = 0;
    let mut conflicted_count: usize = 0;
    let mut repo_staged_count: usize = 0;
    let mut repo_unstaged_count: usize = 0;
    let mut repo_untracked_count: usize = 0;
    let mut repo_conflicted_count: usize = 0;
    let mut files_truncated = false;

    let tokens: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    let mut idx = 0usize;

    while idx < tokens.len() {
        let token = tokens[idx];
        idx += 1;
        if token.is_empty() {
            continue;
        }

        let rec = String::from_utf8_lossy(token);

        if let Some(rest) = rec.strip_prefix("# ") {
            if let Some(val) = rest.strip_prefix("branch.oid ") {
                let v = val.trim();
                if v != "(initial)" && !v.is_empty() {
                    head_oid = Some(v.to_string());
                }
            } else if let Some(val) = rest.strip_prefix("branch.head ") {
                let v = val.trim();
                if v == "(detached)" {
                    detached = true;
                    head = None;
                } else if !v.is_empty() {
                    detached = false;
                    head = Some(v.to_string());
                }
            } else if let Some(val) = rest.strip_prefix("branch.upstream ") {
                let v = val.trim();
                if !v.is_empty() {
                    upstream = Some(v.to_string());
                }
            } else if let Some(val) = rest.strip_prefix("branch.ab ") {
                let mut parts = val.split_whitespace();
                if let Some(a) = parts.next().and_then(|s| s.strip_prefix('+')) {
                    ahead = a.parse::<u32>().unwrap_or(0);
                }
                if let Some(b) = parts.next().and_then(|s| s.strip_prefix('-')) {
                    behind = b.parse::<u32>().unwrap_or(0);
                }
            } else if let Some(val) = rest.strip_prefix("stash ") {
                stash_count = val.trim().parse::<u32>().unwrap_or(0);
            }
            continue;
        }

        let mut push_entry = |entry: GitChangedFile| {
            repo_changed_count += 1;
            if entry.kind == "conflicted" {
                repo_conflicted_count += 1;
            } else if entry.kind == "untracked" {
                repo_untracked_count += 1;
            } else {
                if entry.staged {
                    repo_staged_count += 1;
                }
                if entry.unstaged {
                    repo_unstaged_count += 1;
                }
            }

            if entry.in_project_subdir {
                changed_count += 1;
                if entry.kind == "conflicted" {
                    conflicted_count += 1;
                } else if entry.kind == "untracked" {
                    untracked_count += 1;
                } else {
                    if entry.staged {
                        staged_count += 1;
                    }
                    if entry.unstaged {
                        unstaged_count += 1;
                    }
                }
            }
            if collect_files {
                if files.len() < file_cap {
                    files.push(entry);
                } else {
                    files_truncated = true;
                }
            }
        };

        if let Some(rest) = rec.strip_prefix("1 ") {
            // 1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>
            let parts: Vec<&str> = rest.splitn(8, ' ').collect();
            if parts.len() == 8 {
                let xy: Vec<char> = parts[0].chars().collect();
                let x = xy.first().copied().unwrap_or('.');
                let y = xy.get(1).copied().unwrap_or('.');
                let path = parts[7].to_string();
                let in_sub = path_in_subdir(&path, subdir_prefix);
                push_entry(GitChangedFile {
                    path,
                    orig_path: None,
                    index_status: x.to_string(),
                    worktree_status: y.to_string(),
                    kind: classify_xy_kind(x, y).to_string(),
                    staged: x != '.' && x != '?',
                    unstaged: y != '.' && y != '?',
                    in_project_subdir: in_sub,
                });
            }
        } else if let Some(rest) = rec.strip_prefix("2 ") {
            // 2 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <Xscore> <path>\0<origPath>\0
            let parts: Vec<&str> = rest.splitn(9, ' ').collect();
            let orig_path = if idx < tokens.len() {
                let p = String::from_utf8_lossy(tokens[idx]).to_string();
                idx += 1;
                if p.is_empty() {
                    None
                } else {
                    Some(p)
                }
            } else {
                None
            };
            if parts.len() == 9 {
                let xy: Vec<char> = parts[0].chars().collect();
                let x = xy.first().copied().unwrap_or('.');
                let y = xy.get(1).copied().unwrap_or('.');
                let path = parts[8].to_string();
                let in_sub = path_in_subdir(&path, subdir_prefix)
                    || orig_path
                        .as_deref()
                        .map(|op| path_in_subdir(op, subdir_prefix))
                        .unwrap_or(false);
                push_entry(GitChangedFile {
                    path,
                    orig_path,
                    index_status: x.to_string(),
                    worktree_status: y.to_string(),
                    kind: classify_xy_kind(x, y).to_string(),
                    staged: x != '.' && x != '?',
                    unstaged: y != '.' && y != '?',
                    in_project_subdir: in_sub,
                });
            }
        } else if let Some(rest) = rec.strip_prefix("u ") {
            // u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>
            let parts: Vec<&str> = rest.splitn(10, ' ').collect();
            if parts.len() == 10 {
                let xy: Vec<char> = parts[0].chars().collect();
                let x = xy.first().copied().unwrap_or('U');
                let y = xy.get(1).copied().unwrap_or('U');
                let path = parts[9].to_string();
                let in_sub = path_in_subdir(&path, subdir_prefix);
                push_entry(GitChangedFile {
                    path,
                    orig_path: None,
                    index_status: x.to_string(),
                    worktree_status: y.to_string(),
                    kind: "conflicted".to_string(),
                    staged: false,
                    unstaged: true,
                    in_project_subdir: in_sub,
                });
            }
        } else if let Some(path_str) = rec.strip_prefix("? ") {
            let path = path_str.to_string();
            let in_sub = path_in_subdir(&path, subdir_prefix);
            push_entry(GitChangedFile {
                path,
                orig_path: None,
                index_status: "?".to_string(),
                worktree_status: "?".to_string(),
                kind: "untracked".to_string(),
                staged: false,
                unstaged: true,
                in_project_subdir: in_sub,
            });
        }
    }

    ParsedStatus {
        head,
        head_oid,
        detached,
        upstream,
        ahead,
        behind,
        stash_count,
        files,
        changed_count,
        repo_changed_count,
        staged_count,
        unstaged_count,
        untracked_count,
        conflicted_count,
        repo_staged_count,
        repo_unstaged_count,
        repo_untracked_count,
        repo_conflicted_count,
        files_truncated,
    }
}

/// Parse `%D` output from `git log --decorate=full` into structured ref badges.
pub(crate) fn parse_decorate_full(raw: &str) -> Vec<GitRefBadge> {
    let mut badges = Vec::new();
    for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(target) = item.strip_prefix("HEAD -> ") {
            let clean = target
                .strip_prefix("refs/heads/")
                .unwrap_or(target)
                .to_string();
            badges.push(GitRefBadge {
                kind: "head".to_string(),
                name: clean,
            });
        } else if item == "HEAD" {
            badges.push(GitRefBadge {
                kind: "head".to_string(),
                name: "HEAD".to_string(),
            });
        } else if let Some(tag_raw) = item.strip_prefix("tag: ") {
            let clean = tag_raw
                .strip_prefix("refs/tags/")
                .unwrap_or(tag_raw)
                .to_string();
            badges.push(GitRefBadge {
                kind: "tag".to_string(),
                name: clean,
            });
        } else if let Some(branch) = item.strip_prefix("refs/heads/") {
            badges.push(GitRefBadge {
                kind: "branch".to_string(),
                name: branch.to_string(),
            });
        } else if let Some(remote) = item.strip_prefix("refs/remotes/") {
            // Skip redundant symbolic `origin/HEAD` pointers
            if remote.ends_with("/HEAD") {
                continue;
            }
            badges.push(GitRefBadge {
                kind: "remote".to_string(),
                name: remote.to_string(),
            });
        } else if let Some(tag) = item.strip_prefix("refs/tags/") {
            badges.push(GitRefBadge {
                kind: "tag".to_string(),
                name: tag.to_string(),
            });
        } else if item != "refs/stash" {
            badges.push(GitRefBadge {
                kind: "branch".to_string(),
                name: item.to_string(),
            });
        }
    }
    badges
}

/// Parse `git log -z --decorate=full --format=%H%x1f%h%x1f%P%x1f%an%x1f%ct%x1f%cr%x1f%D%x1f%s`.
pub(crate) fn parse_git_log_z(raw: &[u8]) -> Vec<GitCommitNode> {
    let mut commits = Vec::new();
    for chunk in raw.split(|&b| b == 0) {
        if chunk.is_empty() {
            continue;
        }
        let rec = String::from_utf8_lossy(chunk);
        let parts: Vec<&str> = rec.splitn(8, '\x1f').collect();
        if parts.len() < 8 {
            continue;
        }
        let hash = parts[0].trim().to_string();
        if hash.is_empty() {
            continue;
        }
        let short_hash = parts[1].trim().to_string();
        let parents: Vec<String> = parts[2]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        let author = parts[3].trim().to_string();
        let timestamp = parts[4].trim().parse::<i64>().unwrap_or(0);
        let relative_time = parts[5].trim().to_string();
        let refs = parse_decorate_full(parts[6].trim());
        let subject = parts[7].trim().to_string();

        commits.push(GitCommitNode {
            hash,
            short_hash,
            parents,
            author,
            timestamp,
            relative_time,
            subject,
            refs,
        });
    }
    commits
}

/// Parse `git diff-tree --no-commit-id --name-status -r -M -m --first-parent --root -z <hash>`.
pub(crate) fn parse_diff_tree_name_status_z(
    raw: &[u8],
    cap: usize,
) -> (Vec<GitCommitFile>, usize, bool) {
    let tokens: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    let mut files = Vec::new();
    let mut total_count = 0usize;
    let mut truncated = false;
    let mut i = 0usize;

    while i < tokens.len() {
        let tok = tokens[i];
        i += 1;
        if tok.is_empty() {
            continue;
        }
        let status_raw = String::from_utf8_lossy(tok).trim().to_string();
        if status_raw.is_empty() {
            continue;
        }
        let code = status_raw.chars().next().unwrap_or('M');
        if code == 'R' || code == 'C' {
            if i + 1 >= tokens.len() {
                break;
            }
            let orig_path = String::from_utf8_lossy(tokens[i]).to_string();
            let new_path = String::from_utf8_lossy(tokens[i + 1]).to_string();
            i += 2;
            total_count += 1;
            if files.len() < cap {
                files.push(GitCommitFile {
                    path: new_path,
                    orig_path: Some(orig_path),
                    status: code.to_string(),
                });
            } else {
                truncated = true;
            }
        } else {
            if i >= tokens.len() {
                break;
            }
            let path = String::from_utf8_lossy(tokens[i]).to_string();
            i += 1;
            if path.is_empty() {
                continue;
            }
            total_count += 1;
            if files.len() < cap {
                files.push(GitCommitFile {
                    path,
                    orig_path: None,
                    status: code.to_string(),
                });
            } else {
                truncated = true;
            }
        }
    }

    (files, total_count, truncated)
}

fn query_status_internal(ctx: &RepoContext, collect_files: bool) -> Result<ParsedStatus, String> {
    let out = run_git_cmd(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "--show-stash",
            "-z",
            "-uall",
        ],
    )
    .map_err(|e| match e {
        GitExecError::GitNotFound(m) | GitExecError::Failed(m) => m,
    })?;

    if out.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("git status 失败 (退出码 {})", out.exit_code)
        } else {
            stderr
        });
    }

    Ok(parse_porcelain_v2_z(
        &out.stdout,
        &ctx.subdir_prefix,
        collect_files,
        MAX_CHANGED_FILES,
    ))
}

fn summary_from_parsed(ctx: &RepoContext, parsed: &ParsedStatus) -> GitSummary {
    GitSummary {
        availability: "ok".to_string(),
        repo_root: Some(ctx.repo_root_display.clone()),
        subdir_prefix: ctx.subdir_prefix.clone(),
        head: parsed.head.clone(),
        head_oid: parsed.head_oid.clone(),
        detached: parsed.detached,
        upstream: parsed.upstream.clone(),
        ahead: parsed.ahead,
        behind: parsed.behind,
        stash_count: parsed.stash_count,
        repo_state: ctx.repo_state.clone(),
        changed_count: parsed.changed_count,
        repo_changed_count: parsed.repo_changed_count,
        staged_count: parsed.staged_count,
        unstaged_count: parsed.unstaged_count,
        untracked_count: parsed.untracked_count,
        conflicted_count: parsed.conflicted_count,
        repo_staged_count: parsed.repo_staged_count,
        repo_unstaged_count: parsed.repo_unstaged_count,
        repo_untracked_count: parsed.repo_untracked_count,
        repo_conflicted_count: parsed.repo_conflicted_count,
        error: None,
    }
}

fn query_unpushed_hashes(ctx: &RepoContext, limit: usize) -> Vec<String> {
    let limit_str = limit.to_string();
    match run_git_cmd(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["rev-list", "--max-count", &limit_str, "@{u}..HEAD"],
    ) {
        Ok(out) if out.exit_code == 0 => String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Lightweight summary for the project header pill (branch, ahead/behind, dirty count).
pub fn inspect_git_summary(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
) -> GitSummary {
    let ctx = match probe_repo_context(cwd, extra_paths, project_env) {
        Ok(c) => c,
        Err(summary) => return *summary,
    };

    match query_status_internal(&ctx, false) {
        Ok(parsed) => summary_from_parsed(&ctx, &parsed),
        Err(msg) => GitSummary::unavailable("error", Some(msg)),
    }
}

/// Full read-only snapshot for the Git dual-tree panel (changed files + commit graph).
pub fn inspect_git_snapshot(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    all_branches: bool,
    max_commits: Option<usize>,
) -> GitSnapshot {
    let ctx = match probe_repo_context(cwd, extra_paths, project_env) {
        Ok(c) => c,
        Err(summary) => {
            return GitSnapshot {
                summary: *summary,
                files: Vec::new(),
                files_truncated: false,
                commits: Vec::new(),
                unpushed_hashes: Vec::new(),
            };
        }
    };

    let parsed = match query_status_internal(&ctx, true) {
        Ok(p) => p,
        Err(msg) => {
            return GitSnapshot {
                summary: GitSummary::unavailable("error", Some(msg)),
                files: Vec::new(),
                files_truncated: false,
                commits: Vec::new(),
                unpushed_hashes: Vec::new(),
            };
        }
    };

    let summary = summary_from_parsed(&ctx, &parsed);
    let limit = max_commits
        .unwrap_or(DEFAULT_MAX_COMMITS)
        .clamp(1, MAX_COMMITS_CAP);
    let limit_str = limit.to_string();

    // Unborn repository (0 commits yet) has no `head_oid` -> skip `git log` gracefully.
    let commits = if parsed.head_oid.is_some() {
        let mut args: Vec<&str> = vec!["log"];
        if all_branches {
            args.push("--all");
        } else {
            args.push("HEAD");
        }
        args.extend_from_slice(&[
            "--topo-order",
            "-n",
            &limit_str,
            "--decorate=full",
            "-z",
            "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ct%x1f%cr%x1f%D%x1f%s",
        ]);

        match run_git_cmd(&ctx.git_exe, &ctx.repo_root, &ctx.env, &args) {
            Ok(out) if out.exit_code == 0 => parse_git_log_z(&out.stdout),
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };

    let unpushed_hashes =
        if parsed.head_oid.is_some() && parsed.upstream.is_some() && parsed.ahead > 0 {
            query_unpushed_hashes(&ctx, limit)
        } else {
            Vec::new()
        };

    GitSnapshot {
        summary,
        files: parsed.files,
        files_truncated: parsed.files_truncated,
        commits,
        unpushed_hashes,
    }
}

/// Inspect the list of touched file names (no diff body) for a single commit hash.
pub fn inspect_commit_files(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    commit_hash: &str,
) -> Result<GitCommitFilesResult, String> {
    let trimmed = commit_hash.trim();
    if trimmed.len() < 4
        || trimmed.len() > 64
        || !trimmed.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err("无效的提交哈希格式".into());
    }

    let ctx = probe_repo_context(cwd, extra_paths, project_env)
        .map_err(|s| s.error.unwrap_or_else(|| "当前目录不是有效的 Git 仓库".into()))?;

    let out = run_git_cmd(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &[
            "diff-tree",
            "--no-commit-id",
            "--name-status",
            "-r",
            "-M",
            "-m",
            "--first-parent",
            "--root",
            "-z",
            trimmed,
        ],
    )
    .map_err(|e| match e {
        GitExecError::GitNotFound(m) | GitExecError::Failed(m) => m,
    })?;

    if out.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("读取提交 {} 文件列表失败", trimmed)
        } else {
            stderr
        });
    }

    let (files, total_count, truncated) =
        parse_diff_tree_name_status_z(&out.stdout, MAX_COMMIT_FILES);

    Ok(GitCommitFilesResult {
        commit_hash: trimmed.to_string(),
        files,
        total_count,
        truncated,
    })
}

/// Validate a repository-relative path (rejecting traversal/absolute components) and resolve it under `repo_root`.
pub fn resolve_repo_file_path(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    repo_rel_path: &str,
) -> Result<(PathBuf, PathBuf), String> {
    let normalized = repo_rel_path.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err("文件路径不能为空".into());
    }

    let mut clean_rel = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => clean_rel.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("非法仓库相对路径: {}", repo_rel_path));
            }
        }
    }
    if clean_rel.as_os_str().is_empty() {
        return Err("文件路径不能为空".into());
    }

    let ctx = probe_repo_context(cwd, extra_paths, project_env)
        .map_err(|s| s.error.unwrap_or_else(|| "当前目录不是有效的 Git 仓库".into()))?;

    let target = ctx.repo_root.join(&clean_rel);
    Ok((ctx.repo_root, target))
}

/// Reveal a repository file in the system file manager, falling back to nearest parent dir if deleted.
#[cfg(windows)]
pub fn reveal_file_in_explorer(repo_root: &Path, target: &Path) -> Result<(), String> {
    let env = build_fresh_project_env(&[], &Default::default(), false);
    let explorer = resolve_command("explorer.exe", &[], repo_root, &env)?;

    if target.exists() {
        let win_target = target.to_string_lossy().replace('/', "\\");
        let parameters = format!("/select,\"{}\"", win_target);
        let cmd_line = format!("\"{}\" {}", explorer.application.display(), parameters);
        let resolved = ResolvedCommand {
            application: explorer.application.clone(),
            command_line: cmd_line,
            parameters,
            is_batch: false,
            resolved_path: explorer.resolved_path,
            args: vec!["/select,".to_string(), win_target],
        };
        spawn_detached_no_window(&resolved, repo_root, &env)
    } else {
        // Deleted file fallback: open the nearest existing parent directory inside the repo
        let mut cur = target.parent();
        let fallback_dir = loop {
            match cur {
                Some(p) if p.is_dir() => break p.to_path_buf(),
                Some(p) => cur = p.parent(),
                None => break repo_root.to_path_buf(),
            }
        };
        let win_dir = fallback_dir.to_string_lossy().replace('/', "\\");
        let resolved = resolve_command("explorer.exe", &[win_dir], repo_root, &env)?;
        spawn_detached_no_window(&resolved, repo_root, &env)
    }
}

/// Reveal a repository file in macOS Finder (`open -R <file>`), falling back to the nearest
/// existing parent directory when the file has been deleted.
#[cfg(unix)]
pub fn reveal_file_in_explorer(repo_root: &Path, target: &Path) -> Result<(), String> {
    let env = build_fresh_project_env(&[], &Default::default(), false);
    if target.exists() {
        let resolved = resolve_command(
            "open",
            &["-R".to_string(), target.to_string_lossy().to_string()],
            repo_root,
            &env,
        )?;
        spawn_detached_no_window(&resolved, repo_root, &env)
    } else {
        let mut cur = target.parent();
        let fallback_dir = loop {
            match cur {
                Some(p) if p.is_dir() => break p.to_path_buf(),
                Some(p) => cur = p.parent(),
                None => break repo_root.to_path_buf(),
            }
        };
        let resolved = resolve_command(
            "open",
            &[fallback_dir.to_string_lossy().to_string()],
            repo_root,
            &env,
        )?;
        spawn_detached_no_window(&resolved, repo_root, &env)
    }
}

// ============================================================================
// Interactive Git Write, Diff, Branch & Stash Operations
// ============================================================================

fn probe_repo_or_err(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
) -> Result<RepoContext, String> {
    probe_repo_context(cwd, extra_paths, project_env)
        .map_err(|s| s.error.unwrap_or_else(|| "当前目录不是有效的 Git 仓库".into()))
}

/// Resolve canonicalized repo root path so callers can serialize writes per Git repository.
pub fn resolve_repo_root(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
) -> Result<PathBuf, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    Ok(ctx.repo_root.canonicalize().unwrap_or(ctx.repo_root))
}

fn clean_git_error(out: &GitOutput, fallback: &str) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !stderr.is_empty() {
        return stderr;
    }
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !stdout.is_empty() {
        return stdout;
    }
    format!("{} (退出码 {})", fallback, out.exit_code)
}

fn exec_err_to_string(err: GitExecError) -> String {
    match err {
        GitExecError::GitNotFound(m) | GitExecError::Failed(m) => m,
    }
}

fn sanitize_repo_rel_path(raw: &str) -> Result<String, String> {
    let normalized = raw.trim().replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("路径不能为空".into());
    }

    let mut segs: Vec<String> = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy().to_string();
                if segs.is_empty() && s.eq_ignore_ascii_case(".git") {
                    return Err("不允许直接操作 .git 内部目录".into());
                }
                segs.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("非法仓库相对路径: {}", raw));
            }
        }
    }

    if segs.is_empty() {
        return Err("路径不能为空".into());
    }
    Ok(segs.join("/"))
}

fn sanitize_repo_rel_paths(paths: &[String]) -> Result<Vec<String>, String> {
    let mut seen = HashSet::new();
    let mut clean = Vec::new();
    for raw in paths {
        let p = sanitize_repo_rel_path(raw)?;
        if seen.insert(p.clone()) {
            clean.push(p);
        }
    }
    if clean.is_empty() {
        return Err("未指定要操作的文件路径".into());
    }
    Ok(clean)
}

fn ensure_head_unpushed_and_attached(parsed: &ParsedStatus) -> Result<(), String> {
    if parsed.head_oid.is_none() {
        return Err("当前仓库尚无提交记录".into());
    }
    if parsed.detached {
        return Err("当前处于游离 HEAD 状态，请先切回本地分支后再执行该操作".into());
    }
    if parsed.upstream.is_some() && parsed.ahead == 0 {
        return Err("最新提交已推送到远端，禁止撤回或修改已推送提交".into());
    }
    Ok(())
}

fn validate_stash_ref(stash_ref: &str) -> Result<String, String> {
    let s = stash_ref.trim();
    let Some(inner) = s.strip_prefix("stash@{").and_then(|v| v.strip_suffix('}')) else {
        return Err(format!("无效的 Stash 引用格式: {}", stash_ref));
    };
    if inner.is_empty() || !inner.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("无效的 Stash 引用格式: {}", stash_ref));
    }
    Ok(s.to_string())
}

fn validate_branch_ref_name(ctx: &RepoContext, raw_name: &str) -> Result<String, String> {
    let name = raw_name.trim();
    if name.is_empty() {
        return Err("分支名不能为空".into());
    }
    if name.starts_with('-') || name.contains("..") || name.contains(char::is_whitespace) {
        return Err(format!("非法分支名: {}", name));
    }
    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["check-ref-format", "--branch", name],
        GitCmdMode::ReadOnly,
        None,
    )
    .map_err(exec_err_to_string)?;
    if out.exit_code != 0 {
        return Err(format!("分支名「{}」不符合 Git 命名规范", name));
    }
    Ok(name.to_string())
}

fn stage_files_with_ctx(
    ctx: &RepoContext,
    paths: &[String],
    all_in_scope: bool,
    only_subdir: bool,
) -> Result<(), String> {
    if all_in_scope {
        let mut args: Vec<&str> = vec!["add", "-A"];
        let subdir = ctx.subdir_prefix.trim_end_matches('/');
        if only_subdir && !subdir.is_empty() {
            args.push("--");
            args.push(subdir);
        }
        let out = run_git_cmd_opts(
            &ctx.git_exe,
            &ctx.repo_root,
            &ctx.env,
            &args,
            GitCmdMode::LocalWrite,
            None,
        )
        .map_err(exec_err_to_string)?;
        if out.exit_code != 0 {
            return Err(clean_git_error(&out, "git add 暂存失败"));
        }
        return Ok(());
    }

    let clean = sanitize_repo_rel_paths(paths)?;
    for chunk in clean.chunks(GIT_PATH_CHUNK_SIZE) {
        let mut args: Vec<&str> = Vec::with_capacity(chunk.len() + 3);
        args.push("add");
        args.push("-A");
        args.push("--");
        for p in chunk {
            args.push(p.as_str());
        }
        let out = run_git_cmd_opts(
            &ctx.git_exe,
            &ctx.repo_root,
            &ctx.env,
            &args,
            GitCmdMode::LocalWrite,
            None,
        )
        .map_err(exec_err_to_string)?;
        if out.exit_code != 0 {
            return Err(clean_git_error(&out, "git add 暂存失败"));
        }
    }
    Ok(())
}

/// Stage specific files/directories or all changes in scope (`git add -A`).
pub fn stage_files(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    paths: &[String],
    all_in_scope: bool,
    only_subdir: bool,
) -> Result<GitActionResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    stage_files_with_ctx(&ctx, paths, all_in_scope, only_subdir)?;
    let summary = if all_in_scope {
        "已暂存全部改动".to_string()
    } else if paths.len() == 1 {
        format!("已暂存 {}", paths[0])
    } else {
        format!("已暂存 {} 项改动", paths.len())
    };
    Ok(GitActionResult {
        summary,
        detail: None,
        commit_hash: None,
    })
}

/// Unstage specific files/directories or all staged changes in scope (handles unborn repos cleanly).
pub fn unstage_files(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    paths: &[String],
    all_in_scope: bool,
    only_subdir: bool,
) -> Result<GitActionResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let parsed = query_status_internal(&ctx, false)?;
    let unborn = parsed.head_oid.is_none();

    if all_in_scope {
        let subdir = ctx.subdir_prefix.trim_end_matches('/');
        let args: Vec<&str> = if unborn {
            let mut a = vec!["rm", "--cached", "-r", "-f", "--ignore-unmatch", "--"];
            if only_subdir && !subdir.is_empty() {
                a.push(subdir);
            } else {
                a.push(".");
            }
            a
        } else {
            let mut a = vec!["reset", "-q", "HEAD"];
            if only_subdir && !subdir.is_empty() {
                a.push("--");
                a.push(subdir);
            }
            a
        };
        let out = run_git_cmd_opts(
            &ctx.git_exe,
            &ctx.repo_root,
            &ctx.env,
            &args,
            GitCmdMode::LocalWrite,
            None,
        )
        .map_err(exec_err_to_string)?;
        if out.exit_code != 0 {
            return Err(clean_git_error(&out, "撤销暂存失败"));
        }
        return Ok(GitActionResult {
            summary: "已撤销全部暂存".into(),
            detail: None,
            commit_hash: None,
        });
    }

    let clean = sanitize_repo_rel_paths(paths)?;
    for chunk in clean.chunks(GIT_PATH_CHUNK_SIZE) {
        let mut args: Vec<&str> = if unborn {
            vec!["rm", "--cached", "-r", "-f", "--ignore-unmatch", "--"]
        } else {
            vec!["reset", "-q", "HEAD", "--"]
        };
        for p in chunk {
            args.push(p.as_str());
        }
        let out = run_git_cmd_opts(
            &ctx.git_exe,
            &ctx.repo_root,
            &ctx.env,
            &args,
            GitCmdMode::LocalWrite,
            None,
        )
        .map_err(exec_err_to_string)?;
        if out.exit_code != 0 {
            return Err(clean_git_error(&out, "撤销暂存失败"));
        }
    }

    let summary = if clean.len() == 1 {
        format!("已撤销暂存 {}", clean[0])
    } else {
        format!("已撤销 {} 项暂存", clean.len())
    };
    Ok(GitActionResult {
        summary,
        detail: None,
        commit_hash: None,
    })
}

/// Discard unstaged working-tree edits (tracked -> `git checkout --`, untracked -> `git clean -f -d --`).
pub fn discard_file_changes(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    paths: &[String],
) -> Result<GitActionResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let clean = sanitize_repo_rel_paths(paths)?;
    let parsed = query_status_internal(&ctx, true)?;

    let mut tracked_targets: Vec<String> = Vec::new();
    let mut untracked_targets: Vec<String> = Vec::new();
    let mut seen_tracked = HashSet::new();
    let mut seen_untracked = HashSet::new();

    for req in &clean {
        let dir_prefix = format!("{}/", req);
        let mut matched_any = false;
        for f in &parsed.files {
            let matches = f.path == *req || f.path.starts_with(&dir_prefix);
            if !matches {
                continue;
            }
            matched_any = true;
            if f.kind == "untracked" {
                if seen_untracked.insert(f.path.clone()) {
                    untracked_targets.push(f.path.clone());
                }
            } else if f.unstaged {
                if seen_tracked.insert(f.path.clone()) {
                    tracked_targets.push(f.path.clone());
                }
            }
        }
        if !matched_any {
            return Err(format!("未找到可丢弃的未暂存改动: {}", req));
        }
    }

    if tracked_targets.is_empty() && untracked_targets.is_empty() {
        return Err("选定路径没有可丢弃的未暂存改动（已暂存内容请先撤销暂存）".into());
    }

    for chunk in tracked_targets.chunks(GIT_PATH_CHUNK_SIZE) {
        let mut args: Vec<&str> = vec!["checkout", "--"];
        for p in chunk {
            args.push(p.as_str());
        }
        let out = run_git_cmd_opts(
            &ctx.git_exe,
            &ctx.repo_root,
            &ctx.env,
            &args,
            GitCmdMode::LocalWrite,
            None,
        )
        .map_err(exec_err_to_string)?;
        if out.exit_code != 0 {
            return Err(clean_git_error(&out, "丢弃已跟踪文件改动失败"));
        }
    }

    for chunk in untracked_targets.chunks(GIT_PATH_CHUNK_SIZE) {
        let mut args: Vec<&str> = vec!["clean", "-f", "-d", "--"];
        for p in chunk {
            args.push(p.as_str());
        }
        let out = run_git_cmd_opts(
            &ctx.git_exe,
            &ctx.repo_root,
            &ctx.env,
            &args,
            GitCmdMode::LocalWrite,
            None,
        )
        .map_err(exec_err_to_string)?;
        if out.exit_code != 0 {
            return Err(clean_git_error(&out, "清理未跟踪文件失败"));
        }
    }

    let total = tracked_targets.len() + untracked_targets.len();
    Ok(GitActionResult {
        summary: format!("已丢弃 {} 个文件的未暂存改动", total),
        detail: None,
        commit_hash: None,
    })
}

/// Read the full message body of HEAD commit (used to prefill Amend input).
pub fn get_head_commit_message(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
) -> Result<String, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["log", "-1", "--format=%B", "HEAD"],
        GitCmdMode::ReadOnly,
        None,
    )
    .map_err(exec_err_to_string)?;
    if out.exit_code != 0 {
        return Err(clean_git_error(&out, "读取上次提交说明失败"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Create a commit (or amend an unpushed local HEAD commit) via `git commit -F -` stdin pipe.
pub fn commit_staged(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    message: &str,
    amend: bool,
    stage_all_if_empty: bool,
    only_subdir: bool,
) -> Result<GitActionResult, String> {
    let msg = message.trim();
    if msg.is_empty() {
        return Err("提交说明不能为空".into());
    }

    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let parsed = query_status_internal(&ctx, false)?;

    if parsed.repo_conflicted_count > 0 {
        return Err("当前存在未解决的合并冲突，请先解决冲突后再提交".into());
    }

    if amend {
        ensure_head_unpushed_and_attached(&parsed)?;
    } else if parsed.repo_staged_count == 0 {
        if stage_all_if_empty {
            let scoped_total = if only_subdir {
                parsed.changed_count
            } else {
                parsed.repo_changed_count
            };
            if scoped_total == 0 {
                return Err("当前没有可提交的改动文件".into());
            }
            stage_files_with_ctx(&ctx, &[], true, only_subdir)?;
        } else {
            return Err("暂存区为空，请先 git add 至少一个文件后再提交".into());
        }
    }

    let mut args: Vec<&str> = vec!["commit", "-F", "-"];
    if amend {
        args.push("--amend");
    }

    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &args,
        GitCmdMode::LocalWrite,
        Some(msg.as_bytes()),
    )
    .map_err(exec_err_to_string)?;

    if out.exit_code != 0 {
        return Err(clean_git_error(&out, "git commit 提交失败"));
    }

    let short_hash = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["rev-parse", "--short", "HEAD"],
        GitCmdMode::ReadOnly,
        None,
    )
    .ok()
    .filter(|o| o.exit_code == 0)
    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    .filter(|s| !s.is_empty());

    let subject_line = msg.lines().next().unwrap_or(msg);
    Ok(GitActionResult {
        summary: if amend {
            "已更新上次本地提交 (Amend)".into()
        } else {
            "提交成功".into()
        },
        detail: Some(subject_line.to_string()),
        commit_hash: short_hash,
    })
}

/// Soft-undo the latest local unpushed HEAD commit, keeping all changes staged and returning its message.
/// Strictly refuses to undo any commit already pushed to the remote tracking branch.
pub fn undo_last_commit(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
) -> Result<GitUndoCommitResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let parsed = query_status_internal(&ctx, false)?;
    ensure_head_unpushed_and_attached(&parsed)?;

    let info_out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["log", "-1", "--format=%h%x1f%P%x1f%B", "HEAD"],
        GitCmdMode::ReadOnly,
        None,
    )
    .map_err(exec_err_to_string)?;
    if info_out.exit_code != 0 {
        return Err(clean_git_error(&info_out, "读取当前 HEAD 提交信息失败"));
    }

    let raw = String::from_utf8_lossy(&info_out.stdout);
    let mut parts = raw.splitn(3, '\x1f');
    let undone_hash = parts.next().unwrap_or("").trim().to_string();
    let parents_raw = parts.next().unwrap_or("").trim();
    let restored_message = parts.next().unwrap_or("").trim().to_string();
    let has_parent = !parents_raw.is_empty();

    let reset_args: &[&str] = if has_parent {
        &["reset", "--soft", "HEAD~1"]
    } else {
        // Initial root commit: remove HEAD ref while keeping all tracked files staged in the index
        &["update-ref", "-d", "HEAD"]
    };

    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        reset_args,
        GitCmdMode::LocalWrite,
        None,
    )
    .map_err(exec_err_to_string)?;

    if out.exit_code != 0 {
        return Err(clean_git_error(&out, "撤销上次提交失败"));
    }

    Ok(GitUndoCommitResult {
        undone_hash,
        restored_message,
    })
}

/// Push current branch to its upstream, or auto-publish (`git push -u <remote> HEAD`) if no upstream is set.
pub fn push_current_branch(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
) -> Result<GitActionResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let parsed = query_status_internal(&ctx, false)?;

    if parsed.head_oid.is_none() {
        return Err("当前仓库尚无提交记录，无法推送".into());
    }
    if parsed.detached {
        return Err("当前处于游离 HEAD 状态，请先切回本地分支后再推送".into());
    }

    let branch_name = parsed.head.clone().unwrap_or_else(|| "HEAD".into());

    if let Some(upstream) = parsed.upstream.clone() {
        let out = run_git_cmd_opts(
            &ctx.git_exe,
            &ctx.repo_root,
            &ctx.env,
            &["push"],
            GitCmdMode::Network,
            None,
        )
        .map_err(exec_err_to_string)?;
        if out.exit_code != 0 {
            return Err(clean_git_error(&out, "git push 推送失败"));
        }
        return Ok(GitActionResult {
            summary: format!("已推送至 {}", upstream),
            detail: None,
            commit_hash: None,
        });
    }

    let rem_out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["remote"],
        GitCmdMode::ReadOnly,
        None,
    )
    .map_err(exec_err_to_string)?;
    let remotes: Vec<String> = String::from_utf8_lossy(&rem_out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();

    let remote = remotes
        .iter()
        .find(|r| r.as_str() == "origin")
        .or_else(|| remotes.first())
        .cloned()
        .ok_or_else(|| "当前仓库尚未配置远端地址（remote），请先在终端执行 git remote add origin <url>".to_string())?;

    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["push", "-u", &remote, "HEAD"],
        GitCmdMode::Network,
        None,
    )
    .map_err(exec_err_to_string)?;
    if out.exit_code != 0 {
        return Err(clean_git_error(&out, "发布分支并推送失败"));
    }

    Ok(GitActionResult {
        summary: format!("已发布并推送至 {}/{}", remote, branch_name),
        detail: None,
        commit_hash: None,
    })
}

/// Fast-forward pull from upstream (`git pull --ff-only`).
pub fn pull_current_branch(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
) -> Result<GitActionResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let parsed = query_status_internal(&ctx, false)?;

    if parsed.detached {
        return Err("当前处于游离 HEAD 状态，无法执行拉取".into());
    }
    let upstream = parsed
        .upstream
        .ok_or_else(|| "当前分支尚未关联上游远端分支，请先推送发布或设置上游分支".to_string())?;

    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["pull", "--ff-only"],
        GitCmdMode::Network,
        None,
    )
    .map_err(exec_err_to_string)?;

    if out.exit_code != 0 {
        let raw_err = clean_git_error(&out, "git pull 拉取失败");
        let lower = raw_err.to_ascii_lowercase();
        if lower.contains("not possible to fast-forward") || lower.contains("diverging branches") {
            return Err(format!(
                "本地与远端 {} 已分叉，无法快进拉取（--ff-only）；请在终端使用 git pull --rebase 或合并处理。\n{}",
                upstream, raw_err
            ));
        }
        return Err(raw_err);
    }

    let stdout_line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    Ok(GitActionResult {
        summary: format!("已从 {} 拉取更新", upstream),
        detail: stdout_line,
        commit_hash: None,
    })
}

/// Fetch all remotes and prune deleted remote tracking refs (`git fetch --all --prune`).
pub fn fetch_remote(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
) -> Result<GitActionResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["fetch", "--all", "--prune"],
        GitCmdMode::Network,
        None,
    )
    .map_err(exec_err_to_string)?;
    if out.exit_code != 0 {
        return Err(clean_git_error(&out, "git fetch 同步远端信息失败"));
    }
    Ok(GitActionResult {
        summary: "已拉取远端分支与提交信息 (Fetch)".into(),
        detail: None,
        commit_hash: None,
    })
}

fn finalize_diff_result(
    path: String,
    mode: String,
    commit_hash: Option<String>,
    raw_bytes: &[u8],
) -> GitDiffResult {
    let sample_len = raw_bytes.len().min(8192);
    let raw_str_sample = String::from_utf8_lossy(&raw_bytes[..sample_len]);
    let has_nul = raw_bytes[..sample_len].contains(&0);
    let git_binary_marker = raw_str_sample.contains("Binary files ")
        || raw_str_sample.contains("GIT binary patch");

    if has_nul || git_binary_marker {
        return GitDiffResult {
            path,
            mode,
            commit_hash,
            diff_text: String::new(),
            additions: 0,
            deletions: 0,
            is_binary: true,
            truncated: false,
        };
    }

    let mut truncated = raw_bytes.len() > MAX_DIFF_BYTES;
    let slice = if truncated {
        &raw_bytes[..MAX_DIFF_BYTES]
    } else {
        raw_bytes
    };
    let text = String::from_utf8_lossy(slice);

    let mut out_lines: Vec<&str> = Vec::new();
    let mut additions = 0usize;
    let mut deletions = 0usize;

    for (idx, line) in text.lines().enumerate() {
        if idx >= MAX_DIFF_LINES {
            truncated = true;
            break;
        }
        if line.starts_with('+') && !line.starts_with("+++") {
            additions += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            deletions += 1;
        }
        out_lines.push(line);
    }

    GitDiffResult {
        path,
        mode,
        commit_hash,
        diff_text: out_lines.join("\n"),
        additions,
        deletions,
        is_binary: false,
        truncated,
    }
}

/// Inspect unified diff preview for a staged, unstaged, untracked, or historical commit file.
pub fn inspect_file_diff(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    repo_rel_path: &str,
    mode: &str,
    commit_hash: Option<&str>,
) -> Result<GitDiffResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let clean_path = sanitize_repo_rel_path(repo_rel_path)?;

    if mode == "untracked" {
        let abs = ctx.repo_root.join(&clean_path);
        if !abs.is_file() {
            return Err("未跟踪文件不存在或已被移除".into());
        }
        let f = std::fs::File::open(&abs)
            .map_err(|e| format!("读取未跟踪文件失败: {}", e))?;
        let mut buf = Vec::new();
        let mut handle = f.take((MAX_DIFF_BYTES + 1) as u64);
        let _ = handle.read_to_end(&mut buf);
        let truncated_read = buf.len() > MAX_DIFF_BYTES;
        if truncated_read {
            buf.truncate(MAX_DIFF_BYTES);
        }
        let sample_len = buf.len().min(8192);
        if buf[..sample_len].contains(&0) {
            return Ok(GitDiffResult {
                path: clean_path,
                mode: "untracked".into(),
                commit_hash: None,
                diff_text: String::new(),
                additions: 0,
                deletions: 0,
                is_binary: true,
                truncated: false,
            });
        }
        let content = String::from_utf8_lossy(&buf);
        let all_lines: Vec<&str> = content.lines().collect();
        let line_count = all_lines.len().min(MAX_DIFF_LINES);
        let truncated = truncated_read || all_lines.len() > MAX_DIFF_LINES;
        let mut diff_lines: Vec<String> = Vec::with_capacity(line_count + 3);
        diff_lines.push("--- /dev/null".into());
        diff_lines.push(format!("+++ b/{}", clean_path));
        diff_lines.push(format!("@@ -0,0 +1,{} @@", line_count));
        for line in all_lines.iter().take(line_count) {
            diff_lines.push(format!("+{}", line));
        }
        return Ok(GitDiffResult {
            path: clean_path,
            mode: "untracked".into(),
            commit_hash: None,
            diff_text: diff_lines.join("\n"),
            additions: line_count,
            deletions: 0,
            is_binary: false,
            truncated,
        });
    }

    if mode == "commit" {
        let hash = commit_hash
            .map(str::trim)
            .filter(|h| h.len() >= 4 && h.len() <= 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
            .ok_or_else(|| "无效的提交哈希".to_string())?;
        let out = run_git_cmd_opts(
            &ctx.git_exe,
            &ctx.repo_root,
            &ctx.env,
            &[
                "diff-tree",
                "-p",
                "--no-commit-id",
                "--root",
                "-m",
                "--first-parent",
                "--no-color",
                "--unified=3",
                hash,
                "--",
                &clean_path,
            ],
            GitCmdMode::ReadOnly,
            None,
        )
        .map_err(exec_err_to_string)?;
        if out.exit_code != 0 {
            return Err(clean_git_error(&out, "读取提交 Diff 失败"));
        }
        return Ok(finalize_diff_result(
            clean_path,
            "commit".into(),
            Some(hash.to_string()),
            &out.stdout,
        ));
    }

    let args: Vec<&str> = if mode == "staged" {
        vec!["diff", "--cached", "--no-color", "--unified=3", "--", &clean_path]
    } else {
        vec!["diff", "--no-color", "--unified=3", "--", &clean_path]
    };

    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &args,
        GitCmdMode::ReadOnly,
        None,
    )
    .map_err(exec_err_to_string)?;
    if out.exit_code != 0 {
        return Err(clean_git_error(&out, "读取文件 Diff 失败"));
    }

    Ok(finalize_diff_result(
        clean_path,
        if mode == "staged" { "staged" } else { "unstaged" }.into(),
        None,
        &out.stdout,
    ))
}

/// List local and remote branches sorted with current branch first, then local by recent activity, then remote.
pub fn list_branches(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
) -> Result<Vec<GitBranchInfo>, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(HEAD)%1f%(refname)%1f%(refname:short)%1f%(upstream:short)%1f%(objectname:short)%1f%(contents:subject)",
            "refs/heads",
            "refs/remotes",
        ],
        GitCmdMode::ReadOnly,
        None,
    )
    .map_err(exec_err_to_string)?;
    if out.exit_code != 0 {
        return Err(clean_git_error(&out, "读取分支列表失败"));
    }

    let mut locals: Vec<GitBranchInfo> = Vec::new();
    let mut remotes: Vec<GitBranchInfo> = Vec::new();
    let stdout = String::from_utf8_lossy(&out.stdout);

    for line in stdout.lines() {
        let parts: Vec<&str> = line.splitn(6, '\x1f').collect();
        if parts.len() < 6 {
            continue;
        }
        let is_current = parts[0].trim() == "*";
        let full_ref = parts[1].trim();
        let short_name = parts[2].trim().to_string();
        if short_name.is_empty() {
            continue;
        }
        let is_remote = full_ref.starts_with("refs/remotes/");
        if is_remote && (full_ref.ends_with("/HEAD") || short_name.ends_with("/HEAD")) {
            continue;
        }
        let upstream = {
            let u = parts[3].trim();
            if u.is_empty() {
                None
            } else {
                Some(u.to_string())
            }
        };
        let info = GitBranchInfo {
            name: short_name,
            is_current,
            is_remote,
            upstream,
            short_hash: parts[4].trim().to_string(),
            subject: parts[5].trim().to_string(),
        };
        if is_remote {
            remotes.push(info);
        } else if is_current {
            locals.insert(0, info);
        } else {
            locals.push(info);
        }
    }

    locals.extend(remotes);
    Ok(locals)
}

/// Switch to an existing local branch or track a remote branch (`git switch`).
pub fn switch_branch(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    branch_name: &str,
    is_remote: bool,
) -> Result<GitActionResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let clean = branch_name.trim();
    if clean.is_empty() || clean.starts_with('-') || clean.contains("..") || clean.contains(char::is_whitespace) {
        return Err(format!("非法分支名: {}", branch_name));
    }

    if is_remote {
        // Strip remote prefix (`origin/feat/x` -> `feat/x`) and check if local branch already exists
        let local_candidate = clean.split_once('/').map(|(_, b)| b).unwrap_or(clean);
        let local_ref = format!("refs/heads/{}", local_candidate);
        let exists = run_git_cmd_opts(
            &ctx.git_exe,
            &ctx.repo_root,
            &ctx.env,
            &["show-ref", "--verify", "--quiet", &local_ref],
            GitCmdMode::ReadOnly,
            None,
        )
        .map(|o| o.exit_code == 0)
        .unwrap_or(false);

        let out = if exists {
            run_git_cmd_opts(
                &ctx.git_exe,
                &ctx.repo_root,
                &ctx.env,
                &["switch", "--", local_candidate],
                GitCmdMode::LocalWrite,
                None,
            )
            .map_err(exec_err_to_string)?
        } else {
            run_git_cmd_opts(
                &ctx.git_exe,
                &ctx.repo_root,
                &ctx.env,
                &["switch", "--track", "--", clean],
                GitCmdMode::LocalWrite,
                None,
            )
            .map_err(exec_err_to_string)?
        };
        if out.exit_code != 0 {
            return Err(clean_git_error(&out, "切换分支失败"));
        }
        return Ok(GitActionResult {
            summary: format!("已切换至分支 {}", local_candidate),
            detail: Some(format!("跟踪 {}", clean)),
            commit_hash: None,
        });
    }

    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["switch", "--", clean],
        GitCmdMode::LocalWrite,
        None,
    )
    .map_err(exec_err_to_string)?;
    if out.exit_code != 0 {
        return Err(clean_git_error(&out, "切换分支失败"));
    }

    Ok(GitActionResult {
        summary: format!("已切换至分支 {}", clean),
        detail: None,
        commit_hash: None,
    })
}

/// Create a new local branch from HEAD (or optional start point) and switch to it (`git switch -c`).
pub fn create_and_switch_branch(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    new_branch: &str,
) -> Result<GitActionResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let valid = validate_branch_ref_name(&ctx, new_branch)?;

    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["switch", "-c", &valid],
        GitCmdMode::LocalWrite,
        None,
    )
    .map_err(exec_err_to_string)?;
    if out.exit_code != 0 {
        return Err(clean_git_error(&out, "新建并切换分支失败"));
    }

    Ok(GitActionResult {
        summary: format!("已新建并切换至分支 {}", valid),
        detail: None,
        commit_hash: None,
    })
}

/// List all entries in `git stash list`.
pub fn list_stashes(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
) -> Result<Vec<GitStashEntry>, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["stash", "list", "--format=%gd%x1f%cr%x1f%gs"],
        GitCmdMode::ReadOnly,
        None,
    )
    .map_err(exec_err_to_string)?;
    if out.exit_code != 0 {
        return Err(clean_git_error(&out, "读取 Stash 列表失败"));
    }

    let mut entries = Vec::new();
    for (idx, line) in String::from_utf8_lossy(&out.stdout).lines().enumerate() {
        let parts: Vec<&str> = line.splitn(3, '\x1f').collect();
        if parts.len() < 3 {
            continue;
        }
        let reference = parts[0].trim().to_string();
        if reference.is_empty() {
            continue;
        }
        entries.push(GitStashEntry {
            index: idx,
            reference,
            relative_time: parts[1].trim().to_string(),
            message: parts[2].trim().to_string(),
        });
    }
    Ok(entries)
}

/// Stash current working tree changes (`git stash push [-u] [-m <msg>]`).
pub fn stash_push(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    message: Option<&str>,
    include_untracked: bool,
) -> Result<GitActionResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let parsed = query_status_internal(&ctx, false)?;
    if parsed.repo_changed_count == 0 {
        return Err("工作区干净，没有可储藏的改动".into());
    }
    if parsed.head_oid.is_none() {
        return Err("当前仓库尚无任何提交记录，Git 暂不支持在首次提交前执行 stash".into());
    }

    let mut args: Vec<&str> = vec!["stash", "push"];
    if include_untracked {
        args.push("-u");
    }
    let trimmed_msg = message.map(str::trim).filter(|s| !s.is_empty());
    if let Some(m) = trimmed_msg {
        args.push("-m");
        args.push(m);
    }

    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &args,
        GitCmdMode::LocalWrite,
        None,
    )
    .map_err(exec_err_to_string)?;
    if out.exit_code != 0 {
        return Err(clean_git_error(&out, "Stash 储藏失败"));
    }

    Ok(GitActionResult {
        summary: "已储藏当前工作区改动 (Stash)".into(),
        detail: trimmed_msg.map(str::to_string),
        commit_hash: None,
    })
}

/// Apply or pop a stash entry (`git stash pop` / `git stash apply`).
pub fn stash_pop_or_apply(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    stash_ref: &str,
    drop_after: bool,
) -> Result<GitActionResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let valid_ref = validate_stash_ref(stash_ref)?;
    let subcmd = if drop_after { "pop" } else { "apply" };

    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["stash", subcmd, &valid_ref],
        GitCmdMode::LocalWrite,
        None,
    )
    .map_err(exec_err_to_string)?;
    if out.exit_code != 0 {
        return Err(clean_git_error(
            &out,
            if drop_after { "弹出 Stash 失败" } else { "应用 Stash 失败" },
        ));
    }

    Ok(GitActionResult {
        summary: if drop_after {
            format!("已恢复并移除 {}", valid_ref)
        } else {
            format!("已应用 {}", valid_ref)
        },
        detail: None,
        commit_hash: None,
    })
}

/// Drop a stash entry (`git stash drop <ref>`).
pub fn stash_drop(
    cwd: &Path,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    stash_ref: &str,
) -> Result<GitActionResult, String> {
    let ctx = probe_repo_or_err(cwd, extra_paths, project_env)?;
    let valid_ref = validate_stash_ref(stash_ref)?;

    let out = run_git_cmd_opts(
        &ctx.git_exe,
        &ctx.repo_root,
        &ctx.env,
        &["stash", "drop", &valid_ref],
        GitCmdMode::LocalWrite,
        None,
    )
    .map_err(exec_err_to_string)?;
    if out.exit_code != 0 {
        return Err(clean_git_error(&out, "删除 Stash 失败"));
    }

    Ok(GitActionResult {
        summary: format!("已删除 {}", valid_ref),
        detail: None,
        commit_hash: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_v2_z_with_unicode_renames_conflicts_and_subdirs() {
        let payload = concat!(
            "# branch.oid 0123456789abcdef0123456789abcdef01234567\0",
            "# branch.head feat/git-tree\0",
            "# branch.upstream origin/feat/git-tree\0",
            "# branch.ab +2 -1\0",
            "# stash 3\0",
            "1 .M N... 100644 100644 100644 aaa bbb packages/web/src/中文 文件.ts\0",
            "1 A. N... 100644 100644 100644 000 ccc packages/web/src/new.ts\0",
            "1 .D N... 100644 100644 100644 ddd 000 packages/api/old.rs\0",
            "2 R. N... 100644 100644 100644 eee fff R100 packages/web/src/renamed.ts\0packages/web/src/before.ts\0",
            "u UU N... 100644 100644 100644 100644 111 222 333 packages/web/conflict.json\0",
            "? packages/web/untracked dir/草稿.md\0",
        );

        let parsed = parse_porcelain_v2_z(payload.as_bytes(), "packages/web/", true, 2000);
        assert_eq!(parsed.head.as_deref(), Some("feat/git-tree"));
        assert_eq!(
            parsed.head_oid.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        assert!(!parsed.detached);
        assert_eq!(parsed.upstream.as_deref(), Some("origin/feat/git-tree"));
        assert_eq!(parsed.ahead, 2);
        assert_eq!(parsed.behind, 1);
        assert_eq!(parsed.stash_count, 3);
        assert_eq!(parsed.repo_changed_count, 6);
        assert_eq!(parsed.changed_count, 5);
        assert_eq!(parsed.repo_staged_count, 2);
        assert_eq!(parsed.repo_unstaged_count, 2);
        assert_eq!(parsed.repo_untracked_count, 1);
        assert_eq!(parsed.repo_conflicted_count, 1);
        assert_eq!(parsed.staged_count, 2);
        assert_eq!(parsed.unstaged_count, 1);
        assert_eq!(parsed.untracked_count, 1);
        assert_eq!(parsed.conflicted_count, 1);
        assert!(!parsed.files_truncated);

        assert_eq!(parsed.files[0].path, "packages/web/src/中文 文件.ts");
        assert_eq!(parsed.files[0].kind, "modified");
        assert!(!parsed.files[0].staged);
        assert!(parsed.files[0].unstaged);
        assert!(parsed.files[0].in_project_subdir);

        assert_eq!(parsed.files[1].kind, "added");
        assert!(parsed.files[1].staged);
        assert!(!parsed.files[1].unstaged);

        assert_eq!(parsed.files[2].kind, "deleted");
        assert!(!parsed.files[2].in_project_subdir);

        assert_eq!(parsed.files[3].kind, "renamed");
        assert_eq!(parsed.files[3].path, "packages/web/src/renamed.ts");
        assert_eq!(
            parsed.files[3].orig_path.as_deref(),
            Some("packages/web/src/before.ts")
        );

        assert_eq!(parsed.files[4].kind, "conflicted");
        assert_eq!(parsed.files[5].kind, "untracked");
        assert_eq!(parsed.files[5].path, "packages/web/untracked dir/草稿.md");
    }

    #[test]
    fn parses_unborn_and_detached_head() {
        let unborn = "# branch.oid (initial)\0# branch.head main\0? README.md\0";
        let p1 = parse_porcelain_v2_z(unborn.as_bytes(), "", true, 100);
        assert_eq!(p1.head.as_deref(), Some("main"));
        assert_eq!(p1.head_oid, None);
        assert!(!p1.detached);
        assert_eq!(p1.changed_count, 1);

        let detached = "# branch.oid deadbeef\0# branch.head (detached)\0";
        let p2 = parse_porcelain_v2_z(detached.as_bytes(), "", true, 100);
        assert!(p2.detached);
        assert_eq!(p2.head, None);
        assert_eq!(p2.head_oid.as_deref(), Some("deadbeef"));
    }

    #[test]
    fn parses_decorate_full_badges_accurately() {
        let badges = parse_decorate_full(
            "HEAD -> refs/heads/feat/ui, refs/remotes/origin/main, refs/remotes/origin/HEAD, tag: refs/tags/v1.2.0, refs/heads/dev/alpha",
        );
        assert_eq!(
            badges,
            vec![
                GitRefBadge {
                    kind: "head".into(),
                    name: "feat/ui".into()
                },
                GitRefBadge {
                    kind: "remote".into(),
                    name: "origin/main".into()
                },
                GitRefBadge {
                    kind: "tag".into(),
                    name: "v1.2.0".into()
                },
                GitRefBadge {
                    kind: "branch".into(),
                    name: "dev/alpha".into()
                },
            ]
        );
    }

    #[test]
    fn parses_git_log_z_and_diff_tree_z() {
        let log_raw = concat!(
            "aaaa1111\x1faaaa111\x1fbbbb2222 cccc3333\x1fAlice\x1f1730000000\x1f2 hours ago\x1fHEAD -> refs/heads/main\x1fMerge branch 'feat'\0",
            "bbbb2222\x1fbbbb222\x1f\x1fBob\x1f1729990000\x1f1 day ago\x1f\x1fInitial commit\0",
        );
        let commits = parse_git_log_z(log_raw.as_bytes());
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].parents, vec!["bbbb2222", "cccc3333"]);
        assert_eq!(commits[0].refs[0].kind, "head");
        assert_eq!(commits[0].refs[0].name, "main");
        assert_eq!(commits[1].parents.len(), 0);

        let diff_raw = "M\0src/main.ts\0R095\0old/a.rs\0new/b.rs\0A\0README.md\0";
        let (files, total, truncated) = parse_diff_tree_name_status_z(diff_raw.as_bytes(), 100);
        assert_eq!(total, 3);
        assert!(!truncated);
        assert_eq!(files[0].status, "M");
        assert_eq!(files[0].path, "src/main.ts");
        assert_eq!(files[1].status, "R");
        assert_eq!(files[1].orig_path.as_deref(), Some("old/a.rs"));
        assert_eq!(files[1].path, "new/b.rs");
        assert_eq!(files[2].status, "A");
    }

    #[test]
    fn inspects_real_temp_git_repo_without_creating_lock_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let env = build_fresh_project_env(&[], &Default::default(), false);
        let Ok(git_exe) = resolve_git_executable(tmp.path(), &env) else {
            // Skip integration check only if git is absent from CI host
            return;
        };

        let init = run_git_cmd(&git_exe, tmp.path(), &env, &["init"]).expect("git init");
        assert_eq!(init.exit_code, 0);
        let _ = run_git_cmd(&git_exe, tmp.path(), &env, &["config", "user.email", "dev@example.com"]);
        let _ = run_git_cmd(&git_exe, tmp.path(), &env, &["config", "user.name", "DevDeck"]);

        std::fs::write(tmp.path().join("hello.txt"), "v1\n").unwrap();
        let _ = run_git_cmd(&git_exe, tmp.path(), &env, &["add", "hello.txt"]);
        let _ = run_git_cmd(&git_exe, tmp.path(), &env, &["commit", "-m", "initial"]);

        // Create a modified tracked file and an untracked nested file
        std::fs::write(tmp.path().join("hello.txt"), "v2\n").unwrap();
        std::fs::create_dir_all(tmp.path().join("src/views")).unwrap();
        std::fs::write(tmp.path().join("src/views/中文视图.ts"), "export {};\n").unwrap();

        let snap = inspect_git_snapshot(tmp.path(), &[], &Default::default(), true, Some(20));
        assert_eq!(snap.summary.availability, "ok");
        assert_eq!(snap.summary.changed_count, 2);
        assert_eq!(snap.commits.len(), 1);
        assert_eq!(snap.commits[0].subject, "initial");
        assert!(snap.files.iter().any(|f| f.path == "hello.txt" && f.kind == "modified"));
        assert!(snap
            .files
            .iter()
            .any(|f| f.path == "src/views/中文视图.ts" && f.kind == "untracked"));
        assert!(!tmp.path().join(".git/index.lock").exists());

        let commit_files = inspect_commit_files(
            tmp.path(),
            &[],
            &Default::default(),
            &snap.commits[0].hash,
        )
        .expect("commit files");
        assert_eq!(commit_files.total_count, 1);
        assert_eq!(commit_files.files[0].path, "hello.txt");
        assert_eq!(commit_files.files[0].status, "A");
    }

    #[test]
    fn tracks_staged_partial_and_unpushed_commits_against_upstream() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let env = build_fresh_project_env(&[], &Default::default(), false);
        let Ok(git_exe) = resolve_git_executable(tmp.path(), &env) else {
            return;
        };

        let remote_dir = tmp.path().join("remote.git");
        let local_dir = tmp.path().join("local");
        std::fs::create_dir_all(&remote_dir).unwrap();
        std::fs::create_dir_all(&local_dir).unwrap();

        assert_eq!(
            run_git_cmd(&git_exe, &remote_dir, &env, &["init", "--bare"])
                .expect("bare init")
                .exit_code,
            0
        );
        assert_eq!(
            run_git_cmd(&git_exe, &local_dir, &env, &["init"])
                .expect("local init")
                .exit_code,
            0
        );
        let _ = run_git_cmd(&git_exe, &local_dir, &env, &["config", "user.email", "dev@example.com"]);
        let _ = run_git_cmd(&git_exe, &local_dir, &env, &["config", "user.name", "DevDeck"]);

        std::fs::write(local_dir.join("app.txt"), "v1\n").unwrap();
        let _ = run_git_cmd(&git_exe, &local_dir, &env, &["add", "app.txt"]);
        let _ = run_git_cmd(&git_exe, &local_dir, &env, &["commit", "-m", "c1"]);

        let remote_str = remote_dir.to_string_lossy().to_string();
        let _ = run_git_cmd(&git_exe, &local_dir, &env, &["remote", "add", "origin", &remote_str]);
        let push1 = run_git_cmd(&git_exe, &local_dir, &env, &["push", "-u", "origin", "HEAD"])
            .expect("push1");
        assert_eq!(push1.exit_code, 0);

        // Local commit (not pushed yet) + partially staged file
        std::fs::write(local_dir.join("app.txt"), "v2\n").unwrap();
        let _ = run_git_cmd(&git_exe, &local_dir, &env, &["add", "app.txt"]);
        let _ = run_git_cmd(&git_exe, &local_dir, &env, &["commit", "-m", "c2 local"]);

        std::fs::write(local_dir.join("app.txt"), "v3 staged\n").unwrap();
        let _ = run_git_cmd(&git_exe, &local_dir, &env, &["add", "app.txt"]);
        std::fs::write(local_dir.join("app.txt"), "v3 unstaged\n").unwrap();

        let snap = inspect_git_snapshot(&local_dir, &[], &Default::default(), true, Some(20));
        assert_eq!(snap.summary.ahead, 1);
        assert_eq!(snap.summary.staged_count, 1);
        assert_eq!(snap.summary.unstaged_count, 1);
        assert_eq!(snap.unpushed_hashes.len(), 1);
        assert_eq!(snap.unpushed_hashes[0], snap.commits[0].hash);

        // Push local commit -> unpushed_hashes becomes empty
        let push2 = run_git_cmd(&git_exe, &local_dir, &env, &["push"]).expect("push2");
        assert_eq!(push2.exit_code, 0);
        let snap_after = inspect_git_snapshot(&local_dir, &[], &Default::default(), true, Some(20));
        assert_eq!(snap_after.summary.ahead, 0);
        assert!(snap_after.unpushed_hashes.is_empty());
    }

    #[test]
    fn non_git_directory_returns_not_a_repo() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let summary = inspect_git_summary(tmp.path(), &[], &Default::default());
        assert!(summary.availability == "not_a_repo" || summary.availability == "git_not_found");
    }

    #[test]
    fn interactive_stage_commit_undo_push_pull_diff_branch_and_stash_workflow() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let env = build_fresh_project_env(&[], &Default::default(), false);
        let Ok(git_exe) = resolve_git_executable(tmp.path(), &env) else {
            return;
        };

        let remote_dir = tmp.path().join("remote.git");
        let local_dir = tmp.path().join("local");
        let peer_dir = tmp.path().join("peer");
        std::fs::create_dir_all(&remote_dir).unwrap();
        std::fs::create_dir_all(&local_dir).unwrap();

        assert_eq!(
            run_git_cmd(&git_exe, &remote_dir, &env, &["init", "--bare"])
                .expect("bare init")
                .exit_code,
            0
        );
        assert_eq!(
            run_git_cmd(&git_exe, &local_dir, &env, &["init"])
                .expect("local init")
                .exit_code,
            0
        );
        let _ = run_git_cmd(&git_exe, &local_dir, &env, &["config", "user.email", "dev@example.com"]);
        let _ = run_git_cmd(&git_exe, &local_dir, &env, &["config", "user.name", "DevDeck"]);
        let remote_str = remote_dir.to_string_lossy().to_string();
        let _ = run_git_cmd(&git_exe, &local_dir, &env, &["remote", "add", "origin", &remote_str]);

        // 1. Path traversal & .git internal guard
        assert!(stage_files(&local_dir, &[], &Default::default(), &["../outside.txt".into()], false, false).is_err());
        assert!(stage_files(&local_dir, &[], &Default::default(), &[".git/config".into()], false, false).is_err());

        // 2. Unborn repo: stage, unstage (`git rm --cached`), stage again, commit root, undo root (`update-ref -d HEAD`)
        std::fs::write(local_dir.join("README.md"), "# 初始文档\n第一行\n").unwrap();
        let diff_untracked = inspect_file_diff(&local_dir, &[], &Default::default(), "README.md", "untracked", None)
            .expect("untracked diff");
        assert_eq!(diff_untracked.additions, 2);
        assert!(diff_untracked.diff_text.contains("+# 初始文档"));

        stage_files(&local_dir, &[], &Default::default(), &["README.md".into()], false, false)
            .expect("stage unborn");
        assert_eq!(
            inspect_git_summary(&local_dir, &[], &Default::default()).staged_count,
            1
        );

        unstage_files(&local_dir, &[], &Default::default(), &["README.md".into()], false, false)
            .expect("unstage unborn");
        assert_eq!(
            inspect_git_summary(&local_dir, &[], &Default::default()).staged_count,
            0
        );

        // Stage-all-if-empty commit with multi-line Chinese & quotes via stdin
        let root_msg = "feat: 初始 \"提交\"\n\n包含多行中文说明";
        let root_commit = commit_staged(&local_dir, &[], &Default::default(), root_msg, false, true, false)
            .expect("commit root");
        assert!(root_commit.commit_hash.is_some());

        // Undo root commit softly -> keeps README.md staged & restores message
        let undone_root = undo_last_commit(&local_dir, &[], &Default::default()).expect("undo root");
        assert_eq!(undone_root.restored_message, root_msg);
        let after_undo_root = inspect_git_summary(&local_dir, &[], &Default::default());
        assert!(after_undo_root.head_oid.is_none());
        assert_eq!(after_undo_root.staged_count, 1);

        // Re-commit and auto-publish (`push -u origin HEAD`)
        commit_staged(&local_dir, &[], &Default::default(), root_msg, false, false, false)
            .expect("recommit root");
        let pub_res = push_current_branch(&local_dir, &[], &Default::default()).expect("publish push");
        assert!(pub_res.summary.contains("origin/"));

        // 3. Strictly refuse undo_last_commit AND amend on already-pushed HEAD!
        assert!(undo_last_commit(&local_dir, &[], &Default::default()).is_err());
        assert!(commit_staged(&local_dir, &[], &Default::default(), "try amend pushed", true, false, false).is_err());

        // 4. Local commit -> amend allowed -> undo allowed -> re-commit -> push
        std::fs::write(local_dir.join("README.md"), "# 初始文档\n第二行修改\n").unwrap();
        let diff_unstaged = inspect_file_diff(&local_dir, &[], &Default::default(), "README.md", "unstaged", None)
            .expect("unstaged diff");
        assert_eq!(diff_unstaged.additions, 1);
        assert_eq!(diff_unstaged.deletions, 1);

        stage_files(&local_dir, &[], &Default::default(), &[], true, false).expect("stage all");
        let diff_staged = inspect_file_diff(&local_dir, &[], &Default::default(), "README.md", "staged", None)
            .expect("staged diff");
        assert_eq!(diff_staged.additions, 1);

        commit_staged(&local_dir, &[], &Default::default(), "feat: 第二次提交", false, false, false)
            .expect("c2");
        assert_eq!(
            get_head_commit_message(&local_dir, &[], &Default::default()).expect("head msg"),
            "feat: 第二次提交"
        );
        commit_staged(&local_dir, &[], &Default::default(), "feat: 修正后的提交说明", true, false, false)
            .expect("amend unpushed");

        let undone_c2 = undo_last_commit(&local_dir, &[], &Default::default()).expect("undo unpushed c2");
        assert_eq!(undone_c2.restored_message, "feat: 修正后的提交说明");
        assert_eq!(inspect_git_summary(&local_dir, &[], &Default::default()).staged_count, 1);

        let c2_final = commit_staged(&local_dir, &[], &Default::default(), "feat: 最终提交", false, false, false)
            .expect("recommit c2");
        let commit_diff = inspect_file_diff(
            &local_dir,
            &[],
            &Default::default(),
            "README.md",
            "commit",
            c2_final.commit_hash.as_deref(),
        )
        .expect("commit diff");
        assert_eq!(commit_diff.additions, 1);

        push_current_branch(&local_dir, &[], &Default::default()).expect("push c2");
        assert_eq!(inspect_git_summary(&local_dir, &[], &Default::default()).ahead, 0);

        // 5. Discard tracked edit + untracked file
        std::fs::write(local_dir.join("README.md"), "dirty edit\n").unwrap();
        std::fs::write(local_dir.join("temp_scratch.txt"), "delete me\n").unwrap();
        discard_file_changes(
            &local_dir,
            &[],
            &Default::default(),
            &["README.md".into(), "temp_scratch.txt".into()],
        )
        .expect("discard");
        assert!(!local_dir.join("temp_scratch.txt").exists());
        assert_eq!(inspect_git_summary(&local_dir, &[], &Default::default()).repo_changed_count, 0);

        // 6. Branches + Stash push/list/pop/drop
        let orig_branch = inspect_git_summary(&local_dir, &[], &Default::default())
            .head
            .expect("orig branch");
        create_and_switch_branch(&local_dir, &[], &Default::default(), "feat/git-ops")
            .expect("create branch");
        let branches = list_branches(&local_dir, &[], &Default::default()).expect("list branches");
        assert!(branches.iter().any(|b| b.name == "feat/git-ops" && b.is_current));

        std::fs::write(local_dir.join("wip.txt"), "work in progress\n").unwrap();
        stash_push(&local_dir, &[], &Default::default(), Some("临时储藏"), true).expect("stash push");
        assert!(!local_dir.join("wip.txt").exists());
        let stashes = list_stashes(&local_dir, &[], &Default::default()).expect("list stashes");
        assert_eq!(stashes.len(), 1);
        assert!(stashes[0].message.contains("临时储藏"));

        stash_pop_or_apply(&local_dir, &[], &Default::default(), "stash@{0}", false).expect("stash apply");
        assert!(local_dir.join("wip.txt").exists());
        stash_drop(&local_dir, &[], &Default::default(), "stash@{0}").expect("stash drop");
        assert!(list_stashes(&local_dir, &[], &Default::default()).expect("empty stashes").is_empty());

        discard_file_changes(&local_dir, &[], &Default::default(), &["wip.txt".into()]).expect("clean wip");
        switch_branch(&local_dir, &[], &Default::default(), &orig_branch, false).expect("switch back");

        // 7. Peer pushes new commit -> fetch & pull fast-forward in local_dir
        let clone_out = run_git_cmd(
            &git_exe,
            tmp.path(),
            &env,
            &["clone", &remote_str, peer_dir.to_string_lossy().as_ref()],
        )
        .expect("clone peer");
        assert_eq!(clone_out.exit_code, 0);
        let _ = run_git_cmd(&git_exe, &peer_dir, &env, &["config", "user.email", "peer@example.com"]);
        let _ = run_git_cmd(&git_exe, &peer_dir, &env, &["config", "user.name", "Peer"]);
        std::fs::write(peer_dir.join("from_peer.txt"), "hello from peer\n").unwrap();
        let _ = run_git_cmd(&git_exe, &peer_dir, &env, &["add", "from_peer.txt"]);
        let _ = run_git_cmd(&git_exe, &peer_dir, &env, &["commit", "-m", "peer commit"]);
        assert_eq!(run_git_cmd(&git_exe, &peer_dir, &env, &["push"]).expect("peer push").exit_code, 0);

        fetch_remote(&local_dir, &[], &Default::default()).expect("fetch");
        assert_eq!(inspect_git_summary(&local_dir, &[], &Default::default()).behind, 1);
        pull_current_branch(&local_dir, &[], &Default::default()).expect("pull");
        assert_eq!(inspect_git_summary(&local_dir, &[], &Default::default()).behind, 0);
        assert!(local_dir.join("from_peer.txt").is_file());
    }
}
