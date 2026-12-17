import {
  api,
  type ConsoleSubTab,
  type GitViewMode,
  type ProjectConfig,
  type ProjectGroup,
  type ProjectRuntimeState,
  type UiState,
  type WorkspaceConfig,
  type WorkspaceSnapshot,
} from "./api/tauri";
import { DEFAULT_TERMINAL_SHELL } from "./utils/platform";
import {
  applyThemeToDocument,
  DEFAULT_THEME_ID,
  normalizeThemeId,
} from "./utils/theme";

type Listener = () => void;
type StateChangeListener = (state: ProjectRuntimeState) => void;

class AppStore {
  config: WorkspaceConfig = {
    version: 1,
    settings: {
      theme: DEFAULT_THEME_ID,
      defaultEditor: "code",
      minimizeToTray: true,
      releaseWebviewOnTray: true,
      maxLogLines: 3000,
      maxLogBytesPerProject: 1048576,
      injectFullstackEnv: true,
      autoStartOnBoot: false,
    },
    groups: [],
    projects: [],
  };

  uiState: UiState = {
    window: null,
    collapsedGroupIds: [],
    activeProjectId: null,
    activeTab: "workspace",
    onlyDevPorts: true,
    consoleSubTab: "logs",
    gitViewMode: "tree",
    gitAllBranches: true,
    gitSplitRatio: 0.38,
    terminalShell: DEFAULT_TERMINAL_SHELL,
    sidebarCollapsed: false,
  };

  states = new Map<string, ProjectRuntimeState>();
  sidebarQuery = "";

  private configListeners = new Set<Listener>();
  private selectionListeners = new Set<Listener>();
  private tabListeners = new Set<Listener>();
  private subTabListeners = new Set<Listener>();
  private sidebarCollapsedListeners = new Set<Listener>();
  private stateListeners = new Set<StateChangeListener>();
  private uiSaveTimer: number | null = null;
  private hasHydrated = false;
  private uiMutationEpoch = 0;
  private pendingSelfConfigTokens: Array<{ timerId: number | null }> = [];

