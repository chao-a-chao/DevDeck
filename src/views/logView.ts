import {
  api,
  type LogLine,
  type LogStreamPayload,
  type ProjectConfig,
  type ProjectRuntimeState,
} from "../api/tauri";
import { IS_MACOS } from "../utils/platform";
import { store } from "../store";
import { renderAnsiToFragment, stripAnsiText } from "../utils/ansi";
import { normalizeExternalUrl } from "../utils/url";
import {
  byId,
  copyToClipboard,
  createCssHighlight,
  createEl,
  formatDuration,
  getCssHighlightRegistry,
  showToast,
  statusLabel,
  syncStatusGlyph,
} from "../utils/dom";

const HARD_DOM_LINE_CAP = 10_000;
const INITIAL_SNAPSHOT_TAIL_LINES = 180;
const HISTORY_PREPEND_CHUNK_SIZE = 200;
const SEARCH_HIGHLIGHT_NAME = "devdeck-search";

export interface LogViewCallbacks {
  onEditProject: (project: ProjectConfig) => void;
}

export class LogView {
  private emptyEl = byId("console-empty");
  private activeEl = byId("console-active");
  private nameEl = byId("detail-name");
  private statusPillEl = byId("detail-status-pill");
  private statusIconEl = byId("detail-status-icon");
  private statusTextEl = byId("detail-status-text");
  private uptimeEl = byId("detail-uptime");
  private shiftBadgeEl = byId("detail-shift-badge");
  private cwdEl = byId("detail-cwd");
  private buildProgressBarEl = byId("build-progress-bar");
  private buildProgressIndicatorEl = byId("build-progress-indicator");
  private buildProgressStageEl = byId("build-progress-stage");
  private buildProgressPercentEl = byId("build-progress-percent");
  private buildProgressTrackEl = byId("build-progress-track");
  private buildProgressFillEl = byId("build-progress-fill");
  private buildProgressDetailEl = byId("build-progress-detail");
  private conflictBarEl = byId("conflict-bar");

  private startBtn = byId<HTMLButtonElement>("btn-proj-start");
  private restartBtn = byId<HTMLButtonElement>("btn-proj-restart");
  private stopBtn = byId<HTMLButtonElement>("btn-proj-stop");
  private stopBtnLabelEl = byId("btn-proj-stop-label");
  private editorBtn = byId<HTMLButtonElement>("btn-proj-editor");
  private explorerBtn = byId<HTMLButtonElement>("btn-proj-explorer");
  private editBtn = byId<HTMLButtonElement>("btn-proj-edit");

  private logInlineControlsEl = byId("log-inline-controls");
  private viewportEl = byId("log-viewport");
  private logEmptyGuideEl = byId("log-empty-guide");
  private logEmptyCmdEl = byId("log-empty-cmd");
  private logEmptyPortEl = byId("log-empty-port");
  private searchInput = byId<HTMLInputElement>("log-search-input");
  private searchCountEl = byId("log-search-count");
  private errorOnlyBtn = byId<HTMLButtonElement>("btn-log-error-only");
  private autoScrollBtn = byId<HTMLButtonElement>("btn-log-autoscroll");
  private copyErrorsBtn = byId<HTMLButtonElement>("btn-log-copy-errors");
  private clearBtn = byId<HTMLButtonElement>("btn-log-clear");

  private callbacks: LogViewCallbacks;
  private subscribedProjectId: string | null = null;
  private autoScroll = true;
  private errorOnly = false;
  private isAdjustingScroll = false;
  private scrollRafId: number | null = null;
  private searchDebounceId: number | null = null;
  private liveSearchTimerId: number | null = null;
  private pendingHistoryLines: LogLine[] = [];
  private historyPrependTimerId: number | null = null;
  private historyPrependRafId: number | null = null;
  private hasInitialSnapshotSettled = false;
  private initialSnapshotWaiters: Array<() => void> = [];
  private readyHideTimerId: number | null = null;
  private dismissedReadyKeys = new Map<string, string>();
  private rawLinesMeta: Array<{ seq: number; stream: string; level: string; text: string }> = [];
  private pendingProjectOps = new Set<string>();
  private ctrlPressed = false;
  private linkMouseDown: { x: number; y: number; linkEl: HTMLElement } | null = null;

  private headerDirtyRaf = false;

  constructor(callbacks: LogViewCallbacks) {
    this.callbacks = callbacks;
    this.bindControls();

    store.onSelection(() => {
      this.clearReadyHideTimer();
      this.scheduleHeaderRender();
      void this.syncSubscriptionForTab();
    });
    store.onConfig(() => {
      const validIds = new Set(store.config.projects.map((p) => p.id));
      for (const id of Array.from(this.dismissedReadyKeys.keys())) {
        if (!validIds.has(id)) {
          this.dismissedReadyKeys.delete(id);
        }
      }
      this.scheduleHeaderRender();
    });
    store.onTab(() => {
      void this.syncSubscriptionForTab();
    });
    store.onSubTab(() => {
      this.syncInlineControlsVisibility();
      void this.syncSubscriptionForTab();
    });
    store.onStateChange((st) => {
      if (st.id === store.uiState.activeProjectId) {
        this.renderHeader();
      }
    });

    this.syncInlineControlsVisibility();
  }

