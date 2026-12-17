import {
  api,
  type GitChangedFile,
  type GitCommitFilesResult,
  type GitCommitNode,
  type GitFileKind,
  type GitSnapshot,
  type GitSummary,
  type ProjectConfig,
} from "../api/tauri";
import { store } from "../store";
import { byId, copyToClipboard, createEl, showToast } from "../utils/dom";
import { IS_MACOS } from "../utils/platform";
import {
  buildCompactFileTree,
  computeCommitGraphLayout,
  formatDisplayPath,
  GIT_GRAPH_ROW_HEIGHT,
  type GitTreeFolderNode,
  type GitTreeNode,
} from "../utils/gitGraph";

const SVG_NS = "http://www.w3.org/2000/svg";
const GIT_POLL_INTERVAL_MS = 5000;
const DEFAULT_MAX_COMMITS = 90;

const REPO_STATE_LABELS: Record<string, string> = {
  merging: "合并中",
  rebasing: "变基中",
  cherry_picking: "拣选中",
  reverting: "回滚中",
  bisecting: "二分定位中",
};

type GitSectionKind = "conflicted" | "staged" | "unstaged";
type GitStageFilter = "all" | "staged" | "unstaged" | "untracked" | "conflicted";

interface GitFileSection {
  kind: GitSectionKind;
  title: string;
  hint: string;
  files: GitChangedFile[];
}

function createSvgEl<K extends keyof SVGElementTagNameMap>(
  tag: K,
  attrs?: Record<string, string | number>
): SVGElementTagNameMap[K] {
  const el = document.createElementNS(SVG_NS, tag);
  if (attrs) {
    for (const [k, v] of Object.entries(attrs)) {
      el.setAttribute(k, String(v));
    }
  }
  return el;
}

function createChevronSvg(): SVGSVGElement {
  const svg = createSvgEl("svg", {
    class: "git-tree-caret-svg",
    viewBox: "0 0 14 14",
    width: 14,
    height: 14,
    fill: "none",
    "aria-hidden": "true",
  });
  svg.appendChild(
    createSvgEl("path", {
      d: "M3.25 5.25L7 9L10.75 5.25",
      stroke: "currentColor",
      "stroke-width": 1.8,
      "stroke-linecap": "round",
      "stroke-linejoin": "round",
    })
  );
  return svg;
}

function createFolderSvg(isCollapsed: boolean): SVGSVGElement {
  const svg = createSvgEl("svg", {
    class: "git-folder-icon-svg",
    viewBox: "0 0 16 16",
    width: 15,
    height: 15,
    fill: "none",
    "aria-hidden": "true",
  });

  if (isCollapsed) {
    svg.appendChild(
      createSvgEl("path", {
        d: "M1.75 4.25A1.25 1.25 0 0 1 3 3h3.15l1.35 1.4H13A1.25 1.25 0 0 1 14.25 5.65v6.6A1.25 1.25 0 0 1 13 13.5H3a1.25 1.25 0 0 1-1.25-1.25V4.25Z",
        fill: "currentColor",
        "fill-opacity": 0.22,
        stroke: "currentColor",
        "stroke-width": 1.25,
        "stroke-linejoin": "round",
      })
    );
  } else {
    svg.appendChild(
      createSvgEl("path", {
        d: "M1.75 4.2A1.2 1.2 0 0 1 2.95 3h3l1.25 1.3h5.55a1.15 1.15 0 0 1 1.15 1.15v1.35H3.55L1.75 12.1V4.2Z",
        fill: "currentColor",
        "fill-opacity": 0.14,
        stroke: "currentColor",
        "stroke-width": 1.2,
        "stroke-linejoin": "round",
      })
    );
    svg.appendChild(
      createSvgEl("path", {
        d: "M1.9 12.55L3.45 6.9h11.3l-1.45 5.45a1.1 1.1 0 0 1-1.06.8H2.85a.95.95 0 0 1-.95-.6Z",
        fill: "currentColor",
        "fill-opacity": 0.26,
        stroke: "currentColor",
        "stroke-width": 1.25,
        "stroke-linejoin": "round",
      })
    );
  }
  return svg;
}

function createToggleExpandAllSvg(allCollapsed: boolean): SVGSVGElement {
  const svg = createSvgEl("svg", {
    viewBox: "0 0 14 14",
    width: 13,
    height: 13,
    fill: "none",
    "aria-hidden": "true",
  });
  if (allCollapsed) {
    // Expand all: outward vertical chevrons
    svg.appendChild(
      createSvgEl("path", {
        d: "M3.5 5.2L7 2.2L10.5 5.2M3.5 8.8L7 11.8L10.5 8.8",
        stroke: "currentColor",
        "stroke-width": 1.5,
        "stroke-linecap": "round",
        "stroke-linejoin": "round",
      })
    );
  } else {
    // Collapse all: inward vertical chevrons
    svg.appendChild(
      createSvgEl("path", {
        d: "M3.5 2.6L7 5.6L10.5 2.6M3.5 11.4L7 8.4L10.5 11.4",
        stroke: "currentColor",
        "stroke-width": 1.5,
        "stroke-linecap": "round",
        "stroke-linejoin": "round",
      })
    );
  }
  return svg;
}

function statusCodeLabel(code: string): string {
  switch (code) {
    case "M":
      return "已修改";
    case "A":
      return "新增";
    case "D":
      return "已删除";
    case "R":
      return "重命名";
    case "C":
      return "复制";
    case "U":
      return "合并冲突";
    case "?":
      return "未跟踪";
    default:
      return "无改动";
  }
}

function fileBadgeCode(file: GitChangedFile): string {
  if (file.kind === "untracked") return "?";
  if (file.kind === "conflicted") return "U";
  if (file.kind === "renamed") return "R";
  if (file.kind === "deleted") return "D";
  if (file.kind === "added") return "A";
  return "M";
}

function kindFromStatusCode(code: string): GitFileKind {
  switch (code) {
    case "A":
      return "added";
    case "D":
      return "deleted";
    case "R":
    case "C":
      return "renamed";
    case "U":
      return "conflicted";
    case "?":
      return "untracked";
    default:
      return "modified";
  }
}

function projectFileForSection(file: GitChangedFile, section: GitSectionKind): GitChangedFile {
  if (section === "staged") {
    return {
      ...file,
      kind: kindFromStatusCode(file.indexStatus),
    };
  }
  if (section === "unstaged" && file.kind !== "untracked") {
    return {
      ...file,
      kind: kindFromStatusCode(file.worktreeStatus),
    };
  }
  return file;
}

function buildFileSections(files: GitChangedFile[], filter: GitStageFilter): GitFileSection[] {
  const conflicted: GitChangedFile[] = [];
  const staged: GitChangedFile[] = [];
  const unstaged: GitChangedFile[] = [];

  for (const file of files) {
    if (file.kind === "conflicted") {
      if (filter === "all" || filter === "conflicted") {
        conflicted.push(file);
      }
      continue;
    }
    if (file.kind === "untracked") {
      if (filter === "all" || filter === "untracked") {
        unstaged.push(file);
      }
      continue;
    }
    if (file.staged && (filter === "all" || filter === "staged")) {
      staged.push(projectFileForSection(file, "staged"));
    }
    if (file.unstaged && (filter === "all" || filter === "unstaged")) {
      unstaged.push(projectFileForSection(file, "unstaged"));
    }
  }

  const sections: GitFileSection[] = [];
  if (conflicted.length > 0) {
    sections.push({
      kind: "conflicted",
      title: "合并冲突",
      hint: "需先解决冲突",
      files: conflicted,
    });
  }
  if (staged.length > 0) {
    sections.push({
      kind: "staged",
      title: "已暂存 · 待 commit",
      hint: "已 git add",
      files: staged,
    });
  }
  if (unstaged.length > 0) {
    sections.push({
      kind: "unstaged",
      title: filter === "untracked" ? "未跟踪 · 待 add" : "未暂存 · 待 add",
      hint: "尚未 git add",
      files: unstaged,
    });
  }
  return sections;
}

function isPartiallyStaged(file: GitChangedFile): boolean {
  return file.staged && file.unstaged && file.kind !== "conflicted" && file.kind !== "untracked";
}

function fileStatusTooltip(file: GitChangedFile): string {
  if (file.kind === "untracked") {
    return "未跟踪的新文件（尚未 git add）";
  }
  const parts: string[] = [];
  if (file.staged) {
    parts.push(`已暂存 (git add): ${statusCodeLabel(file.indexStatus)}`);
  }
  if (file.unstaged) {
    parts.push(`未暂存 (工作区): ${statusCodeLabel(file.worktreeStatus)}`);
  }
  if (isPartiallyStaged(file)) {
    parts.push("部分暂存：暂存后工作区又有新修改");
  }
  if (file.origPath) {
    parts.push(`原路径: ${file.origPath}`);
  }
  return parts.join(" · ") || statusCodeLabel(fileBadgeCode(file));
}

function commitFileKind(status: string): GitFileKind {
  switch (status) {
    case "A":
      return "added";
    case "D":
      return "deleted";
    case "R":
    case "C":
      return "renamed";
    case "U":
      return "conflicted";
    default:
      return "modified";
  }
}

