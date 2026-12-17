import { Channel, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { IS_MACOS } from "../utils/platform";
import type { ThemeId } from "../utils/theme";

export type { ThemeId };
export type ProjectStatus = "stopped" | "starting" | "running" | "stopping" | "crashed";
export type LogStream = "stdout" | "stderr" | "system";
export type LogLevel = "info" | "warn" | "error";

export interface PlatformInfo {
  os: "macos" | "windows" | "linux";
  arch: string;
  isMacos: boolean;
  isWindows: boolean;
  defaultShell: string;
  pathSeparator: string;
}

export interface AppSettings {
  theme: ThemeId;
  defaultEditor: string;
  minimizeToTray: boolean;
  releaseWebviewOnTray: boolean;
  maxLogLines: number;
  maxLogBytesPerProject: number;
  injectFullstackEnv: boolean;
  autoStartOnBoot: boolean;
}

export interface ProjectGroup {
  id: string;
  name: string;
  projectIds: string[];
}

export interface StopCommand {
  program: string;
  args: string[];
  timeoutMs: number;
}

export interface ProjectConfig {
  id: string;
  name: string;
  cwd: string;
  command: string;
  args: string[];
  stopCommand: StopCommand | null;
  stopTimeoutMs: number;
  extraPaths: string[];
  env: Record<string, string>;
  expectedPort: number | null;
  autoOpenBrowser: boolean;
}

export interface WorkspaceConfig {
  version: number;
  settings: AppSettings;
  groups: ProjectGroup[];
  projects: ProjectConfig[];
}

export interface WindowGeometry {
  x: number;
  y: number;
  width: number;
  height: number;
  maximized: boolean;
}

export type ConsoleSubTab = "logs" | "git" | "terminal";
export type GitViewMode = "tree" | "flat";

export interface UiState {
  window: WindowGeometry | null;
  collapsedGroupIds: string[];
  activeProjectId: string | null;
  activeTab: "workspace" | "ports";
  onlyDevPorts: boolean;
  consoleSubTab: ConsoleSubTab;
  gitViewMode: GitViewMode;
  gitAllBranches: boolean;
  gitSplitRatio: number;
  terminalShell: string;
  sidebarCollapsed: boolean;
}

export interface PortBinding {
  port: number;
  bindAddr: string;
  ipVersion: string;
  pid: number;
}

export interface PortConflict {
  kind: "process" | "winnat_reserved";
  port: number;
  pid: number | null;
  createTime: number | null;
  processName: string | null;
  processPath: string | null;
  category: string;
  canKill: boolean;
  managedProjectId: string | null;
  managedProjectName: string | null;
  message: string;
}

export interface BuildProgress {
  phase: "building" | "ready" | "error";
  percent: number | null;
  stage: string;
  detail: string | null;
}

export interface ProjectRuntimeState {
  id: string;
  status: ProjectStatus;
  pid: number | null;
  startedAtMs: number | null;
  lastExitCode: number | null;
  actualPorts: PortBinding[];
  primaryPort: number | null;
  accessUrl: string | null;
  lanReachable: boolean;
  portShifted: boolean;
  pendingConflict: PortConflict | null;
  logLineCount: number;
  buildProgress: BuildProgress | null;
}

export interface WorkspaceSnapshot {
  config: WorkspaceConfig;
  uiState: UiState;
  states: Record<string, ProjectRuntimeState>;
}

export interface ScriptOption {
  name: string;
  command: string;
  args: string[];
  preview: string;
}

export interface ScannedProject {
  name: string;
  cwd: string;
  projectType: string;
  detectedManager: string | null;
  command: string;
  args: string[];
  stopCommand: StopCommand | null;
  expectedPort: number | null;
  availableScripts: ScriptOption[];
  suggestedJavaMajor: number | null;
}

export type StartResult =
  | { outcome: "started"; state: ProjectRuntimeState }
  | { outcome: "alreadyRunning"; state: ProjectRuntimeState }
  | { outcome: "conflict"; conflict: PortConflict; state: ProjectRuntimeState };

export interface SkippedSharedProject {
  projectId: string;
  projectName: string;
  activeGroups: string[];
}

export interface StopGroupResult {
  groupId: string;
  stoppedIds: string[];
  skippedShared: SkippedSharedProject[];
}

export interface LogLine {
  seq: number;
  timestamp: string;
  stream: LogStream;
  level: LogLevel;
  text: string;
}

export type LogStreamPayload =
  | { type: "snapshot"; lines: LogLine[]; latestSeq: number }
  | { type: "append"; lines: LogLine[] }
  | { type: "replaceLine"; line: LogLine }
  | { type: "clear" };

export interface PortInfo {
  port: number;
  bindAddr: string;
  ipVersion: string;
  pid: number;
  createTime: number;
  processName: string;
  processPath: string;
  category: "managed" | "docker_wsl" | "system" | "user";
  isDevPort: boolean;
  canKill: boolean;
  protectionReason: string | null;
  managedProjectId: string | null;
  managedProjectName: string | null;
}

export interface ToastNoticeEvent {
  kind: "info" | "warn" | "error" | "success";
  title: string;
  message: string;
}

export interface DetectedIde {
  name: string;
  path: string;
  source: string;
}

export interface DetectedJdk {
  version: string;
  major: number;
  vendor: string;
  arch: string;
  home: string;
  source: string;
}

export type GitAvailability = "ok" | "not_a_repo" | "git_not_found" | "error";

export type GitFileKind =
  | "modified"
  | "added"
  | "deleted"
  | "renamed"
  | "conflicted"
  | "untracked";

export interface GitSummary {
  availability: GitAvailability;
  repoRoot: string | null;
  subdirPrefix: string;
  head: string | null;
  headOid: string | null;
  detached: boolean;
  upstream: string | null;
  ahead: number;
  behind: number;
  stashCount: number;
  repoState: "merging" | "rebasing" | "cherry_picking" | "reverting" | "bisecting" | null;
  changedCount: number;
  repoChangedCount: number;
  stagedCount: number;
  unstagedCount: number;
  untrackedCount: number;
  conflictedCount: number;
  repoStagedCount: number;
  repoUnstagedCount: number;
  repoUntrackedCount: number;
  repoConflictedCount: number;
  error: string | null;
}

export interface GitChangedFile {
  path: string;
  origPath: string | null;
  indexStatus: string;
  worktreeStatus: string;
  kind: GitFileKind;
  staged: boolean;
  unstaged: boolean;
  inProjectSubdir: boolean;
}

export interface GitRefBadge {
  kind: "head" | "branch" | "remote" | "tag";
  name: string;
}

export interface GitCommitNode {
  hash: string;
  shortHash: string;
  parents: string[];
  author: string;
  timestamp: number;
  relativeTime: string;
  subject: string;
  refs: GitRefBadge[];
}

export interface GitSnapshot {
  summary: GitSummary;
  files: GitChangedFile[];
  filesTruncated: boolean;
  commits: GitCommitNode[];
  unpushedHashes: string[];
}

export interface GitCommitFile {
  path: string;
  origPath: string | null;
  status: string;
}

export interface GitCommitFilesResult {
  commitHash: string;
  files: GitCommitFile[];
  totalCount: number;
  truncated: boolean;
}

export interface GitActionResult {
  summary: string;
  detail: string | null;
  commitHash: string | null;
}

export interface GitUndoCommitResult {
  undoneHash: string;
  restoredMessage: string;
}

export type GitDiffMode = "staged" | "unstaged" | "untracked" | "commit";

export interface GitDiffResult {
  path: string;
  mode: GitDiffMode;
  commitHash: string | null;
  diffText: string;
  additions: number;
  deletions: number;
  isBinary: boolean;
  truncated: boolean;
}

export interface GitBranchInfo {
  name: string;
  isCurrent: boolean;
  isRemote: boolean;
  upstream: string | null;
  shortHash: string;
  subject: string;
}

export interface GitStashEntry {
  index: number;
  reference: string;
  message: string;
  relativeTime: string;
}

export interface ShellInfo {
  id: string;
  label: string;
  available: boolean;
}

export interface TerminalHostStatus {
  elevatedReady: boolean;
  processElevated: boolean;
  activeSessionIds: string[];
  availableShells: ShellInfo[];
}

export interface TerminalSessionInfo {
  projectId: string;
  shell: string;
  running: boolean;
  elevated: boolean;
  exitCode: number | null;
}

export type TerminalStreamPayload =
  | {
      type: "snapshot";
      data: string;
      running: boolean;
      exitCode: number | null;
      shell: string;
      elevated: boolean;
    }
  | { type: "data"; data: string }
  | { type: "exited"; exitCode: number | null }
  | { type: "error"; message: string };

// ============================================================================
// IPC Command Wrappers
// ============================================================================

export const api = {
  getWorkspaceSnapshot: () => invoke<WorkspaceSnapshot>("get_workspace_snapshot"),

  saveWorkspaceConfig: (config: WorkspaceConfig) =>
    invoke<void>("save_workspace_config", { config }),

  setWindowTheme: (theme: string) =>
    invoke<void>("set_window_theme", { theme }),

  saveUiState: (uiState: UiState) =>
    invoke<void>("save_ui_state", { uiState }),

  scanProjectDir: (path: string) =>
    invoke<ScannedProject>("scan_project_dir", { path }),

  startProject: (id: string, skipPrecheck = false) =>
    invoke<StartResult>("start_project", { id, skipPrecheck }),

  stopProject: (id: string) => invoke<void>("stop_project", { id }),

  restartProject: (id: string) => invoke<StartResult>("restart_project", { id }),

  startGroup: (groupId: string) => invoke<void>("start_group", { groupId }),

  stopGroup: (groupId: string) => invoke<StopGroupResult>("stop_group", { groupId }),

  subscribeProjectLogs: (id: string, onPayload: (payload: LogStreamPayload) => void) => {
    const channel = new Channel<LogStreamPayload>();
    channel.onmessage = onPayload;
    return invoke<void>("subscribe_project_logs", { id, onLog: channel });
  },

  unsubscribeProjectLogs: () => invoke<void>("unsubscribe_project_logs"),

  clearProjectLogs: (id: string) => invoke<void>("clear_project_logs", { id }),

  revealMainWindow: () => invoke<void>("reveal_main_window"),

  minimizeWindow: () => getCurrentWindow().minimize(),

  toggleMaximizeWindow: () => getCurrentWindow().toggleMaximize(),

  closeWindow: () => getCurrentWindow().close(),

  isWindowMaximized: () => getCurrentWindow().isMaximized(),

  onWindowResized: (cb: () => void): Promise<UnlistenFn> =>
    getCurrentWindow().onResized(() => cb()),

  onWindowFocusChanged: (cb: (focused: boolean) => void): Promise<UnlistenFn> =>
    getCurrentWindow().onFocusChanged((ev) => cb(ev.payload)),

  listListeningPorts: (onlyDev: boolean) =>
    invoke<PortInfo[]>("list_listening_ports", { onlyDev }),

  killProcessSafe: (pid: number, createTime: number) =>
    invoke<void>("kill_process_safe", { pid, createTime }),

  openInEditor: (projectId: string) =>
    invoke<void>("open_in_editor", { projectId }),

  detectInstalledIdes: () => invoke<DetectedIde[]>("detect_installed_ides"),

  detectInstalledJdks: () => invoke<DetectedJdk[]>("detect_installed_jdks"),

  openInExplorer: (projectId: string) =>
    invoke<void>("open_in_explorer", { projectId }),

  getProjectGitSummary: (projectId: string) =>
    invoke<GitSummary>("get_project_git_summary", { projectId }),

  getProjectGitSnapshot: (
    projectId: string,
    allBranches: boolean,
    maxCommits = 80
  ) =>
    invoke<GitSnapshot>("get_project_git_snapshot", {
      projectId,
      allBranches,
      maxCommits,
    }),

  getGitCommitFiles: (projectId: string, commitHash: string) =>
    invoke<GitCommitFilesResult>("get_git_commit_files", {
      projectId,
      commitHash,
    }),

  openGitFileInEditor: (projectId: string, repoRelPath: string) =>
    invoke<void>("open_git_file_in_editor", { projectId, repoRelPath }),

  revealGitFileInExplorer: (projectId: string, repoRelPath: string) =>
    invoke<void>("reveal_git_file_in_explorer", { projectId, repoRelPath }),

  gitStageFiles: (
    projectId: string,
    paths: string[],
    allInScope: boolean,
    onlySubdir: boolean
  ) =>
    invoke<GitActionResult>("git_stage_files", {
      projectId,
      paths,
      allInScope,
      onlySubdir,
    }),

  gitUnstageFiles: (
    projectId: string,
    paths: string[],
    allInScope: boolean,
    onlySubdir: boolean
  ) =>
    invoke<GitActionResult>("git_unstage_files", {
      projectId,
      paths,
      allInScope,
      onlySubdir,
    }),

  gitDiscardFiles: (projectId: string, paths: string[]) =>
    invoke<GitActionResult>("git_discard_files", { projectId, paths }),

  gitGetHeadCommitMessage: (projectId: string) =>
    invoke<string>("git_get_head_commit_message", { projectId }),

  gitCommit: (
    projectId: string,
    message: string,
    amend: boolean,
    stageAllIfEmpty: boolean,
    onlySubdir: boolean
  ) =>
    invoke<GitActionResult>("git_commit", {
      projectId,
      message,
      amend,
      stageAllIfEmpty,
      onlySubdir,
    }),

  gitUndoLastCommit: (projectId: string) =>
    invoke<GitUndoCommitResult>("git_undo_last_commit", { projectId }),

  gitPush: (projectId: string) => invoke<GitActionResult>("git_push", { projectId }),

  gitPull: (projectId: string) => invoke<GitActionResult>("git_pull", { projectId }),

  gitFetch: (projectId: string) => invoke<GitActionResult>("git_fetch", { projectId }),

  getGitFileDiff: (
    projectId: string,
    repoRelPath: string,
    mode: GitDiffMode,
    commitHash?: string | null
  ) =>
    invoke<GitDiffResult>("get_git_file_diff", {
      projectId,
      repoRelPath,
      mode,
      commitHash: commitHash ?? null,
    }),

  gitListBranches: (projectId: string) =>
    invoke<GitBranchInfo[]>("git_list_branches", { projectId }),

  gitSwitchBranch: (projectId: string, branchName: string, isRemote: boolean) =>
    invoke<GitActionResult>("git_switch_branch", { projectId, branchName, isRemote }),

  gitCreateBranch: (projectId: string, newBranch: string) =>
    invoke<GitActionResult>("git_create_branch", { projectId, newBranch }),

  gitListStashes: (projectId: string) =>
    invoke<GitStashEntry[]>("git_list_stashes", { projectId }),

  gitStashPush: (
    projectId: string,
    message: string | null,
    includeUntracked: boolean
  ) =>
    invoke<GitActionResult>("git_stash_push", {
      projectId,
      message,
      includeUntracked,
    }),

  gitStashPopOrApply: (projectId: string, stashRef: string, dropAfter: boolean) =>
    invoke<GitActionResult>("git_stash_pop_or_apply", {
      projectId,
      stashRef,
      dropAfter,
    }),

  gitStashDrop: (projectId: string, stashRef: string) =>
    invoke<GitActionResult>("git_stash_drop", { projectId, stashRef }),

  getTerminalHostStatus: (projectId: string | null) =>
    invoke<TerminalHostStatus>("get_terminal_host_status", { projectId }),

  startOrAttachTerminal: (
    projectId: string,
    shell: string,
    cols: number,
    rows: number,
    forceRestart: boolean,
    onEvent: (payload: TerminalStreamPayload) => void
  ) => {
    const channel = new Channel<TerminalStreamPayload>();
    channel.onmessage = onEvent;
    return invoke<TerminalSessionInfo>("start_or_attach_terminal", {
      projectId,
      shell,
      cols,
      rows,
      forceRestart,
      onEvent: channel,
    });
  },

  detachTerminalStream: () => invoke<void>("detach_terminal_stream"),

  writeTerminalInput: (projectId: string, data: string) =>
    invoke<void>("write_terminal_input", { projectId, data }),

  resizeTerminal: (projectId: string, cols: number, rows: number) =>
    invoke<void>("resize_terminal", { projectId, cols, rows }),

  clearTerminalBuffer: (projectId: string) =>
    invoke<void>("clear_terminal_buffer", { projectId }),

  killTerminal: (projectId: string) =>
    invoke<void>("kill_terminal", { projectId }),

  pickDirectory: async (): Promise<string | null> => {
    const selected = await openDialog({
      directory: true,
      multiple: false,
      title: "选择项目根目录",
    });
    return typeof selected === "string" ? selected : null;
  },

  getPlatformInfo: () => invoke<PlatformInfo>("get_platform_info"),

  pickExecutable: async (defaultPath?: string): Promise<string | null> => {
    const trimmed = defaultPath?.trim();
    const selected = await openDialog({
      directory: false,
      multiple: false,
      title: IS_MACOS ? "选择 IDE 可执行文件（CLI 脚本）" : "选择 IDE 可执行文件",
      defaultPath: trimmed && /[\\/]/.test(trimmed) ? trimmed : undefined,
      filters: IS_MACOS
        ? [{ name: "所有文件", extensions: ["*"] }]
        : [
            { name: "IDE 可执行程序", extensions: ["exe", "cmd", "bat"] },
            { name: "所有文件", extensions: ["*"] },
          ],
    });
    return typeof selected === "string" ? selected : null;
  },

  openExternalUrl: (url: string) => openUrl(url),

  onProjectStateChanged: (cb: (state: ProjectRuntimeState) => void): Promise<UnlistenFn> =>
    listen<ProjectRuntimeState>("project-state-changed", (ev) => cb(ev.payload)),

  onWorkspaceConfigChanged: (cb: () => void): Promise<UnlistenFn> =>
    listen<void>("workspace-config-changed", () => cb()),

  onToast: (cb: (notice: ToastNoticeEvent) => void): Promise<UnlistenFn> =>
    listen<ToastNoticeEvent>("devdeck-toast", (ev) => cb(ev.payload)),

  onMainWindowWoken: (cb: () => void): Promise<UnlistenFn> =>
    listen<void>("main-window-woken", () => cb()),
};