  private syncInlineControlsVisibility(): void {
    this.logInlineControlsEl.classList.toggle("is-hidden", store.uiState.consoleSubTab !== "logs");
  }

  private scheduleHeaderRender(): void {
    if (this.headerDirtyRaf) return;
    this.headerDirtyRaf = true;
    queueMicrotask(() => {
      this.headerDirtyRaf = false;
      this.renderHeader();
    });
  }

  private async runProjectLifecycleOp(
    projectId: string,
    op: () => Promise<void>
  ): Promise<void> {
    if (this.pendingProjectOps.has(projectId)) return;
    this.pendingProjectOps.add(projectId);
    this.renderHeader();
    try {
      await op();
    } finally {
      this.pendingProjectOps.delete(projectId);
      if (store.uiState.activeProjectId === projectId) {
        this.renderHeader();
      }
    }
  }

  private bindControls(): void {
    this.startBtn.addEventListener("click", async () => {
      const p = store.getActiveProject();
      if (!p) return;
      await this.runProjectLifecycleOp(p.id, async () => {
        try {
          const res = await api.startProject(p.id, false);
          if (res.outcome === "conflict") {
            store.updateProjectState(res.state);
          }
        } catch (err) {
          showToast({ kind: "error", title: "启动失败", message: String(err) });
        }
      });
    });

    this.restartBtn.addEventListener("click", async () => {
      const p = store.getActiveProject();
      if (!p) return;
      await this.runProjectLifecycleOp(p.id, async () => {
        try {
          const res = await api.restartProject(p.id);
          if (res.outcome === "conflict") {
            store.updateProjectState(res.state);
          }
        } catch (err) {
          showToast({ kind: "error", title: "重启失败", message: String(err) });
        }
      });
    });

    this.stopBtn.addEventListener("click", async () => {
      const p = store.getActiveProject();
      if (!p) return;
      await this.runProjectLifecycleOp(p.id, async () => {
        try {
          await api.stopProject(p.id);
        } catch (err) {
          showToast({ kind: "error", title: "停止失败", message: String(err) });
        }
      });
    });

    this.editorBtn.addEventListener("click", async () => {
      const p = store.getActiveProject();
      if (!p) return;
      try {
        await api.openInEditor(p.id);
      } catch (err) {
        showToast({ kind: "error", title: "打开 IDE 失败", message: String(err) });
      }
    });

    this.explorerBtn.addEventListener("click", async () => {
      const p = store.getActiveProject();
      if (!p) return;
      try {
        await api.openInExplorer(p.id);
      } catch (err) {
        showToast({ kind: "error", title: IS_MACOS ? "打开访达失败" : "打开资源管理器失败", message: String(err) });
      }
    });

    this.editBtn.addEventListener("click", () => {
      const p = store.getActiveProject();
      if (p) this.callbacks.onEditProject(p);
    });

    // Event delegation for conflict self-heal action bar
    this.conflictBarEl.addEventListener("click", (ev) => {
      void this.handleConflictAction(ev);
    });

    // Auto-scroll lock when user scrolls up to read or select logs
    this.viewportEl.addEventListener("scroll", () => {
      if (this.isAdjustingScroll) return;
      const distFromBottom =
        this.viewportEl.scrollHeight -
        this.viewportEl.scrollTop -
        this.viewportEl.clientHeight;
      if (distFromBottom > 32 && this.autoScroll) {
        this.setAutoScroll(false);
      } else if (distFromBottom <= 8 && !this.autoScroll) {
        this.setAutoScroll(true);
      }
    });

    // Ctrl + Left Click on detected URLs in live logs to open in system default browser
    window.addEventListener("keydown", (ev) => {
      if (ev.key === "Control" || ev.key === "Meta" || ev.ctrlKey || ev.metaKey) {
        this.setCtrlPressed(true);
      }
    });
    window.addEventListener("keyup", (ev) => {
      if (!ev.ctrlKey && !ev.metaKey) {
        this.setCtrlPressed(false);
      }
    });
    window.addEventListener("blur", () => {
      this.setCtrlPressed(false);
      this.linkMouseDown = null;
    });
    document.addEventListener("visibilitychange", () => {
      if (document.hidden) {
        this.setCtrlPressed(false);
        this.linkMouseDown = null;
      }
    });

    this.viewportEl.addEventListener(
      "mousemove",
      (ev) => {
        this.setCtrlPressed(ev.ctrlKey || ev.metaKey);
      },
      { passive: true }
    );

    this.viewportEl.addEventListener("mousedown", (ev) => {
      if (ev.button === 0 && (ev.ctrlKey || ev.metaKey) && !ev.altKey) {
        const linkEl = (ev.target as HTMLElement | null)?.closest<HTMLElement>(".log-link[data-url]");
        if (linkEl) {
          this.linkMouseDown = { x: ev.clientX, y: ev.clientY, linkEl };
          return;
        }
      }
      this.linkMouseDown = null;
    });

    this.viewportEl.addEventListener("click", (ev) => {
      const down = this.linkMouseDown;
      this.linkMouseDown = null;

      if (ev.button !== 0 || !(ev.ctrlKey || ev.metaKey) || ev.altKey) {
        return;
      }

      const linkEl = (ev.target as HTMLElement | null)?.closest<HTMLElement>(".log-link[data-url]");
      if (!linkEl) return;

      if (down) {
        const dist = Math.hypot(ev.clientX - down.x, ev.clientY - down.y);
        if (down.linkEl !== linkEl || dist > 6) return;
      } else if (window.getSelection()?.toString()) {
        return;
      }

      const url = linkEl.dataset.url;
      if (!url) return;

      ev.preventDefault();
      ev.stopPropagation();
      void this.openUrlInBrowser(url);
    });

    // 0ms pure CSS error-only filter toggle
    this.errorOnlyBtn.addEventListener("click", () => {
      this.flushPendingHistorySync();
      this.errorOnly = !this.errorOnly;
      this.viewportEl.dataset.errorOnly = this.errorOnly ? "true" : "false";
      this.errorOnlyBtn.classList.toggle("is-error-on", this.errorOnly);
      this.errorOnlyBtn.setAttribute("aria-checked", String(this.errorOnly));
      if (this.autoScroll) this.scheduleScrollToBottom();
    });

    this.autoScrollBtn.addEventListener("click", () => {
      this.setAutoScroll(!this.autoScroll);
    });

    this.clearBtn.addEventListener("click", () => {
      void this.clearActiveLogs();
    });

    this.copyErrorsBtn.addEventListener("click", () => {
      void this.copyLatestErrorStack();
    });

    this.searchInput.addEventListener("input", () => {
      if (this.searchDebounceId !== null) window.clearTimeout(this.searchDebounceId);
      this.searchDebounceId = window.setTimeout(() => {
        this.searchDebounceId = null;
        this.flushPendingHistorySync();
        this.applySearchHighlights();
      }, 120);
    });
  }

