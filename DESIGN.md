# DevDeck — 全栈本地开发工作台设计文档（v1.2 深度优化定稿版）

> **定位**：面向 Windows 全栈开发者的极致轻量级本地开发控制台。  
> **核心理念**：100% 核心逻辑与状态真相由 Rust 承担，前端采用 **原生 HTML / CSS / TypeScript（零框架）** 仅作为极薄视图层；启动多项目前后端不再需要开一堆 IDE 和终端，彻底告别僵尸进程、乱码卡顿与端口冲突；最小化到托盘后释放 WebView2，后台常驻内存稳定控制在 **< 10MB**（辅以单项目日志行数 + 字节数双重硬上限兜底）。

---

## 1. 前端渲染层定型：原生 HTML / CSS / TypeScript（零框架）

采用**原生 HTML / CSS / TypeScript**，追求理论极限的轻量化、冷启动速度与运行性能：

* **零框架运行时开销**：无虚拟 DOM、无框架 diff 负担，配合 `@tauri-apps/api@^2` 按需 Tree-shaking 后前端静态产物仅几十 KB，冷启动与托盘唤醒均在 `< 80ms` 内完成。
* **防屎山架构规范（原生 TS 保持高可维护性的 4 条约定）**：
  1. **单向数据流 + 极简 `Store`**：前端只维护轻量的 UI 视图状态（当前选中的项目 ID、搜索词、当前面板 Tab），业务状态真相始终在 Rust 后端。
  2. **按 `data-project-id` 批量局部更新 DOM**：由于同一基础服务（如 `api-server`）可同时归属多个联调分组，项目状态（五态状态、运行时长、实测端口、访问 URL）变更时，统一通过 `document.querySelectorAll('[data-project-id="..."]')` 批量同步对应卡片节点的属性与文本，绝不整列表 `innerHTML` 重建，也避免单节点 `querySelector` 漏更共享卡片。
  3. **事件委托（Event Delegation）**：侧边栏项目卡片、端口表格操作按钮统一在父容器绑定监听，避免反复绑定/销毁事件引发内存泄漏。
  4. **原生 CSS Variables + Flex/Grid**：无 CSS-in-JS 运行时开销，内置 **7 套低饱和莫兰迪主题（3 深 + 4 浅）**；状态过滤（如「仅看报错」）基于 Rust 端标注的 `data-level="error"` 通过外层容器属性选择器切换显隐，实现 **0ms 纯 CSS 过滤**；关键词搜索采用 Chromium 原生 **`CSS.highlights` API** 高亮，不破坏 ANSI `<span>` 结构与鼠标文本选区。
* **高频日志流性能与交互保障（决定丝滑度的核心）**：
  1. **按需单通道订阅 + 双重内存硬上限**：Rust 端为每个项目维护带单调递增序号 `seq: u64` 的 **环形缓冲区（默认上限 `3000` 行且单项目总字节上限 `1MB`）**；前端**仅订阅当前激活查看的项目日志流**（以 **50ms 批量聚合 + Tauri v2 `Channel`** 推送），后台未查看的运行中项目**零日志 IPC 序列化开销**。
  2. **批量挂载与视口补偿防跳字裁剪**：前端日志容器采用 **`DocumentFragment` 一次性批量插入**，配合 `requestAnimationFrame` 合并滚动；当用户上滚回看报错或框选复制文本（`autoScroll === false`）时，**自动暂停头部 DOM 节点裁剪**（设 `10000` 行硬上限兜底；若触发兜底裁剪头部节点，同步扣减 `container.scrollTop -= removedHeight` 补偿滚动偏移），防止阅读位置跳动或选中态丢失，待恢复自动滚动时再一次性裁剪回 `3000` 行。
  3. **极端无换行单行 O(1) 防护**：单行字节累加满 `4096` 字节后，在 Rust 端立即解码入队（追加 `[...单行超 4KB 已截断]` 标记）并进入 `discarding_until_newline` 丢弃状态，O(1) 内存跳过后续字节直至遇到 `\n`——既杜绝 20MB 压缩 JS 报错瞬时撑爆内存，也防止按 4KB 切分出数千条假行冲空历史缓冲区。
  4. **平滑演进伪终端**：若后续接入完整交互式伪终端（ConPTY），`xterm.js` 本身也是纯框架无关库，原生 TS 直接 `new Terminal().open(container)` 即可无缝挂载。

---

## 2. 系统总体架构

核心原则：**所有状态真相（Single Source of Truth）都在 Rust 后端**，进程生命周期与 UI 窗口生命周期完全解耦。即使销毁前端 WebView2 窗口仅保留托盘驻留，所有受管服务、端口感知与日志缓冲仍在 Rust 核心层无缝运转，且运行态持久保留 `startedAtMs`、`lastExitCode` 与 `pendingConflict` 快照供窗口重建时无损恢复。

```mermaid
flowchart LR
    subgraph UI["前端渲染层 (WebView2 · 原生 HTML/CSS/TS · 可随时销毁重建)"]
        Sidebar["项目分组 / 卡片列表 (事件委托 + querySelectorAll 局部同步)"]
        LogView["实时彩色日志 (按需订阅 + 视口补偿裁剪 + CSS.highlights)"]
        PortView["端口监控与安全查杀面板"]
    end

    subgraph IPC["Tauri v2 IPC (ACL 最小权限)"]
        Cmd["invoke Commands (启停 / 编排 / 配置 / 预检)"]
        Chan["tauri::ipc::Channel (Snapshot/Append/ReplaceLine/Clear)"]
        Evt["State Events (五态变更 / 实测端口 / 冲突与共享跳过提示)"]
    end

    subgraph Core["Rust 核心层 (src-tauri · 托盘常驻内存 < 10MB)"]
        PM["ProcessManager (五态互斥状态机 + 注册表PATH展开 + 三级优雅退出)"]
        LogBuf["LogBuffer (按行UTF8/GBK双解码 + 行数/字节双上限 + 50ms节流)"]
        Scan["ProjectScanner (全栈探测 + Monorepo寻锁 + Gradle无守护模式)"]
        Port["PortInspector (双栈 LISTEN 扫描 + Job PID反查 + WinNAT诊断)"]
        Cfg["ConfigStore (业务配置与逻辑像素UI状态分离 · 原子落盘)"]
        Tray["SystemTray (左键唤醒 + 异步重建WebView2 + 退出全量优雅关停)"]
    end

    subgraph OS["Windows 操作系统"]
        Job["Win32 Job Object (JOB_LIST原子入组 + HANDLE_LIST白名单 + IOCP归零监听)"]
        Net["TCP IPv4 / IPv6 监听表 (GetExtendedTcpTable)"]
        FS["项目目录 & %APPDATA% 配置目录 & 注册表 Environment"]
    end

    UI --> Cmd --> Core
    Core --> Chan --> LogView
    Core --> Evt --> Sidebar
    PM --> Job
    Port --> Job
    Port --> Net
    Scan --> FS
    Cfg --> FS
```