function buildSnapshotFingerprint(projectId: string, allBranches: boolean, snap: GitSnapshot): string {
  const s = snap.summary;
  const fileSig = snap.files
    .map((f) => `${f.indexStatus}${f.worktreeStatus}:${f.path}:${f.origPath ?? ""}`)
    .join("|");
  const commitSig = snap.commits
    .slice(0, 20)
    .map((c) => `${c.hash}:${c.refs.map((r) => `${r.kind}:${r.name}`).join(",")}`)
    .join("|");
  return [
    projectId,
    allBranches ? "all" : "cur",
    s.availability,
    s.head ?? "",
    s.headOid ?? "",
    s.upstream ?? "",
    s.detached ? "1" : "0",
    s.ahead,
    s.behind,
    s.stashCount,
    s.repoState ?? "",
    s.changedCount,
    s.repoChangedCount,
    s.stagedCount,
    s.unstagedCount,
    s.untrackedCount,
    s.conflictedCount,
    s.repoStagedCount,
    s.repoUnstagedCount,
    s.repoUntrackedCount,
    s.repoConflictedCount,
    snap.files.length,
    snap.commits.length,
    snap.unpushedHashes.join(","),
    fileSig,
    commitSig,
  ].join("#");
}

function collectFolderKeys(nodes: GitTreeNode[], out: Set<string>, prefix = ""): void {
  for (const n of nodes) {
    if (n.type === "folder") {
      out.add(prefix ? `${prefix}${n.key}` : n.key);
      collectFolderKeys(n.children, out, prefix);
    }
  }
}

function getProjectGitContextKey(proj: ProjectConfig | undefined): string {
  if (!proj) return "";
  return `${proj.id}\0${proj.cwd}\0${proj.extraPaths.join(";")}\0${JSON.stringify(proj.env)}`;
}

export class GitView {
  private gitPillEl = byId<HTMLButtonElement>("detail-git-pill");
  private subtabsEl = byId("console-subtabs");
  private subtabGitCountEl = byId("subtab-git-count");
  private logsPaneEl = byId("console-logs-pane");
  private gitPaneEl = byId("console-git-pane");

  private unavailableEl = byId("git-unavailable-state");
  private workbenchEl = byId("git-workbench");

  private filesCountEl = byId("git-files-count");
  private scopeBtnEl = byId<HTMLButtonElement>("btn-git-scope");
  private viewModeGroupEl = byId("git-view-mode-group");
  private toggleExpandBtnEl = byId<HTMLButtonElement>("btn-git-toggle-expand");
  private fileSearchEl = byId<HTMLInputElement>("git-file-search");
  private filesBodyEl = byId("git-files-body");
  private filesFooterEl = byId("git-files-footer");

  private syncStatusChipEl = byId("git-sync-status-chip");
  private repoStateChipEl = byId("git-repo-state-chip");
  private branchScopeGroupEl = byId("git-branch-scope-group");
  private refreshBtnEl = byId<HTMLButtonElement>("btn-git-refresh");
  private graphBodyEl = byId("git-graph-body");

  private drawerEl = byId("git-commit-drawer");
  private drawerHashEl = byId("git-drawer-hash");
  private drawerTitleEl = byId("git-drawer-title");
  private drawerMetaEl = byId("git-drawer-meta");
  private drawerCloseBtnEl = byId<HTMLButtonElement>("btn-git-drawer-close");
  private drawerListEl = byId("git-drawer-list");

  private currentProjectId: string | null = null;
  private currentProjectContextKey = "";
  private currentSummary: GitSummary | null = null;
  private currentSnapshot: GitSnapshot | null = null;
  private lastFingerprint: string | null = null;
  private fileFilterQuery = "";
  private stageFilter: GitStageFilter = "all";
  private onlyProjectSubdir = true;
  private selectedCommitHash: string | null = null;
  private collapsedFoldersByProject = new Map<string, Set<string>>();
  private collapsedSectionsByProject = new Map<string, Set<GitSectionKind>>();

  private reqSeq = 0;
  private commitFilesReqSeq = 0;
  private pollTimerId: number | null = null;
  private isFetching = false;
  private refreshQueued = false;
  private pendingSilentRefresh = true;

  constructor() {
    this.bindControls();

    store.onSelection(() => {
      this.handleProjectSelectionChanged();
    });
    store.onConfig(() => {
      const active = store.getActiveProject();
      const nextKey = getProjectGitContextKey(active);
      if (nextKey === this.currentProjectContextKey) return;
      this.currentProjectContextKey = nextKey;
      this.currentSummary = null;
      this.currentSnapshot = null;
      this.lastFingerprint = null;
      this.closeCommitDrawer();
      this.renderHeaderGitPill(null);
      this.syncPollingLifecycle();
      if (active) {
        if (store.uiState.consoleSubTab === "git") {
          this.renderLoadingState();
        }
        this.scheduleRefresh(false);
      }
    });
    store.onTab(() => {
      this.syncPollingLifecycle();
      if (store.uiState.activeTab === "workspace") {
        this.scheduleRefresh(false);
      }
    });
    store.onSubTab(() => {
      this.renderSubTabChrome();
      this.syncPollingLifecycle();
      this.scheduleRefresh(false);
    });
  }

  private bindControls(): void {
    // Clicking the header branch pill jumps straight to the Git tab
    this.gitPillEl.addEventListener("click", () => {
      store.setConsoleSubTab(store.uiState.consoleSubTab === "git" ? "logs" : "git");
    });

    // Sub-tab switcher delegation (实时日志 / Git 状态 / 终端)
    this.subtabsEl.addEventListener("click", (ev) => {
      const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-subtab]");
      if (!btn) return;
      const raw = btn.dataset.subtab;
      const subTab = raw === "git" ? "git" : raw === "terminal" ? "terminal" : "logs";
      store.setConsoleSubTab(subTab);
    });