  private setCtrlPressed(pressed: boolean): void {
    if (this.ctrlPressed === pressed) return;
    this.ctrlPressed = pressed;
    this.viewportEl.classList.toggle("is-ctrl-pressed", pressed);
  }

  private async openUrlInBrowser(rawUrl: string): Promise<void> {
    const url = normalizeExternalUrl(rawUrl);
    if (!url) return;
    try {
      await api.openExternalUrl(url);
    } catch (err) {
      showToast({ kind: "error", title: "打开浏览器失败", message: String(err) });
    }
  }

  focusSearch(): void {
    if (
      store.uiState.activeTab === "workspace" &&
      store.uiState.consoleSubTab === "logs" &&
      store.getActiveProject()
    ) {
      this.searchInput.focus();
      this.searchInput.select();
    }
  }

  async clearActiveLogs(): Promise<void> {
    const p = store.getActiveProject();
    if (!p) return;
    await api.clearProjectLogs(p.id);
  }

  async triggerStartOrRestartActive(): Promise<void> {
    const p = store.getActiveProject();
    if (!p) return;
    const st = store.getState(p.id);
    if (st.status === "stopping") return;
    await this.runProjectLifecycleOp(p.id, async () => {
      const latest = store.getState(p.id);
      if (latest.status === "stopping") return;
      const shouldRestart = latest.status === "running" || latest.status === "starting";
      try {
        const res = shouldRestart
          ? await api.restartProject(p.id)
          : await api.startProject(p.id, false);
        if (res.outcome === "conflict") {
          store.updateProjectState(res.state);
        }
      } catch (err) {
        showToast({
          kind: "error",
          title: shouldRestart ? "重启失败" : "启动失败",
          message: String(err),
        });
      }
    });
  }

  tickUptime(): void {
    if (document.hidden) return;
    const p = store.getActiveProject();
    if (!p) return;
    const st = store.getState(p.id);
    let next = "";
    if (st.startedAtMs && (st.status === "running" || st.status === "starting")) {
      next = formatDuration(st.startedAtMs);
    } else if (st.lastExitCode !== null && st.status === "crashed") {
      next = `(${st.lastExitCode})`;
    } else if (st.lastExitCode !== null && st.status === "stopped" && st.lastExitCode !== 0) {
      next = `退出码 ${st.lastExitCode}`;
    }
    if (this.uptimeEl.textContent !== next) {
      this.uptimeEl.textContent = next;
    }
  }

  waitForInitialPaintReady(timeoutMs = 90): Promise<void> {
    if (
      this.hasInitialSnapshotSettled ||
      store.uiState.activeTab !== "workspace" ||
      store.uiState.consoleSubTab !== "logs" ||
      !store.uiState.activeProjectId
    ) {
      return Promise.resolve();
    }
    return new Promise((resolve) => {
      let done = false;
      const finish = () => {
        if (done) return;
        done = true;
        resolve();
      };
      this.initialSnapshotWaiters.push(finish);
      window.setTimeout(finish, timeoutMs);
    });
  }

  async ensureSubscribedOnWake(): Promise<void> {
    this.subscribedProjectId = null;
    await this.syncSubscriptionForTab();
  }

  private resolveInitialSnapshotWaiters(): void {
    this.hasInitialSnapshotSettled = true;
    if (this.initialSnapshotWaiters.length === 0) return;
    const waiters = this.initialSnapshotWaiters.splice(0);
    for (const fn of waiters) fn();
  }