---

## 3. 第一版（MVP）核心三大模块详细设计

### 模块一：全栈多项目与工作分组编排

#### 1.1 功能清单
* **全栈智能导入项目（`scanner.rs`）**：选择任意文件夹，Rust 自动探测：
  * **Node.js 前端/全栈项目**：解析 `package.json` 提取 `scripts` 与 `packageManager` 字段；识别锁文件自动匹配包管理器（`pnpm-lock.yaml` → `pnpm`、`yarn.lock` → `yarn`、`bun.lock` / `bun.lockb` → `bun`，默认 `npm`）。**支持向父级目录回溯查找锁文件（遇到 `.git` 根目录或最多向上 4 层即停止）**，确保导入 `pnpm` / `yarn` Monorepo 子包（如 `packages/admin-web`）时精准识别包管理器。
  * **后端与容器项目自动识别**：探测 `Cargo.toml`（`cargo run`）、`go.mod`（`go run .`）、`pyproject.toml` / `uv.lock` / `requirements.txt`（优先关联 `uv run` 或项目内 `.venv\Scripts\python.exe`）、`pom.xml`（`mvnw.cmd` / `mvn spring-boot:run`）、`build.gradle` / `build.gradle.kts`（`gradlew.bat bootRun --no-daemon`，默认关闭外部 GradleDaemon 确保 JVM 进程纳入当前 Job Object 受管）、`compose.yaml` / `docker-compose.yml`（`docker compose up` 及默认配套结构化停止命令 `docker compose stop`）。
  * **多版本环境与 `.cmd` 可执行文件兼容（`env_win.rs`）**：
    1. **实时刷新与 `%VAR%` 联动展开**：以当前进程基础环境变量（保留 `USERPROFILE`、`APPDATA`、`LOCALAPPDATA`、`SystemRoot` 等系统关键变量）初始化**大小写不敏感字典（基于 `UniCase` 归一键名，杜绝 `"Path"` 与 `"PATH"` 大小写冲突）**，读取注册表 `HKLM` 与 `HKCU` 下最新 `Environment` 键值覆盖并在内存新字典上自行展开 `REG_EXPAND_SZ`（如 `%JAVA_HOME%\bin`、`%NVM_SYMLINK%`，避免直接调 `ExpandEnvironmentStringsW` 误读旧进程环境块），最后按 `extraPaths` → `HKLM\Path` → `HKCU\Path` 顺序合并去重。
    2. **`PATHEXT` 解析与安全调用**：Windows 下 `pnpm`、`npm`、`yarn`、`mvnw`、`code`、`cursor` 实为 `.cmd` 脚本，直接传无扩展名字符串调用 `CreateProcessW` 会报 `NotFound`。启动前统一通过 `which::which_in` 结合最新 `PATH` 与 `PATHEXT` 解析为绝对路径：若为 `.exe` 直接作为 `lpApplicationName` 启动（省去外层 `cmd.exe`）；若为 `.cmd` / `.bat`，严格按 `cmd.exe /d /s /c ""完整路径" 参数..."` **双层外引号规范**拼接命令行（兼容 `C:\Program Files` 空格路径）并转义批处理元字符。
* **工作分组（Workspace Group）与共享服务智能协同**：
  * 将关联的前后端服务组成一个分组（例如「电商联调」= `api-server` + `admin-web` + `h5-app`），同一底层服务可被多个分组共同引用；
  * **智能编排一键全启（`start_group`）**：
    * 支持 `CancellationToken`（执行中途点击停止或前序项目启动崩溃/触发端口冲突时立即熔断中止后续编排，正常结束自动清理 Token）；
    * 若组内引用的共享项目已处于 `Running` / `Starting` 状态，直接复用并跳过重启；
    * 按组内编排顺序立即依次拉起服务，无阻塞等待。
  * **多分组引用感知的一键全停（`stop_group`）**：
    * 按组内 `projectIds` **逆序**（先停前端/上层业务，后停后端 API/底座服务）执行优雅停机；
    * **共享服务保护策略**：若组内某个项目（如 `api-server`）同时归属于其他**当前仍有运行中服务的分组**（如「小程序联调」分组仍在运行），则**自动跳过停止该共享项目**，并在返回结果与界面顶部 Toast 明确提示：**「已跳过共享服务 `api-server`（『小程序联调』分组仍在运行中）」**；仅当无其他活跃分组依赖时才一并关停。
  * 顶部实时汇总工作台运行状态（如 `运行中 3 / 5`）。
* **单项目五态状态机与快捷操作**：
  * **五态互斥状态机**：每个项目由独立异步互斥锁保护，严格流转于 `Stopped | Starting | Running | Stopping | Crashed` 五种状态，防止双击连点重复创建 Job 泄漏句柄或「停止中」并发触发「重启」竞态；
  * **访问地址智能重写与跳转**：日志与内置终端中的 URL 支持 `Ctrl + 左键`（或日志右键菜单）直达默认浏览器；当服务绑定全网卡 `0.0.0.0:xxxx` 或 `[::]:xxxx` 时，本机跳转地址**自动重写为 `http://localhost:xxxx`**（规避 Windows 浏览器访问 `0.0.0.0` 报 `ERR_ADDRESS_INVALID`）；`autoOpenBrowser` 仅在单次 `start_project` 首次就绪时触发，`restart_project` 全程持锁重启且不重复弹新标签页；若发生端口顺延（如期望 `5173` 实际变为 `5174`），醒目显示 `⚠ 端口偏移 5173 → 5174`；
  * 一键用指定编辑器打开目录（VS Code / Cursor / WebStorm / IDEA，支持可选管理员提权，附带 `CREATE_NO_WINDOW` 防 `.cmd` 闪黑框）、一键打开资源管理器。

#### 1.2 Windows 底层难点与 Rust 解决方案

> [!IMPORTANT]
> **Windows 下进程管理的四大陷阱**：
> 1. **孤儿孙进程残留**：`npm run dev` 链路为 `cmd.exe -> node.exe (npm) -> node.exe (vite) -> esbuild.exe`，普通 `child.kill()` 仅杀最外层 `cmd.exe`；且若外层包装进程先退就过早关闭 Job 句柄，会腰斩正在刷盘的孙进程；
> 2. **挂起句柄缺失与跨项目管道泄漏**：Rust 标准库 `Command` 不暴露主线程句柄 `hThread`（无法配合 `CREATE_SUSPENDED`），而原生 `CreateProcessW` 开启句柄继承并发启动多项目时，若不限定句柄白名单会导致项目 B 继承项目 A 的管道写端，使项目 A 停止后日志流永不 EOF；
> 3. **`CREATE_NEW_PROCESS_GROUP` 屏蔽 `Ctrl+C`**：Windows 内核会对带 `CREATE_NEW_PROCESS_GROUP` 的进程组隐式屏蔽 `CTRL_C_EVENT`，导致优雅停止信号失效；
> 4. **GUI 无控制台与 PID 复用误杀**：GUI 主进程直接 `AttachConsole` 会污染全局状态，而辅助进程若只传裸 PID 可能因进程刚退出、PID 复用而误杀用户外部终端。