    // File view mode toggle (目录树 / 平铺)
    this.viewModeGroupEl.addEventListener("click", (ev) => {
      const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-view-mode]");
      if (!btn) return;
      const mode = btn.dataset.viewMode === "flat" ? "flat" : "tree";
      store.setGitViewMode(mode);
      this.syncControlButtons();
      this.renderFilesPane();
    });

    // Monorepo subdir vs whole repo toggle
    this.scopeBtnEl.addEventListener("click", () => {
      this.onlyProjectSubdir = !this.onlyProjectSubdir;
      this.syncControlButtons();
      this.renderHeaderGitPill(this.currentSummary);
      this.renderFilesPane();
    });

    // Collapse / expand all folders in tree mode
    this.toggleExpandBtnEl.addEventListener("click", () => {
      if (!this.currentProjectId || !this.currentSnapshot) return;
      const visibleFiles = this.getFilteredFiles();
      const stripPrefix = this.getActiveStripPrefix();
      const sections = buildFileSections(visibleFiles, this.stageFilter);
      const allKeys = new Set<string>();
      for (const sec of sections) {
        const tree = buildCompactFileTree(sec.files, stripPrefix);
        collectFolderKeys(tree, allKeys, `${sec.kind}::`);
      }
      if (allKeys.size === 0) return;

      const collapsed = this.getCollapsedSet(this.currentProjectId);
      const allCollapsed = Array.from(allKeys).every((k) => collapsed.has(k));
      if (allCollapsed) {
        for (const k of allKeys) collapsed.delete(k);
      } else {
        for (const k of allKeys) collapsed.add(k);
      }
      this.renderFilesPane();
    });

    // Search changed files
    this.fileSearchEl.addEventListener("input", () => {
      this.fileFilterQuery = this.fileSearchEl.value.trim().toLowerCase();
      this.renderFilesPane();
    });

    // Branch graph scope toggle (全部分支 / 当前分支)
    this.branchScopeGroupEl.addEventListener("click", (ev) => {
      const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>(
        "[data-branch-scope]"
      );
      if (!btn) return;
      const allBranches = btn.dataset.branchScope !== "current";
      if (store.uiState.gitAllBranches === allBranches) return;
      store.setGitAllBranches(allBranches);
      this.syncControlButtons();
      void this.loadFullSnapshot(false);
    });

    // Manual refresh button
    this.refreshBtnEl.addEventListener("click", () => {
      void this.loadFullSnapshot(false, true);
    });

    // Event delegation on changed-files tree/list
    this.filesBodyEl.addEventListener("click", (ev) => {
      void this.handleFilesClick(ev);
    });

    // Interactive stage filter pills in footer
    this.filesFooterEl.addEventListener("click", (ev) => {
      const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-stage-filter]");
      if (!btn || btn.disabled) return;
      const raw = btn.dataset.stageFilter as GitStageFilter | undefined;
      if (!raw) return;
      this.stageFilter = this.stageFilter === raw ? "all" : raw;
      this.renderFilesPane();
    });

    // Event delegation on commit graph rows
    this.graphBodyEl.addEventListener("click", (ev) => {
      void this.handleGraphClick(ev);
    });

    // Commit drawer controls
    this.drawerCloseBtnEl.addEventListener("click", () => {
      this.closeCommitDrawer();
    });
    this.drawerListEl.addEventListener("click", (ev) => {
      void this.handleDrawerClick(ev);
    });
  }

  focusSearch(): void {
    if (
      store.uiState.activeTab === "workspace" &&
      store.uiState.consoleSubTab === "git" &&
      store.getActiveProject()
    ) {
      this.fileSearchEl.focus();
      this.fileSearchEl.select();
    }
  }

  closeCommitDrawer(): void {
    if (this.selectedCommitHash === null) return;
    this.selectedCommitHash = null;
    this.drawerEl.classList.add("is-hidden");
    this.drawerListEl.replaceChildren();
    this.syncSelectedCommitHighlight();
  }

  refreshOnWakeOrFocus(): void {
    if (store.uiState.activeTab !== "workspace" || !store.uiState.activeProjectId) return;
    this.scheduleRefresh(true);
  }

  refreshHeaderSummary(): void {
    if (store.uiState.activeTab !== "workspace" || !store.uiState.activeProjectId) return;
    void this.loadSummaryOnly();
  }

  private scheduleRefresh(silent: boolean): void {
    if (!silent) {
      this.pendingSilentRefresh = false;
    }
    if (this.refreshQueued) return;
    this.refreshQueued = true;
    queueMicrotask(() => {
      const useSilent = this.pendingSilentRefresh;
      this.refreshQueued = false;
      this.pendingSilentRefresh = true;
      this.refreshForActiveSubTab(useSilent);
    });
  }

  private handleProjectSelectionChanged(): void {
    const nextId = store.uiState.activeProjectId;
    const changed = nextId !== this.currentProjectId;
    this.currentProjectId = nextId;
    this.currentProjectContextKey = getProjectGitContextKey(store.getActiveProject());

    this.renderSubTabChrome();
    this.syncControlButtons();

    if (changed) {
      this.currentSummary = null;
      this.currentSnapshot = null;
      this.lastFingerprint = null;
      this.onlyProjectSubdir = true;
      this.fileFilterQuery = "";
      this.stageFilter = "all";
      this.fileSearchEl.value = "";
      this.closeCommitDrawer();
      this.renderHeaderGitPill(null);
      if (store.uiState.consoleSubTab === "git") {
        this.renderLoadingState();
      }
    }

    this.syncPollingLifecycle();
    this.scheduleRefresh(false);
  }

  private renderSubTabChrome(): void {
    const subTab = store.uiState.consoleSubTab;
    this.logsPaneEl.classList.toggle("is-hidden", subTab !== "logs");
    this.gitPaneEl.classList.toggle("is-hidden", subTab !== "git");

    this.subtabsEl.querySelectorAll<HTMLButtonElement>(".console-subtab").forEach((btn) => {
      const isMatch = btn.dataset.subtab === subTab;
      btn.classList.toggle("is-active", isMatch);
      btn.setAttribute("aria-selected", String(isMatch));
    });
  }

  private syncControlButtons(): void {
    const mode = store.uiState.gitViewMode;
    this.viewModeGroupEl.querySelectorAll<HTMLButtonElement>(".git-seg-btn").forEach((btn) => {
      btn.classList.toggle("is-active", btn.dataset.viewMode === mode);
    });
    this.toggleExpandBtnEl.classList.toggle("is-hidden", mode !== "tree");

    const allBranches = store.uiState.gitAllBranches;
    this.branchScopeGroupEl.querySelectorAll<HTMLButtonElement>(".git-seg-btn").forEach((btn) => {
      const isAll = btn.dataset.branchScope !== "current";
      btn.classList.toggle("is-active", isAll === allBranches);
    });

    const summary = this.currentSnapshot?.summary ?? this.currentSummary;
    const hasSubdir = Boolean(summary?.subdirPrefix);
    this.scopeBtnEl.classList.toggle("is-hidden", !hasSubdir);
    if (hasSubdir && summary) {
      const shortPrefix = summary.subdirPrefix.replace(/\/$/, "");
      this.scopeBtnEl.textContent = this.onlyProjectSubdir
        ? `仅当前目录 (${summary.changedCount})`
        : `整个仓库 (${summary.repoChangedCount})`;
      this.scopeBtnEl.classList.toggle("is-on", this.onlyProjectSubdir);
      this.scopeBtnEl.title = this.onlyProjectSubdir
        ? `当前仅显示子目录 ${shortPrefix} 下的改动，点击切换为整个仓库`
        : `当前显示整个仓库改动，点击切换为仅显示 ${shortPrefix}`;
    }
  }

  private syncPollingLifecycle(): void {
    const shouldPoll =
      store.uiState.activeTab === "workspace" &&
      store.uiState.consoleSubTab === "git" &&
      Boolean(store.uiState.activeProjectId);

    if (shouldPoll && this.pollTimerId === null) {
      this.pollTimerId = window.setInterval(() => {
        if (document.hidden || this.isFetching) return;
        if (
          store.uiState.activeTab !== "workspace" ||
          store.uiState.consoleSubTab !== "git" ||
          !store.uiState.activeProjectId
        ) {
          this.stopPolling();
          return;
        }
        void this.loadFullSnapshot(true);
      }, GIT_POLL_INTERVAL_MS);
    } else if (!shouldPoll) {
      this.stopPolling();
    }
  }

  private stopPolling(): void {
    if (this.pollTimerId !== null) {
      window.clearInterval(this.pollTimerId);
      this.pollTimerId = null;
    }
  }

  private refreshForActiveSubTab(silent: boolean): void {
    if (store.uiState.activeTab !== "workspace" || !store.uiState.activeProjectId) {
      return;
    }
    if (store.uiState.consoleSubTab === "git") {
      void this.loadFullSnapshot(silent);
    } else {
      void this.loadSummaryOnly();
    }
  }

  private async loadSummaryOnly(): Promise<void> {
    const projectId = store.uiState.activeProjectId;
    if (!projectId) return;
    const seq = ++this.reqSeq;

    try {
      const summary = await api.getProjectGitSummary(projectId);
      if (seq !== this.reqSeq || projectId !== store.uiState.activeProjectId) return;
      this.currentSummary = summary;
      this.renderHeaderGitPill(summary);
    } catch {
      if (seq !== this.reqSeq || projectId !== store.uiState.activeProjectId) return;
      this.renderHeaderGitPill(null);
    }
  }

  private async loadFullSnapshot(silent: boolean, manualToast = false): Promise<void> {
    const projectId = store.uiState.activeProjectId;
    if (!projectId) return;
    const allBranches = store.uiState.gitAllBranches;
    const seq = ++this.reqSeq;
    this.isFetching = true;

    if (!silent) {
      this.refreshBtnEl.disabled = true;
      this.refreshBtnEl.textContent = "↻ 刷新中...";
    }

    try {
      const snapshot = await api.getProjectGitSnapshot(projectId, allBranches, DEFAULT_MAX_COMMITS);
      if (seq !== this.reqSeq || projectId !== store.uiState.activeProjectId) return;

      this.currentSummary = snapshot.summary;
      this.currentSnapshot = snapshot;
      this.renderHeaderGitPill(snapshot.summary);
      this.syncControlButtons();

      const fp = buildSnapshotFingerprint(projectId, allBranches, snapshot);
      if (!silent || fp !== this.lastFingerprint) {
        this.lastFingerprint = fp;
        this.renderSnapshotBody(snapshot);
      }

      if (manualToast && snapshot.summary.availability === "ok") {
        const s = snapshot.summary;
        const st = this.onlyProjectSubdir ? s.stagedCount : s.repoStagedCount;
        const un =
          (this.onlyProjectSubdir ? s.unstagedCount : s.repoUnstagedCount) +
          (this.onlyProjectSubdir ? s.untrackedCount : s.repoUntrackedCount);
        const toastParts = [this.formatBranchDisplay(s)];
        if (st > 0 || un > 0) {
          toastParts.push(`已暂存 ${st} / 未暂存 ${un}`);
        } else {
          toastParts.push("工作区干净");
        }
        if (s.ahead > 0) toastParts.push(`↑${s.ahead} 待推送`);
        showToast(
          {
            kind: "success",
            title: "Git 状态已刷新",
            message: toastParts.join(" · "),
          },
          2200
        );
      }
    } catch (err) {
      if (seq !== this.reqSeq || projectId !== store.uiState.activeProjectId) return;
      if (!silent) {
        this.renderUnavailableState("error", `读取 Git 状态失败: ${String(err)}`);
      }
    } finally {
      if (seq === this.reqSeq) {
        this.isFetching = false;
        this.refreshBtnEl.disabled = false;
        this.refreshBtnEl.textContent = "↻ 刷新";
      }
    }
  }

  private formatBranchDisplay(summary: GitSummary): string {
    if (summary.detached) {
      const short = summary.headOid ? summary.headOid.slice(0, 7) : "detached";
      return `游离 @ ${short}`;
    }
    return summary.head ?? "HEAD";
  }

  private renderHeaderGitPill(summary: GitSummary | null): void {
    if (!summary || summary.availability !== "ok") {
      this.gitPillEl.classList.add("is-hidden");
      this.subtabGitCountEl.classList.add("is-hidden");
      delete this.subtabGitCountEl.dataset.gitBadge;
      return;
    }

    const branchText = this.formatBranchDisplay(summary);
    const displayCount = this.onlyProjectSubdir ? summary.changedCount : summary.repoChangedCount;
    const stagedCount = this.onlyProjectSubdir ? summary.stagedCount : summary.repoStagedCount;
    const unstagedCount = this.onlyProjectSubdir ? summary.unstagedCount : summary.repoUnstagedCount;
    const untrackedCount = this.onlyProjectSubdir ? summary.untrackedCount : summary.repoUntrackedCount;
    const conflictedCount = this.onlyProjectSubdir
      ? summary.conflictedCount
      : summary.repoConflictedCount;
    const unstagedTotal = unstagedCount + untrackedCount;

    const frag = document.createDocumentFragment();
    const glyphWrap = createEl("span", { className: "git-pill-glyph" });
    const branchSvg = createSvgEl("svg", {
      viewBox: "0 0 16 16",
      width: 13,
      height: 13,
      fill: "none",
      "aria-hidden": "true",
    });
    branchSvg.append(
      createSvgEl("circle", { cx: 5, cy: 3.5, r: 1.6, stroke: "currentColor", "stroke-width": 1.4 }),
      createSvgEl("circle", { cx: 11.5, cy: 5, r: 1.6, stroke: "currentColor", "stroke-width": 1.4 }),
      createSvgEl("circle", { cx: 5, cy: 12.5, r: 1.6, stroke: "currentColor", "stroke-width": 1.4 }),
      createSvgEl("path", {
        d: "M5 5.1v5.8M11.5 6.6c0 2.2-1.8 3.2-6.5 3.4",
        stroke: "currentColor",
        "stroke-width": 1.4,
        "stroke-linecap": "round",
      })
    );
    glyphWrap.appendChild(branchSvg);
    frag.appendChild(glyphWrap);
    frag.appendChild(createEl("span", { className: "git-pill-branch", text: branchText }));

    if (summary.repoState) {
      frag.appendChild(
        createEl("span", {
          className: "git-pill-state",
          text: REPO_STATE_LABELS[summary.repoState] ?? summary.repoState,
        })
      );
    }

    if (conflictedCount > 0) {
      frag.appendChild(
        createEl("span", {
          className: "git-pill-chip is-conflict",
          text: `冲突 ${conflictedCount}`,
        })
      );
    }

    if (stagedCount > 0) {
      frag.appendChild(
        createEl("span", {
          className: "git-pill-chip is-staged",
          text: `暂存 ${stagedCount}`,
        })
      );
    }

    if (unstagedTotal > 0) {
      frag.appendChild(
        createEl("span", {
          className: "git-pill-chip is-unstaged",
          text: `未暂存 ${unstagedTotal}`,
        })
      );
    }

    if (summary.ahead > 0) {
      frag.appendChild(
        createEl("span", {
          className: "git-pill-chip is-ahead",
          text: `↑${summary.ahead}`,
        })
      );
    }

    if (summary.behind > 0) {
      frag.appendChild(
        createEl("span", {
          className: "git-pill-chip is-behind",
          text: `↓${summary.behind}`,
        })
      );
    }

    this.gitPillEl.replaceChildren(frag);
    this.gitPillEl.classList.remove("is-hidden");
    this.gitPillEl.classList.toggle("is-dirty", displayCount > 0);
    this.gitPillEl.classList.toggle("has-staged", stagedCount > 0);
    this.gitPillEl.classList.toggle("has-ahead", summary.ahead > 0);

    const statusDescParts: string[] = [];
    if (conflictedCount > 0) statusDescParts.push(`冲突 ${conflictedCount}`);
    if (stagedCount > 0) statusDescParts.push(`已暂存(已 add) ${stagedCount}`);
    if (unstagedCount > 0) statusDescParts.push(`未暂存 ${unstagedCount}`);
    if (untrackedCount > 0) statusDescParts.push(`未跟踪 ${untrackedCount}`);
    const syncDescParts: string[] = [];
    if (summary.ahead > 0) syncDescParts.push(`本地领先 ${summary.ahead} 个提交（待 push）`);
    if (summary.behind > 0) syncDescParts.push(`落后远端 ${summary.behind} 个提交（待 pull）`);

    this.gitPillEl.title = [
      `分支: ${branchText}`,
      summary.upstream ? `上游: ${summary.upstream}` : null,
      statusDescParts.length > 0 ? statusDescParts.join(" · ") : "工作区干净",
      syncDescParts.length > 0 ? syncDescParts.join(" · ") : null,
      "点击切换 Git 状态视图",
    ]
      .filter(Boolean)
      .join(" · ");

    if (conflictedCount > 0) {
      this.subtabGitCountEl.textContent = String(displayCount);
      this.subtabGitCountEl.dataset.gitBadge = "conflict";
      this.subtabGitCountEl.classList.remove("is-hidden");
    } else if (stagedCount > 0) {
      this.subtabGitCountEl.textContent = String(displayCount);
      this.subtabGitCountEl.dataset.gitBadge = "staged";
      this.subtabGitCountEl.classList.remove("is-hidden");
    } else if (displayCount > 0) {
      this.subtabGitCountEl.textContent = String(displayCount);
      this.subtabGitCountEl.dataset.gitBadge = "unstaged";
      this.subtabGitCountEl.classList.remove("is-hidden");
    } else if (summary.ahead > 0) {
      this.subtabGitCountEl.textContent = `↑${summary.ahead}`;
      this.subtabGitCountEl.dataset.gitBadge = "ahead";
      this.subtabGitCountEl.classList.remove("is-hidden");
    } else {
      this.subtabGitCountEl.classList.add("is-hidden");
      delete this.subtabGitCountEl.dataset.gitBadge;
    }
  }

  private renderLoadingState(): void {
    this.workbenchEl.classList.add("is-hidden");
    this.unavailableEl.classList.remove("is-hidden");
    const box = createEl("div", { className: "git-empty-card" });
    box.appendChild(createEl("div", { className: "git-empty-mark", text: "⎇" }));
    box.appendChild(createEl("div", { className: "git-empty-title", text: "正在读取 Git 状态与提交树..." }));
    this.unavailableEl.replaceChildren(box);
  }

  private renderUnavailableState(kind: string, message?: string | null): void {
    this.workbenchEl.classList.add("is-hidden");
    this.unavailableEl.classList.remove("is-hidden");

    let title = "当前项目未启用 Git 仓库";
    let desc = "该目录及其上级目录均未检测到 .git 仓库，因此无法展示改动文件树与提交分支图。";
    let glyph = "⎇";

    if (kind === "git_not_found") {
      glyph = "!";
      title = "未在系统 PATH 中检测到 Git";
      desc =
        message ??
        (IS_MACOS
          ? "请运行 xcode-select --install 安装命令行工具（自带 git），或在项目配置的 extraPaths 中补充 git 所在目录后重试。"
          : "请安装 Git for Windows 或在项目配置的 extraPaths 中补充 git.exe 所在目录后重试。");
    } else if (kind === "error") {
      glyph = "!";
      title = "读取 Git 仓库信息失败";
      desc = message ?? "请确认项目目录存在且 Git 仓库配置正常。";
    }

    const box = createEl("div", { className: "git-empty-card" });
    box.appendChild(createEl("div", { className: "git-empty-mark", text: glyph }));
    box.appendChild(createEl("h3", { className: "git-empty-title", text: title }));
    box.appendChild(createEl("p", { className: "git-empty-desc", text: desc }));

    const retryBtn = createEl("button", {
      className: "btn btn-secondary btn-sm",
      text: "↻ 重新检测",
      attrs: { type: "button" },
    });
    retryBtn.addEventListener("click", () => {
      void this.loadFullSnapshot(false);
    });
    box.appendChild(retryBtn);

    this.unavailableEl.replaceChildren(box);
  }

  private renderSnapshotBody(snapshot: GitSnapshot): void {
    if (snapshot.summary.availability !== "ok") {
      this.renderUnavailableState(snapshot.summary.availability, snapshot.summary.error);
      return;
    }

    this.unavailableEl.classList.add("is-hidden");
    this.workbenchEl.classList.remove("is-hidden");

    if (snapshot.summary.repoState) {
      this.repoStateChipEl.textContent =
        REPO_STATE_LABELS[snapshot.summary.repoState] ?? snapshot.summary.repoState;
      this.repoStateChipEl.classList.remove("is-hidden");
    } else {
      this.repoStateChipEl.classList.add("is-hidden");
    }

    this.renderGraphSyncStatusChip(snapshot.summary);
    this.renderFilesPane();
    this.renderGraphPane(snapshot);
  }

  private renderGraphSyncStatusChip(summary: GitSummary): void {
    const el = this.syncStatusChipEl;
    if (summary.upstream) {
      if (summary.ahead > 0 && summary.behind > 0) {
        el.textContent = `↑${summary.ahead} 待推送 · ↓${summary.behind} 待拉取`;
        el.dataset.syncState = "diverged";
        el.title = `本地分支领先 ${summary.upstream} ${summary.ahead} 个提交，同时落后 ${summary.behind} 个提交`;
      } else if (summary.ahead > 0) {
        el.textContent = `↑${summary.ahead} 本地待推送`;
        el.dataset.syncState = "ahead";
        el.title = `本地已 git commit ${summary.ahead} 个提交，尚未 git push 到 ${summary.upstream}`;
      } else if (summary.behind > 0) {
        el.textContent = `↓${summary.behind} 远端有更新`;
        el.dataset.syncState = "behind";
        el.title = `${summary.upstream} 领先本地 ${summary.behind} 个提交，可执行 git pull 同步`;
      } else {
        el.textContent = "✓ 已同步远端";
        el.dataset.syncState = "synced";
        el.title = `当前分支提交已与 ${summary.upstream} 完全同步`;
      }
      el.classList.remove("is-hidden");
      return;
    }

    if (summary.headOid) {
      el.textContent = "仅本地分支";
      el.dataset.syncState = "local";
      el.title = "当前分支尚未关联上游远端分支（可执行 git push -u 绑定）";
      el.classList.remove("is-hidden");
    } else {
      el.textContent = "尚无提交";
      el.dataset.syncState = "unborn";
      el.title = "当前仓库尚无 commit 记录";
      el.classList.remove("is-hidden");
    }
  }

  private getActiveStripPrefix(): string {
    const summary = this.currentSnapshot?.summary;
    if (!summary || !summary.subdirPrefix) return "";
    return this.onlyProjectSubdir ? summary.subdirPrefix : "";
  }

  private getScopedFiles(): GitChangedFile[] {
    if (!this.currentSnapshot) return [];
    const { summary, files } = this.currentSnapshot;
    if (summary.subdirPrefix && this.onlyProjectSubdir) {
      return files.filter((f) => f.inProjectSubdir);
    }
    return files;
  }

  private getFilteredFiles(): GitChangedFile[] {
    const scoped = this.getScopedFiles();
    if (!this.fileFilterQuery) return scoped;
    const q = this.fileFilterQuery;
    return scoped.filter((f) => {
      if (
        f.path.toLowerCase().includes(q) ||
        (f.origPath && f.origPath.toLowerCase().includes(q)) ||
        fileBadgeCode(f).toLowerCase() === q
      ) {
        return true;
      }
      if ((q === "已暂存" || q === "暂存" || q === "staged" || q === "已add") && f.staged) {
        return true;
      }
      if ((q === "未暂存" || q === "unstaged" || q === "未add") && f.unstaged && f.kind !== "untracked") {
        return true;
      }
      if ((q === "未跟踪" || q === "untracked") && f.kind === "untracked") {
        return true;
      }
      if ((q === "冲突" || q === "conflicted") && f.kind === "conflicted") {
        return true;
      }
      return false;
    });
  }

  private getCollapsedSet(projectId: string): Set<string> {
    let set = this.collapsedFoldersByProject.get(projectId);
    if (!set) {
      set = new Set<string>();
      this.collapsedFoldersByProject.set(projectId, set);
    }
    return set;
  }

  private getCollapsedSectionsSet(projectId: string): Set<GitSectionKind> {
    let set = this.collapsedSectionsByProject.get(projectId);
    if (!set) {
      set = new Set<GitSectionKind>();
      this.collapsedSectionsByProject.set(projectId, set);
    }
    return set;
  }

  private buildFooterFilterPill(
    filter: Exclude<GitStageFilter, "all">,
    label: string,
    count: number
  ): HTMLButtonElement {
    const active = this.stageFilter === filter;
    const btn = createEl("button", {
      className: `git-footer-pill${count > 0 ? " has-count" : ""}${active ? " is-active" : ""}`,
      attrs: {
        type: "button",
        "data-stage-filter": filter,
        "aria-pressed": String(active),
        title:
          count > 0
            ? active
              ? `当前仅显示「${label}」，点击恢复显示全部`
              : `点击仅筛选「${label}」文件`
            : `当前无${label}文件`,
      },
    });
    if (count === 0 && !active) {
      btn.disabled = true;
    }
    btn.appendChild(createEl("span", { className: "git-footer-dot", attrs: { "aria-hidden": "true" } }));
    btn.appendChild(createEl("span", { className: "git-footer-pill-label", text: label }));
    btn.appendChild(createEl("span", { className: "git-footer-pill-num", text: String(count) }));
    return btn;
  }

  private renderFilesPane(): void {
    const snap = this.currentSnapshot;
    if (!snap || snap.summary.availability !== "ok") return;

    const prevScrollTop = this.filesBodyEl.scrollTop;
    const scoped = this.getScopedFiles();
    const stripPrefix = this.getActiveStripPrefix();

    // Footer breakdown counts across scoped files
    let stagedCount = 0;
    let unstagedCount = 0;
    let untrackedCount = 0;
    let conflictedCount = 0;
    for (const f of scoped) {
      if (f.kind === "conflicted") conflictedCount += 1;
      else if (f.kind === "untracked") untrackedCount += 1;
      else {
        if (f.staged) stagedCount += 1;
        if (f.unstaged) unstagedCount += 1;
      }
    }

    // Automatically reset stage filter if the filtered bucket became empty after git add/commit
    if (
      (this.stageFilter === "staged" && stagedCount === 0) ||
      (this.stageFilter === "unstaged" && unstagedCount === 0) ||
      (this.stageFilter === "untracked" && untrackedCount === 0) ||
      (this.stageFilter === "conflicted" && conflictedCount === 0)
    ) {
      this.stageFilter = "all";
    }

    const filtered = this.getFilteredFiles();
    const sections = buildFileSections(filtered, this.stageFilter);

    const visibleUniquePaths = new Set<string>();
    for (const sec of sections) {
      for (const f of sec.files) visibleUniquePaths.add(f.path);
    }

    this.filesCountEl.textContent =
      visibleUniquePaths.size === scoped.length
        ? String(scoped.length)
        : `${visibleUniquePaths.size} / ${scoped.length}`;

    const footerFrag = document.createDocumentFragment();
    const pillsWrap = createEl("div", { className: "git-footer-pills" });
    if (conflictedCount > 0) {
      pillsWrap.appendChild(this.buildFooterFilterPill("conflicted", "冲突", conflictedCount));
    }
    pillsWrap.appendChild(this.buildFooterFilterPill("staged", "已暂存", stagedCount));
    pillsWrap.appendChild(this.buildFooterFilterPill("unstaged", "未暂存", unstagedCount));
    pillsWrap.appendChild(this.buildFooterFilterPill("untracked", "未跟踪", untrackedCount));
    footerFrag.appendChild(pillsWrap);

    const rightMeta: string[] = [];
    if (snap.summary.stashCount > 0) {
      rightMeta.push(`Stash ${snap.summary.stashCount}`);
    }
    if (snap.filesTruncated) {
      rightMeta.push("已截断至前 2000 项");
    }
    if (rightMeta.length > 0) {
      footerFrag.appendChild(
        createEl("span", { className: "git-footer-meta", text: rightMeta.join(" · ") })
      );
    }
    this.filesFooterEl.replaceChildren(footerFrag);

    if (scoped.length === 0) {
      this.renderCleanFilesState(snap);
      return;
    }

    if (sections.length === 0) {
      const emptyFilter = createEl("div", {
        className: "git-clean-state",
      });
      emptyFilter.appendChild(
        createEl("div", {
          className: "git-clean-desc",
          text: this.fileSearchEl.value.trim()
            ? `没有匹配「${this.fileSearchEl.value.trim()}」的改动文件`
            : "当前筛选条件下没有改动文件",
        })
      );
      this.filesBodyEl.replaceChildren(emptyFilter);
      return;
    }

    const collapsedFolders = this.currentProjectId
      ? this.getCollapsedSet(this.currentProjectId)
      : new Set<string>();
    const collapsedSections = this.currentProjectId
      ? this.getCollapsedSectionsSet(this.currentProjectId)
      : new Set<GitSectionKind>();
    const forceExpand = Boolean(this.fileFilterQuery) || this.stageFilter !== "all";

    const frag = document.createDocumentFragment();
    const allFolderKeys = new Set<string>();

    for (const section of sections) {
      const sectionCollapsed = !forceExpand && collapsedSections.has(section.kind);
      const secWrap = createEl("div", {
        className: `git-stage-section${sectionCollapsed ? " is-collapsed" : ""}`,
        attrs: { "data-stage-section": section.kind },
      });

      secWrap.appendChild(this.buildSectionHeaderEl(section, sectionCollapsed));

      if (!sectionCollapsed) {
        const secBody = createEl("div", { className: "git-stage-section-body" });
        const secBodyFrag = document.createDocumentFragment();

        if (store.uiState.gitViewMode === "flat") {
          const sorted = [...section.files].sort((a, b) =>
            formatDisplayPath(a.path, stripPrefix).localeCompare(
              formatDisplayPath(b.path, stripPrefix),
              undefined,
              { sensitivity: "base", numeric: true }
            )
          );
          for (const file of sorted) {
            const displayPath = formatDisplayPath(file.path, stripPrefix);
            const lastSlash = displayPath.lastIndexOf("/");
            const fileName = lastSlash >= 0 ? displayPath.slice(lastSlash + 1) : displayPath;
            const dirPart = lastSlash >= 0 ? displayPath.slice(0, lastSlash) : "";
            secBodyFrag.appendChild(this.buildFileRowEl(file, section.kind, fileName, dirPart, 0));
          }
        } else {
          const tree = buildCompactFileTree(section.files, stripPrefix);
          const keyPrefix = `${section.kind}::`;
          collectFolderKeys(tree, allFolderKeys, keyPrefix);
          this.appendTreeNodes(
            secBodyFrag,
            tree,
            section.kind,
            keyPrefix,
            0,
            collapsedFolders,
            forceExpand
          );
        }

        secBody.appendChild(secBodyFrag);
        secWrap.appendChild(secBody);
      } else if (store.uiState.gitViewMode === "tree") {
        const tree = buildCompactFileTree(section.files, stripPrefix);
        collectFolderKeys(tree, allFolderKeys, `${section.kind}::`);
      }

      frag.appendChild(secWrap);
    }

    if (store.uiState.gitViewMode === "tree") {
      const allCollapsed =
        !forceExpand &&
        allFolderKeys.size > 0 &&
        Array.from(allFolderKeys).every((k) => collapsedFolders.has(k));
      this.toggleExpandBtnEl.replaceChildren(createToggleExpandAllSvg(allCollapsed));
      this.toggleExpandBtnEl.title = allCollapsed ? "全部展开目录" : "全部折叠目录";
    }

    this.filesBodyEl.replaceChildren(frag);
    this.filesBodyEl.scrollTop = prevScrollTop;
  }

  private renderCleanFilesState(snap: GitSnapshot): void {
    const s = snap.summary;
    const cleanBox = createEl("div", { className: "git-clean-state" });

    if (s.subdirPrefix && this.onlyProjectSubdir && s.repoChangedCount > 0) {
      cleanBox.appendChild(createEl("span", { className: "git-clean-check", text: "✓" }));
      cleanBox.appendChild(createEl("div", { className: "git-clean-title", text: "当前子目录工作区干净" }));
      const repoUnstaged = s.repoUnstagedCount + s.repoUntrackedCount;
      cleanBox.appendChild(
        createEl("div", {
          className: "git-clean-desc",
          text: `仓库其他目录有 ${s.repoChangedCount} 处改动（已暂存 ${s.repoStagedCount} · 未暂存 ${repoUnstaged}），可点击上方切换查看全仓`,
        })
      );
      this.filesBodyEl.replaceChildren(cleanBox);
      return;
    }

    if (s.ahead > 0) {
      cleanBox.appendChild(createEl("span", { className: "git-clean-check is-ahead", text: "↑" }));
      cleanBox.appendChild(
        createEl("div", {
          className: "git-clean-title",
          text: "改动已全部 commit",
        })
      );
      cleanBox.appendChild(
        createEl("div", {
          className: "git-clean-desc",
          text: `当前工作区干净，本地领先 ${s.upstream ?? "远端"} ${s.ahead} 个提交，尚未 git push`,
        })
      );
      const chips = createEl("div", { className: "git-clean-chips" });
      chips.appendChild(
        createEl("span", {
          className: "git-clean-pill is-ahead",
          text: `↑${s.ahead} 待推送`,
        })
      );
      if (s.behind > 0) {
        chips.appendChild(
          createEl("span", {
            className: "git-clean-pill is-behind",
            text: `↓${s.behind} 待拉取`,
          })
        );
      }
      cleanBox.appendChild(chips);
      this.filesBodyEl.replaceChildren(cleanBox);
      return;
    }

    if (s.behind > 0) {
      cleanBox.appendChild(createEl("span", { className: "git-clean-check is-behind", text: "↓" }));
      cleanBox.appendChild(
        createEl("div", {
          className: "git-clean-title",
          text: "工作区干净 · 远端有新提交",
        })
      );
      cleanBox.appendChild(
        createEl("div", {
          className: "git-clean-desc",
          text: `本地无未提交改动，${s.upstream ?? "远端"} 领先本地 ${s.behind} 个提交（待 git pull）`,
        })
      );
      this.filesBodyEl.replaceChildren(cleanBox);
      return;
    }

    cleanBox.appendChild(createEl("span", { className: "git-clean-check", text: "✓" }));
    cleanBox.appendChild(
      createEl("div", {
        className: "git-clean-title",
        text: s.upstream ? "工作区干净 · 已同步远端" : "工作区非常干净",
      })
    );
    cleanBox.appendChild(
      createEl("div", {
        className: "git-clean-desc",
        text: s.upstream
          ? `当前没有未提交改动，本地提交已与 ${s.upstream} 保持一致`
          : "当前没有未提交的文件改动或未跟踪文件",
      })
    );
    this.filesBodyEl.replaceChildren(cleanBox);
  }

  private buildSectionHeaderEl(section: GitFileSection, isCollapsed: boolean): HTMLElement {
    const btn = createEl("button", {
      className: `git-section-header${isCollapsed ? " is-collapsed" : ""}`,
      attrs: {
        type: "button",
        "aria-expanded": String(!isCollapsed),
        "data-git-action": "toggle-section",
        "data-section-kind": section.kind,
        title: `${section.title}（${section.files.length} 个文件，点击${isCollapsed ? "展开" : "收起"}）`,
      },
    });

    const caret = createEl("span", { className: "git-tree-caret" });
    caret.appendChild(createChevronSvg());
    btn.appendChild(caret);

    btn.appendChild(
      createEl("span", {
        className: "git-section-dot",
        attrs: { "aria-hidden": "true" },
      })
    );

    btn.appendChild(
      createEl("span", {
        className: "git-section-title",
        text: section.title,
      })
    );

    btn.appendChild(
      createEl("span", {
        className: "git-section-hint",
        text: section.hint,
      })
    );

    btn.appendChild(
      createEl("span", {
        className: "git-section-count",
        text: String(section.files.length),
      })
    );

    return btn;
  }

  private appendTreeNodes(
    parent: DocumentFragment,
    nodes: GitTreeNode[],
    sectionKind: GitSectionKind,
    keyPrefix: string,
    depth: number,
    collapsed: Set<string>,
    forceExpand: boolean
  ): void {
    for (const node of nodes) {
      if (node.type === "folder") {
        const scopedKey = `${keyPrefix}${node.key}`;
        const isCollapsed = !forceExpand && collapsed.has(scopedKey);
        parent.appendChild(this.buildFolderRowEl(node, scopedKey, depth, isCollapsed));
        if (!isCollapsed) {
          this.appendTreeNodes(
            parent,
            node.children,
            sectionKind,
            keyPrefix,
            depth + 1,
            collapsed,
            forceExpand
          );
        }
      } else {
        parent.appendChild(this.buildFileRowEl(node.file, sectionKind, node.name, "", depth));
      }
    }
  }

  private buildFolderRowEl(
    folder: GitTreeFolderNode,
    scopedFolderKey: string,
    depth: number,
    isCollapsed: boolean
  ): HTMLElement {
    const row = createEl("button", {
      className: `git-tree-row git-folder-row${isCollapsed ? " is-collapsed" : ""}`,
      attrs: {
        type: "button",
        role: "treeitem",
        "aria-expanded": String(!isCollapsed),
        "data-git-action": "toggle-folder",
        "data-folder-key": scopedFolderKey,
        style: `--tree-depth: ${depth}`,
        title: `${folder.key}（${isCollapsed ? "点击展开" : "点击收起"} · ${folder.fileCount} 个改动文件）`,
      },
    });

    const caretWrap = createEl("span", { className: "git-tree-caret" });
    caretWrap.appendChild(createChevronSvg());
    row.appendChild(caretWrap);

    const iconWrap = createEl("span", {
      className: "git-folder-icon",
      attrs: { "data-kind": folder.dominantKind },
    });
    iconWrap.appendChild(createFolderSvg(isCollapsed));
    row.appendChild(iconWrap);

    row.appendChild(
      createEl("span", {
        className: "git-folder-name",
        text: folder.name,
      })
    );
    row.appendChild(
      createEl("span", {
        className: "git-folder-count",
        text: String(folder.fileCount),
      })
    );
    return row;
  }

  private buildFileRowEl(
    file: GitChangedFile,
    sectionKind: GitSectionKind,
    fileName: string,
    flatDirPath: string,
    depth: number
  ): HTMLElement {
    const partial = isPartiallyStaged(file);
    const stageAttr =
      sectionKind === "unstaged" && file.kind === "untracked" ? "untracked" : sectionKind;

    const row = createEl("div", {
      className: "git-tree-row git-file-row",
      attrs: {
        role: "treeitem",
        "data-kind": file.kind,
        "data-stage": stageAttr,
        "data-repo-path": file.path,
        style: `--tree-depth: ${depth}`,
        title: `${file.path}\n${fileStatusTooltip(file)}`,
      },
    });
    if (partial) {
      row.dataset.partial = "true";
    }

    const main = createEl("div", { className: "git-file-main" });

    const nameEl = createEl("span", {
      className: `git-file-name${file.kind === "deleted" ? " is-deleted" : ""}`,
      text: fileName,
    });
    main.appendChild(nameEl);

    if (file.origPath) {
      const origBase = file.origPath.split("/").pop() ?? file.origPath;
      main.appendChild(
        createEl("span", {
          className: "git-file-orig",
          text: `← ${origBase}`,
        })
      );
    } else if (flatDirPath) {
      main.appendChild(
        createEl("span", {
          className: "git-file-dir",
          text: flatDirPath,
        })
      );
    }

    const right = createEl("div", { className: "git-file-right" });

    const actions = createEl("div", { className: "git-file-actions" });
    if (file.kind !== "deleted") {
      actions.appendChild(
        createEl("button", {
          className: "git-mini-btn",
          text: "IDE",
          attrs: {
            type: "button",
            title: "在默认 IDE 中打开该文件",
            "data-git-action": "open-file",
            "data-repo-path": file.path,
          },
        })
      );
    }
    actions.appendChild(
      createEl("button", {
        className: "git-mini-btn",
        text: "定位",
        attrs: {
          type: "button",
          title:
            file.kind === "deleted"
              ? IS_MACOS
                ? "在访达中打开所在父目录"
                : "在资源管理器中打开所在父目录"
              : IS_MACOS
              ? "在访达中显示该文件"
              : "在资源管理器中选中该文件",
          "data-git-action": "reveal-file",
          "data-repo-path": file.path,
        },
      })
    );
    actions.appendChild(
      createEl("button", {
        className: "git-mini-btn",
        text: "复制",
        attrs: {
          type: "button",
          title: "复制文件相对路径",
          "data-git-action": "copy-path",
          "data-repo-path": file.path,
        },
      })
    );

    right.appendChild(actions);

    const stageLabel =
      sectionKind === "conflicted"
        ? "冲突"
        : sectionKind === "staged"
          ? partial
            ? "部分add"
            : "已add"
          : file.kind === "untracked"
            ? "未跟踪"
            : partial
              ? "另有改动"
              : "未add";

    right.appendChild(
      createEl("span", {
        className: "git-stage-tag",
        text: stageLabel,
        attrs: {
          "data-stage": stageAttr,
          title: fileStatusTooltip(file),
        },
      })
    );

    right.appendChild(
      createEl("span", {
        className: "git-status-badge",
        text: fileBadgeCode(file),
        attrs: {
          "data-kind": file.kind,
          "data-stage": stageAttr,
          title: fileStatusTooltip(file),
        },
      })
    );

    row.appendChild(main);
    row.appendChild(right);
    return row;
  }

  private renderGraphPane(snapshot: GitSnapshot): void {
    const prevScrollTop = this.graphBodyEl.scrollTop;
    const repoStaged = snapshot.summary.repoStagedCount;
    const repoUnstagedTotal =
      snapshot.summary.repoUnstagedCount +
      snapshot.summary.repoUntrackedCount +
      snapshot.summary.repoConflictedCount;

    if (snapshot.commits.length === 0 && repoStaged === 0 && repoUnstagedTotal === 0) {
      const empty = createEl("div", { className: "git-clean-state" });
      empty.appendChild(createEl("div", { className: "git-clean-title", text: "尚无任何提交记录" }));
      empty.appendChild(
        createEl("div", {
          className: "git-clean-desc",
          text: `当前分支 ${this.formatBranchDisplay(snapshot.summary)} 处于初始空仓库状态`,
        })
      );
      this.graphBodyEl.replaceChildren(empty);
      return;
    }

    const layout = computeCommitGraphLayout(snapshot.commits, {
      stagedCount: repoStaged,
      unstagedCount: repoUnstagedTotal,
      headOid: snapshot.summary.headOid,
      unpushedHashes: snapshot.unpushedHashes,
    });

    const canvas = createEl("div", {
      className: "git-graph-canvas",
      attrs: {
        style: `min-height: ${Math.max(layout.totalHeight, GIT_GRAPH_ROW_HEIGHT)}px; --git-graph-w: ${layout.graphWidth}px;`,
      },
    });

    // Single crisp SVG layer for all branch swimlanes & commit nodes
    const svg = createSvgEl("svg", {
      class: "git-graph-svg",
      width: layout.graphWidth,
      height: layout.totalHeight,
      viewBox: `0 0 ${layout.graphWidth} ${layout.totalHeight}`,
      "aria-hidden": "true",
    });

    for (const edge of layout.edges) {
      const pathAttrs: Record<string, string | number> = {
        d: edge.d,
        fill: "none",
        stroke: edge.color,
        "stroke-width": edge.dashed ? 1.5 : 1.75,
        "stroke-linecap": "round",
        "stroke-opacity": edge.dashed ? 0.85 : 0.88,
      };
      if (edge.dashed) {
        pathAttrs["stroke-dasharray"] = "3 2.5";
      }
      svg.appendChild(createSvgEl("path", pathAttrs));
    }

    for (const row of layout.rows) {
      if (row.virtualKind === "unstaged") {
        svg.appendChild(
          createSvgEl("circle", {
            cx: row.cx,
            cy: row.cy,
            r: 4.5,
            fill: "var(--bg-canvas)",
            stroke: row.color,
            "stroke-width": 1.6,
            "stroke-dasharray": "2.4 1.6",
          })
        );
      } else if (row.virtualKind === "staged") {
        svg.appendChild(
          createSvgEl("circle", {
            cx: row.cx,
            cy: row.cy,
            r: 6.4,
            fill: row.color,
            "fill-opacity": 0.22,
          })
        );
        svg.appendChild(
          createSvgEl("circle", {
            cx: row.cx,
            cy: row.cy,
            r: 3.7,
            fill: row.color,
            stroke: "var(--bg-canvas)",
            "stroke-width": 1.4,
          })
        );
      } else if (row.isHead) {
        svg.appendChild(
          createSvgEl("circle", {
            cx: row.cx,
            cy: row.cy,
            r: 6.8,
            fill: row.isUnpushed ? "var(--signal-info)" : row.color,
            "fill-opacity": 0.24,
          })
        );
        svg.appendChild(
          createSvgEl("circle", {
            cx: row.cx,
            cy: row.cy,
            r: 4.1,
            fill: row.color,
            stroke: "var(--bg-canvas)",
            "stroke-width": 1.4,
          })
        );
      } else if (row.isMerge) {
        if (row.isUnpushed) {
          svg.appendChild(
            createSvgEl("circle", {
              cx: row.cx,
              cy: row.cy,
              r: 6.0,
              fill: "var(--signal-info)",
              "fill-opacity": 0.16,
            })
          );
        }
        svg.appendChild(
          createSvgEl("circle", {
            cx: row.cx,
            cy: row.cy,
            r: 3.9,
            fill: "var(--bg-canvas)",
            stroke: row.color,
            "stroke-width": 2,
          })
        );
      } else {
        if (row.isUnpushed) {
          svg.appendChild(
            createSvgEl("circle", {
              cx: row.cx,
              cy: row.cy,
              r: 5.6,
              fill: "var(--signal-info)",
              "fill-opacity": 0.18,
            })
          );
        }
        svg.appendChild(
          createSvgEl("circle", {
            cx: row.cx,
            cy: row.cy,
            r: 3.3,
            fill: row.color,
            stroke: "var(--bg-canvas)",
            "stroke-width": 1.1,
          })
        );
      }
    }

    const rowsHost = createEl("div", { className: "git-commit-rows" });
    const rowsFrag = document.createDocumentFragment();

    for (const row of layout.rows) {
      if (row.virtualKind === "unstaged") {
        const el = createEl("div", {
          className: "git-commit-row is-worktree is-worktree-unstaged",
          attrs: {
            "data-graph-action": "focus-unstaged",
            title: "点击聚焦左侧未暂存改动分组",
          },
        });
        const content = createEl("div", { className: "git-commit-content" });
        content.appendChild(
          createEl("span", {
            className: "git-ref-badge",
            text: "未暂存",
            attrs: { "data-ref-kind": "worktree-unstaged" },
          })
        );
        content.appendChild(
          createEl("span", {
            className: "git-commit-subject is-worktree-label is-unstaged",
            text: `尚未 git add（共 ${row.worktreeCount} 个文件）`,
          })
        );
        el.appendChild(content);
        el.appendChild(createEl("span", { className: "git-worktree-hint", text: "待 add" }));
        rowsFrag.appendChild(el);
        continue;
      }

      if (row.virtualKind === "staged") {
        const el = createEl("div", {
          className: "git-commit-row is-worktree is-worktree-staged",
          attrs: {
            "data-graph-action": "focus-staged",
            title: "点击聚焦左侧已暂存（待 commit）文件分组",
          },
        });
        const content = createEl("div", { className: "git-commit-content" });
        content.appendChild(
          createEl("span", {
            className: "git-ref-badge",
            text: "已暂存 · 待 commit",
            attrs: { "data-ref-kind": "worktree-staged" },
          })
        );
        content.appendChild(
          createEl("span", {
            className: "git-commit-subject is-worktree-label is-staged",
            text: `已 git add，等待提交（共 ${row.worktreeCount} 个文件）`,
          })
        );
        el.appendChild(content);
        el.appendChild(createEl("span", { className: "git-worktree-hint is-staged", text: "可 commit" }));
        rowsFrag.appendChild(el);
        continue;
      }

      const commit = row.commit!;
      const isSelected = commit.hash === this.selectedCommitHash;
      const el = createEl("div", {
        className: `git-commit-row${row.isHead ? " is-head" : ""}${row.isUnpushed ? " is-unpushed" : ""}${isSelected ? " is-selected" : ""}`,
        attrs: {
          "data-graph-action": "select-commit",
          "data-commit-hash": commit.hash,
          title: [
            `${commit.shortHash} · ${commit.subject}`,
            row.isUnpushed
              ? `状态: 本地已 git commit，尚未 git push 到 ${snapshot.summary.upstream ?? "远端"}`
              : null,
            `作者: ${commit.author} · ${commit.relativeTime}`,
            "点击查看本次提交涉及的文件清单",
          ]
            .filter(Boolean)
            .join("\n"),
        },
      });

      const content = createEl("div", { className: "git-commit-content" });

      if (commit.refs.length > 0 || row.isUnpushed) {
        const refsWrap = createEl("span", { className: "git-ref-list" });
        for (const ref of commit.refs) {
          refsWrap.appendChild(
            createEl("span", {
              className: "git-ref-badge",
              text: ref.kind === "tag" ? `🏷 ${ref.name}` : ref.name,
              attrs: {
                "data-ref-kind": ref.kind,
                title: ref.name,
              },
            })
          );
        }
        if (row.isUnpushed) {
          refsWrap.appendChild(
            createEl("span", {
              className: "git-ref-badge",
              text: "↑ 待推送",
              attrs: {
                "data-ref-kind": "unpushed",
                title: `本地已 git commit，尚未 git push 到 ${snapshot.summary.upstream ?? "远端"}`,
              },
            })
          );
        }
        content.appendChild(refsWrap);
      }

      content.appendChild(
        createEl("span", {
          className: "git-commit-subject",
          text: commit.subject || "(无提交说明)",
        })
      );

      const meta = createEl("div", { className: "git-commit-meta" });
      meta.appendChild(
        createEl("span", {
          className: "git-commit-author",
          text: commit.author,
        })
      );
      meta.appendChild(
        createEl("span", {
          className: "git-commit-time",
          text: commit.relativeTime,
        })
      );
      meta.appendChild(
        createEl("button", {
          className: "git-commit-hash",
          text: commit.shortHash,
          attrs: {
            type: "button",
            title: `复制提交哈希 ${commit.shortHash}`,
            "data-graph-action": "copy-hash",
            "data-commit-hash": commit.shortHash,
          },
        })
      );

      el.appendChild(content);
      el.appendChild(meta);
      rowsFrag.appendChild(el);
    }

    rowsHost.appendChild(rowsFrag);
    canvas.appendChild(svg);
    canvas.appendChild(rowsHost);
    this.graphBodyEl.replaceChildren(canvas);
    this.graphBodyEl.scrollTop = prevScrollTop;
  }

  private async handleFilesClick(ev: MouseEvent): Promise<void> {
    const target = ev.target as HTMLElement | null;
    if (!target) return;

    const actionEl = target.closest<HTMLElement>("[data-git-action]");
    if (!actionEl) return;

    const action = actionEl.dataset.gitAction;
    const projectId = store.uiState.activeProjectId;

    if (action === "toggle-section") {
      const sectionKind = actionEl.dataset.sectionKind as GitSectionKind | undefined;
      if (!sectionKind || !projectId) return;
      const set = this.getCollapsedSectionsSet(projectId);
      if (set.has(sectionKind)) {
        set.delete(sectionKind);
      } else {
        set.add(sectionKind);
      }
      this.renderFilesPane();
      return;
    }

    if (action === "toggle-folder") {
      const folderKey = actionEl.dataset.folderKey;
      if (!folderKey || !projectId) return;
      const set = this.getCollapsedSet(projectId);
      if (set.has(folderKey)) {
        set.delete(folderKey);
      } else {
        set.add(folderKey);
      }
      this.renderFilesPane();
      return;
    }

    const repoPath = actionEl.dataset.repoPath;
    if (!repoPath || !projectId) return;

    if (action === "copy-path") {
      ev.stopPropagation();
      const display = formatDisplayPath(repoPath, this.getActiveStripPrefix());
      if (await copyToClipboard(display)) {
        showToast({ kind: "success", title: "已复制路径", message: display }, 2000);
      }
      return;
    }

    if (action === "open-file") {
      ev.stopPropagation();
      try {
        await api.openGitFileInEditor(projectId, repoPath);
      } catch (err) {
        showToast({ kind: "error", title: "IDE 打开文件失败", message: String(err) });
      }
      return;
    }

    if (action === "reveal-file") {
      ev.stopPropagation();
      try {
        await api.revealGitFileInExplorer(projectId, repoPath);
      } catch (err) {
        showToast({ kind: "error", title: IS_MACOS ? "访达定位失败" : "资源管理器定位失败", message: String(err) });
      }
    }
  }

  private focusFilesSection(sectionKind: GitSectionKind): void {
    this.closeCommitDrawer();
    const projectId = this.currentProjectId;
    const snap = this.currentSnapshot;
    if (!projectId || !snap) return;

    // If the target section only has changes outside the current monorepo subdir, switch to full repo.
    const summary = snap.summary;
    if (summary.subdirPrefix && this.onlyProjectSubdir) {
      const hasInSubdir =
        sectionKind === "staged"
          ? summary.stagedCount > 0
          : summary.unstagedCount + summary.untrackedCount + summary.conflictedCount > 0;
      const hasInRepo =
        sectionKind === "staged"
          ? summary.repoStagedCount > 0
          : summary.repoUnstagedCount + summary.repoUntrackedCount + summary.repoConflictedCount > 0;
      if (!hasInSubdir && hasInRepo) {
        this.onlyProjectSubdir = false;
        this.syncControlButtons();
        this.renderHeaderGitPill(summary);
      }
    }

    this.stageFilter = "all";
    this.getCollapsedSectionsSet(projectId).delete(sectionKind);
    this.renderFilesPane();

    const targetSec = this.filesBodyEl.querySelector<HTMLElement>(
      `[data-stage-section="${sectionKind}"]`
    );
    if (targetSec) {
      targetSec.scrollIntoView({ behavior: "smooth", block: "nearest" });
      targetSec.classList.remove("is-flash");
      void targetSec.offsetWidth;
      targetSec.classList.add("is-flash");
    }
  }

  private async handleGraphClick(ev: MouseEvent): Promise<void> {
    const target = ev.target as HTMLElement | null;
    if (!target) return;

    const actionEl = target.closest<HTMLElement>("[data-graph-action]");
    if (!actionEl) return;

    const action = actionEl.dataset.graphAction;

    if (action === "focus-staged") {
      this.focusFilesSection("staged");
      return;
    }

    if (action === "focus-unstaged") {
      this.focusFilesSection("unstaged");
      return;
    }

    if (action === "copy-hash") {
      ev.stopPropagation();
      const hash = actionEl.dataset.commitHash;
      if (hash && (await copyToClipboard(hash))) {
        showToast({ kind: "success", title: "已复制提交哈希", message: hash }, 1800);
      }
      return;
    }

    if (action === "select-commit") {
      const hash = actionEl.dataset.commitHash;
      if (!hash) return;
      if (this.selectedCommitHash === hash) {
        this.closeCommitDrawer();
        return;
      }
      const commit = this.currentSnapshot?.commits.find((c) => c.hash === hash) ?? null;
      await this.openCommitDrawer(hash, commit);
    }
  }

  private async openCommitDrawer(hash: string, commit: GitCommitNode | null): Promise<void> {
    const projectId = store.uiState.activeProjectId;
    if (!projectId) return;

    this.selectedCommitHash = hash;
    this.syncSelectedCommitHighlight();

    this.drawerHashEl.textContent = commit?.shortHash ?? hash.slice(0, 7);
    this.drawerTitleEl.textContent = commit?.subject ?? "";
    this.drawerMetaEl.textContent = "加载文件清单...";
    this.drawerListEl.replaceChildren(
      createEl("div", { className: "git-drawer-loading", text: "正在读取该次提交涉及的文件..." })
    );
    this.drawerEl.classList.remove("is-hidden");

    const seq = ++this.commitFilesReqSeq;
    try {
      const res = await api.getGitCommitFiles(projectId, hash);
      if (seq !== this.commitFilesReqSeq || this.selectedCommitHash !== hash) return;
      this.renderCommitDrawerFiles(res);
    } catch (err) {
      if (seq !== this.commitFilesReqSeq || this.selectedCommitHash !== hash) return;
      this.drawerMetaEl.textContent = "读取失败";
      this.drawerListEl.replaceChildren(
        createEl("div", { className: "git-drawer-loading", text: String(err) })
      );
    }
  }

  private renderCommitDrawerFiles(res: GitCommitFilesResult): void {
    this.drawerMetaEl.textContent = res.truncated
      ? `共 ${res.totalCount} 个文件（仅展示前 ${res.files.length} 个）`
      : `改动 ${res.totalCount} 个文件`;

    if (res.files.length === 0) {
      this.drawerListEl.replaceChildren(
        createEl("div", { className: "git-drawer-loading", text: "本次提交无文件增删改（空提交）" })
      );
      return;
    }

    const frag = document.createDocumentFragment();
    for (const f of res.files) {
      const kind = commitFileKind(f.status);
      const item = createEl("div", {
        className: "git-drawer-item",
        attrs: { "data-kind": kind, title: f.origPath ? `${f.origPath} → ${f.path}` : f.path },
      });

      const left = createEl("div", { className: "git-drawer-item-path" });
      left.appendChild(
        createEl("span", {
          className: "git-status-badge",
          text: f.status,
          attrs: { "data-kind": kind },
        })
      );
      left.appendChild(
        createEl("span", {
          className: `git-drawer-path-text${kind === "deleted" ? " is-deleted" : ""}`,
          text: f.origPath ? `${f.origPath} → ${f.path}` : f.path,
        })
      );

      const actions = createEl("div", { className: "git-file-actions" });
      if (kind !== "deleted") {
        actions.appendChild(
          createEl("button", {
            className: "git-mini-btn",
            text: "IDE",
            attrs: {
              type: "button",
              "data-drawer-action": "open-file",
              "data-repo-path": f.path,
            },
          })
        );
      }
      actions.appendChild(
        createEl("button", {
          className: "git-mini-btn",
          text: "复制",
          attrs: {
            type: "button",
            "data-drawer-action": "copy-path",
            "data-repo-path": f.path,
          },
        })
      );

      item.appendChild(left);
      item.appendChild(actions);
      frag.appendChild(item);
    }

    this.drawerListEl.replaceChildren(frag);
  }

  private async handleDrawerClick(ev: MouseEvent): Promise<void> {
    const target = ev.target as HTMLElement | null;
    if (!target) return;
    const btn = target.closest<HTMLButtonElement>("[data-drawer-action]");
    if (!btn) return;
    const action = btn.dataset.drawerAction;
    const repoPath = btn.dataset.repoPath;
    const projectId = store.uiState.activeProjectId;
    if (!repoPath || !projectId) return;

    if (action === "copy-path") {
      if (await copyToClipboard(repoPath)) {
        showToast({ kind: "success", title: "已复制路径", message: repoPath }, 1800);
      }
    } else if (action === "open-file") {
      try {
        await api.openGitFileInEditor(projectId, repoPath);
      } catch (err) {
        showToast({ kind: "error", title: "IDE 打开文件失败", message: String(err) });
      }
    }
  }

  private syncSelectedCommitHighlight(): void {
    this.graphBodyEl
      .querySelectorAll<HTMLElement>(".git-commit-row[data-commit-hash]")
      .forEach((row) => {
        row.classList.toggle("is-selected", row.dataset.commitHash === this.selectedCommitHash);
      });
  }
}
