# 更新日志（Changelog）

本文档记录 **DevDeck** 每个正式版本的重要变更，格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/) 与语义化版本规范（[SemVer](https://semver.org/lang/zh-CN/)）。

---

## [v1.2.1] - 2026-12-17

### 修复（Fixed）
- **macOS DMG 安装布局**：DMG 内除 `DevDeck.app` 外新增 `Applications` 快捷方式，挂载后即为标准的「拖拽到 Applications」安装界面，避免用户直接从只读挂载卷运行导致应用不出现在「应用程序」/ Launchpad 中。
- **macOS 侧边栏头部排版**：为原生红绿灯预留独立顶部行，工具栏（折叠按钮、`>_` 徽标、DevDeck 标题、设置、添加按钮）移到第二行并收紧间距，修复窄窗口（侧边栏 236px）下设置按钮被挤出、`+` 按钮贴边以及红绿灯与图标行垂直不对齐的问题。

---

## [v1.2.0] - 2026-12-17

### 新增（Added）
- **macOS（Apple Silicon / arm64）原生支持**：新增完整 macOS 平台实现，基于 POSIX 进程组（`setsid` + 信号优雅退出）与匿名管道替代 Win32 Job Object，使用 `openpty` 本机 PTY、`libproc` / `lsof` 端口与进程探测、登录 shell 环境捕获；窗口采用原生红绿灯 + Overlay 标题栏、标准 macOS 菜单与 Dock 重开行为，快捷键与界面文案自动适配 `⌘` / `⇧⌘` / `⌥⌘`。
- **项目级 Java 版本选择**：项目编辑弹窗新增「Java 版本（JAVA_HOME）」下拉框，自动探测本机 JDK（`/usr/libexec/java_home`、JavaVirtualMachines、Homebrew、SDKMAN、jenv、asdf、Gradle 及 Windows 各厂商目录）并解析版本、厂商与架构；选择后自动写入项目环境变量 `JAVA_HOME` 并在启动时把 `$JAVA_HOME/bin` 前置到 PATH；扫描 Maven / Gradle 项目时解析 `pom.xml` / `build.gradle` 声明的主版本并自动匹配同主版本 JDK。
- **自动化构建与发布流水线**：新增 CI 工作流（Windows + macOS 矩阵执行类型检查、前端构建、产物引擎测试与 Rust 测试）；重构 Release 工作流，Windows 与 macOS 分别构建后由统一发布任务汇总双平台安装包、校验和与合并版 Release Notes。

### 修复（Fixed）
- **macOS 启动项目工具链回退**：`pnpm` / `yarn` 不在 PATH 时回退 `corepack pnpm/yarn`；无 wrapper 的 Maven 项目在 `mvn` 缺失时自动回退 `~/.m2/wrapper/dists` 缓存发行版、IntelliJ IDEA / OpenIDEA 内置 Maven 或 SDKMAN / asdf / Homebrew 目录。
- **macOS 打开 IDE 自动探测回退**：默认编辑器不可用时自动回退到本机已探测 IDE 并持久化，新增 OpenIDEA 探测。
- **macOS 打包与产物归档**：新增 `tauri.macos.conf.json`（ad-hoc 签名、`icon.icns`、最低 macOS 11.0），由构建脚本调用 `hdiutil create -srcfolder` 生成 DMG，产物引擎与发布清单支持 `devdeck` / `.dmg` / `SHA256SUMS-macos-arm64.txt`。
- 合并上游交互式 Git 工作台、可拖拽分栏、Apple HIG 莫兰迪主题与非提权 IDE 启动等更新，并同步移除已废弃的提权启动路径。

---

## [v1.1.0] - 2026-12-09

### 新增（Added）
- **7 套低饱和莫兰迪主题系统**：内置 3 套深色主题（霜雾灰蓝、极夜绯红、鼠尾草灰绿）与 4 套浅色主题（云雾灰蓝、柔雾干枯玫瑰、浅灰鼠尾草、温润燕麦石膏），在「设置」弹窗顶部支持可视化色卡实时预览与持久化切换；内置 `xterm.js` 终端、Git 图谱与托盘重建窗口同步适配深/浅外观，实现零闪屏秒级唤醒。
- **日志与终端 `Ctrl + 左键` 直达链接**：自动识别实时日志及内置 ConPTY 终端输出中的 URL，按住 `Ctrl + 左键` 直接在系统默认浏览器中打开。
- **自定义右键菜单与安全删除确认弹窗**：支持项目行、分组标题与日志区的快捷上下文操作；删除项目时提供明确的安全提示弹窗（仅移除 DevDeck 配置，不删本地源码目录）。
- **自动化发布流水线**：新增版本清单一致性校验脚本与 GitHub Actions Windows 自动发版工作流，推送 `v*.*.*` 标签后自动完成测试、打包与 GitHub Release 发布。

### 优化与改版（Changed）
- **全新全高双栏一体化布局**：合并旧版顶栏与项目头栏，彻底移除底部冗余状态栏；日志搜索、报错过滤、自动滚动开关与清屏/复制动作上移至日志画布正上方，并支持 `Ctrl+B` 折叠侧边栏与紧凑窗口自适应。
- **侧边栏主视图切换升级**：将「工作台 / 端口」切换区升级为「雾面镜光胶囊」弹簧滑块样式，新增图标、端口独立胶囊数字徽标及服务运行态实时绿点提示，与右上角主按钮及选中项目卡视觉语言统一。
- **分组折叠与编排体验优化**：放大并润色分组展开/收起触发区域，移除分组一键启动中多余的端口就绪等待触发器，加速多服务并发联调启动。
- **前端按需懒加载**：将 `xterm.js` 与 `addon-fit` 拆分为异步动态分包，仅在打开终端标签时加载，进一步压缩首屏体积与托盘唤醒耗时。

### 修复（Fixed）
- **无障碍与多主题可读性校准**：全量复核并修正 7 套莫兰迪主题下的正文、次级文本、选中态与 ANSI 16 色日志对比度，满足 WCAG AA 标准。
- **弹窗与状态同步加固**：修复弹窗 `CloseWatcher` 锁竞争、反向拖拽遮罩误关弹窗、慢保存竞态抑制以及多轮代码审计中发现的进程/端口/终端边界问题，并补充 Win32 Job Object 集成测试覆盖。

---

## [v1.0.0] - 2026-12-07

### 新增（Added）
- **极轻双层桌面架构**：Tauri v2 + Rust 核心层搭配零框架原生 HTML / CSS / TypeScript 视图层，关闭窗口释放 WebView2 后托盘常驻内存 `< 10MB`。
- **多技术栈自动扫描与分组编排**：支持 Node.js（含 Monorepo 向上寻锁 `pnpm` / `yarn` / `bun` / `npm`）、Rust、Go、Java（Maven / Gradle）、Python（`uv` / `venv` / Django）与 Docker Compose 自动探测，以及跨分组共享服务联调编排。
- **Win32 Job Object 进程树管控**：服务进程原子入组并支持三级优雅退出与环境变量实时刷新，彻底消除 Windows 僵尸子进程。
- **高性能双编码实时日志**：支持 UTF-8 / GBK 双编码解析、行数与字节数双上限环形缓冲、ANSI 彩色渲染与原生 `CSS.highlights` 无损搜索高亮。
- **单次 UAC 复用 ConPTY 管理员终端**：多项目共享单一受保护提权宿主（命名管道 + PID 校验 + 256-bit Token），免除重复弹窗。
- **全机端口监控与冲突预检自愈**：支持 IPv4 / IPv6 监听端口透视、Docker/WSL/系统进程防误杀保护、启动前端口占用与 WinNAT 保留端口探测。
- **内置 Git 状态图谱与 IDE 跳转**：提供改动文件树、SVG 提交历史泳道图及本机 IDE 自动探测打开能力。
