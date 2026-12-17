import {
  api,
  type AppSettings,
  type DetectedIde,
  type DetectedJdk,
  type GitBranchInfo,
  type GitStashEntry,
  type ProjectConfig,
  type ProjectGroup,
  type ScannedProject,
  type StopCommand,
} from "../api/tauri";
import { store } from "../store";
import {
  byId,
  createEl,
  formatArgsString,
  genId,
  parseArgsString,
  showToast,
} from "../utils/dom";
import { IS_MACOS } from "../utils/platform";
import {
  applyThemeToDocument,
  normalizeThemeId,
  THEME_CATALOG,
  type ThemeId,
  type ThemeMeta,
} from "../utils/theme";

export class ModalManager {
  private dialog = byId<HTMLDialogElement>("modal-dialog");
  private onDialogCloseCleanup: (() => void) | null = null;
  private onCancelOverride: (() => void) | null = null;
  private backdropPointerDown = false;
  private backdropPointerUp = false;
  private closeLocked = false;

  constructor() {
    this.dialog.addEventListener("mousedown", (ev) => {
      this.backdropPointerDown = ev.target === this.dialog && ev.button === 0;
      this.backdropPointerUp = false;
    });
    this.dialog.addEventListener("mouseup", (ev) => {
      this.backdropPointerUp = ev.target === this.dialog && ev.button === 0;
    });
    this.dialog.addEventListener("click", (ev) => {
      const hitBackdrop =
        this.backdropPointerDown && this.backdropPointerUp && ev.target === this.dialog;
      this.backdropPointerDown = false;
      this.backdropPointerUp = false;
      if (hitBackdrop) {
        this.requestCancel();
      }
    });
    // Intercept Escape on window in capture phase so Chromium's <dialog> CloseWatcher
    // cannot bypass `closeLocked` or `onCancelOverride` even when disabling action buttons
    // drops `document.activeElement` back to `document.body`.
    window.addEventListener(
      "keydown",
      (ev) => {
        if (!this.dialog.open || ev.key !== "Escape") return;
        if (this.closeLocked) {
          ev.preventDefault();
          ev.stopImmediatePropagation();
          return;
        }
        if (this.onCancelOverride) {
          ev.preventDefault();
          ev.stopImmediatePropagation();
          const back = this.onCancelOverride;
          this.onCancelOverride = null;
          back();
        }
      },
      { capture: true }
    );
    this.dialog.addEventListener("cancel", (ev) => {
      if (this.closeLocked) {
        ev.preventDefault();
        return;
      }
      if (this.onCancelOverride) {
        ev.preventDefault();
        const back = this.onCancelOverride;
        this.onCancelOverride = null;
        back();
      }
    });
    this.dialog.addEventListener("close", () => {
      if (this.closeLocked) {
        this.dialog.showModal();
        return;
      }
      this.backdropPointerDown = false;
      this.backdropPointerUp = false;
      this.closeLocked = false;
      this.onCancelOverride = null;
      const cleanup = this.onDialogCloseCleanup;
      this.onDialogCloseCleanup = null;
      cleanup?.();
    });
  }

  requestCancel(): void {
    if (this.closeLocked) return;
    if (this.onCancelOverride) {
      const back = this.onCancelOverride;
      this.onCancelOverride = null;
      back();
      return;
    }
    this.close();
  }

  close(): void {
    if (this.closeLocked) return;
    this.onCancelOverride = null;
    if (this.dialog.open) this.dialog.close();
  }

  private presentModal(shell: HTMLElement, focusTarget?: HTMLElement | null): void {
    this.backdropPointerDown = false;
    this.backdropPointerUp = false;
    this.dialog.replaceChildren(shell);
    if (!this.dialog.open) {
      this.dialog.showModal();
    }
    if (focusTarget) {
      focusTarget.focus();
    }
  }

  private resetCloseCleanup(next: (() => void) | null = null): void {
    this.onCancelOverride = null;
    this.closeLocked = false;
    const prev = this.onDialogCloseCleanup;
    this.onDialogCloseCleanup = null;
    prev?.();
    this.onDialogCloseCleanup = next;
  }