  async syncActiveProject(): Promise<void> {
    this.renderHeader();
    await this.syncSubscriptionForTab();
  }

  private async syncSubscriptionForTab(): Promise<void> {
    const activeId = store.uiState.activeProjectId;
    if (
      store.uiState.activeTab !== "workspace" ||
      store.uiState.consoleSubTab !== "logs" ||
      !activeId
    ) {
      this.resolveInitialSnapshotWaiters();
      if (this.subscribedProjectId !== null) {
        this.subscribedProjectId = null;
        await api.unsubscribeProjectLogs().catch(() => {});
      }
      if (!activeId) {
        this.clearViewportDom();
      }
      return;
    }

    if (this.subscribedProjectId === activeId) {
      return;
    }

    this.subscribedProjectId = activeId;
    this.clearViewportDom();

    try {
      await api.subscribeProjectLogs(activeId, (payload) => {
        if (this.subscribedProjectId !== activeId) return;
        this.handleLogPayload(payload);
      });
    } catch (err) {
      this.resolveInitialSnapshotWaiters();
      showToast({ kind: "error", title: "订阅日志流失败", message: String(err) });
    }
  }

  renderHeader(): void {
    const project = store.getActiveProject();
    if (!project) {
      this.emptyEl.classList.remove("is-hidden");
      this.activeEl.classList.add("is-hidden");
      this.logEmptyGuideEl.classList.add("is-hidden");
      return;
    }

    this.emptyEl.classList.add("is-hidden");
    this.activeEl.classList.remove("is-hidden");
    this.syncInlineControlsVisibility();

    const state = store.getState(project.id);
    this.nameEl.textContent = project.name;
    this.statusPillEl.setAttribute("data-status", state.status);
    syncStatusGlyph(this.statusIconEl, state.status);
    this.statusTextEl.textContent = statusLabel(state.status);
    this.cwdEl.textContent = project.cwd;
    this.cwdEl.title = project.cwd;
    const adminTag = !IS_MACOS && store.config.settings.openEditorAsAdmin ? "管理员权限 · " : "";
    this.editorBtn.title = `在 IDE 中打开（${adminTag}全局设置：${store.config.settings.defaultEditor || "code"}）`;

    this.tickUptime();

    if (state.portShifted && project.expectedPort && state.primaryPort) {
      this.shiftBadgeEl.textContent = `⚠ 端口偏移 ${project.expectedPort} → ${state.primaryPort}`;
      this.shiftBadgeEl.classList.remove("is-hidden");
    } else {
      this.shiftBadgeEl.classList.add("is-hidden");
    }

    // Strict Single-Prominent-Button Budget (Start <-> Stop toggle on rightmost CTA)
    const isPendingOp = this.pendingProjectOps.has(project.id);
    const isActive = state.status === "running" || state.status === "starting";
    const isStopping = state.status === "stopping";
    this.startBtn.classList.toggle("is-hidden", isActive || isStopping);
    this.startBtn.disabled = isPendingOp;
    this.stopBtn.classList.toggle("is-hidden", !isActive && !isStopping);
    this.stopBtn.disabled = isStopping || isPendingOp;
    this.stopBtnLabelEl.textContent = isStopping ? "停止中..." : "停止";
    this.stopBtn.title = isStopping ? "正在停止服务..." : "优雅停止服务";
    this.restartBtn.classList.toggle("is-hidden", !isActive);
    this.restartBtn.disabled = isStopping || isPendingOp;

    this.renderBuildProgress(project, state);
    this.renderConflictBar(project, state);
    this.syncLogEmptyGuide();
  }

  private syncLogEmptyGuide(): void {
    const project = store.getActiveProject();
    if (!project) {
      this.logEmptyGuideEl.classList.add("is-hidden");
      return;
    }
    const state = store.getState(project.id);
    const isStoppedLike = state.status === "stopped" || state.status === "crashed";
    const shouldShow = isStoppedLike && this.rawLinesMeta.length === 0;
    this.logEmptyGuideEl.classList.toggle("is-hidden", !shouldShow);
    if (!shouldShow) return;

    const cmdPreview = `${project.command} ${project.args.join(" ")}`.trim();
    this.logEmptyCmdEl.textContent = cmdPreview || project.command;
    if (project.expectedPort) {
      this.logEmptyPortEl.textContent = `期望端口 :${project.expectedPort}`;
      this.logEmptyPortEl.classList.remove("is-hidden");
    } else {
      this.logEmptyPortEl.classList.add("is-hidden");
    }
  }

  private clearReadyHideTimer(): void {
    if (this.readyHideTimerId !== null) {
      window.clearTimeout(this.readyHideTimerId);
      this.readyHideTimerId = null;
    }
  }

