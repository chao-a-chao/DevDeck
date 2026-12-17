import { api, type PortInfo } from "../api/tauri";
import { store } from "../store";
import { byId, createEl, showToast } from "../utils/dom";
import { IS_MACOS } from "../utils/platform";

export class PortTableView {
  private tbody = byId("ports-tbody");
  private searchInput = byId<HTMLInputElement>("ports-search");
  private onlyDevCheckbox = byId<HTMLInputElement>("ports-only-dev");
  private statsEl = byId("ports-stats");
  private refreshBtn = byId<HTMLButtonElement>("btn-refresh-ports");
  private navBadgeEl = byId("nav-port-count");

  private ports: PortInfo[] = [];
  private pollTimer: number | null = null;
  private refreshPromise: Promise<void> | null = null;
  private rowsDirty = true;

  constructor() {
    this.onlyDevCheckbox.checked = store.uiState.onlyDevPorts;

    this.searchInput.addEventListener("input", () => this.renderRows());
    this.onlyDevCheckbox.addEventListener("change", () => {
      store.setOnlyDevPorts(this.onlyDevCheckbox.checked);
      void this.refresh();
    });
    this.refreshBtn.addEventListener("click", () => void this.refresh());

    // Event delegation on table body
    this.tbody.addEventListener("click", (ev) => {
      void this.handleRowAction(ev);
    });

    store.onTab(() => this.handleTabVisibility());
  }

  syncInitialState(): void {
    this.onlyDevCheckbox.checked = store.uiState.onlyDevPorts;
    if (store.uiState.activeTab === "ports") {
      this.handleTabVisibility();
    } else {
      // Defer background port badge count until after the window open animation finishes
      window.setTimeout(() => {
        if (store.uiState.activeTab !== "ports") {
          void this.refresh();
        }
      }, 260);
    }
  }

  focusSearch(): void {
    if (store.uiState.activeTab === "ports") {
      this.searchInput.focus();
      this.searchInput.select();
    }
  }

  private handleTabVisibility(): void {
    if (store.uiState.activeTab === "ports") {
      if (this.rowsDirty) {
        this.renderRows();
        this.rowsDirty = false;
      }
      void this.refresh();
      if (this.pollTimer === null) {
        this.pollTimer = window.setInterval(() => {
          if (!document.hidden) {
            void this.refresh();
          }
        }, 3000);
      }
    } else if (this.pollTimer !== null) {
      window.clearInterval(this.pollTimer);
      this.pollTimer = null;
    }
  }

  refresh(): Promise<void> {
    if (this.refreshPromise) return this.refreshPromise;
    this.refreshPromise = this.doRefresh().finally(() => {
      this.refreshPromise = null;
    });
    return this.refreshPromise;
  }

  private async doRefresh(): Promise<void> {
    try {
      this.ports = await api.listListeningPorts(this.onlyDevCheckbox.checked);
      this.navBadgeEl.textContent = String(this.ports.length);
      if (store.uiState.activeTab === "ports") {
        this.renderRows();
        this.rowsDirty = false;
      } else {
        this.rowsDirty = true;
      }
    } catch (err) {
      showToast({ kind: "error", title: "扫描端口失败", message: String(err) });
    }
  }

