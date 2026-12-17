use crate::env_win::{build_fresh_project_env, resolve_command, WinEnvMap};
#[cfg(windows)]
use crate::env_win::ResolvedCommand;
use crate::process::spawn_detached_no_window;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const GIT_CMD_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CHANGED_FILES: usize = 2000;
const MAX_COMMIT_FILES: usize = 500;
const DEFAULT_MAX_COMMITS: usize = 80;
const MAX_COMMITS_CAP: usize = 200;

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
    let mut cmd = Command::new(git_exe);
    cmd.current_dir(cwd)
        .arg("--no-optional-locks")
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    cmd.env_clear();
    for (k, v) in env.iter() {
        cmd.env(k, v);
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GCM_INTERACTIVE", "never");

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| GitExecError::Failed(format!("启动 git 失败: {}", e)))?;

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

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() >= GIT_CMD_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(GitExecError::Failed(
                        "执行 git 命令超时（超过 5 秒），请检查磁盘或仓库状态".into(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(12));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(GitExecError::Failed(format!("等待 git 进程异常: {}", e)));
            }
        }
    };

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
}
