import {
  api,
  type ProjectConfig,
  type ProjectGroup,
  type ProjectRuntimeState,
} from "./api/tauri";
import { store } from "./store";
import { byId, copyToClipboard, createEl, showToast } from "./utils/dom";
import { applyPlatformToDocument, shortcut } from "./utils/platform";
import { normalizeExternalUrl } from "./utils/url";
import { GitView } from "./views/gitView";
import { LogView } from "./views/logView";
import { PortTableView } from "./views/portTable";
import { ModalManager } from "./views/projectModal";
import { SidebarView } from "./views/sidebar";
import { TerminalView } from "./views/terminalView";

function nextAnimationFrame(): Promise<void> {
  return new Promise((resolve) => {
    window.requestAnimationFrame(() => resolve());
  });
}

async function bootstrap(): Promise<void> {
  // Tag <html data-platform> and rewrite static Ctrl+X hints to ⌘X on macOS before first paint
  applyPlatformToDocument();
  const appRoot = byId("app");
  const navTabs = byId("nav-tabs");
  const navWorkspaceTab = byId<HTMLButtonElement>("nav-tab-workspace");
  const panelWorkspace = byId("panel-workspace");
  const panelPorts = byId("panel-ports");
  const btnToggleSidebar = byId<HTMLButtonElement>("btn-toggle-sidebar");
  const btnSidebarAdd = byId<HTMLButtonElement>("btn-sidebar-add");
  const sidebarAddMenu = byId("sidebar-add-menu");
  const btnWinMinimize = byId<HTMLButtonElement>("btn-win-minimize");
  const btnWinMaximize = byId<HTMLButtonElement>("btn-win-maximize");
  const btnWinClose = byId<HTMLButtonElement>("btn-win-close");
  const contextMenuEl = byId("app-context-menu");
  const modalDialogEl = byId<HTMLDialogElement>("modal-dialog");

  let maximizeSyncQueued = false;
  const syncMaximizeState = async (): Promise<void> => {
    try {
      const maximized = await api.isWindowMaximized();
      btnWinMaximize.dataset.maximized = String(maximized);
      const label = maximized ? "向下还原" : "最大化";
      btnWinMaximize.title = label;
      btnWinMaximize.setAttribute("aria-label", label);
      document.documentElement.classList.toggle("is-maximized", maximized);
    } catch (_) {
      // ignore transient window query errors
    }
  };

  const scheduleSyncMaximizeState = () => {
    if (maximizeSyncQueued) return;
    maximizeSyncQueued = true;
    window.requestAnimationFrame(() => {
      maximizeSyncQueued = false;
      void syncMaximizeState();
    });
  };

  const modals = new ModalManager();
  new SidebarView({
    onEditGroup: (grp) => modals.openGroupModal(grp),
  });
  const logView = new LogView({
    onEditProject: (proj) => modals.openProjectModal(proj),
  });
  let terminalView!: TerminalView;
  const gitView = new GitView({
    modals,
    onGitMutated: () => terminalView?.refreshOnWakeOrFocus(),
  });
  terminalView = new TerminalView({
    onBranchDetected: () => gitView.refreshHeaderSummary(),
  });
  const portTable = new PortTableView();

  // Sidebar collapse sync
  const renderSidebarCollapsed = () => {
    const collapsed = store.uiState.sidebarCollapsed;
    document.documentElement.classList.toggle("is-sidebar-collapsed", collapsed);
    btnToggleSidebar.setAttribute("aria-expanded", String(!collapsed));
    btnToggleSidebar.title = collapsed ? `展开侧边栏 (${shortcut("B")})` : `折叠侧边栏 (${shortcut("B")})`;
  };

  btnToggleSidebar.addEventListener("click", () => {
    store.toggleSidebarCollapsed();
  });

  // Collapsed-state chrome buttons across workspace/empty/ports headers
  appRoot.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-chrome-action]");
    if (!btn) return;
    const action = btn.dataset.chromeAction;
    if (action === "expand-sidebar") {
      store.setSidebarCollapsed(false);
    } else if (action === "open-settings") {
      modals.openSettingsModal();
    }
  });

  // Sidebar [+] add menu popover (添加本地项目 / 新建工作分组)
  let addMenuOpen = false;
  const closeAddMenu = () => {
    if (!addMenuOpen) return;
    addMenuOpen = false;
    sidebarAddMenu.classList.add("is-hidden");
    btnSidebarAdd.setAttribute("aria-expanded", "false");
  };

  btnSidebarAdd.addEventListener("click", (ev) => {
    ev.stopPropagation();
    addMenuOpen = !addMenuOpen;
    sidebarAddMenu.classList.toggle("is-hidden", !addMenuOpen);
    btnSidebarAdd.setAttribute("aria-expanded", String(addMenuOpen));
  });

  sidebarAddMenu.addEventListener("click", (ev) => {
    const item = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-add-action]");
    if (!item) return;
    const action = item.dataset.addAction;
    closeAddMenu();
    if (action === "project") {
      modals.openProjectModal();
    } else if (action === "group") {
      modals.openGroupModal();
    }
  });

  // Header & Empty-State buttons
  byId("btn-empty-add-project").addEventListener("click", () => modals.openProjectModal());
  byId("btn-open-settings").addEventListener("click", () => modals.openSettingsModal());

  // Integrated custom frameless window controls
  btnWinMinimize.addEventListener("click", () => {
    void api.minimizeWindow().catch((err) => {
      console.error("[DevDeck] minimizeWindow failed:", err);
    });
  });
  btnWinMaximize.addEventListener("click", () => {
    void api
      .toggleMaximizeWindow()
      .then(() => syncMaximizeState())
      .catch((err) => {
        console.error("[DevDeck] toggleMaximizeWindow failed:", err);
      });
  });
  btnWinClose.addEventListener("click", () => {
    void api.closeWindow().catch((err) => {
      console.error("[DevDeck] closeWindow failed:", err);
    });
  });

  // Primary view segmented control (工作台 | 端口 N)
  navTabs.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-tab]");
    if (!btn) return;
    const tab = btn.dataset.tab === "ports" ? "ports" : "workspace";
    store.setActiveTab(tab);
  });

  const renderTab = () => {
    const active = store.uiState.activeTab;
    navTabs.dataset.activeTab = active;
    panelWorkspace.classList.toggle("is-hidden", active !== "workspace");
    panelPorts.classList.toggle("is-hidden", active !== "ports");
    navTabs.querySelectorAll<HTMLButtonElement>(".nav-tab").forEach((btn) => {
      const isMatch = btn.dataset.tab === active;
      btn.classList.toggle("is-active", isMatch);
      btn.setAttribute("aria-selected", String(isMatch));
    });
  };

  const renderSummaryTooltips = () => {
    const { running, total } = store.countActive();
    navWorkspaceTab.title = `工作台 · 运行中 ${running} / ${total} 个服务`;
    navWorkspaceTab.classList.toggle("has-running", running > 0);

    const s = store.config.settings;
    if (s.minimizeToTray && s.releaseWebviewOnTray) {
      btnWinClose.title = "关闭到托盘（释放 WebView2，<10MB 驻留）";
    } else if (s.minimizeToTray) {
      btnWinClose.title = "隐藏到托盘";
    } else {
      btnWinClose.title = "关闭并退出 DevDeck";
    }
  };

  store.onTab(renderTab);
  store.onSidebarCollapsed(renderSidebarCollapsed);
  store.onConfig(renderSummaryTooltips);
  store.onStateChange(renderSummaryTooltips);

  // Custom right-click context menu (supports text/link copy, project rows, group headers, and general refresh)
  let contextTargetProject: ProjectConfig | null = null;
  let contextTargetGroup: ProjectGroup | null = null;
  let contextSelectedText: string | null = null;
  let contextTargetLinkUrl: string | null = null;
  let contextMenuOpen = false;

  const closeContextMenu = () => {
    if (!contextMenuOpen) return;
    contextMenuOpen = false;
    contextTargetProject = null;
    contextTargetGroup = null;
    contextSelectedText = null;
    contextTargetLinkUrl = null;
    contextMenuEl.classList.add("is-hidden");
    contextMenuEl.replaceChildren();
  };

  const refreshWorkbench = async () => {
    try {
      await store.flushUiStateSave();
      const epochBefore = store.getUiMutationEpoch();
      const snap = await api.getWorkspaceSnapshot();
      store.hydrate(snap, {
        preserveUnsavedUiState: store.getUiMutationEpoch() !== epochBefore,
      });
      if (store.uiState.activeTab === "ports") {
        await portTable.refresh();
      } else {
        gitView.refreshOnWakeOrFocus();
        terminalView.refreshOnWakeOrFocus();
      }
      showToast({ kind: "success", title: "已刷新", message: "" }, 1600);
    } catch (err) {
      showToast({ kind: "error", title: "刷新失败", message: String(err) });
    }
  };

  const appendCtxItem = (
    frag: DocumentFragment,
    action: string,
    icon: string,
    label: string,
    danger = false
  ) => {
    const btn = createEl("button", {
      className: `context-menu-item${danger ? " is-danger" : ""}`,
      attrs: { type: "button", role: "menuitem", "data-ctx-action": action },
    });
    btn.append(
      createEl("span", { className: "context-menu-icon", text: icon }),
      createEl("span", { className: "context-menu-label", text: label })
    );
    frag.appendChild(btn);
  };

  const openContextMenu = (
    x: number,
    y: number,
    project: ProjectConfig | null,
    group: ProjectGroup | null,
    selectedText: string | null,
    linkUrl: string | null
  ) => {
    contextTargetProject = project;
    contextTargetGroup = group;
    contextSelectedText = selectedText;
    contextTargetLinkUrl = linkUrl;
    contextMenuOpen = true;

    const frag = document.createDocumentFragment();

    if (linkUrl || selectedText) {
      if (linkUrl) {
        appendCtxItem(frag, "open-link", "↗", "打开链接");
        appendCtxItem(frag, "copy-link", "⧉", "复制链接地址");
      }
      if (selectedText) {
        appendCtxItem(frag, "copy-selection", "⧉", "复制选中文本");
      }
      frag.appendChild(createEl("div", { className: "context-menu-sep" }));
    }

    if (group) {
      appendCtxItem(frag, "start-group", "▶", `一键全启「${group.name}」`);
      appendCtxItem(frag, "stop-group", "■", `一键全停「${group.name}」`);
      appendCtxItem(frag, "edit-group", "✎", "编辑分组");
      frag.appendChild(createEl("div", { className: "context-menu-sep" }));
      appendCtxItem(frag, "refresh", "↻", "刷新");
    } else if (project) {
      appendCtxItem(frag, "edit-project", "⚙", "编辑项目配置");
      appendCtxItem(frag, "refresh", "↻", "刷新");
      frag.appendChild(createEl("div", { className: "context-menu-sep" }));
      appendCtxItem(frag, "delete-project", "✕", "从列表删除", true);
    } else {
      appendCtxItem(frag, "refresh", "↻", "刷新");
    }

    contextMenuEl.replaceChildren(frag);
    contextMenuEl.classList.remove("is-hidden");
    contextMenuEl.style.left = "0px";
    contextMenuEl.style.top = "0px";

    const rect = contextMenuEl.getBoundingClientRect();
    const maxX = Math.max(8, window.innerWidth - rect.width - 8);
    const maxY = Math.max(8, window.innerHeight - rect.height - 8);
    contextMenuEl.style.left = `${Math.min(x, maxX)}px`;
    contextMenuEl.style.top = `${Math.min(y, maxY)}px`;
  };

  // Prevent clicking inside custom context menu from collapsing active text selection
  contextMenuEl.addEventListener("mousedown", (ev) => {
    ev.preventDefault();
  });

  contextMenuEl.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ctx-action]");
    if (!btn) return;
    const action = btn.dataset.ctxAction;
    const targetProject = contextTargetProject;
    const targetGroup = contextTargetGroup;
    const targetSelectedText = contextSelectedText;
    const targetLinkUrl = contextTargetLinkUrl;
    closeContextMenu();

    if (action === "open-link" && targetLinkUrl) {
      void api.openExternalUrl(targetLinkUrl).catch((err) => {
        showToast({ kind: "error", title: "打开浏览器失败", message: String(err) });
      });
    } else if (action === "copy-link" && targetLinkUrl) {
      void copyToClipboard(targetLinkUrl).then((ok) => {
        if (ok) showToast({ kind: "success", title: "已复制链接地址", message: "" }, 1400);
      });
    } else if (action === "copy-selection" && targetSelectedText) {
      void copyToClipboard(targetSelectedText).then((ok) => {
        if (ok) showToast({ kind: "success", title: "已复制选中文本", message: "" }, 1400);
      });
    } else if (action === "refresh") {
      void refreshWorkbench();
    } else if (action === "edit-project" && targetProject) {
      modals.openProjectModal(targetProject);
    } else if (action === "delete-project" && targetProject) {
      modals.openDeleteProjectConfirm(targetProject);
    } else if (action === "edit-group" && targetGroup) {
      modals.openGroupModal(targetGroup);
    } else if (action === "start-group" && targetGroup) {
      void api.startGroup(targetGroup.id).catch((err) => {
        showToast({ kind: "error", title: "启动分组失败", message: String(err) });
      });
    } else if (action === "stop-group" && targetGroup) {
      void api.stopGroup(targetGroup.id).catch((err) => {
        showToast({ kind: "error", title: "停止分组失败", message: String(err) });
      });
    }
  });

  document.addEventListener("contextmenu", (ev) => {
    const target = ev.target as HTMLElement | null;
    if (!target) return;

    // Preserve native text input menu and TerminalView's custom copy/paste right-click
    if (
      target.closest("#term-xterm-host") ||
      target.closest("input, textarea, [contenteditable='true']")
    ) {
      closeContextMenu();
      return;
    }

    // Native <dialog> renders in browser #top-layer above custom z-index menus; intercept cleanly
    if (modalDialogEl.open) {
      ev.preventDefault();
      closeContextMenu();
      return;
    }

    ev.preventDefault();
    closeAddMenu();

    const rawSelection = window.getSelection()?.toString() ?? "";
    const selectedText = rawSelection.trim().length > 0 ? rawSelection : null;
    const linkEl = target.closest<HTMLElement>(".log-link[data-url]");
    const linkUrl = linkEl?.dataset.url ? normalizeExternalUrl(linkEl.dataset.url) : null;

    const groupHeader = target.closest<HTMLElement>(".group-header[data-group-id]");
    const group = groupHeader?.dataset.groupId
      ? store.getGroup(groupHeader.dataset.groupId) ?? null
      : null;
    const card = group ? null : target.closest<HTMLElement>(".project-card[data-project-id]");
    const project = card?.dataset.projectId ? store.getProject(card.dataset.projectId) ?? null : null;
    openContextMenu(ev.clientX, ev.clientY, project, group, selectedText, linkUrl);
  });

  document.addEventListener("mousedown", (ev) => {
    const targetNode = ev.target as Node;
    if (contextMenuOpen && !contextMenuEl.contains(targetNode)) {
      closeContextMenu();
    }
    if (
      addMenuOpen &&
      !sidebarAddMenu.contains(targetNode) &&
      !btnSidebarAdd.contains(targetNode)
    ) {
      closeAddMenu();
    }
  });
  window.addEventListener("blur", () => {
    closeContextMenu();
    closeAddMenu();
  });
  window.addEventListener("resize", () => {
    closeContextMenu();
    closeAddMenu();
  });
  document.addEventListener(
    "scroll",
    () => {
      closeContextMenu();
      closeAddMenu();
    },
    { capture: true, passive: true }
  );

  // Unified Desktop Keyboard Shortcuts (Spec 6.1)
  window.addEventListener("keydown", (ev) => {
    if (ev.defaultPrevented) return;
    const target = ev.target as HTMLElement | null;
    const inTerminal = Boolean(target?.closest("#term-xterm-host"));
    const modalOpen = modalDialogEl.open;
    const key = ev.key.toLowerCase();
    const mod = ev.ctrlKey || ev.metaKey;

    if (mod && !ev.altKey && !ev.shiftKey && key === "f") {
      if (modalOpen) return;
      if (store.uiState.activeTab === "ports") {
        ev.preventDefault();
        if (!ev.repeat) portTable.focusSearch();
      } else if (store.uiState.activeTab === "workspace" && store.uiState.consoleSubTab !== "terminal") {
        ev.preventDefault();
        if (ev.repeat) return;
        if (store.uiState.consoleSubTab === "git") {
          gitView.focusSearch();
        } else {
          logView.focusSearch();
        }
      }
    } else if (mod && !ev.altKey && !ev.shiftKey && key === "b") {
      if (modalOpen || inTerminal) return;
      ev.preventDefault();
      if (ev.repeat) return;
      store.toggleSidebarCollapsed();
    } else if (mod && !ev.altKey && !ev.shiftKey && key === "l") {
      if (modalOpen || inTerminal) return;
      if (store.uiState.activeTab === "workspace" && store.uiState.consoleSubTab === "logs") {
        ev.preventDefault();
        if (ev.repeat) return;
        void logView.clearActiveLogs();
      }
    } else if (mod && !ev.altKey && !ev.shiftKey && key === "r") {
      if (modalOpen || inTerminal) return;
      ev.preventDefault();
      if (ev.repeat) return;
      if (store.uiState.activeTab === "workspace") {
        void logView.triggerStartOrRestartActive();
      } else if (store.uiState.activeTab === "ports") {
        void portTable.refresh();
      }
    } else if (ev.key === "Escape") {
      if (modalOpen) return;
      const hadMenuOpen = contextMenuOpen || addMenuOpen;
      closeContextMenu();
      closeAddMenu();
      if (hadMenuOpen) return;
      if (
        target instanceof HTMLInputElement &&
        target.type === "search" &&
        target.value.length > 0
      ) {
        return;
      }
      gitView.closeCommitDrawer();
    }
  });

  // Parallelize event subscriptions + initial workspace snapshot in a single IPC wave
  let hydrated = false;
  const bufferedStates: ProjectRuntimeState[] = [];

  const [, , , , , , snapshot] = await Promise.all([
    api.onProjectStateChanged((state) => {
      if (!hydrated) {
        bufferedStates.push(state);
        return;
      }
      store.updateProjectState(state);
    }),
    api.onWorkspaceConfigChanged(async () => {
      if (store.consumeSelfConfigEvent()) {
        return;
      }
      try {
        const epochBefore = store.getUiMutationEpoch();
        const snap = await api.getWorkspaceSnapshot();
        store.hydrate(snap, {
          preserveUnsavedUiState: store.getUiMutationEpoch() !== epochBefore,
        });
      } catch (_) {
        // ignore transient reload errors
      }
    }),
    api.onToast((notice) => {
      showToast(notice);
    }),
    api.onMainWindowWoken(async () => {
      try {
        await store.flushUiStateSave();
        const epochBefore = store.getUiMutationEpoch();
        const snap = await api.getWorkspaceSnapshot();
        store.hydrate(snap, {
          preserveUnsavedUiState: store.getUiMutationEpoch() !== epochBefore,
        });
        await logView.ensureSubscribedOnWake();
        gitView.refreshOnWakeOrFocus();
        terminalView.refreshOnWakeOrFocus();
        void syncMaximizeState();
        if (store.uiState.activeTab === "ports") {
          void portTable.refresh();
        }
      } catch (_) {
        // ignore transient wake reload errors
      }
    }),
    api.onWindowResized(scheduleSyncMaximizeState),
    api.onWindowFocusChanged((focused) => {
      document.documentElement.classList.toggle("is-window-unfocused", !focused);
      if (focused) {
        gitView.refreshOnWakeOrFocus();
        terminalView.refreshOnWakeOrFocus();
      }
    }),
    api.getWorkspaceSnapshot(),
  ]);

  // Hydrate initial workspace snapshot (applies saved theme + layout before reveal)
  store.hydrate(snapshot);
  hydrated = true;
  for (const st of bufferedStates) {
    store.updateProjectState(st);
  }
  bufferedStates.length = 0;

  // Ensure visible panel content is mounted before revealing the native window
  if (store.uiState.activeTab === "ports") {
    await portTable.refresh();
  } else {
    await logView.waitForInitialPaintReady(90);
  }

  // Wait 2 rAF ticks so WebView2's GPU compositor commits the rendered swapchain frame
  // before Windows DWM begins its window-open animation (zero blank flash / frame drop)
  await nextAnimationFrame();
  await nextAnimationFrame();
  await api.revealMainWindow();
  void syncMaximizeState();

  portTable.syncInitialState();

  // Lightweight 1s uptime clock for currently visible project header
  window.setInterval(() => {
    if (store.uiState.activeTab === "workspace") {
      logView.tickUptime();
    }
  }, 1000);
}

void bootstrap().catch((err) => {
  console.error("[DevDeck] bootstrap failed:", err);
  void api.revealMainWindow().catch(() => {});
  showToast({ kind: "error", title: "初始化工作台失败", message: String(err) });
});