**Rust 解决方案（零僵尸进程 + 零句柄泄漏 + 可靠优雅退出）**：
1. **内核原子入组 + 句柄白名单 + 异步命名管道 + IOCP 整树归零监控**：
   * 创建专属 Win32 Job Object（`CreateJobObjectW`），设置 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`，并通过 `JobObjectAssociateCompletionPortInformation` 绑定 IOCP 监听 **`JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO`**——以 **Job 内活动进程数归零**（而非初始根 PID 退出）作为服务停止与优雅退出完成的唯一判据；
   * 创建带 `FILE_FLAG_OVERLAPPED` 的命名管道对（接入 `tokio::net::windows::named_pipe`，纯 IOCP 异步读取，零额外 OS 阻塞线程），子进程 `stdin` 固定绑定 `NUL` 设备（防止批处理收到 `Ctrl+C` 卡死在 `(Y/N)?` 提示）；
   * 调用 `CreateProcessW` 传入 `CREATE_NO_WINDOW (0x08000000) | EXTENDED_STARTUPINFO_PRESENT (0x00080000)`（**严禁传 `CREATE_NEW_PROCESS_GROUP`**，确保 `CTRL_C_EVENT` 正常送达；无控制台 GUI 主进程以 `CREATE_NO_WINDOW` 拉起各子进程时，内核自动为每个项目分配彼此隔离的隐藏控制台），同时通过 `LPPROC_THREAD_ATTRIBUTE_LIST` 挂载两项属性：
     1. **`PROC_THREAD_ATTRIBUTE_JOB_LIST`**：进程创建瞬间由内核原子放入 Job Object，**零逃逸时间窗**；
     2. **`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`**：严格白名单仅放行当前项目自身的 `[hStdoutWrite, hStderrWrite]`，彻底杜绝多项目并发启动时的跨项目管道句柄继承泄漏。
2. **三级优雅停止机制（单项目停止 / 分组停止 / 退出 DevDeck 全量一并关停）**：
   * **第一级（结构化自定义停止命令）**：若项目配置了 `stopCommand`（如 `{ "program": "docker", "args": ["compose", "stop"] }`），在独立超时保护（默认 `15000ms`）与临时 Job 下优先执行，回收外部容器资源；**当用户退出整个 DevDeck 应用时，对所有运行中项目（含 `docker compose` 容器项目）统一执行本优雅停机流程一并关停**；
   * **第二级（防 PID 复用隔离式 `CTRL_C_EVENT`）**：从 `QueryInformationJobObject` 枚举当前 Job 内活动进程 `(pid, create_time)`，以 `DETACHED_PROCESS` 拉起毫秒级辅助进程 `DevDeck.exe --internal-ctrl-c <pid> <create_time>`，执行 `FreeConsole()` → `GetProcessTimes` 二次核对创建时间（防 PID 复用误发） → `AttachConsole(pid)` → `SetConsoleCtrlHandler(None, TRUE)` → `GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0)`；
   * **第三级（内核级兜底销毁）**：等待 IOCP 返回 `JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO`；若超过项目可配 `stopTimeoutMs`（默认 `5000ms`）仍未归零，调用 `TerminateJobObject` + `CloseHandle` 内核级清空整棵进程树。

```mermaid
sequenceDiagram
    participant UI as 前端界面
    participant PM as Rust ProcessManager
    participant Port as Rust PortInspector
    participant Win as Windows 内核 (Job Object + IOCP)
    participant App as 受管项目进程树

    UI->>PM: start_project(project_id, skip_precheck)
    PM->>Port: 启动前 2ms 双栈预检 expectedPort (含 WinNAT 排除段诊断)
    alt expectedPort 冲突且 !skip_precheck
        Port-->>UI: 弹出冲突操作条 ([强杀占用并启动] / [忽略并允许顺延启动])
    else 端口空闲或允许顺延
        PM->>Win: CreateJobObject (KILL_ON_JOB_CLOSE + 绑定 IOCP 归零监听)
        PM->>App: CreateProcessW (CREATE_NO_WINDOW + JOB_LIST原子入组 + HANDLE_LIST白名单)
        loop 后台异步采集与端口感知
            App-->>PM: Overlapped 命名管道字节流 (按完整行 UTF-8 → GBK 回退解码)
            PM-->>PM: 写入双上限环形缓冲 (分配 seq) + 超 4KB O(1) 截断丢弃 + 跨块 \r\n 处理
            Port->>Win: JobObject PID 集合 ∩ GetExtendedTcpTable (LISTEN) 选举主端口
            PM-->>UI: 推送状态 Event + 向当前激活项目 Channel 推送 50ms 日志批次
        end
        UI->>PM: stop_project(project_id) / 退出应用全量关停
        PM->>App: 1. stopCommand(独立超时) → 2. --internal-ctrl-c <pid> <create_time>
        PM->>Win: 3. 等待 IOCP ACTIVE_PROCESS_ZERO，超 stopTimeoutMs(5s) 则 TerminateJobObject
        PM-->>UI: Event 状态更新为 Stopped
    end