  hydrate(snapshot: WorkspaceSnapshot, opts?: { preserveUnsavedUiState?: boolean }): void {
    const isInitial = !this.hasHydrated;
    const prevActiveProjectId = this.uiState.activeProjectId;
    const prevActiveTab = this.uiState.activeTab;
    const prevSubTab = this.uiState.consoleSubTab;
    const prevSidebarCollapsed = this.uiState.sidebarCollapsed;

    const normalizedTheme = normalizeThemeId(snapshot.config.settings?.theme);
    this.config = {
      ...snapshot.config,
      settings: {
        ...this.config.settings,
        ...snapshot.config.settings,
        theme: normalizedTheme,
      },
    };
    applyThemeToDocument(normalizedTheme);

    const preserveLocalUi =
      !isInitial && (this.uiSaveTimer !== null || Boolean(opts?.preserveUnsavedUiState));

    if (preserveLocalUi) {
      this.uiState = {
        ...this.uiState,
        window: this.uiState.window ?? snapshot.uiState.window,
      };
    } else {
      this.uiState = {
        ...this.uiState,
        ...snapshot.uiState,
        activeTab: snapshot.uiState.activeTab === "ports" ? "ports" : "workspace",
        consoleSubTab:
          snapshot.uiState.consoleSubTab === "git"
            ? "git"
            : snapshot.uiState.consoleSubTab === "terminal"
            ? "terminal"
            : "logs",
        gitViewMode: snapshot.uiState.gitViewMode === "flat" ? "flat" : "tree",
        gitAllBranches: snapshot.uiState.gitAllBranches !== false,
        gitSplitRatio:
          typeof snapshot.uiState.gitSplitRatio === "number" &&
          Number.isFinite(snapshot.uiState.gitSplitRatio)
            ? Math.min(0.78, Math.max(0.15, snapshot.uiState.gitSplitRatio))
            : 0.38,
        terminalShell: snapshot.uiState.terminalShell || DEFAULT_TERMINAL_SHELL,
        sidebarCollapsed: Boolean(snapshot.uiState.sidebarCollapsed),
      };
    }

    const validGroupIds = new Set(this.config.groups.map((g) => g.id));
    this.uiState.collapsedGroupIds = (this.uiState.collapsedGroupIds ?? []).filter((gid) =>
      validGroupIds.has(gid)
    );

    this.states.clear();
    for (const [id, st] of Object.entries(snapshot.states)) {
      this.states.set(id, st);
    }

    // Ensure every configured project has a runtime state object
    for (const p of this.config.projects) {
      if (!this.states.has(p.id)) {
        this.states.set(p.id, defaultStoppedState(p.id));
      }
    }

    // Ensure activeProjectId points to an existing project if available
    if (
      this.uiState.activeProjectId &&
      !this.config.projects.some((p) => p.id === this.uiState.activeProjectId)
    ) {
      this.uiState.activeProjectId = this.config.projects[0]?.id ?? null;
    } else if (!this.uiState.activeProjectId && this.config.projects.length > 0) {
      this.uiState.activeProjectId = this.config.projects[0].id;
    }

    this.hasHydrated = true;

    this.notifyConfig();
    if (isInitial || this.uiState.sidebarCollapsed !== prevSidebarCollapsed) {
      this.notifySidebarCollapsed();
    }
    if (isInitial || this.uiState.activeTab !== prevActiveTab) {
      this.notifyTab();
    }
    if (isInitial || this.uiState.consoleSubTab !== prevSubTab) {
      this.notifySubTab();
    }
    if (isInitial || this.uiState.activeProjectId !== prevActiveProjectId) {
      this.notifySelection();
    }
  }

  getProject(id: string | null | undefined): ProjectConfig | undefined {
    if (!id) return undefined;
    return this.config.projects.find((p) => p.id === id);
  }

  getGroup(id: string): ProjectGroup | undefined {
    return this.config.groups.find((g) => g.id === id);
  }

  getState(id: string): ProjectRuntimeState {
    return this.states.get(id) ?? defaultStoppedState(id);
  }

  getActiveProject(): ProjectConfig | undefined {
    return this.getProject(this.uiState.activeProjectId);
  }

  updateProjectState(next: ProjectRuntimeState): void {
    this.states.set(next.id, next);
    for (const fn of this.stateListeners) {
      fn(next);
    }
  }

  setActiveProject(id: string | null): void {
    if (this.uiState.activeProjectId === id) return;
    this.uiState.activeProjectId = id;
    this.scheduleUiStateSave();
    this.notifySelection();
  }

  setActiveTab(tab: "workspace" | "ports"): void {
    if (this.uiState.activeTab === tab) return;
    this.uiState.activeTab = tab;
    this.scheduleUiStateSave();
    this.notifyTab();
  }

  setConsoleSubTab(subTab: ConsoleSubTab): void {
    if (this.uiState.consoleSubTab === subTab) return;
    this.uiState.consoleSubTab = subTab;
    this.scheduleUiStateSave();
    this.notifySubTab();
  }

  setGitViewMode(mode: GitViewMode): void {
    if (this.uiState.gitViewMode === mode) return;
    this.uiState.gitViewMode = mode;
    this.scheduleUiStateSave();
  }

  setGitAllBranches(allBranches: boolean): void {
    if (this.uiState.gitAllBranches === allBranches) return;
    this.uiState.gitAllBranches = allBranches;
    this.scheduleUiStateSave();
  }

  setGitSplitRatio(ratio: number): void {
    const clamped = Math.round(Math.min(0.78, Math.max(0.15, ratio)) * 10000) / 10000;
    if (Math.abs(this.uiState.gitSplitRatio - clamped) < 0.0005) return;
    this.uiState.gitSplitRatio = clamped;
    this.scheduleUiStateSave();
  }

