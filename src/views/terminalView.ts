import type { FitAddon } from "@xterm/addon-fit";
import type { ILink, Terminal } from "@xterm/xterm";
import {
  api,
  type GitSummary,
  type ProjectConfig,
  type ShellInfo,
  type TerminalHostStatus,
  type TerminalStreamPayload,
} from "../api/tauri";
import { store } from "../store";
import { byId, copyToClipboard, createEl, showToast } from "../utils/dom";
import { buildXtermTheme, getCurrentThemeId, onThemeChange } from "../utils/theme";
import { DEFAULT_TERMINAL_SHELL, IS_MACOS } from "../utils/platform";
import { findHttpUrls, normalizeExternalUrl } from "../utils/url";

export interface TerminalViewCallbacks {
  onBranchDetected?: () => void;
}

export class TerminalView {
  private paneEl = byId("console-term-pane");
  private adminBadgeEl = byId("term-admin-badge");
  private branchBadgeEl = byId("term-git-branch");
  private cwdEl = byId("term-cwd-text");
  private shellSelectEl = byId<HTMLSelectElement>("term-shell-select");
  private clearBtnEl = byId<HTMLButtonElement>("btn-term-clear");
  private restartBtnEl = byId<HTMLButtonElement>("btn-term-restart");
  private killBtnEl = byId<HTMLButtonElement>("btn-term-kill");

  private authGateEl = byId("term-auth-gate");
  private authTitleEl = byId("term-auth-title");
  private authDescEl = byId("term-auth-desc");
  private authErrEl = byId("term-auth-error");
  private authBtnEl = byId<HTMLButtonElement>("btn-term-authorize");
  private xtermWrapEl = byId("term-xterm-wrap");
  private xtermHostEl = byId("term-xterm-host");

  private callbacks: TerminalViewCallbacks;
  private term: Terminal | null = null;
  private fitAddon: FitAddon | null = null;
  private xtermInitPromise: Promise<Terminal> | null = null;
  private resizeObserver: ResizeObserver | null = null;
  private resizeRafId: number | null = null;
  private ptyResizeDebounceId: number | null = null;
  private lastSyncedPtySize: { projectId: string; cols: number; rows: number } | null = null;

  private hostStatus: TerminalHostStatus | null = null;
  private attachedProjectId: string | null = null;
  private lastProjectContextKey = "";
  private sessionRunning = false;
  private starting = false;
  private disposed = false;
  private attachSeq = 0;
  private branchReqSeq = 0;
  private branchRefreshTimerId: number | null = null;
  private lastKnownBranchKey = "";
  private syncQueued = false;
  private ctrlPressed = false;
  private cleanupModifierListeners: (() => void) | null = null;
  private unsubscribeTheme: (() => void) | null = null;

  constructor(callbacks: TerminalViewCallbacks = {}) {
    this.callbacks = callbacks;
    this.bindControls();

    store.onSelection(() => {
      this.scheduleSync();
    });
    store.onConfig(() => {
      this.handleConfigUpdated();
    });
    store.onTab(() => {
      this.scheduleSync();
    });
    store.onSubTab(() => {
      this.scheduleSync();
    });

    this.unsubscribeTheme = onThemeChange((themeId) => {
      if (this.term) {
        this.term.options.theme = buildXtermTheme(themeId);
      }
    });
  }

  private handleConfigUpdated(): void {
    const active = store.getActiveProject();
    const nextKey = getProjectTerminalContextKey(active);
    if (nextKey === this.lastProjectContextKey) return;
    this.lastProjectContextKey = nextKey;
    if (!active) return;

    this.cwdEl.textContent = active.cwd;
    this.cwdEl.title = active.cwd;
    if (store.uiState.activeTab === "workspace" && store.uiState.consoleSubTab === "terminal") {
      void this.probeProjectGitBranch();
    }
  }

  private scheduleSync(): void {
    this.paneEl.classList.toggle("is-hidden", store.uiState.consoleSubTab !== "terminal");
    if (this.syncQueued) return;
    this.syncQueued = true;
    queueMicrotask(() => {
      this.syncQueued = false;
      void this.syncForCurrentView(false);
    });
  }