```

---

### 模块二：实时彩色日志与智能感知

#### 2.1 日志捕获与全栈编码/缓冲治理（方案 A 落地，预留方案 B）
* **方案 A（MVP 首选，极轻极稳）**：Overlapped 异步命名管道分别捕获 `stdout` / `stderr`，在底层彻底解决 Windows 管道四大痛点：
  1. **按行 UTF-8 / GBK 双编码无损解码**：`stdout` 与 `stderr` 各自维护字节行状态机，**切出完整单行后再优先走零开销 `std::str::from_utf8`，失败则回退 `encoding_rs::GBK`**——既避免多字节 UTF-8 汉字跨两次 `read()` 切分误触发 GBK 产生「锟斤拷」乱码，又完美兼容同一进程树内 `cmd.exe` 输出 GBK 而子进程 `vite` 输出 UTF-8 的混合场景。
  2. **全栈环境变量默认注入**（可在设置开关）：
     * `FORCE_COLOR=1`、`CLICOLOR_FORCE=1`：强制 Vite / Next / Chalk 等在非 TTY 管道下保留 ANSI 彩色码；
     * `SPRING_OUTPUT_ANSI_ENABLED=ALWAYS`：开启 Spring Boot 彩色日志；
     * `PYTHONUTF8=1`、`PYTHONUNBUFFERED=1`：解决 Windows 下 Python 管道默认 `cp936` 打印 Emoji 触发 `UnicodeEncodeError` 崩溃的问题，并关闭 4KB 缓冲延迟实现毫秒级实时吐字。
  3. **跨块 `CRLF` 边界、同行刷新与超长 O(1) 截断**：状态机维护 `pending_cr: bool` 正确合并跨 `read()` 边界的 `\r\n`（防止误判为孤立 `\r` 吞掉上一行）；对孤立 `\r`（及 80ms 无换行进度刷新）生成 `ReplaceLine` 原地覆盖最后一行，防止 `npm` / `cargo` / `webpack` 进度条刷爆缓冲区；单行超过 `4096` 字节立即截断并进入 `discarding_until_newline` 模式直至换行。
* **方案 B（后续按需升级）**：对需要交互按键的项目可选开启 `portable-pty`（Windows ConPTY 伪终端），支持向运行中的 Vite 发送快捷键（如 `r` 重启、`u` 显示地址）。

#### 2.2 核心特性
* **不卡顿流式协议与生命周期**：
  * Rust 端每个项目维护 `VecDeque<LogLine>`（默认上限 `3000` 行 + `1MB` 字节上限，每行含 `seq`、`timestamp`、`stream`、`level`、`text`）；
  * `LogStreamPayload` 定义为 `Snapshot { lines, latest_seq } | Append { lines } | ReplaceLine { line } | Clear` 四种强类型变体；仅对当前激活订阅的项目每 `50ms`（或满 100 行）推送一次；当发起新订阅、收到 `WindowEvent::Destroyed` 或 `Channel::send` 返回错误时，Rust 自动回收旧通道订阅。
  * 前端 `ansi.ts` 将常见 ANSI SGR 16 色 / 256 色 / TrueColor 解析为严格 HTML 转义的 `<span>`（严防日志内容触发 XSS），并自动剥离 `\x1b[2K`、`\x1b[1G`、`\x1b[?25l`、OSC 超链接等非颜色终端控制码。
* **智能感知提取与分级标注**：
  * **字节级快速预筛 + 去 ANSI 提取**：先对原始行做 `http`、`EADDRINUSE`、`EACCES`、`10013`、`already in use` 等快速子串预筛，命中后再完整剥离 ANSI 转义码做正则提取（避免含大量 TrueColor 渐变码的 Banner 在前 512 字节截断真实 URL）；
  * **访问地址提取与重写**：捕获 `http(s)://localhost:xxxx`、`127.0.0.1:xxxx`、`0.0.0.0:xxxx`、`[::]:xxxx` 及局域网地址（`0.0.0.0` / `[::]` 自动重写为 `localhost` 供本机浏览器点击）；
  * **端口冲突与 WinNAT 保留端口区分诊断**：区分进程占用（`EADDRINUSE` / `address already in use`）与 Windows Hyper-V / WSL2 / WinNAT 系统动态保留端口拒绝访问（`EACCES` / `OS error 10013` / `forbidden by its access permissions`），后者明确提示用户更换端口或重启 `winnat` 服务；
  * **精准报错分级（`level`）**：由于 `cargo`、`docker compose`、Python `logging` 正常进度均输出在 `stderr`，而 Java/Go 报错栈常输出在 `stdout`，Rust 入队时结合错误特征词（`ERROR`、`Exception`、`Traceback`、`panic!`、`FAIL`）与缩进堆栈延续行（`^\s+at `、`^\s+File `）状态机准确标记 `Info | Warn | Error`。
* **日志交互功能**：关键词无损高亮搜索（`CSS.highlights`）、「仅看报错」（0ms CSS 属性过滤）、自动滚动开关（上滚自动锁定视口）、一键清屏、一键复制最新报错栈。

---

### 模块三：原生端口监控、进程树关联与安全自愈

#### 3.1 内核级高速扫描 + Job 进程树精准反查
摒弃缓慢且闪黑框的外部 `netstat.exe`，Rust 直接通过 `windows` crate 调用原生系统 API：
* **双栈纯 `LISTEN` 高速扫描**：调用 **`GetExtendedTcpTable`** 传入 `TCP_TABLE_OWNER_PID_LISTENER`（精准过滤掉海量 `TIME_WAIT` / `ESTABLISHED` 连接），同时查询 **`AF_INET`（IPv4）** 与 **`AF_INET6`（IPv6）**（同时拦截 IPv4/IPv6 同端口双栈遮蔽问题；端口号转换先截断低 16 位 `(dwLocalPort as u16).to_be()`，进程路径通过 `PROCESS_QUERY_LIMITED_INFORMATION` 低权限查询），单次扫描耗时仅 **1–3ms**；**当窗口销毁处于托盘静默态且无编排任务等待端口时，自动暂停定时扫描实现真正 `0% CPU`**。
* **Job Object 进程树 PID 交集反查 + 多端口主端口选举**：调用 `QueryInformationJobObject(..., JobObjectBasicProcessIdList)` 获取每个受管项目的全部子孙 PID 集合，与 TCP 监听表 `owning_pid` 求交集：
  1. **100% 精准归属标注**：即使 `esbuild` / `java` / `go` 派生了多层子进程，端口面板也能零误差标出所属 DevDeck 项目名；
  2. **多监听端口防误判选举**：针对同时开启 JVM JMX 随机高位端口、JDWP (`:5005`) 或 Node `--inspect (:9229)` 的服务，运行态记录全部 `actualPorts: Vec<PortBinding>`，主业务端口按 **`expectedPort` 精确命中 > 日志提取 HTTP URL 端口 > 排除调试端口(`9229`/`5005`)及动态临时端口段(`49152–65535`)后的首个监听端口** 优先级自动选出。

#### 3.2 安全查杀防呆与冲突自愈闭环
* **常用开发端口智能聚合**：优先置顶开发端口区间（如 `3000–9999`、`5173`、`8080`、`1420`、`3306`、`5432`、`6379`），默认折叠系统底层服务。
* **三重防误杀安全护栏**：
  1. **Docker / WSL2 宿主转发保护**：自动识别 `com.docker.backend.exe`、`wslrelay.exe`、`vpnkit.exe`、`vmwp.exe` 及系统核心进程，界面明确标记为 `🐳 Docker / WSL 映射端口`，禁止直接强杀宿主转发进程（防止把整个 Docker Desktop 或 WSL 网络干崩），引导用户停止对应容器；
  2. **工作台内部受管项目联动保护**：若占用端口的 PID 归属于工作台内另一个受管项目，禁止裸杀叶子 PID（避免触发对方守护脚本重启），直接提示并提供「优雅停止对应项目」快捷入口；
  3. **防 PID 复用校验（TOCTOU 防护）与权限识别**：查杀指令同时传入 `(pid, process_create_time)`，执行 `TerminateProcess` 前通过 `GetProcessTimes` 二次核对创建时间；若遇到系统服务（如 Windows 服务态 `mysqld.exe`）返回 `ERROR_ACCESS_DENIED (5)`，给出明确的系统服务/管理员权限指引。
* **冲突双路径自愈闭环**：
  * 启动前 2ms 双栈预检发现外部普通进程（如残留旧 `node.exe`）占用目标端口时，顶部弹出操作条：**「端口 5173 被 `node.exe (PID: 18420)` 占用」**，提供两个动作：
    1. **「强杀占用并启动」**：一键完成 `(pid, create_time)` 校验 → 终止进程 → 等待端口释放 → 拉起项目；
    2. **「忽略并启动（允许顺延）」**：以 `skip_precheck: true` 直接启动，交由 Vite / Next.js 自动顺延至 `5174` 并点亮端口偏移提示。

---

## 4. 界面信息架构与「极致低内存托盘模式」

```text
+--------------------------+-----------------------------------------------------------+
| [◫] [>_] DevDeck  [⚙][+] |  admin-web                                      —   □   × |
| [   工作台   |  端口 4  ] |  ● 运行中 01:24:10  ⎇ main       [↻重启][IDE][目录][配置][■停止] |
| [ 🔍 筛选项目或分组... ] |  D:\work\ecom-monorepo\packages\admin-web                 |
|                          +-----------------------------------------------------------+
| ⌄ 电商联调 (3)   [▶][■]  | [ 实时日志 | Git 状态 | 终端 ] [🔍 搜索(Ctrl+F)] 仅看报错 自动滚动 |
|   ● api-server     :8080 +-----------------------------------------------------------+
| ┃ ● admin-web      :5173 |  ⚠ 端口 5173 被 node.exe(18420) 占用 [强杀启动][忽略顺延] |
|   ○ h5-mobile            +-----------------------------------------------------------+
|                          |  VITE v6.x  ready in 312 ms                               |
| ⌄ 小程序联调 (2) [▶][■]  |  ➜  Local:   http://localhost:5173/  (Ctrl+左键打开)      |
|   ● api-server     :8080 |  [17:20:03] hmr update /src/App.vue                       |
|   ○ miniapp-bff          |  ... (按需流式日志 · 暂停滚动视口补偿防跳字)              |
+--------------------------+-----------------------------------------------------------+
| 系统托盘极轻驻留: 关闭窗口销毁 WebView2 (< 10MB)，左键单击秒级唤醒 / 右键快捷菜单    |
+--------------------------------------------------------------------------------------+
```

### 杀手级内存优化：托盘驻留释放 WebView2 及 5 项底层防坑保障
* 普通桌面前端框架隐藏窗口（`window.hide()`）时，后台 `msedgewebview2.exe` 进程组仍会常驻占用 **80MB–160MB** 内存。
* 由于 DevDeck **100% 状态与日志均在 Rust 内存维护**，当用户点击窗口关闭按钮最小化到托盘时（默认开启 `releaseWebviewOnTray: true`），直接**销毁并释放 WebView2 渲染进程**，后台仅剩纯 Rust 的 `DevDeck.exe`（常驻内存 **6MB–10MB**）；**左键单击托盘图标**时重新构建窗口并一次性拉取 `WorkspaceSnapshot`，`< 80ms` 瞬间恢复完整画面（开机自启带 `--minimized` 参数启动时，直接跳过初始建窗直入 `< 10MB` 托盘态）。
* **Tauri v2 窗口销毁/重建的 5 条工程铁律**：
  1. **左键抬起过滤 + 异步建窗防 COM 死锁**：Tauri v2 的 `TrayIconEvent::Click` 会在左/右键及按下/抬起时均触发，且回调运行在主窗口消息泵线程。必须严格限定 **`button == MouseButton::Left && button_state == MouseButtonState::Up`** 才触发唤醒（右键专用于弹出托盘菜单），并将 `WebviewWindowBuilder::new(app, "main", ...).build()` 投递至 `tauri::async_runtime::spawn` 异步执行 + `AtomicBool` 防并发重入，彻底规避 Windows WebView2 STA COM 死锁与右键误弹窗。
  2. **拦截默认无窗口退出**：在 `app.run` 中监听 `RunEvent::ExitRequested`，只要 `!is_quitting.load(Ordering::Acquire)` 即调用 `api.prevent_exit()`，确保销毁唯一窗口后主进程稳健常驻。
  3. **原生弹窗退出确认 + 全量优雅关停**：右键托盘点击「退出 DevDeck」且仍有服务运行时，直接调用 `tauri-plugin-dialog` 弹出零内存开销的原生 Win32 确认框（无需为确认退出重建 WebView2）；用户确认后，**并行对所有运行中受管项目（含 `docker compose` 容器项目）执行完整三级优雅关停**，全部结束后置 `is_quitting = true` 干净退出。
  4. **单实例锁与 `--internal-ctrl-c` 严格次序**：引入 `tauri-plugin-single-instance` 防止无任务栏图标时用户二次双击快捷方式双开实例（重复启动时自动唤醒已有实例主窗口）；**`main.rs` 必须在初始化单实例插件与 Tauri Builder 之前第一行优先拦截 `--internal-ctrl-c` 参数并直接退出**，防止停止信号辅助进程被单实例锁吞掉。
  5. **高分屏 DPI 逻辑像素持久化**：`window.inner_size()` 返回物理像素而 `WebviewWindowBuilder::inner_size()` 接收逻辑像素，`ui-state.json` 必须通过 `to_logical::<f64>(scale_factor)` 统一存储逻辑坐标与 `maximized: bool`（过滤最小化 `-32000, -32000` 与离线显示器越界坐标），杜绝 150% 缩放屏每次唤醒窗口膨胀 `2.25` 倍。

---

## 5. 核心数据模型与持久化设计

配置文件存放在 `%APPDATA%\DevDeck\`（同时支持程序同目录放置 `.portable` 文件切换便携模式）。
将**核心业务配置（`config.json`）**与**高频界面状态（`ui-state.json`，记录窗口逻辑像素尺寸位置、`maximized`、折叠分组、上次激活项目 ID，防抖写入）**物理分离；落盘统一采用 **写同目录临时文件 → `sync_all()` 刷盘 → 原子重命名（Atomic Rename）** 策略。保存配置时若删除了正在运行的项目，`ProcessManager` 自动联动优雅关停并回收其 Job 与日志缓冲。

```json
{
  "version": 1,
  "settings": {
    "theme": "mist-blue",
    "defaultEditor": "code",
    "openEditorAsAdmin": true,
    "minimizeToTray": true,
    "releaseWebviewOnTray": true,
    "maxLogLines": 3000,
    "maxLogBytesPerProject": 1048576,
    "injectFullstackEnv": true,
    "autoStartOnBoot": false
  },
  "groups": [
    {
      "id": "grp_ecom",
      "name": "电商全栈联调",
      "projectIds": ["prj_api", "prj_admin", "prj_h5"]
    }
  ],
  "projects": [
    {
      "id": "prj_admin",
      "name": "admin-web",
      "cwd": "D:\\work\\ecom-monorepo\\packages\\admin-web",
      "command": "pnpm",
      "args": ["run", "dev"],
      "stopCommand": null,
      "stopTimeoutMs": 5000,
      "extraPaths": [],
      "env": {},
      "expectedPort": 5173,
      "autoOpenBrowser": false
    },
    {
      "id": "prj_infra",
      "name": "local-infra",
      "cwd": "D:\\work\\ecom-monorepo\\deploy",
      "command": "docker",
      "args": ["compose", "up"],
      "stopCommand": {
        "program": "docker",
        "args": ["compose", "stop"],
        "timeoutMs": 15000
      },
      "stopTimeoutMs": 5000,
      "extraPaths": [],
      "env": {},
      "expectedPort": null,
      "autoOpenBrowser": false
    }
  ]
}
```

---

## 6. Rust ↔ 前端 IPC 接口契约

进程控制与日志流订阅完全解耦，所有命令通过 Tauri v2 `#[tauri::command]` 暴露（系统路径类操作统一接收受管 `project_id` 而非裸路径字符串，既适配 Tauri v2 ACL 权限模型，又从根源阻断任意路径执行风险）：

| 分类 | Command 名称 | 入参 / 返回 | 说明 |
| :--- | :--- | :--- | :--- |
| **配置与视图状态** | `get_workspace_snapshot` | `() -> WorkspaceSnapshot` | 窗口创建/唤醒时一次性拉取 `config` + `uiState` + 全部项目运行态（含 `startedAtMs`、`actualPorts`、`pendingConflict`） |
| | `save_workspace_config` | `(WorkspaceConfig) -> ()` | 原子保存项目、分组与全局设置（联动清理已删项目进程与开机自启注册表项） |
| | `save_ui_state` | `(UiState) -> ()` | 防抖保存折叠分组、当前选中项目 ID 等高频界面状态至 `ui-state.json` |
| | `scan_project_dir` | `(path: String) -> ScannedProject` | 全栈项目探测 + Monorepo 向上寻锁（限 4 层/遇到 `.git` 止）+ 虚拟环境与 Gradle/Docker 识别 |
| **进程与编排** | `start_project` | `(id: String, skip_precheck: bool) -> StartResult` | 刷新并展开注册表 PATH → 2ms 双栈预检 → `JOB_LIST + HANDLE_LIST` 原子入组启动 |
| | `stop_project` | `(id: String) -> ()` | 三级优雅退出（`stopCommand` / 防复用隔离 `Ctrl+C` / 等待 IOCP 归零超时后 `TerminateJobObject`） |
| | `restart_project` | `(id: String) -> StartResult` | 停止并等待 Job 归零与端口释放后重新启动（不重复触发 `autoOpenBrowser`） |
| | `start_group` | `(group_id: String) -> ()` | 复用已运行共享服务，按组内顺序立即依次拉起服务（支持中途取消与冲突熔断） |
| | `stop_group` | `(group_id: String) -> StopGroupResult` | 逆序优雅停机；**自动跳过仍被其他运行中分组引用的共享项目，并返回跳过项目及所属活跃分组列表供前端提示** |
| **按需日志流** | `subscribe_project_logs` | `(id: String, on_log: Channel<LogStreamPayload>) -> ()` | 切换激活项目时调用：自动回收旧通道，先推 `Snapshot`，再按 `seq` 推 `Append / ReplaceLine / Clear` |
| | `unsubscribe_project_logs` | `() -> ()` | 切离日志页时主动释放当前日志通道订阅 |
| | `clear_project_logs` | `(id: String) -> ()` | 清空指定项目的 Rust 内存环形日志缓冲并广播 `Clear` |
| **端口与网络** | `list_listening_ports` | `(only_dev: bool) -> Vec<PortInfo>` | Win32 双栈 `LISTEN` 扫描 + Job PID 归属匹配 + Docker/WSL 与内部受管项目识别 |
| | `kill_process_safe` | `(pid: u32, create_time: u64) -> ()` | 校验宿主保护名单与 `create_time` 防 PID 复用后安全终止外部冲突进程 |
| **内置终端** | `start_or_attach_terminal` | `(project_id, shell, cols, rows, force_restart, on_event) -> TerminalSessionInfo` | 单次 UAC 提权宿主复用 + ConPTY 交互会话连接与 128KB 缓冲回放 |
| | `clear_terminal_buffer` | `(project_id: String) -> ()` | 清空指定项目终端会话的后端 `SessionBuffer` 历史回放缓冲 |
| **系统便捷** | `open_in_editor` | `(project_id: String) -> ()` | 解析 `.cmd`/`.exe` 并调用配置的全局 IDE 打开受管项目目录 |
| | `open_in_explorer` | `(project_id: String) -> ()` | 在 Windows 资源管理器中打开受管项目目录 |

---

## 7. 推荐目录结构与工具链选型

```text
DevDeck/
├── package.json                # 锁定 @tauri-apps/api@^2 与 esbuild@^0.19.12 (兼容 Node v16+)
├── tsconfig.json               # TypeScript 严格模式配置
├── public/                     # 静态骨架资源 (构建时原样同步至 dist/)
│   └── index.html              # 单页入口骨架
├── scripts/
│   └── build.mjs               # 极简构建/开发服务脚本 (禁用 Node 20+ 专属 API，兼容 Node v16)
├── src/                        # 原生 TypeScript + CSS 渲染层 (零框架)
│   ├── main.ts                 # 应用启动、快照同步与全局快捷键
│   ├── store.ts                # 轻量前端 UI 状态容器
│   ├── api/
│   │   └── tauri.ts            # 强类型 Tauri invoke / Event / Channel (@tauri-apps/api) 封装
│   ├── views/
│   │   ├── sidebar.ts          # 分组与卡片列表 (事件委托 + querySelectorAll 多分组同步)
│   │   ├── logView.ts          # 按需日志流 + 视口补偿裁剪 + CSS.highlights 搜索 + 报错过滤
│   │   ├── gitView.ts          # 只读 Git 改动文件树与 SVG 提交分支图谱
│   │   ├── terminalView.ts     # 按需动态加载 xterm.js + 管理员 ConPTY 交互终端
│   │   ├── portTable.ts        # 端口监控与三重防误杀表格
│   │   └── projectModal.ts     # 添加/编辑项目、分组、删除确认与全局设置弹窗 (原生 <dialog>)
│   ├── utils/
│   │   ├── ansi.ts             # ANSI SGR 解析 (含反色) + URL 识别 + 防 XSS DOM 渲染
│   │   ├── dom.ts              # 极简 DOM 辅助工具
│   │   ├── gitGraph.ts         # Git 文件树压缩与拓扑泳道布局算法
│   │   ├── theme.ts            # 7 套莫兰迪主题元数据与 xterm 主题映射
│   │   └── url.ts              # HTTP/HTTPS 链接提取与本地通配地址规范化
│   └── styles/
│       ├── tokens.css          # CSS Variables (7 套深/浅莫兰迪主题色板/字号/间距)
│       └── main.css            # 布局与组件样式
└── src-tauri/                  # 100% Rust 核心逻辑
    ├── Cargo.toml
    ├── build.rs                # Tauri Windows 资源编译脚本
    ├── tauri.conf.json         # 窗口定义 (label: "main")、严格 CSP 与构建钩子配置
    ├── capabilities/
    │   └── default.json        # Tauri v2 最小权限声明 (core / event / dialog / opener:allow-open-url)
    ├── icons/
    │   └── icon.ico            # 应用与系统托盘图标
    └── src/
        ├── main.rs             # 第一行优先拦截 --internal-ctrl-c 分支退出，否则进入 Tauri 主程序
        ├── lib.rs              # 单实例锁、状态注入、ExitRequested 保活、窗口异步重建、指令注册
        ├── config.rs           # config.json 与逻辑像素 ui-state.json 分离存储、开机自启与原子落盘
        ├── scanner.rs          # Node(Monorepo 寻锁) / Rust / Go / Python(uv/venv) / Maven / Gradle / Docker 探测
        ├── env_win.rs          # 大小写不敏感环境变量合并、注册表 REG_EXPAND_SZ 实时展开与 which 解析
        ├── process/
        │   ├── mod.rs          # ProcessManager 五态状态机、共享服务引用计数保护与端口就绪编排
        │   ├── job_win.rs      # CreateProcessW(JOB_LIST+HANDLE_LIST)、IOCP 归零监听、安全 Ctrl+C 与兜底销毁
        │   └── log_buffer.rs   # Overlapped 管道按行 UTF-8/GBK 解码、跨块 CRLF、4KB 丢弃截断与双上限缓冲
        ├── ports.rs            # 双栈 LISTEN 扫描、多端口选举、WinNAT 诊断与三重防误杀校验
        └── tray.rs             # 左键抬起异步唤醒、右键分组启停菜单、原生弹窗确认与全量优雅关停退出
```

### 工具链与前端构建策略（Cargo 版 `cargo tauri` + 极简 `esbuild`）
* **统一使用 Cargo 版 Tauri CLI**：全局通过 Cargo 管理，摆脱 CLI 对高版本 Node 的依赖：
  ```powershell
  # 首次安装 Tauri v2 CLI
  cargo install tauri-cli --version "^2" --locked

  # 日常开发与正式打包
  cargo tauri dev
  cargo tauri build
  ```
* **前端极简打包与防阻塞联动（兼容当前本机 `Node v16.20.2` 环境）**：
  * 安装 `@tauri-apps/api@^2`（零第三方依赖、无 Node 引擎版本限制）与 **`esbuild@^0.19.12`**（`v0.20+` 要求 Node 18+，锁定 `0.19.12` 在本机 Node v16 下零警告运行，冷构建 `< 50ms`）。
  * **避免 `beforeDevCommand` 阻塞与常用端口冲突**：开发态通过 `scripts/build.mjs --serve` 同步 `public/index.html` 并启动 `esbuild` 内置静态服务（绑定 `127.0.0.1:14270`，避开常用业务端口），在 `tauri.conf.json` 配置：
    * `build.devUrl`：`"http://127.0.0.1:14270"`（Tauri 自动后台拉起 `beforeDevCommand` 并在端口就绪瞬间打开窗口）；
    * `build.beforeBuildCommand`：`node scripts/build.mjs`（一次性压缩打包 TS/CSS 并输出完整 `dist/`）；
    * `build.frontendDist`：`"../dist"`。

### 核心 Rust Crates
* `tauri = "2"` + `tauri-plugin-single-instance` + `tauri-plugin-dialog` + `tauri-plugin-opener`
* `tokio`（Overlapped 异步命名管道、IOCP 事件等待、50ms 定时批量刷日志、分组编排）
* `windows`（Win32 `CreateProcessW` 扩展属性列表、`JobObjects` + IOCP、`ConPTY`、`GetExtendedTcpTable`、进程与注册表 API）
* `which`（结合刷新后的 `PATH` 与 `PATHEXT` 精准解析 `.exe` / `.cmd` / `.bat` 绝对路径）
* `encoding_rs`（高性能按行 UTF-8 回退 GBK 双编码无损解码）
* `unicase` / `indexmap`（Windows 环境变量大小写不敏感有序合并）
* `serde` / `serde_json`（配置与强类型 IPC 序列化）
* `regex`（去 ANSI 后的 URL、异常冲突与报错级别特征提取）

---

## 8. 预留扩展点（二期平滑演进，不破坏一期架构）

底层纯 Rust + 极薄前端架构已为后续能力留好干净扩展槽：
1. **多套 `.env` 环境快速切换**：在项目模型中启用 `envProfiles`（如「本地 Mock」「测试服联调」「预发环境」），启动前在内存直接覆盖注入环境变量，无需反复手改磁盘 `.env` 文件防止误提交 Git。
2. **Hosts 方案切换与系统代理开关**：新增 `network.rs` 操作注册表 `Internet Settings` 一键切换系统代理；`hosts` 方案切换通过按需 UAC 提权助手执行。
3. **局域网「手机 ↔ 电脑」零安装秒传**：在 Rust 端内嵌按需启停的轻量 `axum` HTTP 服务，按需探测局域网物理网卡地址，互传测试截图、安装包与剪贴板文本。
4. **交互式伪终端（ConPTY）按需切换**：在项目高级设置增加「交互终端模式」开关，底层平滑切换至 `portable-pty` + 前端 `xterm.js`。

---

## 9. 本机环境评估与开发里程碑

### 本机环境现状
* **Rust 工具链**：`rustc 1.100.0` / `cargo 1.100.0` —— **已就绪，原生支持 Tauri v2 与 `windows` crate**。
* **Tauri CLI**：初始化前执行 `cargo install tauri-cli --version "^2" --locked`。
* **Node.js 环境**：本机当前全局为 `node v16.20.2` / `npm 8.19.4` —— 配合 `@tauri-apps/api@^2` + `esbuild@^0.19.12` 可直接完成前端编译与完整打包。

### 开发里程碑（3 阶段渐进交付）
1. **Milestone 1（底层进程闭环跑通）**：
   * 初始化 Tauri v2（含 `single-instance`、`capabilities`）+ 原生 TS (`esbuild`) 工程骨架；
   * 实现 `env_win.rs`（注册表 `REG_EXPAND_SZ` 展开 + `which` 解析 `.cmd` 双层引号转义）、`job_win.rs`（`JOB_LIST + HANDLE_LIST` 原子创建 + IOCP `ACTIVE_PROCESS_ZERO` 归零监听 + `--internal-ctrl-c <pid> <create_time>` 安全信号 + 兜底销毁）与 `log_buffer.rs`（Overlapped 管道按行 UTF-8/GBK 解码 + 4KB 丢弃截断 + 行数/字节双上限环形缓冲）；
   * 实现 `scanner.rs` 全栈项目导入，跑通单项目五态启停与 60fps 彩色日志面板（专项验证空格路径 `.cmd` 派生多层孙进程的优雅 `Ctrl+C` 与零残留回收）。
2. **Milestone 2（多分组联调与极轻托盘可用）**：
   * 实现 `ports.rs`（双栈 `LISTEN` 扫描 + Job PID 交集多端口主端口选举 + 本地访问 URL 规范化）；
   * 完成工作分组编排一键全启、**多分组共享服务引用检测与跳过提示的一键全停**、逻辑像素 `ui-state.json` 与 `config.json` 原子持久化；
   * 打通系统托盘常驻、**左键抬起异步重建 WebView2**（`< 10MB` 驻留 + `0% CPU` 休眠轮询）与**退出原生确认弹窗 + 全项目（含 `docker compose`）一并优雅关停**闭环。
3. **Milestone 3（端口监控与冲突自愈收官）**：
   * 完成独立端口监控面板、Docker/WSL 宿主保护、内部受管项目联动保护与 `(pid, create_time)` 防复用查杀；
   * 打通「启动前 2ms 双栈预检 + WinNAT 保留端口诊断 → 冲突双路径操作条（强杀启动 / 忽略顺延）」与「端口偏移告警」；
   * 执行 `cargo tauri build` 输出 Release 安装包，实测验证连续开关窗口 50 次后的内存稳定性、冷启动耗时与托盘常驻内存。

---

## 10. macOS（Apple Silicon）平台适配

macOS 版本通过 `#[cfg(windows)]` / `#[cfg(unix)]` 在模块边界分裂实现、统一导出同名 API，Windows 构建路径保持不变。

### 10.1 平台能力映射

| 能力 | Windows 实现 | macOS（`unix`）实现 |
| --- | --- | --- |
| 进程树原子管控 | `process/job_win.rs`：Win32 Job Object（`JOB_LIST`、`ACTIVE_PROCESS_ZERO`） | `process/job_unix.rs`：子进程 `setsid()` 自成会话 / 进程组，`pgid == root pid`；`kill(-pgid, ...)` 广播信号，`kill(-pgid, 0)` 轮询模拟活跃进程归零 |
| 优雅停止 | `--internal-ctrl-c` 助手注入 `CTRL_C_EVENT` | 向进程组发送 `SIGINT`，超时后 `SIGKILL` |
| 日志管道 | Overlapped 命名管道 + IOCP | 匿名管道 + 读线程 + `tokio::sync::mpsc`（`ProcessPipe` 保持与 `NamedPipeServer` 相同接口） |
| 交互终端 | `terminal/conpty_win.rs`：ConPTY + UAC 提权宿主 | `terminal/pty_unix.rs`：`openpty` + `setsid`/`TIOCSCTTY`，`poll` 读线程；支持 `zsh`/`bash`/`fish`/`sh`，无提权门禁（`elevated_ready = true`） |
| 端口扫描 | `GetExtendedTcpTable`（IPv4/IPv6） | `sys_macos.rs`：libproc `proc_listallpids` + `proc_pidinfo(PROC_PIDLISTFDS)` + `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)`，失败回退 `lsof -nP -iTCP -sTCP:LISTEN -Fpcn` |
| 进程元数据 / 防复用查杀 | `OpenProcess` + `GetProcessTimes` + `TerminateProcess` | `proc_pidinfo(PROC_PIDTBSDINFO)` 读取 `pbi_pgid` / `pbi_start_tvsec`；`SIGTERM` → 3s 轮询复核创建时间 → `SIGKILL` |
| 环境变量刷新 | 读取注册表 `HKLM/HKCU` `REG_EXPAND_SZ` 并展开 `%VAR%` | 捕获登录 shell 环境 `$SHELL -ilc 'env -0'`（3.5s 超时、1.5s 缓存），支持 `$VAR` / `${VAR}`，PATH 以 `:` 合并 |
| 可执行文件解析 | `which` + `PATHEXT` + `.cmd` 双层引号 | 检查可执行位（`mode & 0o111`），`which_in` + PATH 手工扫描；无权限提示 `chmod +x` |
| IDE 探测 | 注册表卸载项 + 常见安装目录 + PATH | 扫描 `/Applications`、`~/Applications`、`/System/Applications`，优先 bundle 内 CLI（如 `Contents/Resources/app/bin/code`），`.app` 通过 `/usr/bin/open -a` 打开 |
| 文件定位 / 打开目录 | `explorer.exe /select,`、`explorer.exe` | `open -R <file>`、`open <dir>` |
| 开机自启 | `HKCU\...\Run` 注册表项 | `~/Library/LaunchAgents/com.devdeck.app.plist` + `launchctl bootstrap/bootout gui/<uid>`（`--minimized`） |
| 配置目录 | `%APPDATA%\DevDeck` | `~/Library/Application Support/DevDeck`（支持 exe 旁或 `.app` 上级 `.portable` 便携模式） |
| 窗口与标题栏 | 无边框 `decorations(false)` + 前端自绘窗口控制按钮 | 原生红绿灯：`decorations(true)` + `titleBarStyle: Overlay` + `hiddenTitle(true)`；前端按 `data-platform="macos"` 隐藏 `.window-controls` 并为头部预留红绿灯内边距；`RunEvent::Reopen` 负责 Dock 图标点击重建窗口；`Menu::default` 提供 `⌘C/⌘V` 等编辑快捷键 |
| 快捷键与文案 | `Ctrl+X`、PowerShell、UAC 管理员终端 | 前端 `src/utils/platform.ts` 统一检测平台：`shortcut()` 生成 `⌘X`，`applyPlatformToDocument()` 标记 `data-platform` 并改写静态 `Ctrl+` 提示、终端默认 shell（`zsh`）与静态文案 |
| 打包产物 | `tauri.conf.json`：NSIS `.exe` + 便携 exe | `tauri.macos.conf.json`（构建脚本在 darwin 下自动 `--config` 合并）：`app`、`icons/icon.icns`、`minimumSystemVersion: 11.0`、ad-hoc 签名（`signingIdentity: "-"`）；DMG 由 `scripts/tauri-build.mjs` 在构建后用 `hdiutil create -srcfolder` 生成（规避新版 macOS `hdiutil` 输出变化导致 Tauri 内置 `bundle_dmg.sh` 失败的问题） |

### 10.2 平台信息 IPC

新增 `get_platform_info` 命令，返回 `PlatformInfo { os, arch, isMacos, isWindows, defaultShell, pathSeparator }`，供前端与调试面板按平台分支。

### 10.3 测试

* 单元测试：`cargo test --lib` 在 macOS 上覆盖端口扫描（libproc 真实监听端口）、PTY 启停、编辑器路径解析（含 `.app`、无执行权限提示）、扫描器平台路径等。
* 集成测试：`src-tauri/tests/job_integration_unix.rs`（`#![cfg(unix)]`）验证带空格路径的 shell 包装脚本、多层进程树（`sh -> node -> node`）进程组回收、libproc 端口探测与零僵尸残留；原 `job_integration.rs` 标记 `#![cfg(windows)]` 仅 Windows 运行。
* 产物脚本：`scripts/lib/artifact-engine.mjs` 按平台识别主程序名（`devdeck` / `devdeck.exe`）与安装包目录（`dmg` / `nsis` / `msi` / `appimage` / `deb`），`npm run test:artifacts` 在 macOS 同样通过。