  setTerminalShell(shell: string): void {
    if (this.uiState.terminalShell === shell) return;
    this.uiState.terminalShell = shell;
    this.scheduleUiStateSave();
  }

  setOnlyDevPorts(onlyDev: boolean): void {
    this.uiState.onlyDevPorts = onlyDev;
    this.scheduleUiStateSave();
  }

  setSidebarCollapsed(collapsed: boolean): void {
    if (this.uiState.sidebarCollapsed === collapsed) return;
    this.uiState.sidebarCollapsed = collapsed;
    this.scheduleUiStateSave();
    this.notifySidebarCollapsed();
  }

  toggleSidebarCollapsed(): boolean {
    const next = !this.uiState.sidebarCollapsed;
    this.setSidebarCollapsed(next);
    return next;
  }

  toggleGroupCollapsed(groupId: string): boolean {
    const idx = this.uiState.collapsedGroupIds.indexOf(groupId);
    let collapsed: boolean;
    if (idx >= 0) {
      this.uiState.collapsedGroupIds.splice(idx, 1);
      collapsed = false;
    } else {
      this.uiState.collapsedGroupIds.push(groupId);
      collapsed = true;
    }
    this.scheduleUiStateSave();
    return collapsed;
  }

  isGroupCollapsed(groupId: string): boolean {
    return this.uiState.collapsedGroupIds.includes(groupId);
  }

  setSidebarQuery(query: string): void {
    this.sidebarQuery = query.trim().toLowerCase();
    this.notifyConfig();
  }

  countActive(): { running: number; total: number } {
    let running = 0;
    for (const p of this.config.projects) {
      const st = this.states.get(p.id);
      if (st && (st.status === "running" || st.status === "starting")) {
        running += 1;
      }
    }
    return { running, total: this.config.projects.length };
  }

  async saveConfig(nextConfig: WorkspaceConfig): Promise<void> {
    const normalizedTheme = normalizeThemeId(nextConfig.settings?.theme);
    const sanitizedConfig: WorkspaceConfig = {
      ...nextConfig,
      settings: {
        ...nextConfig.settings,
        theme: normalizedTheme,
      },
    };

    const selfToken: { timerId: number | null } = { timerId: null };
    this.pendingSelfConfigTokens.push(selfToken);

    try {
      await api.saveWorkspaceConfig(sanitizedConfig);
    } catch (err) {
      const idx = this.pendingSelfConfigTokens.indexOf(selfToken);
      if (idx >= 0) {
        this.pendingSelfConfigTokens.splice(idx, 1);
      }
      if (selfToken.timerId !== null) {
        window.clearTimeout(selfToken.timerId);
      }
      throw err;
    }

    // Only arm fallback cleanup AFTER saveWorkspaceConfig resolves so slow saves
    // (e.g. stopping a removed running service for up to stopTimeoutMs) never expire prematurely.
    if (this.pendingSelfConfigTokens.includes(selfToken)) {
      selfToken.timerId = window.setTimeout(() => {
        const idx = this.pendingSelfConfigTokens.indexOf(selfToken);
        if (idx >= 0) {
          this.pendingSelfConfigTokens.splice(idx, 1);
        }
      }, 2500);
    }

    this.config = sanitizedConfig;
    applyThemeToDocument(normalizedTheme);

    const validProjectIds = new Set(sanitizedConfig.projects.map((p) => p.id));
    for (const id of Array.from(this.states.keys())) {
      if (!validProjectIds.has(id)) {
        this.states.delete(id);
      }
    }
    for (const p of sanitizedConfig.projects) {
      if (!this.states.has(p.id)) {
        this.states.set(p.id, defaultStoppedState(p.id));
      }
    }

    const validGroupIds = new Set(sanitizedConfig.groups.map((g) => g.id));
    const prevCollapsedLen = this.uiState.collapsedGroupIds.length;
    this.uiState.collapsedGroupIds = this.uiState.collapsedGroupIds.filter((gid) =>
      validGroupIds.has(gid)
    );
    let uiMutated = this.uiState.collapsedGroupIds.length !== prevCollapsedLen;

    let selectionChanged = false;
    if (
      this.uiState.activeProjectId &&
      !sanitizedConfig.projects.some((p) => p.id === this.uiState.activeProjectId)
    ) {
      this.uiState.activeProjectId = sanitizedConfig.projects[0]?.id ?? null;
      uiMutated = true;
      selectionChanged = true;
    } else if (!this.uiState.activeProjectId && sanitizedConfig.projects.length > 0) {
      this.uiState.activeProjectId = sanitizedConfig.projects[0].id;
      uiMutated = true;
      selectionChanged = true;
    }

    if (uiMutated) {
      this.scheduleUiStateSave();
    }
    this.notifyConfig();
    if (selectionChanged) {
      this.notifySelection();
    }
  }