  private renderBuildProgress(project: ProjectConfig, state: ProjectRuntimeState): void {
    const bp = state.buildProgress;
    if (!bp || state.status === "stopped") {
      this.clearReadyHideTimer();
      this.buildProgressBarEl.classList.add("is-hidden");
      return;
    }

    if (bp.phase === "building") {
      this.clearReadyHideTimer();
      this.dismissedReadyKeys.delete(project.id);
    }

    if (bp.phase === "ready") {
      const readyKey = `${state.startedAtMs ?? 0}:${bp.detail ?? ""}:${bp.stage}`;
      if (this.dismissedReadyKeys.get(project.id) === readyKey) {
        this.buildProgressBarEl.classList.add("is-hidden");
        return;
      }

      if (this.readyHideTimerId === null) {
        this.readyHideTimerId = window.setTimeout(() => {
          this.readyHideTimerId = null;
          this.dismissedReadyKeys.set(project.id, readyKey);
          if (store.uiState.activeProjectId === project.id) {
            this.buildProgressBarEl.classList.add("is-hidden");
          }
        }, 3400);
      }
    } else if (bp.phase === "error") {
      this.clearReadyHideTimer();
    }

    this.buildProgressBarEl.classList.remove("is-hidden");
    this.buildProgressBarEl.setAttribute("data-phase", bp.phase);

    if (bp.phase === "ready") {
      this.buildProgressIndicatorEl.textContent = "✓";
    } else if (bp.phase === "error") {
      this.buildProgressIndicatorEl.textContent = "✖";
    } else {
      this.buildProgressIndicatorEl.textContent = "";
    }

    if (this.buildProgressStageEl.textContent !== bp.stage) {
      this.buildProgressStageEl.textContent = bp.stage;
    }

    const isIndeterminate = bp.phase === "building" && bp.percent === null;
    this.buildProgressTrackEl.classList.toggle("is-indeterminate", isIndeterminate);

    if (isIndeterminate) {
      this.buildProgressPercentEl.textContent = "启动中";
      this.buildProgressFillEl.style.transform = "";
      this.buildProgressTrackEl.removeAttribute("aria-valuenow");
    } else {
      const pct = bp.phase === "ready" ? 100 : Math.max(0, Math.min(100, bp.percent ?? 0));
      const pctLabel = `${pct}%`;
      if (this.buildProgressPercentEl.textContent !== pctLabel) {
        this.buildProgressPercentEl.textContent = pctLabel;
      }
      this.buildProgressFillEl.style.transform = `scaleX(${pct / 100})`;
      this.buildProgressTrackEl.setAttribute("aria-valuenow", String(pct));
    }

    if (bp.detail) {
      if (this.buildProgressDetailEl.textContent !== bp.detail) {
        this.buildProgressDetailEl.textContent = bp.detail;
        this.buildProgressDetailEl.title = bp.detail;
      }
      this.buildProgressDetailEl.classList.remove("is-hidden");
    } else {
      this.buildProgressDetailEl.classList.add("is-hidden");
    }
  }

  private renderConflictBar(project: ProjectConfig, state: ProjectRuntimeState): void {
    const conflict = state.pendingConflict;
    if (!conflict) {
      this.conflictBarEl.classList.add("is-hidden");
      this.conflictBarEl.replaceChildren();
      return;
    }

    this.conflictBarEl.classList.remove("is-hidden");
    const msgWrap = createEl("div", {
      className: "conflict-bar-msg",
      text: `⚠ ${conflict.message}`,
    });

    const actions = createEl("div", { className: "conflict-bar-actions" });

    if (conflict.canKill && conflict.pid !== null) {
      actions.appendChild(
        createEl("button", {
          className: "btn btn-danger btn-xs",
          text: "强杀占用并启动",
          attrs: {
            type: "button",
            "data-conflict-action": "kill-and-start",
            "data-project-id": project.id,
            "data-pid": String(conflict.pid),
            "data-create-time": String(conflict.createTime ?? 0),
          },
        })
      );
    } else if (conflict.category === "managed" && conflict.managedProjectId) {
      actions.appendChild(
        createEl("button", {
          className: "btn btn-amber btn-xs",
          text: `停止「${conflict.managedProjectName ?? "冲突项目"}」并启动`,
          attrs: {
            type: "button",
            "data-conflict-action": "stop-managed-and-start",
            "data-project-id": project.id,
            "data-managed-id": conflict.managedProjectId,
          },
        })
      );
    }

    actions.appendChild(
      createEl("button", {
        className: "btn btn-secondary btn-xs",
        text: "忽略并启动（允许顺延）",
        attrs: {
          type: "button",
          "data-conflict-action": "ignore-and-start",
          "data-project-id": project.id,
        },
      })
    );

    actions.appendChild(
      createEl("button", {
        className: "btn btn-ghost btn-xs",
        text: "✕",
        attrs: {
          type: "button",
          title: "关闭提示",
          "data-conflict-action": "dismiss",
          "data-project-id": project.id,
        },
      })
    );

    this.conflictBarEl.replaceChildren(msgWrap, actions);
  }

