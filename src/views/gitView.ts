import {
  api,
  type GitChangedFile,
  type GitCommitFilesResult,
  type GitCommitNode,
  type GitDiffMode,
  type GitDiffResult,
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
import type { ModalManager } from "./projectModal";

export interface GitViewCallbacks {
  modals: ModalManager;
  onGitMutated?: () => void;
}

const SVG_NS = "http://www.w3.org/2000/svg";
const GIT_POLL_INTERVAL_MS = 5000;
const DEFAULT_MAX_COMMITS = 90;
const DEFAULT_GIT_SPLIT_RATIO = 0.38;
const MIN_GIT_SPLIT_RATIO = 0.15;
const MAX_GIT_SPLIT_RATIO = 0.78;
const MIN_LEFT_COL_PX = 210;
const MIN_RIGHT_COL_PX = 280;

const REPO_STATE_LABELS: Record<string, string> = {
  merging: "合并中",
  rebasing: "变基中",
  cherry_picking: "拣选中",
  reverting: "回滚中",
  bisecting: "二分定位中",
};

type GitSectionKind = "conflicted" | "staged" | "unstaged";
type GitStageFilter = "all" | "staged" | "unstaged" | "conflicted";

interface GitFileSection {
  kind: GitSectionKind;
  title: string;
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
  if (file.kind === "untracked") return "U";
  if (file.kind === "conflicted") return "!";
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
      if (filter === "all" || filter === "unstaged") {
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
      files: conflicted,
    });
  }
  if (staged.length > 0) {
    sections.push({
      kind: "staged",
      title: "已暂存",
      files: staged,
    });
  }
  if (unstaged.length > 0) {
    sections.push({
      kind: "unstaged",
      title: "未暂存",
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
  private splitterEl = byId("git-splitter");

  private stageTabsEl = byId("git-stage-tabs");
  private scopeBtnEl = byId<HTMLButtonElement>("btn-git-scope");
  private viewModeGroupEl = byId("git-view-mode-group");
  private toggleExpandBtnEl = byId<HTMLButtonElement>("btn-git-toggle-expand");
  private commitBoxEl = byId("git-commit-box");
  private commitInputEl = byId<HTMLTextAreaElement>("git-commit-input");
  private amendWrapEl = byId("git-amend-wrap");
  private amendCheckEl = byId<HTMLInputElement>("git-amend-check");
  private commitHintEl = byId("git-commit-hint");
  private splitCommitEl = byId("git-split-commit");
  private commitBtnEl = byId<HTMLButtonElement>("btn-git-commit");
  private commitMenuBtnEl = byId<HTMLButtonElement>("btn-git-commit-menu");
  private commitPopoverEl = byId("git-commit-popover");
  private commitMenuCommitBtnEl = byId<HTMLButtonElement>("btn-git-commit-menu-commit");
  private popoverCommitLabelEl = byId("git-popover-commit-label");
  private popoverPushLabelEl = byId("git-popover-push-label");
  private commitPushBtnEl = byId<HTMLButtonElement>("btn-git-commit-push");
  private fileSearchEl = byId<HTMLInputElement>("git-file-search");
  private filesBodyEl = byId("git-files-body");

  private syncStatusChipEl = byId("git-sync-status-chip");
  private repoStateChipEl = byId("git-repo-state-chip");
  private branchesBtnEl = byId<HTMLButtonElement>("btn-git-branches");
  private branchTriggerLabelEl = byId("git-branch-trigger-label");
  private stashBtnEl = byId<HTMLButtonElement>("btn-git-stash");
  private fetchBtnEl = byId<HTMLButtonElement>("btn-git-fetch");
  private pullBtnEl = byId<HTMLButtonElement>("btn-git-pull");
  private pushBtnEl = byId<HTMLButtonElement>("btn-git-push");
  private branchScopeGroupEl = byId("git-branch-scope-group");
  private refreshBtnEl = byId<HTMLButtonElement>("btn-git-refresh");
  private graphMetaEl = byId("git-graph-meta");
  private graphBodyEl = byId("git-graph-body");

  private drawerEl = byId("git-commit-drawer");
  private drawerBackBtnEl = byId<HTMLButtonElement>("btn-git-drawer-back");
  private drawerHashEl = byId("git-drawer-hash");
  private drawerTitleEl = byId("git-drawer-title");
  private drawerMetaEl = byId("git-drawer-meta");
  private drawerActionsEl = byId("git-drawer-actions");
  private drawerCloseBtnEl = byId<HTMLButtonElement>("btn-git-drawer-close");
  private drawerListEl = byId("git-drawer-list");

  private callbacks: GitViewCallbacks;
  private currentProjectId: string | null = null;
  private currentProjectContextKey = "";
  private currentSummary: GitSummary | null = null;
  private currentSnapshot: GitSnapshot | null = null;
  private lastFingerprint: string | null = null;
  private fileFilterQuery = "";
  private stageFilter: GitStageFilter = "all";
  private onlyProjectSubdir = true;
  private selectedCommitHash: string | null = null;
  private selectedCommitNode: GitCommitNode | null = null;
  private drawerMode: "closed" | "commit" | "diff" = "closed";
  private activeDiffTarget: {
    path: string;
    mode: GitDiffMode;
    commitHash?: string | null;
    fromCommit?: GitCommitNode | null;
  } | null = null;
  private collapsedFoldersByProject = new Map<string, Set<string>>();
  private collapsedSectionsByProject = new Map<string, Set<GitSectionKind>>();
  private commitDraftByProject = new Map<string, string>();
  private amendByProject = new Map<string, boolean>();

  private reqSeq = 0;
  private commitFilesReqSeq = 0;
  private diffReqSeq = 0;
  private pollTimerId: number | null = null;
  private isFetching = false;
  private isMutating = false;
  private activeMutationKind: string | null = null;
  private refreshQueued = false;
  private pendingSilentRefresh = true;

  constructor(callbacks: GitViewCallbacks) {
    this.callbacks = callbacks;
    this.bindControls();
    this.bindSplitter();
    this.applySplitRatio(store.uiState.gitSplitRatio);

    store.onSelection(() => {
      this.applySplitRatio(store.uiState.gitSplitRatio);
      this.handleProjectSelectionChanged();
    });
    store.onConfig(() => {
      this.applySplitRatio(store.uiState.gitSplitRatio);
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
      this.applySplitRatio(store.uiState.gitSplitRatio);
      this.renderSubTabChrome();
      this.syncPollingLifecycle();
      this.scheduleRefresh(false);
    });
  }

  private applySplitRatio(ratio: number): number {
    const safe = Number.isFinite(ratio)
      ? Math.min(MAX_GIT_SPLIT_RATIO, Math.max(MIN_GIT_SPLIT_RATIO, ratio))
      : DEFAULT_GIT_SPLIT_RATIO;
    const pct = Number((safe * 100).toFixed(2));
    this.workbenchEl.style.setProperty("--git-left-pct", `${pct}%`);
    this.splitterEl.setAttribute("aria-valuenow", String(Math.round(pct)));
    return safe;
  }

  private bindSplitter(): void {
    let activePointerId: number | null = null;
    let currentRatio = store.uiState.gitSplitRatio;

    const finishDrag = (commit: boolean): void => {
      if (activePointerId === null) return;
      const pid = activePointerId;
      activePointerId = null;
      this.splitterEl.classList.remove("is-dragging");
      document.body.classList.remove("git-resizing");
      try {
        if (this.splitterEl.hasPointerCapture(pid)) {
          this.splitterEl.releasePointerCapture(pid);
        }
      } catch {
        // Ignore if pointer capture already released
      }
      if (commit) {
        store.setGitSplitRatio(currentRatio);
      }
    };

    const updateFromClientX = (clientX: number): void => {
      const rect = this.workbenchEl.getBoundingClientRect();
      if (rect.width <= 0) return;
      const maxLeftPx = Math.max(MIN_LEFT_COL_PX, rect.width - MIN_RIGHT_COL_PX - 1);
      const rawLeftPx = Math.min(maxLeftPx, Math.max(MIN_LEFT_COL_PX, clientX - rect.left));
      currentRatio = this.applySplitRatio(rawLeftPx / rect.width);
    };

    this.splitterEl.addEventListener("pointerdown", (ev) => {
      if (ev.button !== 0) return;
      ev.preventDefault();
      activePointerId = ev.pointerId;
      currentRatio = store.uiState.gitSplitRatio;
      this.splitterEl.classList.add("is-dragging");
      document.body.classList.add("git-resizing");
      try {
        this.splitterEl.setPointerCapture(ev.pointerId);
      } catch {
        // Ignore if capture fails
      }
      updateFromClientX(ev.clientX);
    });

    this.splitterEl.addEventListener("pointermove", (ev) => {
      if (activePointerId === null || ev.pointerId !== activePointerId) return;
      updateFromClientX(ev.clientX);
    });

    this.splitterEl.addEventListener("pointerup", (ev) => {
      if (ev.pointerId !== activePointerId) return;
      updateFromClientX(ev.clientX);
      finishDrag(true);
    });

    this.splitterEl.addEventListener("pointercancel", (ev) => {
      if (ev.pointerId !== activePointerId) return;
      finishDrag(true);
    });

    this.splitterEl.addEventListener("lostpointercapture", () => {
      finishDrag(true);
    });

    this.splitterEl.addEventListener("dblclick", () => {
      const reset = this.applySplitRatio(DEFAULT_GIT_SPLIT_RATIO);
      store.setGitSplitRatio(reset);
    });

    this.splitterEl.addEventListener("keydown", (ev) => {
      const step = ev.shiftKey ? 0.05 : 0.025;
      let next: number | null = null;
      if (ev.key === "ArrowLeft") {
        next = store.uiState.gitSplitRatio - step;
      } else if (ev.key === "ArrowRight") {
        next = store.uiState.gitSplitRatio + step;
      } else if (ev.key === "Home") {
        next = MIN_GIT_SPLIT_RATIO;
      } else if (ev.key === "End") {
        next = MAX_GIT_SPLIT_RATIO;
      } else if (ev.key === "Enter" || ev.key === " ") {
        next = DEFAULT_GIT_SPLIT_RATIO;
      }
      if (next === null) return;
      ev.preventDefault();
      const applied = this.applySplitRatio(next);
      store.setGitSplitRatio(applied);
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
      this.syncCommitControls();
      this.renderHeaderGitPill(this.currentSummary);
      this.renderFilesPane();
    });

    // Inline commit message input (per-project draft persistence + Ctrl+Enter submit)
    this.commitInputEl.addEventListener("input", () => {
      if (this.currentProjectId) {
        this.commitDraftByProject.set(this.currentProjectId, this.commitInputEl.value);
      }
      this.autoSizeCommitInput();
      this.syncCommitControls();
    });
    this.commitInputEl.addEventListener("keydown", (ev) => {
      if ((ev.ctrlKey || ev.metaKey) && ev.key === "Enter") {
        ev.preventDefault();
        this.setCommitPopoverOpen(false);
        void this.triggerCommit(ev.shiftKey);
      }
    });

    // Amend toggle (strictly restricted to local unpushed HEAD commits)
    this.amendCheckEl.addEventListener("change", () => {
      if (!this.currentProjectId) return;
      const checked = this.amendCheckEl.checked;
      this.amendByProject.set(this.currentProjectId, checked);
      this.syncCommitControls();
      if (checked && !this.commitInputEl.value.trim()) {
        const pid = this.currentProjectId;
        void api
          .gitGetHeadCommitMessage(pid)
          .then((msg) => {
            if (pid !== this.currentProjectId || !this.amendCheckEl.checked) return;
            if (!this.commitInputEl.value.trim() && msg) {
              this.commitInputEl.value = msg;
              this.commitDraftByProject.set(pid, msg);
              this.autoSizeCommitInput();
              this.syncCommitControls();
            }
          })
          .catch(() => {});
      }
    });

    this.commitBtnEl.addEventListener("click", () => {
      this.setCommitPopoverOpen(false);
      void this.triggerCommit(false);
    });
    this.commitMenuBtnEl.addEventListener("click", (ev) => {
      ev.stopPropagation();
      if (this.commitMenuBtnEl.disabled) return;
      const isOpen = !this.commitPopoverEl.classList.contains("is-hidden");
      this.setCommitPopoverOpen(!isOpen);
    });
    this.commitMenuCommitBtnEl.addEventListener("click", () => {
      this.setCommitPopoverOpen(false);
      void this.triggerCommit(false);
    });
    this.commitPushBtnEl.addEventListener("click", () => {
      this.setCommitPopoverOpen(false);
      void this.triggerCommit(true);
    });
    document.addEventListener("click", (ev) => {
      if (this.commitPopoverEl.classList.contains("is-hidden")) return;
      const target = ev.target as Node | null;
      if (target && this.splitCommitEl.contains(target)) return;
      this.setCommitPopoverOpen(false);
    });
    document.addEventListener("keydown", (ev) => {
      if (ev.key === "Escape" && !this.commitPopoverEl.classList.contains("is-hidden")) {
        this.setCommitPopoverOpen(false);
        this.commitMenuBtnEl.focus();
      }
    });

    // Right toolbar interactive actions (Branch, Stash, Fetch, Pull, Push)
    this.branchesBtnEl.addEventListener("click", () => {
      this.openBranchModal();
    });
    this.stashBtnEl.addEventListener("click", () => {
      this.openStashModal();
    });
    this.fetchBtnEl.addEventListener("click", () => {
      void this.triggerFetch();
    });
    this.pullBtnEl.addEventListener("click", () => {
      void this.triggerPull();
    });
    this.pushBtnEl.addEventListener("click", () => {
      void this.triggerPush();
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

    // Top stage filter tabs (全部 / 已暂存 / 未暂存 / 冲突)
    this.stageTabsEl.addEventListener("click", (ev) => {
      const target = ev.target as HTMLElement | null;
      const btn = target?.closest<HTMLButtonElement>("[data-stage-filter]");
      if (!btn || btn.disabled) return;
      const raw = btn.dataset.stageFilter as GitStageFilter | undefined;
      if (!raw) return;
      if (this.stageFilter === raw && raw !== "all") {
        this.stageFilter = "all";
      } else {
        this.stageFilter = raw;
      }
      this.renderFilesPane();
    });

    // Event delegation on commit graph rows
    this.graphBodyEl.addEventListener("click", (ev) => {
      void this.handleGraphClick(ev);
    });

    // Commit / Diff drawer controls
    this.drawerCloseBtnEl.addEventListener("click", () => {
      this.closeCommitDrawer();
    });
    this.drawerBackBtnEl.addEventListener("click", () => {
      if (this.activeDiffTarget?.fromCommit) {
        const commit = this.activeDiffTarget.fromCommit;
        void this.openCommitDrawer(commit.hash, commit);
      }
    });
    this.drawerListEl.addEventListener("click", (ev) => {
      void this.handleDrawerClick(ev);
    });
    this.drawerActionsEl.addEventListener("click", (ev) => {
      void this.handleDrawerHeaderActionClick(ev);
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
    if (this.drawerMode === "closed" && this.selectedCommitHash === null) return;
    this.drawerMode = "closed";
    this.selectedCommitHash = null;
    this.selectedCommitNode = null;
    this.activeDiffTarget = null;
    this.drawerEl.classList.add("is-hidden");
    this.drawerBackBtnEl.classList.add("is-hidden");
    this.drawerActionsEl.replaceChildren();
    this.drawerListEl.replaceChildren();
    this.syncSelectedCommitHighlight();
    this.syncActiveDiffFileHighlight();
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
      this.commitInputEl.value = nextId ? (this.commitDraftByProject.get(nextId) ?? "") : "";
      this.amendCheckEl.checked = nextId ? Boolean(this.amendByProject.get(nextId)) : false;
      this.autoSizeCommitInput();
      this.syncCommitControls();
      this.syncGraphToolbarButtons();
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
        if (document.hidden || this.isFetching || this.isMutating) return;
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
      this.refreshBtnEl.classList.add("is-spinning");
    }

    try {
      const snapshot = await api.getProjectGitSnapshot(projectId, allBranches, DEFAULT_MAX_COMMITS);
      if (seq !== this.reqSeq || projectId !== store.uiState.activeProjectId) return;

      this.currentSummary = snapshot.summary;
      this.currentSnapshot = snapshot;
      this.renderHeaderGitPill(snapshot.summary);
      this.syncControlButtons();
      this.syncCommitControls();
      this.syncGraphToolbarButtons();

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
        this.refreshBtnEl.classList.remove("is-spinning");
      }
    }
  }

  private setCommitPopoverOpen(open: boolean): void {
    this.commitPopoverEl.classList.toggle("is-hidden", !open);
    this.commitMenuBtnEl.setAttribute("aria-expanded", String(open));
  }

  private autoSizeCommitInput(): void {
    this.commitInputEl.style.height = "auto";
    const next = Math.min(108, Math.max(46, this.commitInputEl.scrollHeight));
    this.commitInputEl.style.height = `${next}px`;
  }

  /**
   * Only local unpushed HEAD commits (ahead > 0 or branch with no upstream yet) may be
   * soft-undone or amended. Already-pushed commits are strictly immutable.
   */
  private canMutateHeadCommit(summary: GitSummary | null): boolean {
    if (!summary || summary.availability !== "ok") return false;
    if (!summary.headOid || summary.detached) return false;
    return !summary.upstream || summary.ahead > 0;
  }

  private syncCommitControls(): void {
    const s = this.currentSnapshot?.summary ?? this.currentSummary;
    if (!s || s.availability !== "ok") {
      this.setCommitPopoverOpen(false);
      this.commitBoxEl.classList.add("is-hidden");
      return;
    }

    const canAmend = this.canMutateHeadCommit(s);
    if (!canAmend && this.amendCheckEl.checked) {
      this.amendCheckEl.checked = false;
      if (this.currentProjectId) {
        this.amendByProject.set(this.currentProjectId, false);
      }
    }
    this.amendWrapEl.classList.toggle("is-hidden", !canAmend);
    this.amendCheckEl.disabled = this.isMutating || !canAmend;

    const scopedChanged = this.onlyProjectSubdir ? s.changedCount : s.repoChangedCount;
    const hasChanges = scopedChanged > 0 || s.repoStagedCount > 0;
    const showBox = hasChanges || canAmend;
    this.commitBoxEl.classList.toggle("is-hidden", !showBox);

    const amend = canAmend && this.amendCheckEl.checked;
    const hasStaged = s.repoStagedCount > 0;
    const canSubmit = !this.isMutating && (amend || hasStaged || scopedChanged > 0);
    const canPush = Boolean(s.headOid || hasStaged || scopedChanged > 0) && !s.detached;

    this.commitInputEl.disabled = this.isMutating;
    this.commitBtnEl.disabled = !canSubmit;
    this.commitMenuBtnEl.disabled = !canSubmit;
    this.commitMenuCommitBtnEl.disabled = !canSubmit;
    this.commitPushBtnEl.disabled = !canSubmit || !canPush;
    if (!canSubmit) {
      this.setCommitPopoverOpen(false);
    }

    if (this.isMutating && this.activeMutationKind === "commit") {
      this.commitBtnEl.textContent = "提交中...";
      this.popoverCommitLabelEl.textContent = "提交";
      this.popoverPushLabelEl.textContent = "提交并推送";
      this.commitHintEl.textContent = "正在提交...";
      this.commitHintEl.dataset.hintState = "muted";
    } else if (this.isMutating && this.activeMutationKind === "commit-push") {
      this.commitBtnEl.textContent = "推送中...";
      this.popoverCommitLabelEl.textContent = "提交";
      this.popoverPushLabelEl.textContent = "提交并推送";
      this.commitHintEl.textContent = "提交并推送中...";
      this.commitHintEl.dataset.hintState = "muted";
    } else if (amend) {
      this.commitBtnEl.textContent = "更新提交";
      this.commitBtnEl.title = "使用当前暂存内容与提交说明更新最近一次本地未推送提交 (Amend)";
      this.popoverCommitLabelEl.textContent = "更新上次提交";
      this.popoverPushLabelEl.textContent = "更新并推送";
      this.commitHintEl.textContent = hasStaged ? `Amend · ${s.repoStagedCount} 项已暂存` : "Amend 上次提交";
      this.commitHintEl.dataset.hintState = "amend";
    } else if (hasStaged) {
      this.commitBtnEl.textContent = "提交";
      this.commitBtnEl.title = `提交已暂存的 ${s.repoStagedCount} 个文件 (${IS_MACOS ? "⌘Enter" : "Ctrl+Enter"})`;
      this.popoverCommitLabelEl.textContent = `提交已暂存 (${s.repoStagedCount})`;
      this.popoverPushLabelEl.textContent = "提交并推送";
      this.commitHintEl.textContent = `${s.repoStagedCount} 个已暂存`;
      this.commitHintEl.dataset.hintState = "staged";
    } else if (scopedChanged > 0) {
      this.commitBtnEl.textContent = "提交";
      this.commitBtnEl.title = `暂存区为空，点击将自动暂存当前范围全部改动并提交 (${IS_MACOS ? "⌘Enter" : "Ctrl+Enter"})`;
      this.popoverCommitLabelEl.textContent = "暂存全部并提交";
      this.popoverPushLabelEl.textContent = "暂存提交并推送";
      this.commitHintEl.textContent = `自动暂存 ${scopedChanged} 项`;
      this.commitHintEl.dataset.hintState = "unstaged";
    } else {
      this.commitBtnEl.textContent = "提交";
      this.popoverCommitLabelEl.textContent = "提交";
      this.popoverPushLabelEl.textContent = "提交并推送";
      this.commitHintEl.textContent = "";
      delete this.commitHintEl.dataset.hintState;
    }
  }

  private syncGraphToolbarButtons(): void {
    const s = this.currentSnapshot?.summary ?? this.currentSummary;
    const ok = Boolean(s && s.availability === "ok");

    this.branchesBtnEl.disabled = !ok || this.isMutating;
    this.stashBtnEl.disabled = !ok || this.isMutating;
    this.fetchBtnEl.disabled = !ok || this.isMutating;

    if (!s || s.availability !== "ok") {
      this.branchTriggerLabelEl.textContent = "分支";
      this.pullBtnEl.disabled = true;
      this.pushBtnEl.disabled = true;
      return;
    }

    const branchName = this.formatBranchDisplay(s);
    this.branchTriggerLabelEl.textContent = branchName;
    this.branchesBtnEl.title = `当前分支: ${branchName}（点击切换或新建分支）`;

    this.stashBtnEl.textContent = s.stashCount > 0 ? `储藏 ${s.stashCount}` : "储藏";
    this.stashBtnEl.classList.toggle("is-highlight", s.stashCount > 0);

    const canPull = Boolean(s.upstream) && !s.detached && !this.isMutating;
    this.pullBtnEl.disabled = !canPull;
    this.pullBtnEl.textContent =
      this.isMutating && this.activeMutationKind === "pull"
        ? "拉取中..."
        : s.behind > 0
          ? `↓${s.behind} 拉取`
          : "↓ 拉取";
    this.pullBtnEl.classList.toggle("is-highlight", s.behind > 0);
    this.pullBtnEl.title = s.upstream
      ? `从 ${s.upstream} 快进拉取更新 (git pull --ff-only)`
      : "当前分支未关联上游远端分支";

    const canPush = Boolean(s.headOid) && !s.detached && !this.isMutating;
    const isPublish = !s.upstream && Boolean(s.headOid) && !s.detached;
    this.pushBtnEl.disabled = !canPush;
    this.pushBtnEl.textContent =
      this.isMutating && this.activeMutationKind === "push"
        ? "推送中..."
        : s.ahead > 0
          ? `↑${s.ahead} 推送`
          : isPublish
            ? "↑ 发布"
            : "↑ 推送";
    this.pushBtnEl.classList.toggle("is-highlight", s.ahead > 0 || isPublish);
    this.pushBtnEl.title = s.upstream
      ? s.ahead > 0
        ? `推送 ${s.ahead} 个本地提交到 ${s.upstream}`
        : `推送当前分支到 ${s.upstream}`
      : "当前分支尚未推送，点击将自动执行 git push -u 发布到远端";

    this.fetchBtnEl.textContent =
      this.isMutating && this.activeMutationKind === "fetch" ? "Fetch..." : "Fetch";
  }

  private async runGitMutation<T>(
    kind: string,
    errorTitle: string,
    fn: () => Promise<T>
  ): Promise<T | null> {
    if (this.isMutating) return null;
    this.isMutating = true;
    this.activeMutationKind = kind;
    this.syncCommitControls();
    this.syncGraphToolbarButtons();
    try {
      const res = await fn();
      await this.loadFullSnapshot(true);
      this.callbacks.onGitMutated?.();
      this.refreshActiveDiffAfterMutation();
      return res;
    } catch (err) {
      showToast({ kind: "error", title: errorTitle, message: String(err) });
      return null;
    } finally {
      this.isMutating = false;
      this.activeMutationKind = null;
      this.syncCommitControls();
      this.syncGraphToolbarButtons();
    }
  }

  private refreshActiveDiffAfterMutation(): void {
    if (this.drawerMode !== "diff" || !this.activeDiffTarget) return;
    const target = this.activeDiffTarget;
    if (target.mode === "commit") return;
    const file = this.currentSnapshot?.files.find((f) => f.path === target.path);
    if (!file) {
      this.closeCommitDrawer();
      return;
    }
    const stillValid =
      (target.mode === "staged" && file.staged) ||
      (target.mode === "untracked" && file.kind === "untracked") ||
      (target.mode === "unstaged" && file.unstaged && file.kind !== "untracked");
    if (stillValid) {
      void this.openDiffDrawer(target.path, target.mode);
    } else if (file.staged) {
      void this.openDiffDrawer(target.path, "staged");
    } else if (file.kind === "untracked") {
      void this.openDiffDrawer(target.path, "untracked");
    } else if (file.unstaged) {
      void this.openDiffDrawer(target.path, "unstaged");
    } else {
      this.closeCommitDrawer();
    }
  }

  private async triggerCommit(andPush: boolean): Promise<void> {
    const projectId = store.uiState.activeProjectId;
    const s = this.currentSnapshot?.summary ?? this.currentSummary;
    if (!projectId || !s || s.availability !== "ok" || this.isMutating) return;

    const msg = this.commitInputEl.value.trim();
    if (!msg) {
      this.commitInputEl.focus();
      showToast({ kind: "warn", title: "请先输入提交说明", message: "" }, 1800);
      return;
    }

    const amend = this.canMutateHeadCommit(s) && this.amendCheckEl.checked;
    const stageAllIfEmpty = !amend && s.repoStagedCount === 0;
    const kind = andPush ? "commit-push" : "commit";

    this.isMutating = true;
    this.activeMutationKind = kind;
    this.syncCommitControls();
    this.syncGraphToolbarButtons();

    try {
      const commitRes = await api.gitCommit(
        projectId,
        msg,
        amend,
        stageAllIfEmpty,
        this.onlyProjectSubdir
      );
      this.commitInputEl.value = "";
      this.commitDraftByProject.set(projectId, "");
      this.amendCheckEl.checked = false;
      this.amendByProject.set(projectId, false);
      this.autoSizeCommitInput();

      if (andPush) {
        await this.loadFullSnapshot(true);
        try {
          const pushRes = await api.gitPush(projectId);
          await this.loadFullSnapshot(true);
          this.callbacks.onGitMutated?.();
          this.refreshActiveDiffAfterMutation();
          showToast(
            {
              kind: "success",
              title: `${commitRes.summary}并已推送`,
              message: `${commitRes.commitHash ? `${commitRes.commitHash} · ` : ""}${pushRes.summary}`,
            },
            2600
          );
        } catch (pushErr) {
          this.callbacks.onGitMutated?.();
          showToast({
            kind: "warn",
            title: "已提交到本地，但推送失败",
            message: String(pushErr),
          });
        }
      } else {
        await this.loadFullSnapshot(true);
        this.callbacks.onGitMutated?.();
        this.refreshActiveDiffAfterMutation();
        showToast(
          {
            kind: "success",
            title: commitRes.summary,
            message: [commitRes.commitHash, commitRes.detail].filter(Boolean).join(" · "),
          },
          2400
        );
      }
    } catch (err) {
      showToast({ kind: "error", title: "提交失败", message: String(err) });
    } finally {
      this.isMutating = false;
      this.activeMutationKind = null;
      this.syncCommitControls();
      this.syncGraphToolbarButtons();
    }
  }

  private async triggerPush(): Promise<void> {
    const projectId = store.uiState.activeProjectId;
    if (!projectId) return;
    const res = await this.runGitMutation("push", "推送失败", () => api.gitPush(projectId));
    if (res) {
      showToast({ kind: "success", title: res.summary, message: res.detail ?? "" }, 2400);
    }
  }

  private async triggerPull(): Promise<void> {
    const projectId = store.uiState.activeProjectId;
    if (!projectId) return;
    const res = await this.runGitMutation("pull", "拉取失败", () => api.gitPull(projectId));
    if (res) {
      showToast({ kind: "success", title: res.summary, message: res.detail ?? "" }, 2400);
    }
  }

  private async triggerFetch(): Promise<void> {
    const projectId = store.uiState.activeProjectId;
    if (!projectId) return;
    const res = await this.runGitMutation("fetch", "Fetch 失败", () => api.gitFetch(projectId));
    if (res) {
      showToast({ kind: "success", title: res.summary, message: "" }, 2000);
    }
  }

  private async triggerUndoLastCommit(): Promise<void> {
    const projectId = store.uiState.activeProjectId;
    const s = this.currentSnapshot?.summary ?? this.currentSummary;
    if (!projectId || !this.canMutateHeadCommit(s)) return;
    const res = await this.runGitMutation("undo-commit", "撤销本地提交失败", () =>
      api.gitUndoLastCommit(projectId)
    );
    if (res) {
      if (res.restoredMessage) {
        this.commitInputEl.value = res.restoredMessage;
        this.commitDraftByProject.set(projectId, res.restoredMessage);
      }
      this.amendCheckEl.checked = false;
      this.amendByProject.set(projectId, false);
      this.autoSizeCommitInput();
      this.syncCommitControls();
      this.commitInputEl.focus();
      showToast(
        {
          kind: "success",
          title: `已撤销本地提交 ${res.undoneHash}`,
          message: "代码改动已完整保留在「已暂存」区，原提交说明已回填",
        },
        3000
      );
    }
  }

  private openBranchModal(): void {
    const projectId = store.uiState.activeProjectId;
    const s = this.currentSnapshot?.summary ?? this.currentSummary;
    if (!projectId || !s || s.availability !== "ok") return;
    this.callbacks.modals.openGitBranchModal({
      projectId,
      currentBranch: this.formatBranchDisplay(s),
      hasDirtyWorktree: s.repoChangedCount > 0,
      onOpenStash: () => this.openStashModal(),
      onMutated: async () => {
        this.closeCommitDrawer();
        await this.loadFullSnapshot(true);
        this.callbacks.onGitMutated?.();
      },
    });
  }

  private openStashModal(): void {
    const projectId = store.uiState.activeProjectId;
    const s = this.currentSnapshot?.summary ?? this.currentSummary;
    if (!projectId || !s || s.availability !== "ok") return;
    this.callbacks.modals.openGitStashModal({
      projectId,
      hasDirtyWorktree: s.repoChangedCount > 0,
      onMutated: async () => {
        await this.loadFullSnapshot(true);
        this.callbacks.onGitMutated?.();
      },
    });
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
        el.textContent = `↑${summary.ahead} · ↓${summary.behind}`;
        el.dataset.syncState = "diverged";
        el.title = `本地分支领先 ${summary.upstream} ${summary.ahead} 个提交，同时落后 ${summary.behind} 个提交`;
      } else if (summary.ahead > 0) {
        el.textContent = `↑${summary.ahead} 待推送`;
        el.dataset.syncState = "ahead";
        el.title = `本地已 git commit ${summary.ahead} 个提交，尚未 git push 到 ${summary.upstream}`;
      } else if (summary.behind > 0) {
        el.textContent = `↓${summary.behind} 待拉取`;
        el.dataset.syncState = "behind";
        el.title = `${summary.upstream} 领先本地 ${summary.behind} 个提交，可执行 git pull 同步`;
      } else {
        el.textContent = `✓ 已同步 ${summary.upstream}`;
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
      if ((q === "未跟踪" || q === "untracked" || q === "?") && f.kind === "untracked") {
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

  private buildStageFilterTab(
    filter: GitStageFilter,
    label: string,
    count: number
  ): HTMLButtonElement {
    const active = this.stageFilter === filter;
    const isDisabled = filter !== "all" && count === 0 && !active;
    const btn = createEl("button", {
      className: `git-stage-tab${active ? " is-active" : ""}${count > 0 ? " has-count" : ""}`,
      attrs: {
        type: "button",
        role: "tab",
        "data-stage-filter": filter,
        "aria-selected": String(active),
        title:
          filter === "all"
            ? `显示全部 ${count} 个改动文件`
            : count > 0
              ? active
                ? `当前仅看「${label}」，再次点击恢复全部`
                : `仅筛选「${label}」文件 (${count})`
              : `当前无${label}文件`,
      },
    });
    if (isDisabled) {
      btn.disabled = true;
    }
    btn.appendChild(createEl("span", { className: "git-stage-tab-label", text: label }));
    btn.appendChild(createEl("span", { className: "git-stage-tab-count", text: String(count) }));
    return btn;
  }

  private renderFilesPane(): void {
    const snap = this.currentSnapshot;
    if (!snap || snap.summary.availability !== "ok") return;

    const prevScrollTop = this.filesBodyEl.scrollTop;
    const scoped = this.getScopedFiles();
    const stripPrefix = this.getActiveStripPrefix();

    // Stage breakdown across scoped files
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
    const unstagedTotal = unstagedCount + untrackedCount;

    // Automatically reset stage filter if the filtered bucket became empty after git add/commit
    if (
      (this.stageFilter === "staged" && stagedCount === 0) ||
      (this.stageFilter === "unstaged" && unstagedTotal === 0) ||
      (this.stageFilter === "conflicted" && conflictedCount === 0)
    ) {
      this.stageFilter = "all";
    }

    const filtered = this.getFilteredFiles();
    const sections = buildFileSections(filtered, this.stageFilter);

    const tabsFrag = document.createDocumentFragment();
    tabsFrag.appendChild(this.buildStageFilterTab("all", "全部", scoped.length));
    if (conflictedCount > 0) {
      tabsFrag.appendChild(this.buildStageFilterTab("conflicted", "冲突", conflictedCount));
    }
    tabsFrag.appendChild(this.buildStageFilterTab("staged", "已暂存", stagedCount));
    tabsFrag.appendChild(this.buildStageFilterTab("unstaged", "未暂存", unstagedTotal));
    this.stageTabsEl.replaceChildren(tabsFrag);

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
            stripPrefix,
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

    if (snap.filesTruncated) {
      frag.appendChild(
        createEl("div", {
          className: "git-truncated-note",
          text: "改动文件过多，列表已截断至前 2000 项",
        })
      );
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
        createEl("button", {
          className: "git-clean-pill is-ahead is-clickable",
          text: `↑${s.ahead} 立即推送`,
          attrs: {
            type: "button",
            "data-git-action": "quick-push",
            title: `点击将 ${s.ahead} 个本地提交推送至 ${s.upstream ?? "远端"}`,
          },
        })
      );
      if (s.behind > 0) {
        chips.appendChild(
          createEl("button", {
            className: "git-clean-pill is-behind is-clickable",
            text: `↓${s.behind} 立即拉取`,
            attrs: {
              type: "button",
              "data-git-action": "quick-pull",
              title: "点击快进拉取远端新提交",
            },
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
      const chips = createEl("div", { className: "git-clean-chips" });
      chips.appendChild(
        createEl("button", {
          className: "git-clean-pill is-behind is-clickable",
          text: `↓${s.behind} 立即拉取`,
          attrs: {
            type: "button",
            "data-git-action": "quick-pull",
            title: "点击快进拉取远端新提交",
          },
        })
      );
      cleanBox.appendChild(chips);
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
    const header = createEl("div", {
      className: `git-section-header${isCollapsed ? " is-collapsed" : ""}`,
    });

    const toggleBtn = createEl("button", {
      className: "git-section-toggle",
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
    toggleBtn.appendChild(caret);

    toggleBtn.appendChild(
      createEl("span", {
        className: "git-section-dot",
        attrs: { "aria-hidden": "true" },
      })
    );

    toggleBtn.appendChild(
      createEl("span", {
        className: "git-section-title",
        text: section.title,
      })
    );

    toggleBtn.appendChild(
      createEl("span", {
        className: "git-section-count",
        text: String(section.files.length),
      })
    );

    header.appendChild(toggleBtn);

    if (section.kind === "unstaged") {
      header.appendChild(
        createEl("button", {
          className: "git-section-action-btn is-stage",
          text: "+ 全部",
          attrs: {
            type: "button",
            "data-git-action": "stage-all",
            title: this.onlyProjectSubdir
              ? "暂存当前项目范围全部改动 (git add)"
              : "暂存整个仓库全部改动 (git add -A)",
          },
        })
      );
    } else if (section.kind === "staged") {
      header.appendChild(
        createEl("button", {
          className: "git-section-action-btn is-unstage",
          text: "− 全部",
          attrs: {
            type: "button",
            "data-git-action": "unstage-all",
            title: this.onlyProjectSubdir
              ? "撤销当前项目范围全部暂存"
              : "撤销整个仓库全部暂存",
          },
        })
      );
    }

    return header;
  }

  private appendTreeNodes(
    parent: DocumentFragment,
    nodes: GitTreeNode[],
    sectionKind: GitSectionKind,
    keyPrefix: string,
    stripPrefix: string,
    depth: number,
    collapsed: Set<string>,
    forceExpand: boolean
  ): void {
    for (const node of nodes) {
      if (node.type === "folder") {
        const scopedKey = `${keyPrefix}${node.key}`;
        const repoFolderPath = stripPrefix ? `${stripPrefix}${node.key}` : node.key;
        const isCollapsed = !forceExpand && collapsed.has(scopedKey);
        parent.appendChild(
          this.buildFolderRowEl(node, sectionKind, scopedKey, repoFolderPath, depth, isCollapsed)
        );
        if (!isCollapsed) {
          this.appendTreeNodes(
            parent,
            node.children,
            sectionKind,
            keyPrefix,
            stripPrefix,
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
    sectionKind: GitSectionKind,
    scopedFolderKey: string,
    repoFolderPath: string,
    depth: number,
    isCollapsed: boolean
  ): HTMLElement {
    const row = createEl("div", {
      className: `git-tree-row git-folder-row${isCollapsed ? " is-collapsed" : ""}`,
      attrs: {
        role: "treeitem",
        tabindex: "0",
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

    if (sectionKind === "unstaged" || sectionKind === "staged") {
      const folderActions = createEl("div", { className: "git-folder-actions" });
      folderActions.appendChild(
        createEl("button", {
          className: `git-mini-btn git-mini-op ${sectionKind === "unstaged" ? "is-stage" : "is-unstage"}`,
          text: sectionKind === "unstaged" ? "+" : "−",
          attrs: {
            type: "button",
            "data-git-action": sectionKind === "unstaged" ? "stage-path" : "unstage-path",
            "data-repo-path": repoFolderPath,
            title:
              sectionKind === "unstaged"
                ? `暂存目录 ${folder.key} 下的全部改动`
                : `撤销目录 ${folder.key} 下的全部暂存`,
          },
        })
      );
      row.appendChild(folderActions);
    }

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
    const diffMode: GitDiffMode =
      sectionKind === "staged"
        ? "staged"
        : file.kind === "untracked"
          ? "untracked"
          : "unstaged";
    const isDiffActive =
      this.drawerMode === "diff" &&
      this.activeDiffTarget?.path === file.path &&
      this.activeDiffTarget?.mode === diffMode;

    const row = createEl("div", {
      className: `git-tree-row git-file-row${isDiffActive ? " is-diff-active" : ""}`,
      attrs: {
        role: "treeitem",
        "data-kind": file.kind,
        "data-stage": stageAttr,
        "data-diff-mode": diffMode,
        "data-repo-path": file.path,
        "data-git-action": "preview-diff",
        style: `--tree-depth: ${depth}`,
        title: `${file.path}\n${fileStatusTooltip(file)}\n点击预览文件 Diff`,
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
    if (sectionKind === "staged") {
      actions.appendChild(
        createEl("button", {
          className: "git-mini-btn git-mini-op is-unstage",
          text: "−",
          attrs: {
            type: "button",
            title: "撤销暂存 (unstage)",
            "data-git-action": "unstage-path",
            "data-repo-path": file.path,
          },
        })
      );
    } else {
      actions.appendChild(
        createEl("button", {
          className: "git-mini-btn git-mini-op is-stage",
          text: "+",
          attrs: {
            type: "button",
            title: sectionKind === "conflicted" ? "标记已解决并暂存 (git add)" : "暂存该文件 (git add)",
            "data-git-action": "stage-path",
            "data-repo-path": file.path,
          },
        })
      );
      if (sectionKind === "unstaged") {
        actions.appendChild(
          createEl("button", {
            className: "git-mini-btn git-mini-op is-discard",
            text: "↺",
            attrs: {
              type: "button",
              title:
                file.kind === "untracked"
                  ? "删除该未跟踪文件（需确认）"
                  : "丢弃工作区未暂存改动（需确认）",
              "data-git-action": "discard-path",
              "data-file-kind": file.kind,
              "data-repo-path": file.path,
            },
          })
        );
      }
    }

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

    // Scheme B solid/hollow micro-dot + Scheme A bare single-letter status code (zero boxes!)
    const isSolidDot = sectionKind === "staged" || sectionKind === "conflicted";
    const signal = createEl("span", {
      className: "git-file-signal",
      attrs: {
        "data-kind": file.kind,
        "data-stage": stageAttr,
        title: fileStatusTooltip(file),
      },
    });
    signal.appendChild(
      createEl("span", {
        className: `git-status-dot ${isSolidDot ? "is-solid" : "is-hollow"}`,
        attrs: {
          "data-kind": file.kind,
          "data-stage": stageAttr,
          "aria-hidden": "true",
        },
      })
    );
    signal.appendChild(
      createEl("span", {
        className: "git-status-code",
        text: fileBadgeCode(file),
        attrs: {
          "data-kind": file.kind,
          "data-stage": stageAttr,
        },
      })
    );
    right.appendChild(signal);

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

    const scopeLabel = store.uiState.gitAllBranches
      ? "全部分支"
      : this.formatBranchDisplay(snapshot.summary);
    this.graphMetaEl.textContent = `${scopeLabel} · ${snapshot.commits.length} 条记录`;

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

    // Single crisp 1.5px Morandi SVG layer for all branch swimlanes & commit nodes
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
        "stroke-width": edge.dashed ? 1.35 : 1.5,
        "stroke-linecap": "round",
        "stroke-opacity": edge.dashed ? 0.62 : 0.84,
      };
      if (edge.dashed) {
        pathAttrs["stroke-dasharray"] = "2.5 2.5";
      }
      svg.appendChild(createSvgEl("path", pathAttrs));
    }

    for (const row of layout.rows) {
      if (row.virtualKind === "worktree") {
        const allStaged = row.stagedCount > 0 && row.unstagedCount === 0;
        svg.appendChild(
          createSvgEl("circle", {
            cx: row.cx,
            cy: row.cy,
            r: 4.2,
            fill: allStaged ? row.color : "var(--bg-canvas)",
            stroke: row.color,
            "stroke-width": 1.5,
            ...(allStaged ? {} : { "stroke-dasharray": "2.2 1.6" }),
          })
        );
      } else if (row.isHead) {
        svg.appendChild(
          createSvgEl("circle", {
            cx: row.cx,
            cy: row.cy,
            r: 6.4,
            fill: row.isUnpushed ? "var(--git-untracked)" : row.color,
            "fill-opacity": 0.2,
          })
        );
        svg.appendChild(
          createSvgEl("circle", {
            cx: row.cx,
            cy: row.cy,
            r: 3.8,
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
              r: 5.8,
              fill: "var(--git-untracked)",
              "fill-opacity": 0.16,
            })
          );
        }
        svg.appendChild(
          createSvgEl("circle", {
            cx: row.cx,
            cy: row.cy,
            r: 3.7,
            fill: "var(--bg-canvas)",
            stroke: row.color,
            "stroke-width": 1.8,
          })
        );
      } else {
        if (row.isUnpushed) {
          svg.appendChild(
            createSvgEl("circle", {
              cx: row.cx,
              cy: row.cy,
              r: 5.4,
              fill: "var(--git-untracked)",
              "fill-opacity": 0.16,
            })
          );
        }
        svg.appendChild(
          createSvgEl("circle", {
            cx: row.cx,
            cy: row.cy,
            r: 3.2,
            fill: row.color,
            stroke: "var(--bg-canvas)",
            "stroke-width": 1.2,
          })
        );
      }
    }

    const rowsHost = createEl("div", { className: "git-commit-rows" });
    const rowsFrag = document.createDocumentFragment();

    for (const row of layout.rows) {
      if (row.virtualKind === "worktree") {
        const defaultAction = row.stagedCount > 0 && row.unstagedCount === 0 ? "focus-staged" : "focus-unstaged";
        const el = createEl("div", {
          className: "git-commit-row is-worktree",
          attrs: {
            "data-graph-action": defaultAction,
            title: "点击跳转到左侧对应工作区文件分组",
          },
        });
        const content = createEl("div", { className: "git-commit-content" });
        content.appendChild(
          createEl("span", {
            className: "git-ref-badge",
            text: "工作区",
            attrs: { "data-ref-kind": "worktree" },
          })
        );
        content.appendChild(
          createEl("span", {
            className: "git-commit-subject is-worktree-label",
            text: "当前未提交改动",
          })
        );
        el.appendChild(content);

        const chips = createEl("div", { className: "git-wt-chips" });
        if (row.stagedCount > 0) {
          const btn = createEl("button", {
            className: "git-wt-chip is-staged",
            attrs: {
              type: "button",
              "data-graph-action": "focus-staged",
              title: "点击聚焦左侧「已暂存」分组",
            },
          });
          btn.appendChild(
            createEl("span", {
              className: "git-status-dot is-solid",
              attrs: { "data-stage": "staged", "aria-hidden": "true" },
            })
          );
          btn.appendChild(createEl("span", { text: `${row.stagedCount} 已暂存` }));
          chips.appendChild(btn);
        }
        if (row.unstagedCount > 0) {
          const btn = createEl("button", {
            className: "git-wt-chip is-unstaged",
            attrs: {
              type: "button",
              "data-graph-action": "focus-unstaged",
              title: "点击聚焦左侧「未暂存」分组",
            },
          });
          btn.appendChild(
            createEl("span", {
              className: "git-status-dot is-hollow",
              attrs: { "data-stage": "unstaged", "aria-hidden": "true" },
            })
          );
          btn.appendChild(createEl("span", { text: `${row.unstagedCount} 未暂存` }));
          chips.appendChild(btn);
        }
        el.appendChild(chips);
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
      if (row.isHead && this.canMutateHeadCommit(snapshot.summary)) {
        meta.appendChild(
          createEl("button", {
            className: "git-undo-commit-btn",
            text: "↶ 撤销",
            attrs: {
              type: "button",
              "data-graph-action": "undo-last-commit",
              title: "软撤销本次本地提交（改动完整保留在已暂存区，原提交说明自动回填；仅限未推送提交）",
            },
          })
        );
      }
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

    if (action === "stage-all") {
      ev.stopPropagation();
      if (!projectId) return;
      const res = await this.runGitMutation("stage", "暂存全部失败", () =>
        api.gitStageFiles(projectId, [], true, this.onlyProjectSubdir)
      );
      if (res) {
        showToast({ kind: "success", title: res.summary, message: "" }, 1800);
      }
      return;
    }

    if (action === "unstage-all") {
      ev.stopPropagation();
      if (!projectId) return;
      const res = await this.runGitMutation("unstage", "撤销全部暂存失败", () =>
        api.gitUnstageFiles(projectId, [], true, this.onlyProjectSubdir)
      );
      if (res) {
        showToast({ kind: "info", title: res.summary, message: "" }, 1800);
      }
      return;
    }

    if (action === "quick-push") {
      ev.stopPropagation();
      await this.triggerPush();
      return;
    }

    if (action === "quick-pull") {
      ev.stopPropagation();
      await this.triggerPull();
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

    if (action === "stage-path") {
      ev.stopPropagation();
      const res = await this.runGitMutation("stage", "暂存失败", () =>
        api.gitStageFiles(projectId, [repoPath], false, this.onlyProjectSubdir)
      );
      if (res) {
        showToast({ kind: "success", title: "已暂存 (git add)", message: repoPath }, 1600);
      }
      return;
    }

    if (action === "unstage-path") {
      ev.stopPropagation();
      const res = await this.runGitMutation("unstage", "撤销暂存失败", () =>
        api.gitUnstageFiles(projectId, [repoPath], false, this.onlyProjectSubdir)
      );
      if (res) {
        showToast({ kind: "info", title: "已撤销暂存", message: repoPath }, 1600);
      }
      return;
    }

    if (action === "discard-path") {
      ev.stopPropagation();
      const fileKind = actionEl.dataset.fileKind;
      const isUntracked = fileKind === "untracked";
      this.callbacks.modals.openConfirmModal({
        title: isUntracked ? "删除未跟踪文件" : "丢弃未暂存改动",
        description: isUntracked
          ? "确定要永久删除该未跟踪文件吗？此操作无法撤销。"
          : "确定要丢弃该文件在工作区的未暂存修改并还原吗？此操作无法撤销。",
        noticeTitle: isUntracked ? "将从磁盘删除以下新文件：" : "将丢弃以下文件的未暂存修改：",
        noticeBody: repoPath,
        confirmLabel: isUntracked ? "确认删除文件" : "确认丢弃改动",
        busyLabel: "正在处理...",
        danger: true,
        onConfirm: async () => {
          const res = await api.gitDiscardFiles(projectId, [repoPath]);
          await this.loadFullSnapshot(true);
          this.callbacks.onGitMutated?.();
          this.refreshActiveDiffAfterMutation();
          showToast({ kind: "info", title: res.summary, message: repoPath }, 2200);
        },
      });
      return;
    }

    if (action === "preview-diff") {
      const mode = (actionEl.dataset.diffMode as GitDiffMode | undefined) ?? "unstaged";
      if (
        this.drawerMode === "diff" &&
        this.activeDiffTarget?.path === repoPath &&
        this.activeDiffTarget?.mode === mode
      ) {
        this.closeCommitDrawer();
        return;
      }
      await this.openDiffDrawer(repoPath, mode);
      return;
    }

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

    if (action === "undo-last-commit") {
      ev.stopPropagation();
      await this.triggerUndoLastCommit();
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
      if (this.drawerMode === "commit" && this.selectedCommitHash === hash) {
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

    this.drawerMode = "commit";
    this.selectedCommitHash = hash;
    this.selectedCommitNode = commit;
    this.activeDiffTarget = null;
    this.syncSelectedCommitHighlight();
    this.syncActiveDiffFileHighlight();

    this.drawerBackBtnEl.classList.add("is-hidden");
    this.drawerActionsEl.replaceChildren();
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
      if (
        seq !== this.commitFilesReqSeq ||
        this.drawerMode !== "commit" ||
        this.selectedCommitHash !== hash
      ) {
        return;
      }
      this.renderCommitDrawerFiles(res);
    } catch (err) {
      if (
        seq !== this.commitFilesReqSeq ||
        this.drawerMode !== "commit" ||
        this.selectedCommitHash !== hash
      ) {
        return;
      }
      this.drawerMetaEl.textContent = "读取失败";
      this.drawerListEl.replaceChildren(
        createEl("div", { className: "git-drawer-loading", text: String(err) })
      );
    }
  }

  private renderCommitDrawerFiles(res: GitCommitFilesResult): void {
    this.drawerMetaEl.textContent = res.truncated
      ? `共 ${res.totalCount} 个文件（仅展示前 ${res.files.length} 个）`
      : `改动 ${res.totalCount} 个文件 · 点击文件查看 Diff`;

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
        className: "git-drawer-item is-clickable",
        attrs: {
          "data-kind": kind,
          "data-drawer-action": "preview-commit-diff",
          "data-repo-path": f.path,
          "data-commit-hash": res.commitHash,
          title: `${f.origPath ? `${f.origPath} → ${f.path}` : f.path}\n点击预览本次提交 Diff`,
        },
      });

      const left = createEl("div", { className: "git-drawer-item-path" });
      left.appendChild(
        createEl("span", {
          className: "git-status-code",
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

  private async openDiffDrawer(
    repoPath: string,
    mode: GitDiffMode,
    commitHash?: string | null,
    fromCommit?: GitCommitNode | null
  ): Promise<void> {
    const projectId = store.uiState.activeProjectId;
    if (!projectId) return;

    this.drawerMode = "diff";
    this.activeDiffTarget = { path: repoPath, mode, commitHash: commitHash ?? null, fromCommit };
    if (mode !== "commit") {
      this.selectedCommitHash = null;
      this.selectedCommitNode = null;
    }
    this.syncSelectedCommitHighlight();
    this.syncActiveDiffFileHighlight();

    this.drawerBackBtnEl.classList.toggle("is-hidden", !fromCommit);
    const modeLabel =
      mode === "staged"
        ? "已暂存 Diff"
        : mode === "untracked"
          ? "新文件预览"
          : mode === "commit"
            ? `${(commitHash ?? "").slice(0, 7)} Diff`
            : "工作区 Diff";

    this.drawerHashEl.textContent = modeLabel;
    this.drawerTitleEl.textContent = repoPath;
    this.drawerMetaEl.textContent = "加载 Diff...";
    this.renderDiffDrawerHeaderActions(repoPath, mode);
    this.drawerListEl.replaceChildren(
      createEl("div", { className: "git-drawer-loading", text: "正在读取文件差异..." })
    );
    this.drawerEl.classList.remove("is-hidden");

    const seq = ++this.diffReqSeq;
    try {
      const res = await api.getGitFileDiff(projectId, repoPath, mode, commitHash ?? null);
      if (
        seq !== this.diffReqSeq ||
        this.drawerMode !== "diff" ||
        this.activeDiffTarget?.path !== repoPath ||
        this.activeDiffTarget?.mode !== mode
      ) {
        return;
      }
      this.renderDiffDrawer(res);
    } catch (err) {
      if (seq !== this.diffReqSeq || this.drawerMode !== "diff") return;
      this.drawerMetaEl.textContent = "读取失败";
      this.drawerListEl.replaceChildren(
        createEl("div", { className: "git-drawer-loading", text: String(err) })
      );
    }
  }

  private renderDiffDrawerHeaderActions(repoPath: string, mode: GitDiffMode): void {
    const frag = document.createDocumentFragment();
    if (mode === "staged") {
      frag.appendChild(
        createEl("button", {
          className: "git-mini-btn git-mini-op is-unstage",
          text: "− 撤销暂存",
          attrs: {
            type: "button",
            "data-diff-header-action": "unstage",
            "data-repo-path": repoPath,
          },
        })
      );
    } else if (mode === "unstaged" || mode === "untracked") {
      frag.appendChild(
        createEl("button", {
          className: "git-mini-btn git-mini-op is-stage",
          text: "+ 暂存",
          attrs: {
            type: "button",
            "data-diff-header-action": "stage",
            "data-repo-path": repoPath,
          },
        })
      );
    }
    frag.appendChild(
      createEl("button", {
        className: "git-mini-btn",
        text: "IDE",
        attrs: {
          type: "button",
          "data-diff-header-action": "open-file",
          "data-repo-path": repoPath,
        },
      })
    );
    this.drawerActionsEl.replaceChildren(frag);
  }

  private renderDiffDrawer(res: GitDiffResult): void {
    if (res.isBinary) {
      this.drawerMetaEl.textContent = "二进制文件";
      this.drawerListEl.replaceChildren(
        createEl("div", {
          className: "git-drawer-loading",
          text: "该文件为二进制内容，无法以文本 Diff 形式预览。",
        })
      );
      return;
    }

    const statParts: string[] = [];
    if (res.additions > 0) statParts.push(`+${res.additions}`);
    if (res.deletions > 0) statParts.push(`-${res.deletions}`);
    if (res.truncated) statParts.push("已截断");
    this.drawerMetaEl.textContent = statParts.length > 0 ? statParts.join(" ") : "无文本差异";

    if (!res.diffText) {
      this.drawerListEl.replaceChildren(
        createEl("div", {
          className: "git-drawer-loading",
          text: "该文件当前无文本行差异（可能仅权限、换行符或空文件变更）。",
        })
      );
      return;
    }

    const viewer = createEl("div", { className: "git-diff-viewer" });
    const frag = document.createDocumentFragment();
    for (const line of res.diffText.split("\n")) {
      let cls = "git-diff-line is-ctx";
      if (line.startsWith("@@")) {
        cls = "git-diff-line is-hunk";
      } else if (
        line.startsWith("diff --git") ||
        line.startsWith("index ") ||
        line.startsWith("--- ") ||
        line.startsWith("+++ ") ||
        line.startsWith("new file") ||
        line.startsWith("deleted file") ||
        line.startsWith("rename ")
      ) {
        cls = "git-diff-line is-meta";
      } else if (line.startsWith("+")) {
        cls = "git-diff-line is-add";
      } else if (line.startsWith("-")) {
        cls = "git-diff-line is-del";
      }
      frag.appendChild(createEl("div", { className: cls, text: line || " " }));
    }
    if (res.truncated) {
      frag.appendChild(
        createEl("div", {
          className: "git-diff-line is-meta",
          text: "… Diff 内容较大已自动截断，完整内容请点击右上角「IDE」查看 …",
        })
      );
    }
    viewer.appendChild(frag);
    this.drawerListEl.replaceChildren(viewer);
  }

  private async handleDrawerHeaderActionClick(ev: MouseEvent): Promise<void> {
    const target = ev.target as HTMLElement | null;
    const btn = target?.closest<HTMLButtonElement>("[data-diff-header-action]");
    if (!btn) return;
    const action = btn.dataset.diffHeaderAction;
    const repoPath = btn.dataset.repoPath;
    const projectId = store.uiState.activeProjectId;
    if (!action || !repoPath || !projectId) return;

    if (action === "stage") {
      const res = await this.runGitMutation("stage", "暂存失败", () =>
        api.gitStageFiles(projectId, [repoPath], false, this.onlyProjectSubdir)
      );
      if (res) showToast({ kind: "success", title: "已暂存 (git add)", message: repoPath }, 1600);
    } else if (action === "unstage") {
      const res = await this.runGitMutation("unstage", "撤销暂存失败", () =>
        api.gitUnstageFiles(projectId, [repoPath], false, this.onlyProjectSubdir)
      );
      if (res) showToast({ kind: "info", title: "已撤销暂存", message: repoPath }, 1600);
    } else if (action === "open-file") {
      try {
        await api.openGitFileInEditor(projectId, repoPath);
      } catch (err) {
        showToast({ kind: "error", title: "IDE 打开文件失败", message: String(err) });
      }
    }
  }

  private async handleDrawerClick(ev: MouseEvent): Promise<void> {
    const target = ev.target as HTMLElement | null;
    if (!target) return;
    const actionEl = target.closest<HTMLElement>("[data-drawer-action]");
    if (!actionEl) return;
    const action = actionEl.dataset.drawerAction;
    const repoPath = actionEl.dataset.repoPath;
    const projectId = store.uiState.activeProjectId;
    if (!repoPath || !projectId) return;

    if (action === "copy-path") {
      ev.stopPropagation();
      if (await copyToClipboard(repoPath)) {
        showToast({ kind: "success", title: "已复制路径", message: repoPath }, 1800);
      }
    } else if (action === "open-file") {
      ev.stopPropagation();
      try {
        await api.openGitFileInEditor(projectId, repoPath);
      } catch (err) {
        showToast({ kind: "error", title: "IDE 打开文件失败", message: String(err) });
      }
    } else if (action === "preview-commit-diff") {
      const commitHash = actionEl.dataset.commitHash ?? this.selectedCommitHash;
      if (!commitHash) return;
      await this.openDiffDrawer(repoPath, "commit", commitHash, this.selectedCommitNode);
    }
  }

  private syncSelectedCommitHighlight(): void {
    this.graphBodyEl
      .querySelectorAll<HTMLElement>(".git-commit-row[data-commit-hash]")
      .forEach((row) => {
        row.classList.toggle("is-selected", row.dataset.commitHash === this.selectedCommitHash);
      });
  }

  private syncActiveDiffFileHighlight(): void {
    this.filesBodyEl.querySelectorAll<HTMLElement>(".git-file-row").forEach((row) => {
      const match =
        this.drawerMode === "diff" &&
        this.activeDiffTarget?.mode !== "commit" &&
        row.dataset.repoPath === this.activeDiffTarget?.path &&
        row.dataset.diffMode === this.activeDiffTarget?.mode;
      row.classList.toggle("is-diff-active", match);
    });
  }
}