  private renderRows(): void {
    const q = this.searchInput.value.trim().toLowerCase();
    const filtered = q
      ? this.ports.filter(
          (p) =>
            String(p.port).includes(q) ||
            String(p.pid).includes(q) ||
            p.processName.toLowerCase().includes(q) ||
            p.bindAddr.toLowerCase().includes(q) ||
            (p.managedProjectName?.toLowerCase().includes(q) ?? false)
        )
      : this.ports;

    this.statsEl.textContent = `显示 ${filtered.length} / ${this.ports.length} 条 LISTEN`;

    if (filtered.length === 0) {
      const tr = createEl("tr");
      const td = createEl("td", {
        text: q ? "没有匹配过滤条件的监听端口" : "当前未检测到符合条件的 LISTEN 端口",
        attrs: { colspan: "6", style: "text-align:center;color:var(--text-muted);padding:32px;" },
      });
      tr.appendChild(td);
      this.tbody.replaceChildren(tr);
      return;
    }

    const frag = document.createDocumentFragment();
    for (const item of filtered) {
      const tr = createEl("tr");

      // Port
      const tdPort = createEl("td");
      tdPort.appendChild(createEl("span", { className: "port-num", text: `:${item.port}` }));

      // Bind address + IP version
      const tdAddr = createEl("td", { className: "mono-cell" });
      tdAddr.textContent = `${item.bindAddr} (${item.ipVersion})`;

      // PID
      const tdPid = createEl("td", { className: "mono-cell", text: String(item.pid) });

      // Process Name + tooltip full path
      const tdProc = createEl("td", {
        text: item.processName,
        attrs: { title: item.processPath || item.processName },
      });

      // Ownership / Triple Anti-Kill Protection status
      const tdOwner = createEl("td");
      if (item.category === "managed") {
        tdOwner.appendChild(
          createEl("span", {
            className: "tag tag-managed",
            text: `受管项目 · ${item.managedProjectName ?? item.managedProjectId}`,
          })
        );
      } else if (item.category === "docker_wsl") {
        tdOwner.appendChild(
          createEl("span", {
            className: "tag tag-docker",
            text: IS_MACOS ? "🐳 Docker 端口转发" : "🐳 Docker / WSL 映射端口",
            attrs: { title: item.protectionReason ?? "" },
          })
        );
      } else if (item.category === "system") {
        tdOwner.appendChild(
          createEl("span", {
            className: "tag tag-system",
            text: "系统核心进程（受保护）",
            attrs: { title: item.protectionReason ?? "" },
          })
        );
      } else {
        tdOwner.appendChild(
          createEl("span", {
            className: "tag tag-user",
            text: "外部进程",
          })
        );
      }

      // Action column
      const tdAct = createEl("td");
      const actWrap = createEl("div", { className: "row-actions" });

      if (item.category === "managed" && item.managedProjectId) {
        actWrap.appendChild(
          createEl("button", {
            className: "btn btn-ghost btn-xs",
            text: "查看日志",
            attrs: {
              type: "button",
              "data-port-action": "jump-project",
              "data-project-id": item.managedProjectId,
            },
          })
        );
        actWrap.appendChild(
          createEl("button", {
            className: "btn btn-amber btn-xs",
            text: "优雅停止项目",
            attrs: {
              type: "button",
              "data-port-action": "stop-managed",
              "data-project-id": item.managedProjectId,
            },
          })
        );
      } else if (item.canKill) {
        actWrap.appendChild(
          createEl("button", {
            className: "btn btn-danger btn-xs",
            text: "安全终止",
            attrs: {
              type: "button",
              title: "核对进程创建时间防 PID 复用后安全终止",
              "data-port-action": "kill-safe",
              "data-pid": String(item.pid),
              "data-create-time": String(item.createTime),
              "data-proc-name": item.processName,
              "data-port": String(item.port),
            },
          })
        );
      } else {
        actWrap.appendChild(
          createEl("button", {
            className: "btn btn-ghost btn-xs",
            text: item.category === "docker_wsl" ? "请停容器" : "禁止强杀",
            attrs: {
              type: "button",
              disabled: "true",
              title: item.protectionReason ?? "受保护进程，禁止直接强杀",
            },
          })
        );
      }

      tdAct.appendChild(actWrap);
      tr.append(tdPort, tdAddr, tdPid, tdProc, tdOwner, tdAct);
      frag.appendChild(tr);
    }

    this.tbody.replaceChildren(frag);
  }

  private async handleRowAction(ev: MouseEvent): Promise<void> {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-port-action]");
    if (!btn) return;
    const action = btn.dataset.portAction;

    if (action === "jump-project") {
      const projectId = btn.dataset.projectId;
      if (projectId) {
        store.setActiveProject(projectId);
        store.setActiveTab("workspace");
      }
      return;
    }

    if (action === "stop-managed") {
      const projectId = btn.dataset.projectId;
      if (!projectId) return;
      btn.disabled = true;
      try {
        await api.stopProject(projectId);
        showToast({ kind: "success", title: "已优雅停止受管项目", message: "" }, 2200);
        await this.refresh();
      } catch (err) {
        showToast({ kind: "error", title: "停止失败", message: String(err) });
      } finally {
        btn.disabled = false;
      }
      return;
    }

    if (action === "kill-safe") {
      const pid = Number(btn.dataset.pid);
      const createTime = Number(btn.dataset.createTime ?? "0");
      const procName = btn.dataset.procName ?? `PID ${pid}`;
      const port = btn.dataset.port ?? "";

      btn.disabled = true;
      try {
        await api.killProcessSafe(pid, createTime);
        showToast({
          kind: "success",
          title: "进程已安全终止",
          message: `已释放端口 :${port}（${procName} / PID ${pid}）`,
        });
        window.setTimeout(() => void this.refresh(), 220);
      } catch (err) {
        showToast({ kind: "error", title: "终止被拦截或失败", message: String(err) }, 5600);
        btn.disabled = false;
      }
    }
  }
}