  private async handleConflictAction(ev: MouseEvent): Promise<void> {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>(
      "[data-conflict-action]"
    );
    if (!btn) return;
    const action = btn.dataset.conflictAction;
    const projectId = btn.dataset.projectId;
    if (!projectId) return;

    if (action === "dismiss") {
      const st = store.getState(projectId);
      store.updateProjectState({ ...st, pendingConflict: null });
      return;
    }

    if (action === "ignore-and-start") {
      try {
        await api.startProject(projectId, true);
      } catch (err) {
        showToast({ kind: "error", title: "顺延启动失败", message: String(err) });
      }
      return;
    }

    if (action === "kill-and-start") {
      const pid = Number(btn.dataset.pid);
      const createTime = Number(btn.dataset.createTime ?? "0");
      btn.disabled = true;
      try {
        await api.killProcessSafe(pid, createTime);
        // Brief settle wait for Windows socket release before re-launching
        await new Promise((r) => window.setTimeout(r, 200));
        await api.startProject(projectId, false);
        showToast({
          kind: "success",
          title: "端口已释放并启动",
          message: `已安全清理 PID ${pid} 并重新拉起服务`,
        });
      } catch (err) {
        showToast({ kind: "error", title: "强杀并启动失败", message: String(err) });
      } finally {
        btn.disabled = false;
      }
      return;
    }

    if (action === "stop-managed-and-start") {
      const managedId = btn.dataset.managedId;
      if (!managedId) return;
      btn.disabled = true;
      try {
        await api.stopProject(managedId);
        await new Promise((r) => window.setTimeout(r, 200));
        await api.startProject(projectId, false);
      } catch (err) {
        showToast({ kind: "error", title: "切换启动失败", message: String(err) });
      } finally {
        btn.disabled = false;
      }
    }
  }

  private handleLogPayload(payload: LogStreamPayload): void {
    switch (payload.type) {
      case "snapshot":
        this.mountSnapshotLines(payload.lines);
        this.resolveInitialSnapshotWaiters();
        break;
      case "append":
        this.appendLogLines(payload.lines);
        break;
      case "replaceLine":
        this.replaceLastLine(payload.line);
        break;
      case "clear":
        this.clearViewportDom();
        break;
    }
  }

  private cancelPendingHistoryPrepend(): void {
    this.pendingHistoryLines = [];
    if (this.historyPrependTimerId !== null) {
      window.clearTimeout(this.historyPrependTimerId);
      this.historyPrependTimerId = null;
    }
    if (this.historyPrependRafId !== null) {
      window.cancelAnimationFrame(this.historyPrependRafId);
      this.historyPrependRafId = null;
    }
  }

  private clearViewportDom(): void {
    this.cancelPendingHistoryPrepend();
    if (this.liveSearchTimerId !== null) {
      window.clearTimeout(this.liveSearchTimerId);
      this.liveSearchTimerId = null;
    }
    this.viewportEl.replaceChildren();
    this.rawLinesMeta = [];
    this.clearSearchHighlights();
    this.syncLogEmptyGuide();
  }

  private mountSnapshotLines(lines: LogLine[]): void {
    this.clearViewportDom();
    if (lines.length === 0) {
      this.setAutoScroll(true);
      this.syncLogEmptyGuide();
      return;
    }

    // Store complete metadata array immediately (<0.2ms) so error stack export is instant
    this.rawLinesMeta = lines.map((l) => ({
      seq: l.seq,
      stream: l.stream,
      level: l.level,
      text: l.text,
    }));
    this.syncLogEmptyGuide();

    // Tail-first mount: render the visible tail immediately (~1ms) so window open & project
    // switching never stall on 3000-line Flexbox layout, then prepend older history in idle slices.
    if (
      lines.length <= INITIAL_SNAPSHOT_TAIL_LINES ||
      this.errorOnly ||
      Boolean(this.searchInput.value.trim())
    ) {
      const frag = document.createDocumentFragment();
      for (const line of lines) {
        frag.appendChild(this.buildLineNode(line));
      }
      this.viewportEl.appendChild(frag);
      this.setAutoScroll(true);
      this.scrollToBottomImmediate();
      if (this.searchInput.value.trim()) {
        this.applySearchHighlights();
      }
      return;
    }

    const splitIdx = lines.length - INITIAL_SNAPSHOT_TAIL_LINES;
    this.pendingHistoryLines = lines.slice(0, splitIdx);
    const tailLines = lines.slice(splitIdx);

    const frag = document.createDocumentFragment();
    for (const line of tailLines) {
      frag.appendChild(this.buildLineNode(line));
    }
    this.viewportEl.appendChild(frag);
    this.setAutoScroll(true);
    this.scrollToBottomImmediate();

    // Defer history prepend until after window-open / project-switch animation settles
    this.historyPrependTimerId = window.setTimeout(() => {
      this.historyPrependTimerId = null;
      this.pumpHistoryPrependSlice();
    }, 180);
  }

  private pumpHistoryPrependSlice(): void {
    this.historyPrependRafId = null;
    if (this.pendingHistoryLines.length === 0) return;

    const takeCount = Math.min(HISTORY_PREPEND_CHUNK_SIZE, this.pendingHistoryLines.length);
    const startIdx = this.pendingHistoryLines.length - takeCount;
    const slice = this.pendingHistoryLines.splice(startIdx, takeCount);

    const frag = document.createDocumentFragment();
    for (const line of slice) {
      frag.appendChild(this.buildLineNode(line));
    }

    this.isAdjustingScroll = true;
    const prevHeight = this.viewportEl.scrollHeight;
    const prevTop = this.viewportEl.scrollTop;
    this.viewportEl.prepend(frag);

    if (this.autoScroll) {
      this.viewportEl.scrollTop = this.viewportEl.scrollHeight;
    } else {
      const addedHeight = this.viewportEl.scrollHeight - prevHeight;
      this.viewportEl.scrollTop = prevTop + addedHeight;
    }
    this.isAdjustingScroll = false;

    if (this.pendingHistoryLines.length > 0) {
      this.historyPrependRafId = window.requestAnimationFrame(() => {
        this.pumpHistoryPrependSlice();
      });
    } else if (this.searchInput.value.trim()) {
      this.scheduleLiveSearchRefresh();
    }
  }

