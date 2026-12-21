# DevDeck

[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64%20%7C%20macOS%2011%2B%20Apple%20Silicon-0078D6?logo=windows)](https://github.com/czh26/DevDeck)
[![Tauri](https://img.shields.io/badge/Tauri-v2-FFC131?logo=tauri&logoColor=black)](https://v2.tauri.app/)
[![Rust](https://img.shields.io/badge/Backend-Rust-DEA584?logo=rust&logoColor=black)](https://www.rust-lang.org/)
[![TypeScript](https://img.shields.io/badge/Frontend-Vanilla%20TS-3178C6?logo=typescript&logoColor=white)](https://www.typescriptlang.org/)
[![License](https://img.shields.io/badge/License-PolyForm%20Noncommercial%201.0.0-orange.svg)](./LICENSE)

**面向 Windows 与 macOS（Apple Silicon）全栈开发者的极致轻量级本地开发工作台。**

在一个窗口内统一管理多项目前后端服务启停、实时彩色日志、内置终端（Windows 管理员 ConPTY / macOS 本机 PTY）、端口监控查杀与 Git 变更图谱；关闭窗口退居系统托盘后自动释放 WebView（Windows WebView2 / macOS WKWebView），后台常驻内存稳定控制在 **< 10MB**。

<p align="center">
  <img src="./docs/preview-carousel.webp" alt="DevDeck 主界面深浅莫兰迪主题轮播预览" width="100%" />
  <br />
  <sub>默认深色莫兰迪（霜雾灰蓝 V6-1） ↔ 浅色莫兰迪（云雾灰蓝 V7-1）自动轮播预览</sub>
</p>

---

## 为什么选择 DevDeck？

日常进行前后端或微服务本地联调时，开发者往往会遇到这些痛点：

- **窗口泛滥**：同时启动前端、网关、多个后端与中间件，要开一堆 IDE 和终端窗口来回切换。
- **僵尸进程残留**：终端关掉后子进程仍在后台占着端口，下次启动频繁报错。
- **日志卡顿与乱码**：GBK / UTF-8 编码混杂、超长报错行刷屏导致控制台卡死或内存暴涨。
- **常驻资源开销大**：传统 Electron 桌面工具光挂在后台就吃掉数百 MB 内存。

**DevDeck 的设计原则**：100% 核心逻辑与状态真相由 **Rust 后端** 承担，前端采用 **零框架原生 HTML / CSS / TypeScript** 作为极薄视图层，窗口可随时销毁重建，进程与日志服务在后台无缝运转。

---

## 核心特性

### 1. 极轻架构与托盘驻留（< 10MB）
- **零前端框架开销**：基于原生 TypeScript + CSS Variables 构建（内置 **7 套低饱和莫兰迪主题**：3 深 4 浅），配合 esbuild 按需动态分包与 Tree-shaking，首屏与托盘唤醒极快。
- **WebView2 按需释放**：开启「关闭到托盘释放 WebView2」后，关闭主窗口仅保留 Rust 核心常驻托盘（内存 < 10MB），左键单击托盘图标秒级无损恢复全部运行态、时长与日志快照。
- **托盘快捷编排与单实例**：托盘右键菜单支持按联调分组一键启动/停止服务；支持 `--minimized` 开机静默启动，重复启动自动唤醒已有窗口。

### 2. 全栈项目自动扫描与分组编排
- **开箱即用的目录探测**：导入项目目录自动识别技术栈、包管理器、可用脚本与预期端口：
  - **Node.js / 前端 / 全栈**：解析 `package.json`，支持 **Monorepo 向上寻锁** 自动识别 `pnpm` / `yarn` / `bun` / `npm`
  - **Rust**：`Cargo.toml`
  - **Go**：`go.mod`
  - **Java / Kotlin**：`pom.xml`（Maven）、`build.gradle` / `build.gradle.kts`（Gradle 无守护模式）
  - **Python**：`uv.lock`、`pyproject.toml`、`requirements.txt`、`manage.py`（Django）
  - **Docker Compose**：`compose.yaml` / `docker-compose.yml`
- **多项目联调分组**：将关联的前后端服务编排进同一分组一键启停；同一个基础服务可同时归属多个分组，启动时自动复用运行中实例并同步卡片状态。

### 3. 进程树原子管控（零僵尸进程）
- **原子入组、彻底清理**：Windows 下所有受管服务绑定 Win32 Job Object；macOS / Linux 下每个服务运行在独立 POSIX 会话 / 进程组（`setsid`）中。配合三级优雅退出策略（Windows 为 `CTRL_C_EVENT` 助手，macOS 为进程组 `SIGINT` → `SIGKILL`），停止单个项目或退出 DevDeck 时彻底清理整棵进程树。
- **实时环境变量刷新**：每次启动服务自动读取并展开最新环境变量（Windows 读取注册表，macOS 捕获登录 shell 环境），修改 `PATH` 等配置后无需重启 DevDeck 即可生效。

### 4. 高性能实时日志控制台
- **双编码与防爆内存**：Rust 端按行自动进行 UTF-8 / GBK 双解码；内置**行数 + 字节数双重环形缓冲上限**，并对超长无换行单行（> 4KB）执行 O(1) 截断防护。
- **按需单通道订阅**：仅订阅当前正在查看的项目日志（Tauri v2 `Channel` + 50ms 批量聚合推送），后台运行项目零 IPC 序列化开销。
- **流畅检索与阅读**：支持 ANSI 彩色渲染（含 256 色、TrueColor 与 SGR 反色）、`Ctrl + 左键` 直达外部浏览器打开 URL、纯 CSS 级别过滤（0ms 快速聚焦报错）、基于原生 `CSS.highlights` 的关键词高亮（不破坏文本选区），以及上滚回看日志时自动暂停头部裁剪并补偿滚动位置，防止画面跳动。

### 5. 内置交互终端
- 基于 `xterm.js`，可在项目面板内直接打开交互式命令行：Windows 使用原生 ConPTY；macOS 使用 `openpty` 本机 PTY，支持 `zsh` / `bash` / `fish` / `sh`。
- Windows 采用**单次 UAC 提权复用架构**（Elevated Helper Host，通过本地命名管道 + 双向 PID 校验 + 256-bit Token 握手通信）：多个项目复用同一个提权宿主，免去反复弹窗，且主程序退出时自动销毁所有会话；macOS 无 UAC 概念，直接以当前用户身份启动本地终端。

### 6. 端口监控与冲突预检自愈
- **全机端口透视与安全查杀**：实时列出本机 IPv4 / IPv6 TCP `LISTEN` 端口，自动归类受管项目、Docker / WSL、普通用户进程与系统进程，提供关键系统进程防误杀保护。
- **启动前冲突预检与自愈**：启动项目前自动探测预期端口占用，并能识别 Windows WinNAT / Hyper-V 保留端口冲突与 macOS 特权端口（< 1024）权限拒绝，支持一键安全强杀占用进程并启动或允许端口顺延。

### 7. 内置 Git 视图与一键跳转 IDE
- **项目级 Git 状态总览**：展示当前分支、上游领先/落后提交数、Stash 数量及合并/变基等仓库状态（支持 Monorepo 子目录聚焦）。
- **变更文件树与提交图谱**：提供紧凑目录变更树与 SVG 提交历史图谱，支持查看任意提交的变更文件清单。
- **本机 IDE 自动探测**：自动检测本机已安装的编辑器（如 VS Code、Cursor、Zed、JetBrains 系列等），支持一键在编辑器或系统文件管理器（资源管理器 / 访达）中打开项目与变更文件。

---

## 系统架构

```mermaid
flowchart LR
    subgraph UI["前端视图层（WebView2 / WKWebView · 原生 HTML/CSS/TS · 可销毁重建）"]
        Sidebar["项目分组 / 服务卡片"]
        Console["实时日志 / Git 图谱 / 内置终端"]
        Ports["端口监控与安全查杀"]
    end

    subgraph IPC["Tauri v2 IPC"]
        Cmd["Commands & Events"]
        Chan["Channel 流式推送"]
    end

    subgraph Core["Rust 核心层（托盘常驻 < 10MB）"]
        PM["ProcessManager + LogBuffer"]
        Term["TerminalManager (ConPTY / PTY)"]
        Scan["ProjectScanner + Git"]
        Port["PortInspector (双栈监听与冲突预检)"]
        Tray["SystemTray + ConfigStore"]
    end

    subgraph OS["系统平台层"]
        Win["Windows: Win32 Job Object / ConPTY / Registry / IP Helper"]
        Mac["macOS: POSIX 进程组 / openpty / libproc / LaunchAgent"]
    end

    UI <--> IPC <--> Core <--> OS
```

更详尽的底层设计与架构规范可参阅 [DESIGN.md](./DESIGN.md)。

---

## 常用快捷键

| 快捷键 | 作用域 | 功能 |
| --- | --- | --- |
| `Ctrl + F`（macOS `⌘F`） | 工作台（日志 / Git）或端口监控 | 聚焦当前视图关键词搜索框 |
| `Ctrl + B`（macOS `⌘B`） | 全局（非终端焦点） | 折叠 / 展开左侧项目边栏 |
| `Ctrl + L`（macOS `⌘L`） | 工作台（实时日志） | 清空当前项目日志 |
| `Ctrl + R`（macOS `⌘R`） | 工作台 / 端口监控（非终端焦点） | 启动或重启当前激活项目 / 立即扫描端口 |
| `Ctrl + 左键`（macOS `⌘ + 左键`） | 实时日志 / 内置终端 | 在系统默认浏览器中打开 URL 链接 |
| `Esc` | 全局 | 关闭弹窗、右键菜单或 Git 提交详情抽屉 |

---

## 快速开始

### 运行环境要求
- **Windows**：Windows 10 / 11 (x64)，需安装 Microsoft Edge WebView2 Runtime（Windows 11 默认自带）。
- **macOS**：macOS 11+（Apple Silicon / arm64，已在 M 系列芯片上适配），系统自带 WKWebView。
- **从源码构建**：
  - [Node.js](https://nodejs.org/) 18+
  - [Rust](https://www.rust-lang.org/) 工具链（Windows 为 MSVC，macOS 为 `aarch64-apple-darwin`，需 Xcode Command Line Tools）与 Tauri CLI（`cargo install tauri-cli --version "^2"`）

### 本地开发

```bash
# 1. 克隆仓库
git clone https://github.com/czh26/DevDeck.git
cd DevDeck

# 2. 安装前端与构建脚本依赖
npm install

# 3. 启动桌面应用开发模式
npm run tauri:dev
```

### 构建与发布

```bash
# 正式打包（Windows 自动构建 NSIS 安装包与便携版 exe；macOS 自动构建 .app 与 DMG，
# 并归档至 releases/ 同时清理冗余编译缓存）
npm run tauri:build

# 正式打包但保留 Rust release 增量缓存以加快下次构建
npm run tauri:build:keep
```

构建完成后，发行产物会归档到 `releases/` 目录：

- **Windows**：`DevDeck_<version>_x64-setup.exe`（NSIS 安装包）、`devdeck.exe`（免安装便携版）、`SHA256SUMS.txt` & `release-manifest.json`
- **macOS（Apple Silicon）**：`DevDeck_<version>_aarch64.dmg`（DMG 安装包）、`devdeck`（免安装可执行文件）、`SHA256SUMS-macos-arm64.txt` & `release-manifest-macos-arm64.json`

### 常用工程命令

| 命令 | 说明 |
| --- | --- |
| `npm run typecheck` | 运行 TypeScript 类型检查 |
| `npm run test:rust` | 运行 Rust 单元测试与进程树集成测试（Windows Job Object / macOS 进程组） |
| `npm run test:artifacts` | 运行产物瘦身与归档脚本测试 |
| `npm run artifacts:report` | 查看当前构建产物磁盘占用报告 |
| `npm run artifacts:slim` | 清理冗余编译缓存并瘦身 `src-tauri/target` |

---

## 项目结构

```text
DevDeck/
├── public/                 # HTML 入口模板
├── src/                    # 零框架原生 TypeScript 前端
│   ├── api/                # Tauri IPC 命令与事件封装
│   ├── styles/             # 7 套莫兰迪主题 Design Tokens 与全局样式
│   ├── utils/              # ANSI 解析、DOM 工具、Git 图谱布局、主题与 URL 解析
│   ├── views/              # 侧边栏、日志、Git、终端、端口表格与弹窗视图
│   ├── store.ts            # 轻量单向数据流 UI 状态容器
│   └── main.ts             # 前端启动与窗口生命周期协调
├── src-tauri/              # Rust 核心层（Tauri v2）
│   ├── src/
│   │   ├── process/        # 进程生命周期、job_win.rs (Win32 Job) / job_unix.rs (POSIX 进程组)、双上限日志缓冲
│   │   ├── terminal/       # conpty_win.rs (ConPTY + UAC 宿主) / pty_unix.rs (openpty 本机 PTY)
│   │   ├── scanner.rs      # 多语言项目自动探测与 Monorepo 寻锁
│   │   ├── ports.rs        # 双栈端口监听扫描、主端口选举与三重防误杀查杀（GetExtendedTcpTable / libproc+lsof）
│   │   ├── git.rs          # Git 仓库状态、变更与提交历史读取
│   │   ├── env_win.rs      # 环境变量刷新（注册表 / 登录 shell）与 IDE 探测
│   │   ├── sys_macos.rs    # macOS libproc 进程/端口查询封装
│   │   ├── config.rs       # 配置与窗口几何信息原子落盘、开机自启（注册表 / LaunchAgent）
│   │   └── tray.rs         # 系统托盘与优雅退出调度
│   └── tests/              # 进程树集成测试（job_integration.rs Windows / job_integration_unix.rs POSIX）
├── scripts/                # 前端构建、Tauri 包装脚本与产物瘦身归档引擎
└── DESIGN.md               # 完整架构与核心机制设计文档
```

---

## 许可协议

本项目采用 [PolyForm Noncommercial License 1.0.0](./LICENSE)（源代码可见，非 OSI 开源协议）：

- **允许**：个人学习、研究、测试、娱乐等非商业用途，可修改并按相同条款分发（须保留 [LICENSE](./LICENSE) 与版权声明）。
- **禁止**：任何商业用途。
- **商业授权**：商业使用须事先取得版权方（czh26、haichao）书面授权，请通过 [GitHub Issues](https://github.com/chao2949717794-arch/DevDeck/issues) 联系作者。