  openProjectModal(existing?: ProjectConfig): void {
    this.resetCloseCleanup();
    const isEdit = Boolean(existing);
    const initial: ProjectConfig = existing
      ? structuredCloneSafe(existing)
      : {
          id: genId("prj"),
          name: "",
          cwd: "",
          command: "",
          args: [],
          stopCommand: null,
          stopTimeoutMs: 5000,
          extraPaths: [],
          env: {},
          expectedPort: null,
          autoOpenBrowser: false,
        };

    const shell = createEl("form", { className: "modal-shell" });

    // Header
    const header = createEl("div", { className: "modal-header" });
    header.appendChild(
      createEl("h2", { className: "modal-title", text: isEdit ? "编辑项目配置" : "添加本地项目" })
    );
    const closeBtn = createEl("button", {
      className: "btn btn-ghost btn-icon",
      text: "✕",
      attrs: { type: "button" },
    });
    closeBtn.addEventListener("click", () => this.close());
    header.appendChild(closeBtn);

    const body = createEl("div", { className: "modal-body" });

    // Directory + Auto-Scan
    const cwdInput = createEl("input", {
      className: "input input-mono",
      attrs: { placeholder: "例如 D:\\work\\my-app", required: "true", value: initial.cwd },
    });
    const browseBtn = createEl("button", {
      className: "btn btn-secondary",
      text: "浏览并探测",
      attrs: { type: "button" },
    });
    const scanBtn = createEl("button", {
      className: "btn btn-ghost",
      text: "重新探测",
      attrs: { type: "button" },
    });

    const scanInfo = createEl("div", { className: "field-hint" });
    const scriptChipsWrap = createEl("div", { className: "script-chips is-hidden" });

    const nameInput = createEl("input", {
      className: "input",
      attrs: { placeholder: "例如 admin-web", required: "true", value: initial.name },
    });
    const portInput = createEl("input", {
      className: "input input-mono",
      attrs: {
        type: "number",
        min: "1",
        max: "65535",
        placeholder: "如 5173（可选）",
        value: initial.expectedPort ? String(initial.expectedPort) : "",
      },
    });
    const cmdInput = createEl("input", {
      className: "input input-mono",
      attrs: { placeholder: "pnpm / cargo / go / uv / docker", required: "true", value: initial.command },
    });
    const argsInput = createEl("input", {
      className: "input input-mono",
      attrs: { placeholder: "run dev", value: formatArgsString(initial.args) },
    });
    const stopCmdProgramInput = createEl("input", {
      className: "input input-mono",
      attrs: {
        placeholder: "可选，如 docker",
        value: initial.stopCommand?.program ?? "",
      },
    });
    const stopCmdArgsInput = createEl("input", {
      className: "input input-mono",
      attrs: {
        placeholder: "如 compose stop",
        value: initial.stopCommand ? formatArgsString(initial.stopCommand.args) : "",
      },
    });
    const stopTimeoutInput = createEl("input", {
      className: "input input-mono",
      attrs: {
        type: "number",
        min: "500",
        max: "60000",
        value: String(initial.stopTimeoutMs || 5000),
      },
    });
    const extraPathsInput = createEl("input", {
      className: "input input-mono",
      attrs: {
        placeholder: "分号分隔，如 C:\\nvm\\v20;D:\\jdk-21\\bin",
        value: initial.extraPaths.join(";"),
      },
    });
    const envTextarea = createEl("textarea", {
      className: "textarea textarea-mono",
      attrs: {
        rows: "3",
        placeholder: "每行一条 KEY=VALUE，支持 %VAR% 引用注册表环境变量",
      },
    });
    envTextarea.value = Object.entries(initial.env)
      .map(([k, v]) => `${k}=${v}`)
      .join("\n");

    // ---- Java 版本选择（自动探测本机 JDK，选中后写入项目环境变量 JAVA_HOME） ----
    const jdkSelect = createEl("select", {
      className: "select input-mono",
      attrs: { "aria-label": "Java 版本 (JAVA_HOME)" },
    });
    const jdkRefreshBtn = createEl("button", {
      className: "btn btn-ghost",
      text: "重新探测",
      attrs: { type: "button", title: "重新扫描本机已安装的 JDK" },
    });
    const jdkHint = createEl("div", { className: "field-hint" });
    let detectedJdks: DetectedJdk[] = [];
    let suggestedJavaMajor: number | null = null;

    const parseEnvText = (raw: string): Record<string, string> => {
      const map: Record<string, string> = {};
      for (const rawLine of raw.split(/\r?\n/)) {
        const line = rawLine.trim();
        if (!line || line.startsWith("#")) continue;
        const eq = line.indexOf("=");
        if (eq > 0) map[line.slice(0, eq).trim()] = line.slice(eq + 1).trim();
      }
      return map;
    };

    const readJavaHomeFromEnv = (): string =>
      parseEnvText(envTextarea.value).JAVA_HOME?.trim() ?? "";

    const setEnvEntry = (key: string, value: string | null): void => {
      const out: string[] = [];
      let replaced = false;
      for (const rawLine of envTextarea.value.split(/\r?\n/)) {
        const line = rawLine.trim();
        const eq = line.indexOf("=");
        const k = eq > 0 && !line.startsWith("#") ? line.slice(0, eq).trim() : null;
        if (k === key) {
          if (value !== null && !replaced) {
            out.push(`${key}=${value}`);
            replaced = true;
          }
          continue;
        }
        out.push(rawLine);
      }
      if (value !== null && !replaced) {
        while (out.length > 0 && out[out.length - 1].trim() === "") out.pop();
        out.push(`${key}=${value}`);
      }
      envTextarea.value = out.join("\n");
    };

    const syncJdkHint = (): void => {
      const current = readJavaHomeFromEnv();
      if (!current) {
        const suggestion = suggestedJavaMajor
          ? `（项目声明 Java ${suggestedJavaMajor}，可从上方下拉选择对应 JDK）`
          : "";
        jdkHint.textContent =
          detectedJdks.length > 0
            ? `使用系统默认 JDK（不覆盖 JAVA_HOME）${suggestion}；选中后启动时会把 $JAVA_HOME/bin 前置到 PATH。`
            : `未探测到本机 JDK，可在下方「环境变量覆盖」手动填写 JAVA_HOME=/path/to/jdk${suggestion}。`;
        return;
      }
      const matched = detectedJdks.find((j) => j.home === current);
      if (matched) {
        const arch = matched.arch ? ` · ${matched.arch}` : "";
        const mismatch =
          suggestedJavaMajor && matched.major !== suggestedJavaMajor
            ? ` · 注意：项目声明 Java ${suggestedJavaMajor}`
            : "";
        jdkHint.textContent = `启动时使用 JAVA_HOME=${current}（Java ${matched.version} · ${matched.vendor}${arch}${mismatch}）`;
      } else {
        jdkHint.textContent = `使用自定义 JAVA_HOME=${current}`;
      }
    };

    const renderJdkOptions = (preferredValue?: string): void => {
      const envJavaHome = readJavaHomeFromEnv();
      const selected = preferredValue !== undefined ? preferredValue : envJavaHome;
      jdkSelect.replaceChildren();
      const defaultOpt = createEl("option", {
        text: "系统默认（不覆盖 JAVA_HOME）",
        attrs: { value: "" },
      });
      jdkSelect.appendChild(defaultOpt);
      for (const jdk of detectedJdks) {
        const arch = jdk.arch ? ` · ${jdk.arch}` : "";
        const sourceTag = jdk.source === "env" ? "（当前环境默认）" : "";
        const opt = createEl("option", {
          text: `Java ${jdk.version} · ${jdk.vendor}${arch}${sourceTag}`,
          attrs: { value: jdk.home, title: jdk.home },
        });
        jdkSelect.appendChild(opt);
      }
      if (selected && !detectedJdks.some((j) => j.home === selected)) {
        jdkSelect.appendChild(
          createEl("option", {
            text: `自定义: ${selected}`,
            attrs: { value: selected, title: selected },
          })
        );
      }
      jdkSelect.value = selected;
      if (jdkSelect.value !== selected) jdkSelect.value = "";
      syncJdkHint();
    };

    const applySuggestedJdkIfNeeded = (): void => {
      const current = readJavaHomeFromEnv();
      if (!current && suggestedJavaMajor) {
        const match = detectedJdks.find((j) => j.major === suggestedJavaMajor);
        if (match) {
          setEnvEntry("JAVA_HOME", match.home);
          renderJdkOptions(match.home);
          return;
        }
      }
      renderJdkOptions(current);
    };

    const loadJdks = async (showFeedback: boolean): Promise<void> => {
      jdkRefreshBtn.disabled = true;
      try {
        detectedJdks = await api.detectInstalledJdks();
        applySuggestedJdkIfNeeded();
        if (showFeedback) {
          showToast({
            kind: detectedJdks.length > 0 ? "success" : "warn",
            title:
              detectedJdks.length > 0
                ? `已探测到 ${detectedJdks.length} 个本机 JDK`
                : "未探测到本机 JDK",
            message:
              detectedJdks.length > 0
                ? "可在「Java 版本」下拉中切换"
                : "可手动在环境变量覆盖中填写 JAVA_HOME",
          });
        }
      } catch (err) {
        renderJdkOptions();
        if (showFeedback) {
          showToast({ kind: "error", title: "探测本机 JDK 失败", message: String(err) });
        }
      } finally {
        jdkRefreshBtn.disabled = false;
      }
    };

    jdkSelect.addEventListener("change", () => {
      const value = jdkSelect.value;
      setEnvEntry("JAVA_HOME", value ? value : null);
      syncJdkHint();
    });

    envTextarea.addEventListener("input", () => {
      renderJdkOptions();
    });

    jdkRefreshBtn.addEventListener("click", () => {
      void loadJdks(true);
    });

    const jdkField = createEl("div", { className: "field" });
    jdkField.appendChild(
      createEl("label", {
        className: "field-label",
        text: "Java 版本（Spring / Java 项目按需选择，写入项目 JAVA_HOME）",
      })
    );
    const jdkRow = createEl("div", { className: "input-with-btn" });
    jdkRow.append(jdkSelect, jdkRefreshBtn);
    jdkField.append(jdkRow, jdkHint);
    renderJdkOptions();
    void loadJdks(false);

    const autoOpenCheck = createEl("input", { attrs: { type: "checkbox" } });
    autoOpenCheck.checked = initial.autoOpenBrowser;

    const applyScanned = (scanned: ScannedProject) => {
      if (!nameInput.value.trim() || !isEdit) nameInput.value = scanned.name;
      cwdInput.value = scanned.cwd;
      if (scanned.command) cmdInput.value = scanned.command;
      argsInput.value = formatArgsString(scanned.args);
      portInput.value = scanned.expectedPort ? String(scanned.expectedPort) : "";
      if (scanned.stopCommand) {
        stopCmdProgramInput.value = scanned.stopCommand.program;
        stopCmdArgsInput.value = formatArgsString(scanned.stopCommand.args);
      }

      const mgr = scanned.detectedManager ? ` · 包管理/运行时: ${scanned.detectedManager}` : "";
      scanInfo.textContent = `已识别项目类型: ${scanned.projectType}${mgr}`;

      suggestedJavaMajor = scanned.suggestedJavaMajor ?? null;
      applySuggestedJdkIfNeeded();

      scriptChipsWrap.replaceChildren();
      if (scanned.availableScripts.length > 0) {
        scriptChipsWrap.classList.remove("is-hidden");
        const formattedDefaultArgs = formatArgsString(scanned.args);
        for (const opt of scanned.availableScripts) {
          const isDefaultMatch =
            opt.command === scanned.command &&
            formatArgsString(opt.args) === formattedDefaultArgs;
          const chip = createEl("button", {
            className: isDefaultMatch ? "script-chip is-active" : "script-chip",
            text: opt.name,
            attrs: { type: "button", title: opt.preview },
          });
          chip.addEventListener("click", () => {
            cmdInput.value = opt.command;
            argsInput.value = formatArgsString(opt.args);
            scriptChipsWrap
              .querySelectorAll(".script-chip")
              .forEach((c) => c.classList.remove("is-active"));
            chip.classList.add("is-active");
          });
          scriptChipsWrap.appendChild(chip);
        }
      } else {
        scriptChipsWrap.classList.add("is-hidden");
      }
    };

    const runScan = async (dirPath: string) => {
      if (!dirPath.trim()) return;
      try {
        const scanned = await api.scanProjectDir(dirPath.trim());
        applyScanned(scanned);
      } catch (err) {
        showToast({ kind: "error", title: "探测目录失败", message: String(err) });
      }
    };

    browseBtn.addEventListener("click", async () => {
      const picked = await api.pickDirectory();
      if (picked) {
        cwdInput.value = picked;
        await runScan(picked);
      }
    });

    scanBtn.addEventListener("click", () => {
      void runScan(cwdInput.value);
    });

    // Assemble form fields
    const cwdField = createEl("div", { className: "field" });
    cwdField.appendChild(createEl("label", { className: "field-label", text: "项目根目录" }));
    const cwdRow = createEl("div", { className: "input-with-btn" });
    cwdRow.append(cwdInput, browseBtn, scanBtn);
    cwdField.append(cwdRow, scanInfo, scriptChipsWrap);

    const row1 = createEl("div", { className: "field-row" });
    row1.append(wrapField("项目名称", nameInput), wrapField("期望端口（用于预检与偏移告警）", portInput));

    const row2 = createEl("div", { className: "field-row" });
    row2.append(wrapField("启动命令", cmdInput), wrapField("启动参数", argsInput));

    const row3 = createEl("div", { className: "field-row" });
    row3.append(
      wrapField("自定义停止命令（如 docker）", stopCmdProgramInput),
      wrapField("停止命令参数（如 compose stop）", stopCmdArgsInput)
    );

    const row4 = createEl("div", { className: "field-row" });
    row4.append(
      wrapField("优雅停止超时 (ms)", stopTimeoutInput),
      wrapField("额外 PATH 前置路径（多版本工具）", extraPathsInput)
    );

    const autoOpenRow = createEl("label", { className: "checkbox-inline" });
    autoOpenRow.append(autoOpenCheck, createEl("span", { text: "首次启动就绪后自动在浏览器中打开访问地址（重启不重复弹页）" }));

    // Group membership checkboxes
    const groupChecks = new Map<string, HTMLInputElement>();
    if (store.config.groups.length > 0) {
      const grpField = createEl("div", { className: "field" });
      grpField.appendChild(
        createEl("label", { className: "field-label", text: "所属工作分组（支持多分组共享同一服务）" })
      );
      const list = createEl("div", { className: "checklist" });
      for (const grp of store.config.groups) {
        const item = createEl("label", { className: "checklist-item" });
        const left = createEl("span", { className: "checkbox-inline" });
        const cb = createEl("input", { attrs: { type: "checkbox" } });
        cb.checked = grp.projectIds.includes(initial.id);
        groupChecks.set(grp.id, cb);
        left.append(cb, createEl("span", { text: grp.name }));
        item.appendChild(left);
        list.appendChild(item);
      }
      grpField.appendChild(list);
      body.append(cwdField, row1, row2, row3, row4, jdkField, wrapField("环境变量覆盖 (KEY=VALUE)", envTextarea), autoOpenRow, grpField);
    } else {
      body.append(cwdField, row1, row2, row3, row4, jdkField, wrapField("环境变量覆盖 (KEY=VALUE)", envTextarea), autoOpenRow);
    }

    // Footer
    const footer = createEl("div", { className: "modal-footer" });
    const footerLeft = createEl("div");
    if (isEdit) {
      const delBtn = createEl("button", {
        className: "btn btn-danger",
        text: "删除项目",
        attrs: { type: "button" },
      });
      delBtn.addEventListener("click", () => {
        const savedScrollTop = body.scrollTop;
        this.openDeleteProjectConfirm(initial, {
          onBack: () => {
            this.onCancelOverride = null;
            this.presentModal(shell, delBtn);
            body.scrollTop = savedScrollTop;
          },
        });
      });
      footerLeft.appendChild(delBtn);
    }

    const footerRight = createEl("div", { className: "modal-footer-right" });
    const cancelBtn = createEl("button", {
      className: "btn btn-ghost",
      text: "取消",
      attrs: { type: "button" },
    });
    cancelBtn.addEventListener("click", () => this.close());
    const saveBtn = createEl("button", {
      className: "btn btn-primary",
      text: isEdit ? "保存修改" : "保存并添加到工作台",
      attrs: { type: "submit" },
    });
    footerRight.append(cancelBtn, saveBtn);
    footer.append(footerLeft, footerRight);

    shell.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const name = nameInput.value.trim();
      const cwd = cwdInput.value.trim();
      const command = cmdInput.value.trim();
      if (!name || !cwd || !command) {
        showToast({ kind: "warn", title: "请填写完整必填项", message: "项目名称、根目录和启动命令不能为空" });
        return;
      }

      const parsedPort = portInput.value.trim() ? Number(portInput.value.trim()) : null;
      const stopProg = stopCmdProgramInput.value.trim();
      const stopCommand: StopCommand | null = stopProg
        ? {
            program: stopProg,
            args: parseArgsString(stopCmdArgsInput.value),
            timeoutMs: initial.stopCommand?.timeoutMs ?? 15000,
          }
        : null;

      const envMap: Record<string, string> = {};
      for (const rawLine of envTextarea.value.split(/\r?\n/)) {
        const line = rawLine.trim();
        if (!line || line.startsWith("#")) continue;
        const eq = line.indexOf("=");
        if (eq > 0) {
          envMap[line.slice(0, eq).trim()] = line.slice(eq + 1).trim();
        }
      }

      const nextProject: ProjectConfig = {
        id: initial.id,
        name,
        cwd,
        command,
        args: parseArgsString(argsInput.value),
        stopCommand,
        stopTimeoutMs: Math.max(500, Number(stopTimeoutInput.value) || 5000),
        extraPaths: extraPathsInput.value
          .split(";")
          .map((s) => s.trim())
          .filter(Boolean),
        env: envMap,
        expectedPort: parsedPort && parsedPort > 0 && parsedPort <= 65535 ? parsedPort : null,
        autoOpenBrowser: autoOpenCheck.checked,
      };

      const nextCfg = structuredCloneSafe(store.config);
      const idx = nextCfg.projects.findIndex((p) => p.id === nextProject.id);
      if (idx >= 0) {
        nextCfg.projects[idx] = nextProject;
      } else {
        nextCfg.projects.push(nextProject);
      }

      // Sync group memberships
      for (const grp of nextCfg.groups) {
        const cb = groupChecks.get(grp.id);
        if (!cb) continue;
        const has = grp.projectIds.includes(nextProject.id);
        if (cb.checked && !has) {
          grp.projectIds.push(nextProject.id);
        } else if (!cb.checked && has) {
          grp.projectIds = grp.projectIds.filter((id) => id !== nextProject.id);
        }
      }

      if (saveBtn.disabled) return;
      saveBtn.disabled = true;
      try {
        await store.saveConfig(nextCfg);
        store.setActiveProject(nextProject.id);
        if (!isEdit) {
          store.setActiveTab("workspace");
        }
        this.close();
        showToast({ kind: "success", title: isEdit ? "配置已保存" : "项目已添加", message: name }, 2400);
      } catch (err) {
        showToast({ kind: "error", title: "保存配置失败", message: String(err) });
      } finally {
        saveBtn.disabled = false;
      }
    });

    shell.append(header, body, footer);
    this.presentModal(shell);
  }

  openGroupModal(existing?: ProjectGroup): void {
    this.resetCloseCleanup();
    const isEdit = Boolean(existing);
    const initial: ProjectGroup = existing
      ? structuredCloneSafe(existing)
      : {
          id: genId("grp"),
          name: "",
          projectIds: [],
        };

    const selectedOrder: string[] = [...initial.projectIds];

    const shell = createEl("form", { className: "modal-shell" });
    const header = createEl("div", { className: "modal-header" });
    header.appendChild(
      createEl("h2", { className: "modal-title", text: isEdit ? "编辑工作分组" : "新建工作分组" })
    );
    const closeBtn = createEl("button", {
      className: "btn btn-ghost btn-icon",
      text: "✕",
      attrs: { type: "button" },
    });
    closeBtn.addEventListener("click", () => this.close());
    header.appendChild(closeBtn);

    const body = createEl("div", { className: "modal-body" });

    const nameInput = createEl("input", {
      className: "input",
      attrs: { placeholder: "例如 电商全栈联调", required: "true", value: initial.name },
    });

    const checklistHost = createEl("div", { className: "checklist" });
    const renderChecklist = () => {
      const frag = document.createDocumentFragment();
      // Render selected projects in exact orchestration order first, then unselected projects
      const selectedProjects = selectedOrder
        .map((id) => store.getProject(id))
        .filter((p): p is ProjectConfig => Boolean(p));
      const unselectedProjects = store.config.projects.filter(
        (p) => !selectedOrder.includes(p.id)
      );

      for (let i = 0; i < selectedProjects.length; i++) {
        const proj = selectedProjects[i];
        const row = createEl("div", { className: "checklist-item" });
        const left = createEl("label", { className: "checkbox-inline" });
        const cb = createEl("input", { attrs: { type: "checkbox", checked: "true" } });
        cb.addEventListener("change", () => {
          const idx = selectedOrder.indexOf(proj.id);
          if (idx >= 0) selectedOrder.splice(idx, 1);
          renderChecklist();
        });
        left.append(
          cb,
          createEl("span", { text: `${i + 1}. ${proj.name}` }),
          proj.expectedPort
            ? createEl("span", { className: "field-hint", text: `(:${proj.expectedPort})` })
            : createEl("span")
        );

        const moveWrap = createEl("div", { className: "group-actions" });
        const upBtn = createEl("button", {
          className: "btn btn-ghost btn-icon",
          text: "↑",
          attrs: { type: "button", title: "上移启动顺序" },
        });
        upBtn.disabled = i === 0;
        upBtn.addEventListener("click", () => {
          [selectedOrder[i - 1], selectedOrder[i]] = [selectedOrder[i], selectedOrder[i - 1]];
          renderChecklist();
        });
        const downBtn = createEl("button", {
          className: "btn btn-ghost btn-icon",
          text: "↓",
          attrs: { type: "button", title: "下移启动顺序" },
        });
        downBtn.disabled = i === selectedProjects.length - 1;
        downBtn.addEventListener("click", () => {
          [selectedOrder[i + 1], selectedOrder[i]] = [selectedOrder[i], selectedOrder[i + 1]];
          renderChecklist();
        });
        moveWrap.append(upBtn, downBtn);
        row.append(left, moveWrap);
        frag.appendChild(row);
      }

      for (const proj of unselectedProjects) {
        const row = createEl("div", { className: "checklist-item" });
        const left = createEl("label", { className: "checkbox-inline" });
        const cb = createEl("input", { attrs: { type: "checkbox" } });
        cb.addEventListener("change", () => {
          selectedOrder.push(proj.id);
          renderChecklist();
        });
        left.append(cb, createEl("span", { text: proj.name }));
        row.appendChild(left);
        frag.appendChild(row);
      }

      if (store.config.projects.length === 0) {
        frag.appendChild(
          createEl("div", { className: "field-hint", text: "请先添加项目后再编排工作分组" })
        );
      }

      checklistHost.replaceChildren(frag);
    };
    renderChecklist();

    const membersField = createEl("div", { className: "field" });
    membersField.append(
      createEl("label", {
        className: "field-label",
        text: "组内项目及启动顺序（全停时自动按逆序关停，且保护其他活跃分组共享服务）",
      }),
      checklistHost
    );

    body.append(wrapField("分组名称", nameInput), membersField);

    const footer = createEl("div", { className: "modal-footer" });
    const footerLeft = createEl("div");
    if (isEdit) {
      const delBtn = createEl("button", {
        className: "btn btn-danger",
        text: "删除分组",
        attrs: { type: "button" },
      });
      delBtn.addEventListener("click", async () => {
        if (delBtn.disabled) return;
        delBtn.disabled = true;
        saveBtn.disabled = true;
        cancelBtn.disabled = true;
        closeBtn.disabled = true;
        this.closeLocked = true;
        try {
          const nextCfg = structuredCloneSafe(store.config);
          nextCfg.groups = nextCfg.groups.filter((g) => g.id !== initial.id);
          await store.saveConfig(nextCfg);
          this.closeLocked = false;
          this.close();
          showToast({ kind: "info", title: "已删除分组", message: initial.name }, 2200);
        } catch (err) {
          this.closeLocked = false;
          delBtn.disabled = false;
          saveBtn.disabled = false;
          cancelBtn.disabled = false;
          closeBtn.disabled = false;
          showToast({ kind: "error", title: "删除分组失败", message: String(err) });
        }
      });
      footerLeft.appendChild(delBtn);
    }

    const footerRight = createEl("div", { className: "modal-footer-right" });
    const cancelBtn = createEl("button", {
      className: "btn btn-ghost",
      text: "取消",
      attrs: { type: "button" },
    });
    cancelBtn.addEventListener("click", () => this.close());
    const saveBtn = createEl("button", {
      className: "btn btn-primary",
      text: "保存分组",
      attrs: { type: "submit" },
    });
    footerRight.append(cancelBtn, saveBtn);
    footer.append(footerLeft, footerRight);

    shell.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const name = nameInput.value.trim();
      if (!name) return;

      const nextGroup: ProjectGroup = {
        id: initial.id,
        name,
        projectIds: [...selectedOrder],
      };

      const nextCfg = structuredCloneSafe(store.config);
      const idx = nextCfg.groups.findIndex((g) => g.id === nextGroup.id);
      if (idx >= 0) nextCfg.groups[idx] = nextGroup;
      else nextCfg.groups.push(nextGroup);

      if (saveBtn.disabled) return;
      saveBtn.disabled = true;
      try {
        await store.saveConfig(nextCfg);
        this.close();
        showToast({ kind: "success", title: "分组已保存", message: name }, 2200);
      } catch (err) {
        showToast({ kind: "error", title: "保存分组失败", message: String(err) });
      } finally {
        saveBtn.disabled = false;
      }
    });

    shell.append(header, body, footer);
    this.presentModal(shell, nameInput);
  }

  openSettingsModal(): void {
    const s = structuredCloneSafe(store.config.settings);
    const initialTheme: ThemeId = normalizeThemeId(s.theme);
    let selectedTheme: ThemeId = initialTheme;
    let committed = false;

    this.resetCloseCleanup(() => {
      if (!committed && selectedTheme !== initialTheme) {
        applyThemeToDocument(initialTheme, { syncNativeWindow: true });
      }
    });

    const shell = createEl("form", { className: "modal-shell" });
    const header = createEl("div", { className: "modal-header" });
    header.appendChild(createEl("h2", { className: "modal-title", text: "DevDeck 全局设置" }));
    const closeBtn = createEl("button", {
      className: "btn btn-ghost btn-icon",
      text: "✕",
      attrs: { type: "button" },
    });
    closeBtn.addEventListener("click", () => this.close());
    header.appendChild(closeBtn);

    const body = createEl("div", { className: "modal-body" });

    // Visual Appearance Theme Selector (Spec 6.3 — Dark 3 + Light 4 Morandi Swatches)
    const themeSection = createEl("section", {
      className: "theme-picker-section",
      attrs: { "aria-label": "外观主题选择" },
    });
    const themeHeader = createEl("div", { className: "theme-picker-header" });
    themeHeader.appendChild(createEl("span", { className: "theme-picker-title", text: "外观主题" }));
    const themePreviewHint = createEl("span", {
      className: "theme-picker-hint",
      text: "点击色卡实时预览整窗效果，保存后持久化",
    });
    themeHeader.appendChild(themePreviewHint);
    themeSection.appendChild(themeHeader);

    const themeCardEls = new Map<ThemeId, HTMLButtonElement>();

    const syncThemeCardHighlight = () => {
      for (const [id, btn] of themeCardEls) {
        const isActive = id === selectedTheme;
        btn.classList.toggle("is-active", isActive);
        btn.setAttribute("aria-pressed", String(isActive));
      }
    };

    const buildThemeGroup = (label: string, gridClass: string, items: ThemeMeta[]) => {
      const groupEl = createEl("div", { className: "theme-group" });
      groupEl.appendChild(createEl("div", { className: "theme-group-label", text: label }));
      const grid = createEl("div", { className: `theme-grid ${gridClass}` });

      for (const theme of items) {
        const p = theme.preview;
        const mirrorMeta = theme.mirrorId
          ? THEME_CATALOG.find((t) => t.id === theme.mirrorId)
          : null;
        const tooltip = mirrorMeta
          ? `${theme.code} ${theme.name} · ${theme.tagline}（昼夜镜像：${mirrorMeta.name}）`
          : `${theme.code} ${theme.name} · ${theme.tagline}`;

        const card = createEl("button", {
          className: `theme-card${theme.id === selectedTheme ? " is-active" : ""}`,
          attrs: {
            type: "button",
            title: tooltip,
            "data-theme-option": theme.id,
            "aria-pressed": String(theme.id === selectedTheme),
          },
        });

        const thumb = createEl("div", { className: "theme-thumb" });
        thumb.style.setProperty("--swatch-border", p.border);
        thumb.style.setProperty("--swatch-bar", p.accentBar);

        const miniSidebar = createEl("div", { className: "theme-thumb-sidebar" });
        miniSidebar.style.backgroundColor = p.sidebarBg;
        if (p.mistGlow) {
          miniSidebar.style.backgroundImage = `radial-gradient(90% 45% at 20% 0%, ${p.mistGlow} 0%, transparent 100%)`;
        }
        const miniItem1 = createEl("div", { className: "theme-thumb-item" });
        miniItem1.style.backgroundColor = p.textMuted;
        const miniItemSel = createEl("div", { className: "theme-thumb-item is-sel" });
        miniItemSel.style.backgroundColor = p.accentSoft;
        const miniItem3 = createEl("div", { className: "theme-thumb-item" });
        miniItem3.style.backgroundColor = p.textMuted;
        miniSidebar.append(miniItem1, miniItemSel, miniItem3);

        const miniMain = createEl("div", { className: "theme-thumb-main" });
        const miniToolbar = createEl("div", { className: "theme-thumb-toolbar" });
        miniToolbar.style.backgroundColor = p.toolbarBg;
        const miniCta = createEl("div", { className: "theme-thumb-cta" });
        miniCta.style.backgroundColor = p.accent;
        miniToolbar.appendChild(miniCta);

        const miniCanvas = createEl("div", { className: "theme-thumb-canvas" });
        miniCanvas.style.backgroundColor = p.canvasBg;
        const line1 = createEl("div", { className: "theme-thumb-line" });
        line1.style.width = "76%";
        line1.style.backgroundColor = p.textPrimary;
        const line2 = createEl("div", { className: "theme-thumb-line" });
        line2.style.width = "54%";
        line2.style.backgroundColor = p.textMuted;
        miniCanvas.append(line1, line2);

        miniMain.append(miniToolbar, miniCanvas);
        thumb.append(miniSidebar, miniMain);

        const checkBadge = createEl("span", {
          className: "theme-card-check",
          text: "✓",
          attrs: { "aria-hidden": "true" },
        });

        const metaRow = createEl("div", { className: "theme-card-meta" });
        const nameWrap = createEl("div", { className: "theme-card-name-wrap" });
        nameWrap.append(
          createEl("span", { className: "theme-card-name", text: theme.name }),
          createEl("span", {
            className: "theme-card-sub",
            text: theme.isDefault ? `${theme.code} · 默认` : theme.code,
          })
        );
        const dot = createEl("span", {
          className: "theme-card-dot",
          attrs: { "aria-hidden": "true" },
        });
        dot.style.backgroundColor = p.accent;
        metaRow.append(nameWrap, dot);

        card.append(thumb, checkBadge, metaRow);
        card.addEventListener("click", () => {
          selectedTheme = theme.id;
          syncThemeCardHighlight();
          applyThemeToDocument(theme.id, { syncNativeWindow: true });
          themePreviewHint.textContent =
            theme.id === initialTheme
              ? `当前已保存：${theme.code} ${theme.name}`
              : `实时预览：${theme.code} ${theme.name}（点击保存后生效）`;
        });

        themeCardEls.set(theme.id, card);
        grid.appendChild(card);
      }

      groupEl.appendChild(grid);
      return groupEl;
    };

    const darkThemes = THEME_CATALOG.filter((t) => t.appearance === "dark");
    const lightThemes = THEME_CATALOG.filter((t) => t.appearance === "light");
    themeSection.append(
      buildThemeGroup("深色莫兰迪（3 套）", "theme-grid-dark", darkThemes),
      buildThemeGroup("浅色莫兰迪（4 套）", "theme-grid-light", lightThemes)
    );

    const editorInput = createEl("input", {
      className: "input input-mono",
      attrs: {
        placeholder: IS_MACOS
          ? "例如 /Applications/Visual Studio Code.app 或 code"
          : "例如 C:\\Program Files\\Microsoft VS Code\\Code.exe 或 code",
        value: s.defaultEditor,
        autocomplete: "off",
        spellcheck: "false",
      },
    });
    const browseEditorBtn = createEl("button", {
      className: "btn btn-secondary",
      text: "浏览选择",
      attrs: {
        type: "button",
        title: IS_MACOS
          ? "选择本机 IDE 的可执行文件（CLI 脚本）"
          : "选择本机 IDE 的 .exe / .cmd 可执行文件",
      },
    });
    const detectEditorBtn = createEl("button", {
      className: "btn btn-ghost",
      text: "探测本机",
      attrs: { type: "button", title: "自动扫描本机已安装的常用 IDE 路径" },
    });

    const editorHint = createEl("div", {
      className: "field-hint",
      text: IS_MACOS
        ? "支持填写 .app 应用路径（如 /Applications/Visual Studio Code.app）、应用内 CLI 脚本路径或 PATH 命令；全部项目的「IDE 打开」均使用此全局配置。"
        : "支持直接选择/粘贴 IDE 可执行文件完整地址（.exe / .cmd）或填写 PATH 命令；全部项目的「IDE 打开」均使用此全局配置。",
    });
    const editorPresets = createEl("div", { className: "script-chips" });

    const fallbackPresets: Array<[string, string]> = [
      ["VS Code", "code"],
      ["Cursor", "cursor"],
      ["WebStorm", "webstorm"],
      ["IntelliJ IDEA", "idea"],
    ];

    const syncEditorChipHighlight = () => {
      const current = normalizeEditorAddress(editorInput.value).toLowerCase();
      editorPresets.querySelectorAll<HTMLButtonElement>(".script-chip").forEach((chip) => {
        const val = (chip.dataset.editorValue ?? "").trim().toLowerCase();
        chip.classList.toggle("is-active", Boolean(current) && val === current);
      });
    };

    const renderEditorChips = (detected: DetectedIde[]) => {
      const frag = document.createDocumentFragment();
      const detectedNames = new Set<string>();

      for (const ide of detected) {
        detectedNames.add(ide.name.toLowerCase());
        const chip = createEl("button", {
          className: "script-chip",
          text: `✓ ${ide.name}`,
          attrs: {
            type: "button",
            title: ide.path,
            "data-editor-value": ide.path,
          },
        });
        chip.addEventListener("click", () => {
          editorInput.value = ide.path;
          syncEditorChipHighlight();
        });
        frag.appendChild(chip);
      }

      for (const [label, cmd] of fallbackPresets) {
        if (detectedNames.has(label.toLowerCase())) continue;
        const chip = createEl("button", {
          className: "script-chip",
          text: `${label} (${cmd})`,
          attrs: {
            type: "button",
            title: `使用 PATH 命令 ${cmd}`,
            "data-editor-value": cmd,
          },
        });
        chip.addEventListener("click", () => {
          editorInput.value = cmd;
          syncEditorChipHighlight();
        });
        frag.appendChild(chip);
      }

      editorPresets.replaceChildren(frag);
      syncEditorChipHighlight();
    };

    renderEditorChips([]);

    editorInput.addEventListener("input", syncEditorChipHighlight);

    browseEditorBtn.addEventListener("click", async () => {
      try {
        const picked = await api.pickExecutable(normalizeEditorAddress(editorInput.value));
        if (picked) {
          editorInput.value = picked;
          syncEditorChipHighlight();
        }
      } catch (err) {
        showToast({ kind: "error", title: "选择 IDE 路径失败", message: String(err) });
      }
    });

    const runDetectIdes = async (showFeedback: boolean) => {
      detectEditorBtn.disabled = true;
      try {
        const detected = await api.detectInstalledIdes();
        renderEditorChips(detected);
        if (detected.length > 0) {
          editorHint.textContent = IS_MACOS
            ? `已在本机探测到 ${detected.length} 个 IDE，点击下方标签可一键填入实际地址（也可手动填写 .app 或 CLI 路径）。`
            : `已在本机探测到 ${detected.length} 个 IDE，点击下方标签可一键填入实际地址（也可手动浏览选择任意 .exe / .cmd）。`;
        } else if (showFeedback) {
          editorHint.textContent = "未在常见安装目录探测到 IDE，请点击「浏览选择」手动指定可执行文件地址。";
        }
      } catch (err) {
        if (showFeedback) {
          showToast({ kind: "error", title: "探测本机 IDE 失败", message: String(err) });
        }
      } finally {
        detectEditorBtn.disabled = false;
      }
    };

    detectEditorBtn.addEventListener("click", () => {
      void runDetectIdes(true);
    });
    void runDetectIdes(false);

    const editorField = createEl("div", { className: "field" });
    editorField.appendChild(
      createEl("label", {
        className: "field-label",
        text: IS_MACOS
          ? "默认 IDE 地址（全局生效 · 支持 .app 应用或 CLI 命令）"
          : "默认 IDE 地址（全局生效 · 自动无黑框调用 .exe / .cmd）",
      })
    );
    const editorRow = createEl("div", { className: "input-with-btn" });
    editorRow.append(editorInput, browseEditorBtn, detectEditorBtn);
    editorField.append(editorRow, editorHint, editorPresets);

    const minimizeTray = makeSettingsToggle(
      "关闭窗口时最小化到系统托盘",
      s.minimizeToTray
    );
    const releaseWebview = makeSettingsToggle(
      IS_MACOS
        ? "托盘驻留时销毁释放 WKWebView（< 10MB 极致内存）"
        : "托盘驻留时销毁释放 WebView2（< 10MB 极致内存）",
      s.releaseWebviewOnTray
    );
    const injectEnv = makeSettingsToggle(
      "自动注入全栈彩色与 UTF-8 环境变量",
      s.injectFullstackEnv
    );
    const autoStart = makeSettingsToggle(
      IS_MACOS
        ? "登录时自动启动（静默进入菜单栏托盘）"
        : "Windows 开机自启（静默直入托盘模式）",
      s.autoStartOnBoot
    );

    const maxLinesInput = createEl("input", {
      className: "input input-mono",
      attrs: { type: "number", min: "100", max: "50000", value: String(s.maxLogLines) },
    });
    const maxBytesMbInput = createEl("input", {
      className: "input input-mono",
      attrs: {
        type: "number",
        min: "0.25",
        max: "32",
        step: "0.25",
        value: String(Number((s.maxLogBytesPerProject / (1024 * 1024)).toFixed(2))),
      },
    });
    const limitsRow = createEl("div", { className: "field-row" });
    limitsRow.append(
      wrapField("单项目日志最大保留行数", maxLinesInput),
      wrapField("单项目日志总内存硬上限 (MB)", maxBytesMbInput)
    );

    body.append(
      themeSection,
      editorField,
      minimizeTray.row,
      releaseWebview.row,
      injectEnv.row,
      autoStart.row,
      limitsRow
    );

    const footer = createEl("div", { className: "modal-footer" });
    footer.appendChild(createEl("span", { className: "field-hint", text: "配置采用临时文件 + sync_all + 原子替换落盘" }));
    const footerRight = createEl("div", { className: "modal-footer-right" });
    const cancelBtn = createEl("button", {
      className: "btn btn-ghost",
      text: "取消",
      attrs: { type: "button" },
    });
    cancelBtn.addEventListener("click", () => this.close());
    const saveBtn = createEl("button", {
      className: "btn btn-primary",
      text: "保存设置",
      attrs: { type: "submit" },
    });
    footerRight.append(cancelBtn, saveBtn);
    footer.appendChild(footerRight);

    shell.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const nextSettings: AppSettings = {
        theme: selectedTheme,
        defaultEditor: normalizeEditorAddress(editorInput.value) || "code",
        minimizeToTray: minimizeTray.input.checked,
        releaseWebviewOnTray: releaseWebview.input.checked,
        injectFullstackEnv: injectEnv.input.checked,
        autoStartOnBoot: autoStart.input.checked,
        maxLogLines: Math.max(100, Number(maxLinesInput.value) || 3000),
        maxLogBytesPerProject: Math.max(
          65536,
          Math.round((Number(maxBytesMbInput.value) || 1) * 1024 * 1024)
        ),
      };

      const nextCfg = structuredCloneSafe(store.config);
      nextCfg.settings = nextSettings;
      if (saveBtn.disabled) return;
      saveBtn.disabled = true;
      try {
        await store.saveConfig(nextCfg);
        committed = true;
        this.close();
        showToast({ kind: "success", title: "设置已生效", message: "" }, 2200);
      } catch (err) {
        showToast({ kind: "error", title: "保存设置失败", message: String(err) });
      } finally {
        saveBtn.disabled = false;
      }
    });

    shell.append(header, body, footer);
    this.presentModal(shell);
  }

  openDeleteProjectConfirm(project: ProjectConfig, opts?: { onBack?: () => void }): void {
    if (!opts?.onBack) {
      this.resetCloseCleanup();
    }
    this.closeLocked = false;
    this.onCancelOverride = opts?.onBack ?? null;

    const state = store.getState(project.id);
    const isRunning = state.status === "running" || state.status === "starting";

    const shell = createEl("div", { className: "modal-shell" });

    const header = createEl("div", { className: "modal-header" });
    header.appendChild(
      createEl("h2", { className: "modal-title", text: `从列表删除「${project.name}」` })
    );
    const closeBtn = createEl("button", {
      className: "btn btn-ghost btn-icon",
      text: "✕",
      attrs: { type: "button", title: opts?.onBack ? "返回编辑表单" : "关闭" },
    });
    closeBtn.addEventListener("click", () => this.requestCancel());
    header.appendChild(closeBtn);

    const body = createEl("div", { className: "modal-body" });
    body.appendChild(
      createEl("p", {
        className: "confirm-desc",
        text: `确定要将项目「${project.name}」从 DevDeck 工作台列表中移除吗？`,
      })
    );

    const safeCallout = createEl("div", { className: "delete-safe-notice" });
    safeCallout.appendChild(
      createEl("div", {
        className: "delete-safe-title",
        text: "仅删除列表记录，不会删除本地实际文件",
      })
    );
    safeCallout.appendChild(
      createEl("div", {
        className: "delete-safe-path",
        text: `以下目录及代码文件将完整保留：${project.cwd}`,
      })
    );
    body.appendChild(safeCallout);

    if (isRunning) {
      body.appendChild(
        createEl("div", {
          className: "delete-warn-notice",
          text: "提示：该项目当前正在运行，移除前将自动优雅停止服务并释放对应端口。",
        })
      );
    }

    const footer = createEl("div", { className: "modal-footer" });
    footer.appendChild(createEl("div"));

    const footerRight = createEl("div", { className: "modal-footer-right" });
    const cancelBtn = createEl("button", {
      className: "btn btn-ghost",
      text: "取消",
      attrs: { type: "button" },
    });
    cancelBtn.addEventListener("click", () => this.requestCancel());

    const confirmBtn = createEl("button", {
      className: "btn btn-danger",
      text: "确认仅从列表删除",
      attrs: { type: "button" },
    });
    confirmBtn.addEventListener("click", async () => {
      if (confirmBtn.disabled) return;
      this.closeLocked = true;
      confirmBtn.disabled = true;
      cancelBtn.disabled = true;
      closeBtn.disabled = true;
      confirmBtn.textContent = isRunning ? "正在停止并移除..." : "正在移除...";
      try {
        if (isRunning) {
          await api.stopProject(project.id).catch(() => {});
        }
        await api.killTerminal(project.id).catch(() => {});

        const nextCfg = structuredCloneSafe(store.config);
        nextCfg.projects = nextCfg.projects.filter((p) => p.id !== project.id);
        for (const g of nextCfg.groups) {
          g.projectIds = g.projectIds.filter((id) => id !== project.id);
        }
        await store.saveConfig(nextCfg);
        this.closeLocked = false;
        this.close();
        showToast(
          {
            kind: "info",
            title: "已从列表删除项目",
            message: `${project.name}（本地实际文件未受影响）`,
          },
          2800
        );
      } catch (err) {
        this.closeLocked = false;
        confirmBtn.disabled = false;
        cancelBtn.disabled = false;
        closeBtn.disabled = false;
        confirmBtn.textContent = "确认仅从列表删除";
        showToast({ kind: "error", title: "删除失败", message: String(err) });
      }
    });

    footerRight.append(cancelBtn, confirmBtn);
    footer.appendChild(footerRight);

    shell.append(header, body, footer);
    this.presentModal(shell, cancelBtn);
  }

  openConfirmModal(opts: {
    title: string;
    description: string;
    noticeTitle?: string;
    noticeBody?: string;
    confirmLabel: string;
    busyLabel?: string;
    danger?: boolean;
    onConfirm: () => Promise<void>;
  }): void {
    this.resetCloseCleanup();
    this.closeLocked = false;
    this.onCancelOverride = null;

    const shell = createEl("div", { className: "modal-shell" });

    const header = createEl("div", { className: "modal-header" });
    header.appendChild(createEl("h2", { className: "modal-title", text: opts.title }));
    const closeBtn = createEl("button", {
      className: "btn btn-ghost btn-icon",
      text: "✕",
      attrs: { type: "button", title: "关闭" },
    });
    closeBtn.addEventListener("click", () => this.requestCancel());
    header.appendChild(closeBtn);

    const body = createEl("div", { className: "modal-body" });
    body.appendChild(createEl("p", { className: "confirm-desc", text: opts.description }));

    if (opts.noticeTitle || opts.noticeBody) {
      const box = createEl("div", {
        className: opts.danger ? "delete-warn-notice git-confirm-notice" : "delete-safe-notice",
      });
      if (opts.noticeTitle) {
        box.appendChild(createEl("div", { className: "git-confirm-notice-title", text: opts.noticeTitle }));
      }
      if (opts.noticeBody) {
        box.appendChild(createEl("div", { className: "git-confirm-notice-body", text: opts.noticeBody }));
      }
      body.appendChild(box);
    }

    const footer = createEl("div", { className: "modal-footer" });
    footer.appendChild(createEl("div"));
    const footerRight = createEl("div", { className: "modal-footer-right" });
    const cancelBtn = createEl("button", {
      className: "btn btn-ghost",
      text: "取消",
      attrs: { type: "button" },
    });
    cancelBtn.addEventListener("click", () => this.requestCancel());

    const confirmBtn = createEl("button", {
      className: opts.danger ? "btn btn-danger" : "btn btn-primary",
      text: opts.confirmLabel,
      attrs: { type: "button" },
    });
    confirmBtn.addEventListener("click", async () => {
      if (confirmBtn.disabled) return;
      this.closeLocked = true;
      confirmBtn.disabled = true;
      cancelBtn.disabled = true;
      closeBtn.disabled = true;
      confirmBtn.textContent = opts.busyLabel ?? "执行中...";
      try {
        await opts.onConfirm();
        this.closeLocked = false;
        this.close();
      } catch (err) {
        this.closeLocked = false;
        confirmBtn.disabled = false;
        cancelBtn.disabled = false;
        closeBtn.disabled = false;
        confirmBtn.textContent = opts.confirmLabel;
        showToast({ kind: "error", title: "操作失败", message: String(err) });
      }
    });

    footerRight.append(cancelBtn, confirmBtn);
    footer.appendChild(footerRight);
    shell.append(header, body, footer);
    this.presentModal(shell, opts.danger ? cancelBtn : confirmBtn);
  }

  openGitBranchModal(opts: {
    projectId: string;
    currentBranch: string;
    hasDirtyWorktree: boolean;
    onOpenStash?: () => void;
    onMutated: () => Promise<void>;
  }): void {
    this.resetCloseCleanup();
    this.closeLocked = false;
    this.onCancelOverride = null;

    const shell = createEl("div", { className: "modal-shell modal-shell-wide" });

    const header = createEl("div", { className: "modal-header" });
    const titleWrap = createEl("div", { className: "git-modal-title-wrap" });
    titleWrap.appendChild(createEl("h2", { className: "modal-title", text: "分支管理与快速切换" }));
    titleWrap.appendChild(
      createEl("span", { className: "git-modal-current-chip", text: opts.currentBranch })
    );
    header.appendChild(titleWrap);
    const closeBtn = createEl("button", {
      className: "btn btn-ghost btn-icon",
      text: "✕",
      attrs: { type: "button", title: "关闭" },
    });
    closeBtn.addEventListener("click", () => this.requestCancel());
    header.appendChild(closeBtn);

    const body = createEl("div", { className: "modal-body git-modal-body" });

    // Create new branch form
    const createForm = createEl("form", { className: "git-modal-create-row" });
    const newBranchInput = createEl("input", {
      className: "input input-sm input-mono",
      attrs: {
        type: "text",
        placeholder: "输入新分支名称（例如 feat/login），基于当前 HEAD 新建并切换...",
        autocomplete: "off",
        spellcheck: "false",
      },
    });
    const createBtn = createEl("button", {
      className: "btn btn-secondary btn-sm",
      text: "+ 新建并切换",
      attrs: { type: "submit" },
    });
    createForm.append(newBranchInput, createBtn);
    body.appendChild(createForm);

    if (opts.hasDirtyWorktree) {
      const dirtyHint = createEl("div", { className: "git-modal-dirty-bar" });
      dirtyHint.appendChild(
        createEl("span", {
          text: "当前工作区有未提交改动；若目标分支存在文件冲突，建议先储藏 (Stash) 再切换。",
        })
      );
      if (opts.onOpenStash) {
        const goStashBtn = createEl("button", {
          className: "btn btn-ghost btn-xs",
          text: "去 Stash 储藏 →",
          attrs: { type: "button" },
        });
        goStashBtn.addEventListener("click", () => {
          opts.onOpenStash?.();
        });
        dirtyHint.appendChild(goStashBtn);
      }
      body.appendChild(dirtyHint);
    }

    // Filter input
    const filterInput = createEl("input", {
      className: "input input-sm",
      attrs: {
        type: "search",
        placeholder: "筛选本地或远端分支...",
        autocomplete: "off",
        spellcheck: "false",
      },
    });
    body.appendChild(filterInput);

    const listHost = createEl("div", { className: "git-modal-list" });
    listHost.appendChild(createEl("div", { className: "git-drawer-loading", text: "正在加载分支列表..." }));
    body.appendChild(listHost);

    let allBranches: GitBranchInfo[] = [];
    let busy = false;

    const setBusy = (next: boolean): void => {
      busy = next;
      this.closeLocked = next;
      closeBtn.disabled = next;
      createBtn.disabled = next;
      newBranchInput.disabled = next;
      listHost.querySelectorAll<HTMLButtonElement>("button").forEach((b) => {
        b.disabled = next || b.dataset.alwaysDisabled === "true";
      });
    };

    const renderList = (): void => {
      const q = filterInput.value.trim().toLowerCase();
      const filtered = q
        ? allBranches.filter(
            (b) =>
              b.name.toLowerCase().includes(q) ||
              (b.upstream && b.upstream.toLowerCase().includes(q)) ||
              b.subject.toLowerCase().includes(q)
          )
        : allBranches;

      if (filtered.length === 0) {
        listHost.replaceChildren(
          createEl("div", {
            className: "git-drawer-loading",
            text: q ? `没有匹配「${filterInput.value.trim()}」的分支` : "当前仓库尚无分支记录",
          })
        );
        return;
      }

      const locals = filtered.filter((b) => !b.isRemote);
      const remotes = filtered.filter((b) => b.isRemote);
      const frag = document.createDocumentFragment();

      const appendGroup = (label: string, items: GitBranchInfo[]): void => {
        if (items.length === 0) return;
        frag.appendChild(
          createEl("div", {
            className: "git-modal-group-label",
            text: `${label} (${items.length})`,
          })
        );
        for (const br of items) {
          const row = createEl("div", {
            className: `git-modal-item${br.isCurrent ? " is-current" : ""}`,
          });
          const main = createEl("div", { className: "git-modal-item-main" });
          const top = createEl("div", { className: "git-modal-item-top" });
          top.appendChild(
            createEl("span", {
              className: "git-modal-item-name",
              text: br.name,
            })
          );
          if (br.isCurrent) {
            top.appendChild(
              createEl("span", { className: "git-ref-badge", text: "当前", attrs: { "data-ref-kind": "head" } })
            );
          } else if (br.isRemote) {
            top.appendChild(
              createEl("span", { className: "git-ref-badge", text: "远端", attrs: { "data-ref-kind": "remote" } })
            );
          }
          if (br.upstream) {
            top.appendChild(
              createEl("span", { className: "git-modal-item-upstream", text: `→ ${br.upstream}` })
            );
          }
          main.appendChild(top);
          main.appendChild(
            createEl("div", {
              className: "git-modal-item-sub",
              text: `${br.shortHash} · ${br.subject || "(无提交说明)"}`,
            })
          );

          const actions = createEl("div", { className: "git-modal-item-actions" });
          if (!br.isCurrent) {
            const switchBtn = createEl("button", {
              className: "btn btn-secondary btn-xs",
              text: br.isRemote ? "检出跟踪" : "切换",
              attrs: { type: "button" },
            });
            switchBtn.addEventListener("click", async () => {
              if (busy) return;
              setBusy(true);
              switchBtn.textContent = "切换中...";
              try {
                const res = await api.gitSwitchBranch(opts.projectId, br.name, br.isRemote);
                await opts.onMutated();
                setBusy(false);
                this.close();
                showToast(
                  { kind: "success", title: res.summary, message: res.detail ?? "" },
                  2400
                );
              } catch (err) {
                setBusy(false);
                switchBtn.textContent = br.isRemote ? "检出跟踪" : "切换";
                showToast({ kind: "error", title: "切换分支失败", message: String(err) });
              }
            });
            actions.appendChild(switchBtn);
          }

          row.append(main, actions);
          frag.appendChild(row);
        }
      };

      appendGroup("本地分支", locals);
      appendGroup("远端分支", remotes);
      listHost.replaceChildren(frag);
    };

    filterInput.addEventListener("input", () => renderList());

    createForm.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      if (busy) return;
      const name = newBranchInput.value.trim();
      if (!name) {
        newBranchInput.focus();
        return;
      }
      setBusy(true);
      createBtn.textContent = "创建中...";
      try {
        const res = await api.gitCreateBranch(opts.projectId, name);
        await opts.onMutated();
        setBusy(false);
        this.close();
        showToast({ kind: "success", title: res.summary, message: "" }, 2400);
      } catch (err) {
        setBusy(false);
        createBtn.textContent = "+ 新建并切换";
        showToast({ kind: "error", title: "新建分支失败", message: String(err) });
      }
    });

    const footer = createEl("div", { className: "modal-footer" });
    footer.appendChild(
      createEl("span", {
        className: "field-hint",
        text: "检出远端分支会自动创建并跟踪对应本地分支",
      })
    );
    const doneBtn = createEl("button", {
      className: "btn btn-ghost",
      text: "关闭",
      attrs: { type: "button" },
    });
    doneBtn.addEventListener("click", () => this.requestCancel());
    footer.appendChild(doneBtn);

    shell.append(header, body, footer);
    this.presentModal(shell, filterInput);

    void api
      .gitListBranches(opts.projectId)
      .then((list) => {
        allBranches = list;
        renderList();
      })
      .catch((err) => {
        listHost.replaceChildren(
          createEl("div", { className: "git-drawer-loading", text: `读取分支失败: ${String(err)}` })
        );
      });
  }

  openGitStashModal(opts: {
    projectId: string;
    hasDirtyWorktree: boolean;
    onMutated: () => Promise<void>;
  }): void {
    this.resetCloseCleanup();
    this.closeLocked = false;
    this.onCancelOverride = null;

    const shell = createEl("div", { className: "modal-shell modal-shell-wide" });

    const header = createEl("div", { className: "modal-header" });
    header.appendChild(createEl("h2", { className: "modal-title", text: "Stash 储藏栈管理" }));
    const closeBtn = createEl("button", {
      className: "btn btn-ghost btn-icon",
      text: "✕",
      attrs: { type: "button", title: "关闭" },
    });
    closeBtn.addEventListener("click", () => this.requestCancel());
    header.appendChild(closeBtn);

    const body = createEl("div", { className: "modal-body git-modal-body" });

    // Stash push form
    const pushSection = createEl("form", { className: "git-stash-push-box" });
    const msgInput = createEl("input", {
      className: "input input-sm",
      attrs: {
        type: "text",
        placeholder: opts.hasDirtyWorktree
          ? "可选：输入储藏备注（例如：临时修线上 bug）..."
          : "当前工作区干净，无可储藏改动",
        autocomplete: "off",
      },
    });
    const untrackedLabel = createEl("label", { className: "git-inline-check" });
    const untrackedCheck = createEl("input", { attrs: { type: "checkbox" } });
    untrackedCheck.checked = true;
    untrackedLabel.append(untrackedCheck, createEl("span", { text: "含未跟踪文件 (-u)" }));

    const pushBtn = createEl("button", {
      className: "btn btn-secondary btn-sm",
      text: "储藏当前改动",
      attrs: { type: "submit" },
    });
    msgInput.disabled = !opts.hasDirtyWorktree;
    untrackedCheck.disabled = !opts.hasDirtyWorktree;
    pushBtn.disabled = !opts.hasDirtyWorktree;

    const pushControls = createEl("div", { className: "git-stash-push-controls" });
    pushControls.append(untrackedLabel, pushBtn);
    pushSection.append(msgInput, pushControls);
    body.appendChild(pushSection);

    const listHost = createEl("div", { className: "git-modal-list" });
    listHost.appendChild(createEl("div", { className: "git-drawer-loading", text: "正在加载 Stash 列表..." }));
    body.appendChild(listHost);

    let busy = false;
    let pendingDropRef: string | null = null;
    let stashes: GitStashEntry[] = [];

    const setBusy = (next: boolean): void => {
      busy = next;
      this.closeLocked = next;
      closeBtn.disabled = next;
      pushBtn.disabled = next || !opts.hasDirtyWorktree;
      listHost.querySelectorAll<HTMLButtonElement>("button").forEach((b) => {
        b.disabled = next;
      });
    };

    const reloadStashes = async (): Promise<void> => {
      try {
        stashes = await api.gitListStashes(opts.projectId);
        renderList();
      } catch (err) {
        listHost.replaceChildren(
          createEl("div", { className: "git-drawer-loading", text: `读取 Stash 失败: ${String(err)}` })
        );
      }
    };

    const renderList = (): void => {
      if (stashes.length === 0) {
        listHost.replaceChildren(
          createEl("div", { className: "git-drawer-loading", text: "当前没有任何 Stash 储藏记录" })
        );
        return;
      }

      const frag = document.createDocumentFragment();
      for (const st of stashes) {
        const row = createEl("div", { className: "git-modal-item" });
        const main = createEl("div", { className: "git-modal-item-main" });
        const top = createEl("div", { className: "git-modal-item-top" });
        top.appendChild(
          createEl("span", {
            className: "git-ref-badge",
            text: st.reference,
            attrs: { "data-ref-kind": "branch" },
          })
        );
        top.appendChild(createEl("span", { className: "git-modal-item-upstream", text: st.relativeTime }));
        main.appendChild(top);
        main.appendChild(createEl("div", { className: "git-modal-item-sub", text: st.message }));

        const actions = createEl("div", { className: "git-modal-item-actions" });

        const popBtn = createEl("button", {
          className: "btn btn-secondary btn-xs",
          text: "Pop 恢复",
          attrs: { type: "button", title: "恢复该储藏并从列表移除 (git stash pop)" },
        });
        popBtn.addEventListener("click", async () => {
          if (busy) return;
          setBusy(true);
          popBtn.textContent = "恢复中...";
          try {
            const res = await api.gitStashPopOrApply(opts.projectId, st.reference, true);
            await opts.onMutated();
            setBusy(false);
            this.close();
            showToast({ kind: "success", title: res.summary, message: "" }, 2400);
          } catch (err) {
            setBusy(false);
            popBtn.textContent = "Pop 恢复";
            showToast({ kind: "error", title: "恢复 Stash 失败", message: String(err) });
          }
        });

        const applyBtn = createEl("button", {
          className: "btn btn-ghost btn-xs",
          text: "仅应用",
          attrs: { type: "button", title: "应用该储藏但保留在列表中 (git stash apply)" },
        });
        applyBtn.addEventListener("click", async () => {
          if (busy) return;
          setBusy(true);
          applyBtn.textContent = "应用中...";
          try {
            const res = await api.gitStashPopOrApply(opts.projectId, st.reference, false);
            await opts.onMutated();
            setBusy(false);
            this.close();
            showToast({ kind: "success", title: res.summary, message: "" }, 2400);
          } catch (err) {
            setBusy(false);
            applyBtn.textContent = "仅应用";
            showToast({ kind: "error", title: "应用 Stash 失败", message: String(err) });
          }
        });

        const isConfirmingDrop = pendingDropRef === st.reference;
        const dropBtn = createEl("button", {
          className: isConfirmingDrop ? "btn btn-danger btn-xs" : "btn btn-ghost btn-xs",
          text: isConfirmingDrop ? "确认删除?" : "删除",
          attrs: { type: "button", title: "永久删除该条 Stash 记录 (git stash drop)" },
        });
        dropBtn.addEventListener("click", async () => {
          if (busy) return;
          if (pendingDropRef !== st.reference) {
            pendingDropRef = st.reference;
            renderList();
            return;
          }
          setBusy(true);
          dropBtn.textContent = "删除中...";
          try {
            const res = await api.gitStashDrop(opts.projectId, st.reference);
            pendingDropRef = null;
            await opts.onMutated();
            await reloadStashes();
            setBusy(false);
            showToast({ kind: "info", title: res.summary, message: "" }, 2200);
          } catch (err) {
            setBusy(false);
            pendingDropRef = null;
            renderList();
            showToast({ kind: "error", title: "删除 Stash 失败", message: String(err) });
          }
        });

        actions.append(popBtn, applyBtn, dropBtn);
        row.append(main, actions);
        frag.appendChild(row);
      }

      listHost.replaceChildren(frag);
    };

    pushSection.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      if (busy || !opts.hasDirtyWorktree) return;
      setBusy(true);
      pushBtn.textContent = "储藏中...";
      try {
        const res = await api.gitStashPush(
          opts.projectId,
          msgInput.value.trim() || null,
          untrackedCheck.checked
        );
        await opts.onMutated();
        setBusy(false);
        this.close();
        showToast({ kind: "success", title: res.summary, message: res.detail ?? "" }, 2400);
      } catch (err) {
        setBusy(false);
        pushBtn.textContent = "储藏当前改动";
        showToast({ kind: "error", title: "Stash 储藏失败", message: String(err) });
      }
    });

    const footer = createEl("div", { className: "modal-footer" });
    footer.appendChild(
      createEl("span", {
        className: "field-hint",
        text: "点击「删除」需再次点击确认，避免误删储藏内容",
      })
    );
    const doneBtn = createEl("button", {
      className: "btn btn-ghost",
      text: "关闭",
      attrs: { type: "button" },
    });
    doneBtn.addEventListener("click", () => this.requestCancel());
    footer.appendChild(doneBtn);

    shell.append(header, body, footer);
    this.presentModal(shell, opts.hasDirtyWorktree ? msgInput : doneBtn);
    void reloadStashes();
  }
}

function wrapField(label: string, control: HTMLElement): HTMLElement {
  const wrap = createEl("div", { className: "field" });
  wrap.appendChild(createEl("label", { className: "field-label", text: label }));
  wrap.appendChild(control);
  return wrap;
}

function makeSettingsToggle(
  title: string,
  checked: boolean
): { row: HTMLElement; input: HTMLInputElement } {
  const row = createEl("label", { className: "settings-toggle" });
  const titleEl = createEl("span", { className: "settings-toggle-title", text: title });
  const input = createEl("input", { attrs: { type: "checkbox" } });
  input.checked = checked;
  row.append(titleEl, input);
  return { row, input };
}

function normalizeEditorAddress(raw: string): string {
  const trimmed = raw.trim();
  if (
    trimmed.length >= 2 &&
    ((trimmed.startsWith('"') && trimmed.endsWith('"') && !trimmed.slice(1, -1).includes('"')) ||
      (trimmed.startsWith("'") && trimmed.endsWith("'") && !trimmed.slice(1, -1).includes("'")))
  ) {
    return trimmed.slice(1, -1).trim();
  }
  return trimmed;
}

function structuredCloneSafe<T>(val: T): T {
  return JSON.parse(JSON.stringify(val)) as T;
}