  private flushPendingHistorySync(): void {
    if (this.pendingHistoryLines.length === 0) return;
    const remaining = this.pendingHistoryLines;
    this.cancelPendingHistoryPrepend();

    const frag = document.createDocumentFragment();
    for (const line of remaining) {
      frag.appendChild(this.buildLineNode(line));
    }

    this.isAdjustingScroll = true;
    const prevHeight = this.viewportEl.scrollHeight;
    const prevTop = this.viewportEl.scrollTop;
    this.viewportEl.prepend(frag);
    if (this.autoScroll) {
      this.viewportEl.scrollTop = this.viewportEl.scrollHeight;
    } else {
      const addedHeight = this.viewportEl.scrollHeight - prevHeight;
      this.viewportEl.scrollTop = prevTop + addedHeight;
    }
    this.isAdjustingScroll = false;
  }

  private scrollToBottomImmediate(): void {
    this.isAdjustingScroll = true;
    this.viewportEl.scrollTop = this.viewportEl.scrollHeight;
    this.isAdjustingScroll = false;
  }

  private buildLineNode(line: LogLine): HTMLElement {
    const row = createEl("div", {
      className: "log-line",
      attrs: {
        "data-seq": String(line.seq),
        "data-stream": line.stream,
        "data-level": line.level,
      },
    });
    row.appendChild(createEl("span", { className: "log-ts", text: line.timestamp }));
    const textSpan = createEl("span", { className: "log-text" });
    textSpan.appendChild(renderAnsiToFragment(line.text));
    row.appendChild(textSpan);
    return row;
  }

  private appendLogLines(lines: LogLine[]): void {
    if (lines.length === 0) return;

    const frag = document.createDocumentFragment();
    for (const line of lines) {
      frag.appendChild(this.buildLineNode(line));
      this.rawLinesMeta.push({
        seq: line.seq,
        stream: line.stream,
        level: line.level,
        text: line.text,
      });
    }
    this.viewportEl.appendChild(frag);
    this.syncLogEmptyGuide();
    this.trimDomNodes();

    if (this.autoScroll) {
      this.scheduleScrollToBottom();
    }
    if (this.searchInput.value.trim()) {
      this.scheduleLiveSearchRefresh();
    }
  }

  private replaceLastLine(line: LogLine): void {
    const lastEl = this.viewportEl.lastElementChild as HTMLElement | null;
    if (lastEl && lastEl.dataset.seq === String(line.seq)) {
      lastEl.dataset.level = line.level;
      const ts = lastEl.querySelector<HTMLElement>(".log-ts");
      if (ts) ts.textContent = line.timestamp;
      const textEl = lastEl.querySelector<HTMLElement>(".log-text");
      if (textEl) {
        textEl.replaceChildren(renderAnsiToFragment(line.text));
      }
      if (this.rawLinesMeta.length > 0) {
        this.rawLinesMeta[this.rawLinesMeta.length - 1] = {
          seq: line.seq,
          stream: line.stream,
          level: line.level,
          text: line.text,
        };
      }
    } else {
      this.appendLogLines([line]);
    }
    if (this.autoScroll) {
      this.scheduleScrollToBottom();
    }
  }

  /**
   * High-frequency DOM trimming with viewport offset compensation:
   * - When `autoScroll === true`: trim back to `maxLogLines` (default 3000).
   * - When `autoScroll === false`: pause trimming until `HARD_DOM_LINE_CAP` (10000),
   *   and subtract exact removed DOM height from `scrollTop` so reading position & selection never jump!
   */
  private trimDomNodes(): void {
    const normalCap = store.config.settings.maxLogLines || 3000;
    const cap = this.autoScroll ? normalCap : HARD_DOM_LINE_CAP;
    let excess = this.pendingHistoryLines.length + this.viewportEl.childElementCount - cap;
    if (excess <= 0) return;

    // Discard oldest not-yet-mounted history lines first in O(1) without touching DOM
    if (this.pendingHistoryLines.length > 0) {
      const dropPending = Math.min(excess, this.pendingHistoryLines.length);
      this.pendingHistoryLines.splice(0, dropPending);
      excess -= dropPending;
    }

    if (excess > 0) {
      let removedHeight = 0;
      const compensate = !this.autoScroll;

      for (let i = 0; i < excess; i++) {
        const first = this.viewportEl.firstElementChild as HTMLElement | null;
        if (!first) break;
        if (compensate) {
          removedHeight += first.offsetHeight;
        }
        first.remove();
      }

      if (compensate && removedHeight > 0) {
        this.isAdjustingScroll = true;
        this.viewportEl.scrollTop = Math.max(0, this.viewportEl.scrollTop - removedHeight);
        this.isAdjustingScroll = false;
      }
    }

    if (this.rawLinesMeta.length > cap) {
      this.rawLinesMeta.splice(0, this.rawLinesMeta.length - cap);
    }
  }