  consumeSelfConfigEvent(): boolean {
    const token = this.pendingSelfConfigTokens.shift();
    if (token !== undefined) {
      if (token.timerId !== null) {
        window.clearTimeout(token.timerId);
      }
      return true;
    }
    return false;
  }

  getUiMutationEpoch(): number {
    return this.uiMutationEpoch;
  }

  scheduleUiStateSave(): void {
    this.uiMutationEpoch += 1;
    if (this.uiSaveTimer !== null) {
      window.clearTimeout(this.uiSaveTimer);
    }
    this.uiSaveTimer = window.setTimeout(() => {
      this.uiSaveTimer = null;
      api.saveUiState(this.uiState).catch(() => {});
    }, 260);
  }

  async flushUiStateSave(): Promise<void> {
    if (this.uiSaveTimer === null) return;
    window.clearTimeout(this.uiSaveTimer);
    this.uiSaveTimer = null;
    await api.saveUiState(this.uiState).catch(() => {});
  }

  onConfig(fn: Listener): () => void {
    this.configListeners.add(fn);
    return () => this.configListeners.delete(fn);
  }

  onSelection(fn: Listener): () => void {
    this.selectionListeners.add(fn);
    return () => this.selectionListeners.delete(fn);
  }

  onTab(fn: Listener): () => void {
    this.tabListeners.add(fn);
    return () => this.tabListeners.delete(fn);
  }

  onSubTab(fn: Listener): () => void {
    this.subTabListeners.add(fn);
    return () => this.subTabListeners.delete(fn);
  }

  onSidebarCollapsed(fn: Listener): () => void {
    this.sidebarCollapsedListeners.add(fn);
    return () => this.sidebarCollapsedListeners.delete(fn);
  }

  onStateChange(fn: StateChangeListener): () => void {
    this.stateListeners.add(fn);
    return () => this.stateListeners.delete(fn);
  }

  private notifyConfig(): void {
    for (const fn of this.configListeners) fn();
  }

  private notifySelection(): void {
    for (const fn of this.selectionListeners) fn();
  }

  private notifyTab(): void {
    for (const fn of this.tabListeners) fn();
  }

  private notifySubTab(): void {
    for (const fn of this.subTabListeners) fn();
  }

  private notifySidebarCollapsed(): void {
    for (const fn of this.sidebarCollapsedListeners) fn();
  }
}

export function defaultStoppedState(id: string): ProjectRuntimeState {
  return {
    id,
    status: "stopped",
    pid: null,
    startedAtMs: null,
    lastExitCode: null,
    actualPorts: [],
    primaryPort: null,
    accessUrl: null,
    lanReachable: false,
    portShifted: false,
    pendingConflict: null,
    logLineCount: 0,
    buildProgress: null,
  };
}

export const store = new AppStore();