  private bindControls(): void {
    this.authBtnEl.addEventListener("click", () => {
      void this.startOrAttachActiveProject(false, true);
    });

    this.shellSelectEl.addEventListener("change", () => {
      const nextShell = this.shellSelectEl.value || DEFAULT_TERMINAL_SHELL;
      store.setTerminalShell(nextShell);
      if (this.hostStatus?.elevatedReady && store.uiState.activeProjectId) {
        void this.startOrAttachActiveProject(true, true);
      }
    });

    this.clearBtnEl.addEventListener("click", () => {
      this.term?.clear();
      const pid = this.attachedProjectId ?? store.uiState.activeProjectId;
      if (pid) {
        void api.clearTerminalBuffer(pid).catch(() => {});
      }
      this.term?.focus();
    });

    this.restartBtnEl.addEventListener("click", () => {
      void this.startOrAttachActiveProject(true, true);
    });

    this.killBtnEl.addEventListener("click", async () => {
      const pid = store.uiState.activeProjectId;
      if (!pid) return;
      try {
        await api.killTerminal(pid);
        this.sessionRunning = false;
        this.syncActionButtons();
        this.term?.writeln(
          `\r\n\x1b[31m[已手动停止${IS_MACOS ? "终端" : "管理员终端"}会话，点击右上角「↻ 重启」可重新拉起]\x1b[0m`
        );
      } catch (err) {
        showToast({ kind: "error", title: "停止终端失败", message: String(err) });
      }
    });

    // Right-click Windows Terminal ergonomics: copy if selected, else paste
    this.xtermHostEl.addEventListener("contextmenu", (ev) => {
      if (!this.term) return;
      ev.preventDefault();
      if (this.term.hasSelection()) {
        const sel = this.term.getSelection();
        this.term.clearSelection();
        void copyToClipboard(sel).then((ok) => {
          if (ok) showToast({ kind: "success", title: "已复制终端文本", message: "" }, 1400);
        });
      } else {
        void this.pasteClipboardIntoTerminal();
      }
    });

    this.xtermHostEl.addEventListener(
      "mousemove",
      (ev) => {
        this.setCtrlPressed(ev.ctrlKey || ev.metaKey);
      },
      { passive: true }
    );

    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === "Control" || ev.key === "Meta" || ev.ctrlKey || ev.metaKey) {
        this.setCtrlPressed(true);
      }
    };
    const onKeyUp = (ev: KeyboardEvent) => {
      if (!ev.ctrlKey && !ev.metaKey) {
        this.setCtrlPressed(false);
      }
    };
    const onBlur = () => {
      this.setCtrlPressed(false);
    };
    const onVisibilityChange = () => {
      if (document.hidden) {
        this.setCtrlPressed(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("blur", onBlur);
    document.addEventListener("visibilitychange", onVisibilityChange);
    this.cleanupModifierListeners = () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("blur", onBlur);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }

  private setCtrlPressed(pressed: boolean): void {
    if (this.ctrlPressed === pressed) return;
    this.ctrlPressed = pressed;
    this.xtermHostEl.classList.toggle("is-ctrl-pressed", pressed);
  }

  private async openTerminalUrl(rawUrl: string): Promise<void> {
    const url = normalizeExternalUrl(rawUrl);
    if (!url) return;
    try {
      await api.openExternalUrl(url);
    } catch (err) {
      showToast({ kind: "error", title: "打开浏览器失败", message: String(err) });
    }
  }

  private ensureXtermInitialized(): Promise<Terminal> {
    if (this.term) {
      return Promise.resolve(this.term);
    }
    if (this.xtermInitPromise) {
      return this.xtermInitPromise;
    }

    this.xtermInitPromise = (async () => {
      const [{ Terminal: TerminalCtor }, { FitAddon: FitAddonCtor }] = await Promise.all([
        import("@xterm/xterm"),
        import("@xterm/addon-fit"),
      ]);

      if (this.disposed) {
        throw new Error("终端视图已销毁");
      }

      const term = new TerminalCtor({
        fontFamily: '"Cascadia Code", "JetBrains Mono", "SF Mono", Consolas, monospace',
        fontSize: 12.5,
        lineHeight: 1.45,
        letterSpacing: 0,
        cursorBlink: true,
        cursorStyle: "bar",
        scrollback: 5000,
        minimumContrastRatio: 4.5,
        allowProposedApi: false,
        theme: buildXtermTheme(getCurrentThemeId()),
        linkHandler: {
          activate: (event, text) => {
            if (event.button !== 0 || !(event.ctrlKey || event.metaKey) || event.altKey) {
              return;
            }
            event.preventDefault();
            void this.openTerminalUrl(text);
          },
        },
      });

      const fitAddon = new FitAddonCtor();
      term.loadAddon(fitAddon);
      term.open(this.xtermHostEl);

      // Ctrl + Left Click on plain/ANSI-colored HTTP(S) URLs inside xterm buffer
      term.registerLinkProvider({
        provideLinks: (bufferLineNumber, callback) => {
          callback(this.detectTerminalLinks(term, bufferLineNumber));
        },
      });

      // Register OSC 633 shell-integration handler emitted by PowerShell prompt:
      // `\x1b]633;DevDeckGit=<branch>|<dirty>|<cwd>\x07`
      term.parser.registerOscHandler(633, (data: string) => {
        if (data.startsWith("DevDeckGit=")) {
          const payload = data.slice("DevDeckGit=".length);
          const parts = payload.split("|");
          const branch = (parts[0] ?? "").trim();
          const dirty = (parts[1] ?? "").trim() === "*";
          const cwd = parts.slice(2).join("|").trim();
          this.applyLiveBranchDisplay(branch || null, dirty);
          if (cwd) {
            this.cwdEl.textContent = cwd;
            this.cwdEl.title = cwd;
          }
          const key = `${branch}|${dirty ? "1" : "0"}`;
          if (key !== this.lastKnownBranchKey) {
            this.lastKnownBranchKey = key;
            this.callbacks.onBranchDetected?.();
          }
        }
        return true;
      });

      // Forward interactive keystrokes to the elevated ConPTY backend
      term.onData((data) => {
        const pid = this.attachedProjectId;
        if (!pid || !this.sessionRunning) return;
        void api.writeTerminalInput(pid, data).catch(() => {});

        // For CMD / Git Bash (without OSC 633), refresh live Git branch shortly after Enter
        if (data.includes("\r") || data.includes("\n")) {
          this.scheduleBranchProbe(550);
        }
      });

      // Windows-friendly Ctrl+C (copy if selection, else SIGINT) & Ctrl+V paste
      term.attachCustomKeyEventHandler((ev: KeyboardEvent) => {
        if (ev.type !== "keydown") return true;
        const key = ev.key.toLowerCase();
        if ((ev.ctrlKey || ev.metaKey) && !ev.altKey && key === "c") {
          if (term.hasSelection()) {
            const sel = term.getSelection();
            term.clearSelection();
            void copyToClipboard(sel);
            return false;
          }
          return true;
        }
        if ((ev.ctrlKey || ev.metaKey) && !ev.altKey && key === "v") {
          void this.pasteClipboardIntoTerminal();
          return false;
        }
        return true;
      });

      // ResizeObserver reflows xterm canvas per frame while debouncing Win32 ConPTY resize by 70ms
      // so sidebar collapse transitions never spam PSReadLine prompt redraws.
      const ro = new ResizeObserver(() => {
        if (store.uiState.activeTab !== "workspace" || store.uiState.consoleSubTab !== "terminal") {
          return;
        }
        if (this.resizeRafId !== null) return;
        this.resizeRafId = window.requestAnimationFrame(() => {
          this.resizeRafId = null;
          this.fitCanvasOnly();
          this.scheduleDebouncedPtyResize(70);
        });
      });
      ro.observe(this.xtermHostEl);

      this.term = term;
      this.fitAddon = fitAddon;
      this.resizeObserver = ro;
      return term;
    })().catch((err) => {
      this.xtermInitPromise = null;
      throw err;
    });

    return this.xtermInitPromise;
  }

  private async pasteClipboardIntoTerminal(): Promise<void> {
    if (!this.term || !this.attachedProjectId || !this.sessionRunning) return;
    try {
      const text = await navigator.clipboard.readText();
      if (text) {
        this.term.paste(text);
      }
    } catch {
      // Clipboard API may be unavailable if unfocused
    }
  }

  private fitCanvasOnly(): { cols: number; rows: number } {
    if (!this.term || !this.fitAddon) {
      return { cols: 110, rows: 28 };
    }
    try {
      this.fitAddon.fit();
    } catch {
      // Ignore transient zero-rect layout while hidden
    }
    const cols = Math.max(24, this.term.cols || 110);
    const rows = Math.max(8, this.term.rows || 28);
    return { cols, rows };
  }

  private syncPtySizeNow(cols: number, rows: number): void {
    const pid = this.attachedProjectId;
    if (!pid || !this.sessionRunning) return;
    if (
      this.lastSyncedPtySize &&
      this.lastSyncedPtySize.projectId === pid &&
      this.lastSyncedPtySize.cols === cols &&
      this.lastSyncedPtySize.rows === rows
    ) {
      return;
    }
    this.lastSyncedPtySize = { projectId: pid, cols, rows };
    void api.resizeTerminal(pid, cols, rows).catch(() => {});
  }

  private clearDebouncedPtyResize(): void {
    if (this.ptyResizeDebounceId !== null) {
      window.clearTimeout(this.ptyResizeDebounceId);
      this.ptyResizeDebounceId = null;
    }
  }

  private scheduleDebouncedPtyResize(delayMs: number): void {
    this.clearDebouncedPtyResize();
    this.ptyResizeDebounceId = window.setTimeout(() => {
      this.ptyResizeDebounceId = null;
      if (store.uiState.activeTab !== "workspace" || store.uiState.consoleSubTab !== "terminal") {
        return;
      }
      const { cols, rows } = this.fitCanvasOnly();
      this.syncPtySizeNow(cols, rows);
    }, delayMs);
  }

  private fitAndSyncPtySize(): { cols: number; rows: number } {
    this.clearDebouncedPtyResize();
    const { cols, rows } = this.fitCanvasOnly();
    this.syncPtySizeNow(cols, rows);
    return { cols, rows };
  }

  refreshOnWakeOrFocus(): void {
    if (store.uiState.activeTab !== "workspace" || store.uiState.consoleSubTab !== "terminal") {
      return;
    }
    void this.probeProjectGitBranch();
    if (this.attachedProjectId && this.sessionRunning) {
      window.requestAnimationFrame(() => {
        this.fitAndSyncPtySize();
      });
    }
  }

  private async syncForCurrentView(allowUacPrompt: boolean): Promise<void> {
    const isVisible =
      store.uiState.activeTab === "workspace" &&
      store.uiState.consoleSubTab === "terminal" &&
      Boolean(store.uiState.activeProjectId);

    this.paneEl.classList.toggle("is-hidden", store.uiState.consoleSubTab !== "terminal");

    if (!isVisible) {
      this.clearDebouncedPtyResize();
      if (this.attachedProjectId !== null) {
        this.attachedProjectId = null;
        this.lastSyncedPtySize = null;
        await api.detachTerminalStream().catch(() => {});
      }
      return;
    }

    const project = store.getActiveProject();
    if (!project) return;

    this.lastProjectContextKey = getProjectTerminalContextKey(project);
    this.cwdEl.textContent = project.cwd;
    this.cwdEl.title = project.cwd;
    this.lastKnownBranchKey = "";

    // Load live git branch immediately for the terminal header
    void this.probeProjectGitBranch();

    // Query elevated host status & available shells
    try {
      const status = await api.getTerminalHostStatus(project.id);
      this.hostStatus = status;
      this.populateShellOptions(status.availableShells);
      this.syncAdminBadge(status);

      if (status.elevatedReady) {
        // Host is already Administrator (either DevDeck runs as Admin or single UAC already approved)
        await this.startOrAttachActiveProject(false, false);
      } else if (allowUacPrompt) {
        await this.startOrAttachActiveProject(false, true);
      } else {
        this.showAuthGate(null);
      }
    } catch (err) {
      this.showAuthGate(`检测管理员终端环境失败: ${String(err)}`);
    }
  }

  private populateShellOptions(shells: ShellInfo[]): void {
    if (!shells.length) return;
    const desired = store.uiState.terminalShell || DEFAULT_TERMINAL_SHELL;
    const frag = document.createDocumentFragment();
    let hasDesired = false;
    for (const s of shells) {
      if (s.id === desired) hasDesired = true;
      frag.appendChild(
        createEl("option", {
          text: s.label,
          attrs: { value: s.id },
        })
      );
    }
    this.shellSelectEl.replaceChildren(frag);
    this.shellSelectEl.value = hasDesired ? desired : shells[0].id;
  }

  private syncAdminBadge(status: TerminalHostStatus | null): void {
    if (IS_MACOS) {
      // macOS has no UAC: the terminal is a native PTY running as the current user.
      this.adminBadgeEl.textContent = "● 本机终端";
      this.adminBadgeEl.classList.add("is-elevated");
      this.adminBadgeEl.title = "本机用户终端（zsh / bash），在项目目录内直接运行";
      return;
    }
    if (status?.elevatedReady) {
      this.adminBadgeEl.textContent = "🛡 管理员";
      this.adminBadgeEl.classList.add("is-elevated");
      this.adminBadgeEl.title = status.processElevated
        ? "当前 DevDeck 以管理员运行，终端已具备完整管理员权限"
        : "已通过 Windows UAC 授权的隔离管理员终端宿主运行";
    } else {
      this.adminBadgeEl.textContent = "🛡 待授权管理员";
      this.adminBadgeEl.classList.remove("is-elevated");
      this.adminBadgeEl.title = "终端强制要求管理员权限，点击下方授权按钮通过 UAC 启动";
    }
  }

  private showAuthGate(errorMessage: string | null): void {
    this.authGateEl.classList.remove("is-hidden");
    this.xtermWrapEl.classList.add("is-hidden");
    this.sessionRunning = false;
    this.syncActionButtons();

    this.authTitleEl.textContent = IS_MACOS ? "启动交互终端" : "启动管理员权限交互终端";
    this.authDescEl.textContent = IS_MACOS
      ? "在项目目录内启动本机用户终端（zsh / bash / fish），退出 DevDeck 时自动关闭。"
      : "终端强制以 Windows 管理员身份运行。首次开启会弹出一次系统 UAC 授权以启动受保护的隔离终端宿主，本次会话内所有项目共享该权限，退出 DevDeck 时自动关闭。";

    if (errorMessage) {
      this.authErrEl.textContent = errorMessage;
      this.authErrEl.classList.remove("is-hidden");
    } else {
      this.authErrEl.textContent = "";
      this.authErrEl.classList.add("is-hidden");
    }
  }

  private showTerminalSurface(): void {
    this.authGateEl.classList.add("is-hidden");
    this.xtermWrapEl.classList.remove("is-hidden");
  }

  private syncActionButtons(): void {
    const ready = Boolean(this.hostStatus?.elevatedReady);
    this.clearBtnEl.disabled = !ready || !this.term;
    this.restartBtnEl.disabled = this.starting || !store.uiState.activeProjectId;
    this.killBtnEl.disabled = !this.sessionRunning;
  }

  private async startOrAttachActiveProject(
    forceRestart: boolean,
    userInitiated: boolean
  ): Promise<void> {
    const project = store.getActiveProject();
    if (!project) return;
    if (this.starting && !forceRestart) return;

    const seq = ++this.attachSeq;
    this.starting = true;
    this.authBtnEl.disabled = true;
    this.authBtnEl.textContent = userInitiated
      ? IS_MACOS
        ? "正在启动终端..."
        : "正在等待 UAC 管理员授权..."
      : IS_MACOS
      ? "正在连接终端..."
      : "正在连接管理员终端...";
    this.syncActionButtons();

    try {
      // Ensure xterm chunk is loaded & mounted so we can measure exact cols/rows
      this.showTerminalSurface();
      const term = await this.ensureXtermInitialized();
      if (
        seq !== this.attachSeq ||
        store.uiState.activeTab !== "workspace" ||
        store.uiState.consoleSubTab !== "terminal"
      ) {
        return;
      }

      const { cols, rows } = this.fitCanvasOnly();
      const shell = this.shellSelectEl.value || store.uiState.terminalShell || DEFAULT_TERMINAL_SHELL;

      if (forceRestart || this.attachedProjectId !== project.id) {
        term.reset();
        this.lastSyncedPtySize = null;
      }

      const info = await api.startOrAttachTerminal(
        project.id,
        shell,
        cols,
        rows,
        forceRestart,
        (payload) => {
          if (seq !== this.attachSeq) return;
          this.handleStreamPayload(payload);
        }
      );

      if (seq !== this.attachSeq) return;

      this.attachedProjectId = project.id;
      this.lastSyncedPtySize = { projectId: project.id, cols, rows };
      this.sessionRunning = info.running;
      if (this.hostStatus) {
        this.hostStatus = { ...this.hostStatus, elevatedReady: true };
      } else {
        this.hostStatus = {
          elevatedReady: true,
          processElevated: false,
          activeSessionIds: [project.id],
          availableShells: [],
        };
      }
      this.syncAdminBadge(this.hostStatus);
      this.shellSelectEl.value = info.shell;
      this.showTerminalSurface();
      this.syncActionButtons();

      window.requestAnimationFrame(() => {
        if (seq !== this.attachSeq) return;
        this.fitAndSyncPtySize();
        term.focus();
      });
    } catch (err) {
      if (seq !== this.attachSeq) return;
      const msg = String(err);
      this.attachedProjectId = null;
      this.sessionRunning = false;
      if (!this.hostStatus?.elevatedReady) {
        this.showAuthGate(msg);
      } else {
        showToast({ kind: "error", title: IS_MACOS ? "启动终端失败" : "启动管理员终端失败", message: msg });
      }
    } finally {
      if (seq === this.attachSeq) {
        this.starting = false;
        this.authBtnEl.disabled = false;
        this.authBtnEl.textContent = IS_MACOS ? "启动终端" : "🛡 授权并启动管理员终端";
        this.syncActionButtons();
      }
    }
  }

  private handleStreamPayload(payload: TerminalStreamPayload): void {
    const term = this.term;
    if (!term) return;
    switch (payload.type) {
      case "snapshot":
        term.reset();
        if (payload.data) {
          term.write(payload.data);
        }
        this.sessionRunning = payload.running;
        if (!payload.running && payload.exitCode !== null) {
          term.writeln(
            `\r\n\x1b[33m[${IS_MACOS ? "终端" : "管理员终端"}已退出，退出码 ${payload.exitCode}，点击「↻ 重启」可重新启动]\x1b[0m`
          );
        }
        this.syncActionButtons();
        break;
      case "data":
        if (payload.data) {
          term.write(payload.data);
        }
        break;
      case "exited":
        this.sessionRunning = false;
        this.syncActionButtons();
        term.writeln(
          `\r\n\x1b[33m[${IS_MACOS ? "终端" : "管理员终端"}进程已退出${
            payload.exitCode !== null ? `（退出码 ${payload.exitCode}）` : ""
          }，点击右上角「↻ 重启」可重新启动]\x1b[0m`
        );
        break;
      case "error":
        this.sessionRunning = false;
        this.syncActionButtons();
        term.writeln(`\r\n\x1b[31m[终端错误] ${payload.message}\x1b[0m`);
        break;
    }
  }

  private scheduleBranchProbe(delayMs: number): void {
    if (this.branchRefreshTimerId !== null) {
      window.clearTimeout(this.branchRefreshTimerId);
    }
    this.branchRefreshTimerId = window.setTimeout(() => {
      this.branchRefreshTimerId = null;
      void this.probeProjectGitBranch();
    }, delayMs);
  }

  private async probeProjectGitBranch(): Promise<void> {
    const projectId = store.uiState.activeProjectId;
    if (!projectId) return;
    const seq = ++this.branchReqSeq;

    try {
      const summary: GitSummary = await api.getProjectGitSummary(projectId);
      if (seq !== this.branchReqSeq || projectId !== store.uiState.activeProjectId) return;

      if (summary.availability === "ok") {
        const label = summary.detached
          ? `@${(summary.headOid ?? "detached").slice(0, 7)}`
          : summary.head ?? "HEAD";
        const dirty = summary.repoChangedCount > 0;
        this.applyLiveBranchDisplay(label, dirty);
        const key = [
          label,
          summary.headOid ?? "",
          summary.repoStagedCount,
          summary.repoUnstagedCount,
          summary.repoUntrackedCount,
          summary.repoConflictedCount,
          summary.ahead,
          summary.behind,
        ].join("|");
        if (this.lastKnownBranchKey && key !== this.lastKnownBranchKey) {
          this.callbacks.onBranchDetected?.();
        }
        this.lastKnownBranchKey = key;
      } else {
        this.applyLiveBranchDisplay(null, false);
      }
    } catch {
      // Ignore transient git probe errors
    }
  }

  private applyLiveBranchDisplay(branch: string | null, dirty: boolean): void {
    if (!branch) {
      this.branchBadgeEl.textContent = "非 Git 目录";
      this.branchBadgeEl.classList.add("is-muted");
      this.branchBadgeEl.classList.remove("is-dirty");
      this.branchBadgeEl.title = "当前目录未检测到 Git 仓库";
      return;
    }

    this.branchBadgeEl.textContent = dirty ? `⎇ ${branch} *` : `⎇ ${branch}`;
    this.branchBadgeEl.classList.remove("is-muted");
    this.branchBadgeEl.classList.toggle("is-dirty", dirty);
    this.branchBadgeEl.title = dirty
      ? `当前分支 ${branch}（存在未提交改动）`
      : `当前分支 ${branch}（工作区干净）`;
  }

  private detectTerminalLinks(term: Terminal, bufferLineNumber: number): ILink[] | undefined {
    const buffer = term.buffer.active;
    const clickedRow = bufferLineNumber - 1;
    if (!buffer.getLine(clickedRow)) return undefined;

    // Expand across soft-wrapped rows belonging to the same logical line
    let startRow = clickedRow;
    while (startRow > 0 && clickedRow - startRow < 16) {
      const cur = buffer.getLine(startRow);
      if (!cur || !cur.isWrapped) break;
      startRow--;
    }

    let endRow = clickedRow;
    while (endRow + 1 < buffer.length && endRow - startRow < 32) {
      const next = buffer.getLine(endRow + 1);
      if (!next || !next.isWrapped) break;
      endRow++;
    }

    let logicalText = "";
    const charStartPos: Array<{ x: number; y: number }> = [];
    const charEndPos: Array<{ x: number; y: number }> = [];
    const cellBuf = buffer.getNullCell();

    for (let row = startRow; row <= endRow; row++) {
      const line = buffer.getLine(row);
      if (!line) continue;

      let lastNonEmptyCol = line.length - 1;
      while (lastNonEmptyCol >= 0) {
        const cell = line.getCell(lastNonEmptyCol, cellBuf);
        if (cell && cell.getWidth() !== 0 && cell.getChars() !== "") {
          break;
        }
        lastNonEmptyCol--;
      }

      for (let col = 0; col <= lastNonEmptyCol; col++) {
        const cell = line.getCell(col, cellBuf);
        if (!cell) continue;
        const width = cell.getWidth();
        if (width === 0) continue; // Second half of a wide (CJK/emoji) cell
        const chars = cell.getChars() || " ";
        const startPos = { x: col + 1, y: row + 1 };
        const endPos = { x: col + width, y: row + 1 };
        for (let k = 0; k < chars.length; k++) {
          charStartPos.push(startPos);
          charEndPos.push(endPos);
        }
        logicalText += chars;
      }
    }

    const matches = findHttpUrls(logicalText);
    if (matches.length === 0) return undefined;

    const links: ILink[] = [];
    for (const m of matches) {
      const start = charStartPos[m.start];
      const end = charEndPos[m.end - 1];
      if (!start || !end) continue;
      if (bufferLineNumber < start.y || bufferLineNumber > end.y) continue;

      const link: ILink = {
        range: { start, end },
        text: m.url,
        decorations: {
          underline: true,
          pointerCursor: true,
        },
        activate: (event, text) => {
          if (event.button !== 0 || !(event.ctrlKey || event.metaKey) || event.altKey) {
            return;
          }
          event.preventDefault();
          void this.openTerminalUrl(text);
        },
        hover: (event) => {
          this.setCtrlPressed(event.ctrlKey || event.metaKey);
        },
      };
      links.push(link);
    }

    return links.length > 0 ? links : undefined;
  }

  dispose(): void {
    this.disposed = true;
    this.clearDebouncedPtyResize();
    if (this.resizeRafId !== null) {
      window.cancelAnimationFrame(this.resizeRafId);
      this.resizeRafId = null;
    }
    this.cleanupModifierListeners?.();
    this.cleanupModifierListeners = null;
    this.unsubscribeTheme?.();
    this.unsubscribeTheme = null;
    this.resizeObserver?.disconnect();
    this.term?.dispose();
  }
}

function getProjectTerminalContextKey(proj: ProjectConfig | undefined): string {
  if (!proj) return "";
  return `${proj.id}\0${proj.cwd}\0${proj.extraPaths.join(";")}`;
}