  private setAutoScroll(enabled: boolean): void {
    this.autoScroll = enabled;
    this.autoScrollBtn.classList.toggle("is-on", enabled);
    this.autoScrollBtn.setAttribute("aria-checked", String(enabled));
    this.autoScrollBtn.title = enabled
      ? "有新日志时自动滚动到底部（已开启）"
      : "自动滚动已暂停（滚动回底部或点击恢复）";
    if (enabled) {
      // Trim excess nodes buffered while scroll-locked and jump to bottom
      this.trimDomNodes();
      this.scheduleScrollToBottom();
    }
  }

  private scheduleScrollToBottom(): void {
    if (this.scrollRafId !== null) return;
    this.scrollRafId = window.requestAnimationFrame(() => {
      this.scrollRafId = null;
      this.scrollToBottomImmediate();
    });
  }

  private scheduleLiveSearchRefresh(): void {
    if (this.liveSearchTimerId !== null) return;
    this.liveSearchTimerId = window.setTimeout(() => {
      this.liveSearchTimerId = null;
      this.applySearchHighlights();
    }, 160);
  }

  /**
   * Non-destructive keyword search via Chromium native `CSS.highlights` API:
   * Preserves ANSI <span> structure and user text selection completely.
   */
  private applySearchHighlights(): void {
    const query = this.searchInput.value.trim().toLowerCase();
    const registry = getCssHighlightRegistry();

    if (!query) {
      this.clearSearchHighlights();
      return;
    }

    const ranges: Range[] = [];
    const maxHighlights = 2000;
    const textNodes = this.viewportEl.querySelectorAll<HTMLElement>(".log-text");

    outer: for (let i = 0; i < textNodes.length; i++) {
      const el = textNodes[i];
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      let node: Node | null;
      while ((node = walker.nextNode()) !== null) {
        const content = node.textContent;
        if (!content) continue;
        const lower = content.toLowerCase();
        let pos = 0;
        while ((pos = lower.indexOf(query, pos)) !== -1) {
          const range = new Range();
          range.setStart(node, pos);
          range.setEnd(node, pos + query.length);
          ranges.push(range);
          if (ranges.length >= maxHighlights) break outer;
          pos += query.length;
        }
      }
    }

    if (registry) {
      const hl = createCssHighlight(ranges);
      if (hl) {
        registry.set(SEARCH_HIGHLIGHT_NAME, hl);
      }
    }

    this.searchCountEl.textContent =
      ranges.length >= maxHighlights ? `${maxHighlights}+ 命中` : `${ranges.length} 命中`;

    if (ranges.length > 0 && !this.autoScroll) {
      const firstContainer = ranges[0].startContainer.parentElement;
      firstContainer?.scrollIntoView({ block: "nearest" });
    }
  }

  private clearSearchHighlights(): void {
    const registry = getCssHighlightRegistry();
    registry?.delete(SEARCH_HIGHLIGHT_NAME);
    this.searchCountEl.textContent = "";
  }

  private async copyLatestErrorStack(): Promise<void> {
    if (this.rawLinesMeta.length === 0) {
      showToast({ kind: "info", title: "暂无日志", message: "当前项目没有可复制的日志输出" }, 2200);
      return;
    }

    let endIdx = -1;
    for (let i = this.rawLinesMeta.length - 1; i >= 0; i--) {
      if (this.rawLinesMeta[i].level === "error") {
        endIdx = i;
        break;
      }
    }

    if (endIdx < 0) {
      showToast({ kind: "info", title: "未发现报错栈", message: "当前缓冲区中没有标记为报错的日志行" }, 2400);
      return;
    }

    let startIdx = endIdx;
    while (startIdx > 0 && this.rawLinesMeta[startIdx - 1].level === "error") {
      startIdx -= 1;
    }

    // If the trailing error is a system exit line (e.g. `✖ 进程异常退出`) separated from the
    // actual stderr/stdout stack trace by runtime footer lines (such as `Node.js v20.x.x`),
    // include the preceding error stack from the same run so stack context is never lost.
    if (startIdx === endIdx && this.rawLinesMeta[endIdx].stream === "system") {
      const lookbehindLimit = Math.max(0, endIdx - 6);
      let prevErrEnd = -1;
      for (let j = endIdx - 1; j >= lookbehindLimit; j--) {
        const item = this.rawLinesMeta[j];
        if (item.stream === "system" && item.text.startsWith("▶")) {
          break;
        }
        if (item.level === "error") {
          prevErrEnd = j;
          break;
        }
      }
      if (prevErrEnd >= 0) {
        startIdx = prevErrEnd;
        while (startIdx > 0 && this.rawLinesMeta[startIdx - 1].level === "error") {
          startIdx -= 1;
        }
      }
    }

    const block = this.rawLinesMeta
      .slice(startIdx, endIdx + 1)
      .map((l) => stripAnsiText(l.text))
      .join("\n");

    if (await copyToClipboard(block)) {
      showToast(
        {
          kind: "success",
          title: "已复制最新报错栈",
          message: `共 ${endIdx - startIdx + 1} 行纯文本（已自动清除 ANSI 转义码）`,
        },
        2600
      );
    }
  }
}
