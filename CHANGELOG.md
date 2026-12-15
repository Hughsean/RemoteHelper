# Changelog

All notable changes to RemoteHelper will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [4.0.1] - 2026-12-16

### 改进

- 深色模式采用 Windows 11 任务管理器风格。左侧导航可展开，主机和刷新间隔移到顶部，服务列表使用紧凑行和列分隔线。浅色模式保留顶部导航。
- 刷新列表或操作服务时，按钮保持原有外观，鼠标显示禁止操作光标，避免重复点击和整页闪烁。
- macOS 本地构建和标签发布共用 `build.sh`，明确指定 Apple Silicon 目标。新增 GitHub Actions 检查应用打包和临时签名。

## [4.0.0] - 2026-12-16

### 升级说明

- 客户端和服务端统一使用 v2 签名握手，需一起升级。首次部署请先运行 `RemoteHelperServer.exe --init-server-identity`，已有服务端身份可继续使用。
- 运行新版 `keygen` 生成 `remotehelper-key.json`，更新服务端的授权公钥和需要的历史管理员公钥。密钥文件使用 Argon2id 和 AES-256-GCM。
- 按 [配置示例](config.example.toml) 更新配置。`[web_panel]` 改为 `[server]`，隧道开关改为 `frpc_enabled`，服务控制开关改为 `allow_control`。

### 改进

- 升级到 GPUI Kit 1.0.0，更新工作区依赖并固定发布构建的锁文件。监控和服务列表按需刷新，模拟数据与真实连接使用独立会话。
- 趋势图按窗口读取压缩块，放大后重新加载细节。滑轨单独汇总已封存数据和最新尾段，增量更新实时曲线。
- 历史同步优先下载可见日期。同一天内平移或跟随时复用下载进度，离开监控页后暂停新请求。新配置默认关闭预取，可在设置中调整。
- 服务端按连接顺序处理请求，复用加密帧收发逻辑。Windows 硬件访问统一使用 `windows-sys`。
- 监控页底栏的刷新间隔改为与趋势图一致的状态样式：圆点加时长，去掉下拉箭头，暂停时整体弱化。

### 修复

- 修复首次封存前历史范围不完整、停录后过期日文件无法清理、跨窗口缺口被阶梯覆盖的问题。离线打开时定位到本地最新采样。
- macOS 客户端补齐应用菜单和窗口快捷键：应用菜单提供设置、隐藏和退出，Command+Q、Command+W、Command+M、Control+Command+F 等快捷键恢复响应。

## [3.0.0] - 2026-11-26

### 新增

- Windows 服务端可在后台持续记录 CPU、内存、网络及可用的温度、功率等指标。采样历史按 UTC 日期保存，支持写入中断后恢复，并按天数或容量清理。
- 桌面端分页同步历史，按服务端身份隔离本地缓存，支持登录前离线回看。趋势图标记采样缺口、时钟回拨、待同步区间和已淘汰历史。
- 登录前后均可进入统一的「设置」，调整主题、磨砂、动画、登录后页面、默认采样刷新和本地缓存。服务器指纹、历史采样与封存、保留策略、时钟和权限归入「远程服务器」，由授权管理员保存更改。

### 改进

- 重做监控趋势图，支持以指针为锚点滚轮缩放、Shift + 滚轮平移，以及按时间加权合并密集采样。底部滑轨独立显示完整的已缓存历史概览，实时跟随时选框贴住右端。
- 左击趋势图定格当前区间，右击恢复实时跟随，保留当前时间窗口宽度。可拖动底部选框和手柄浏览历史，双击滑轨恢复默认窗口。
- 桌面客户端正文、底栏和设置页使用统一的窗口材质。连接状态位于顶部标签栏，刷新间隔位于监控页底栏。
- 简化登录和新增服务流程，统一窗口级通知。关闭 macOS 窗口后，从 Dock 重开可恢复原来的页面。
- Rust 工作区成员统一移入 `crates/`，共享依赖集中声明。
- macOS 安装包提供 Apple Silicon 版，Windows 提供 x64 客户端和服务端。

### 升级说明

1. 使用远程历史时，请同时升级客户端和 Windows 服务端，并备份当前 `config.toml`、服务端身份文件及已有历史。旧服务端可继续用于实时监控；已固定指纹的地址需要通过身份校验。
2. 首次启用历史时，在 `config.toml` 所在的部署目录运行 `RemoteHelperServer.exe --init-server-identity`，核对输出的 SHA-256 指纹后启动服务端。Windows 身份文件使用部署目录的继承权限，请确保服务账户能读取它。已初始化的部署沿用现有身份文件。
3. 如需远程修改历史设置，将客户端公钥加入 `[web_panel].authorized_keys` 和 `[history].admin_keys`，再重启服务端。实时请求与历史同步各用一条 TCP 连接，请将并发上限设为至少 2。默认历史目录为部署目录下的 `history/`。

### 下载

| 平台 | 文件 |
| --- | --- |
| Windows x64 客户端 | `RemoteHelper-x86_64-pc-windows-msvc.exe` |
| Windows x64 服务端 | `RemoteHelperServer-x86_64-pc-windows-msvc.zip`（含服务端、`keygen`、配置示例和许可证） |
| macOS 15+ Apple Silicon | `RemoteHelper-aarch64-apple-darwin.dmg` |

macOS 安装包使用 ad hoc 签名。

## [2.3.1] - 2026-11-25

### Fixed

- Windows 客户端将应用图标嵌入可执行文件，修复标题栏、任务栏和文件资源管理器中的图标缺失。
- macOS 客户端在应用包中生成并嵌入 `icns` 图标，修复 Dock 和访达中的图标缺失。

### Changed

- 清理桌面客户端遗留的 Dioxus 构建配置。

## [2.3.0] - 2026-11-25

### Changed

- 桌面客户端改用 GPUI Kit，使用原生窗口、文件选择器和深色界面。
- 监控页使用自适应趋势图，按真实采样时间平滑滚动。刷新间隔和时间范围通过下拉菜单选择。
- 标签发布流程构建 Windows x64 客户端和 macOS Intel、Apple Silicon 安装映像。
- 更新用户指南、客户端开发指引和配置示例。

### Removed

- 移除旧客户端代码、样式、构建配置和开发教程。

## [2.2.0] - 2026-01-03

### 新增

- **用户模式支持**: 完整的凭据管理系统
  - 新增凭据管理模态框组件 (`credential_modal.rs`)
  - 支持多用户凭据的安全存储和管理
  - 凭据加密存储机制
- **UI/UX 全面升级**:
  - 新增登录视图 (`views/login.rs`)
  - 新增仪表板视图 (`views/home.rs`)
  - 重构应用状态管理系统 (`state/auth.rs`, `state/services.rs`, `state/system.rs`)
  - 新增顶部导航栏组件 (`components/header.rs`)
  - 新增服务添加模态框 (`components/add_service_modal.rs`)
  - 新增服务列表组件 (`components/service_list.rs`)
  - 新增系统状态组件 (`components/system_status.rs`)
- **样式系统重构**:
  - 模块化 CSS 文件结构 (`header.css`, `login.css`, `modal.css`, `services.css`, `status.css`)
  - 优化滚动条样式和行为
  - 改进状态卡片和进度条视觉效果
- **macOS 原生支持增强**:
  - 添加自定义中文菜单
  - 使用 Tauri v2 新的菜单结构和预定义菜单项
  - 更新包名称为 `RemoteHelperApp`

### 改进

- 重构路由系统，支持登录/仪表板视图切换
- 采用现代化的状态管理模式（Arc + RwLock）
- 优化窗口大小配置和标题样式
- 移除未使用的文件和引用
- 更新默认服务器地址为 `frp-try.com:53460`

### 技术细节

- 路由系统：支持 `/login` 和 `/home` 视图
- 状态管理：分离认证、服务和系统状态
- 组件化：模块化的 UI 组件设计
- 样式：CSS 模块化，提升可维护性

## [2.0.1] - 2026-01-01

### Fixed

- **Chart Rendering**: Fixed trend chart X-axis to use actual timestamps instead of data point indices
  - Chart now displays data based on real time intervals, not refresh rate
  - Changing refresh interval (0.1s → 5s) no longer affects visual scrolling speed
  - Time windows (1min/5min/30min) now accurately represent wall-clock time
- **macOS Fullscreen**: Tauri app now properly exits fullscreen mode when showing window from tray
  - Prevents window being stuck in fullscreen without title bar controls
  - Ensures window appears in normal mode with proper size and position
  - Applies to both menu item click and tray icon click events

### Improved

- Chart behavior now matches Windows Task Manager (time-based scrolling)
- More consistent user experience across different refresh rate settings

## [2.1.0] - 2026-01-01

### Changed

- **BREAKING**: Removed `nanoid` dependency and related fields from `SystemInfo` and `ServiceInfo` structures
- **BREAKING**: `SystemInfo` now uses `timestamp: u64` (Unix milliseconds) instead of `nanoid` for unique identification
- `SystemInfo` equality comparison now based on `timestamp` instead of `nanoid`
- `ServiceInfo` equality comparison now based on `id` and `pid` combination

### Added

- `SystemInfo.timestamp` field: Unix timestamp in milliseconds for accurate data collection timing
- Web client now uses time-based data retention (30-minute rolling window) instead of fixed-length buffer

### Improved

- **Performance**: Web client optimized with `VecDeque` instead of `Vec` for O(1) time-series data operations
- Historical data management now based on actual time intervals rather than arbitrary point counts
- Server generates timestamps using `SystemTime::now()` for consistent time tracking

### Removed

- `nanoid` crate dependency from workspace, server, and common library
- `common::func::nanoid_gen()` function (no longer needed)
- Client-side nanoid generation logic from Tauri commands

### Migration Guide

**For Server Operators:**

- No action required - changes are backward compatible in protocol
- Server will automatically generate timestamps for all status responses

**For Custom Client Developers:**

- Update to latest `common` library version
- Remove any code that references `SystemInfo.nanoid` or `ServiceInfo.nanoid`
- Use `SystemInfo.timestamp` for time-based operations
- Ensure proper handling of `timestamp` field (u64, milliseconds since Unix epoch)

## [2.0.2] - 2026-01-01

### Fixed

- **macOS**: Tray icon click and menu "Show/Hide" now automatically reset window size (880x600) and center position
- Window geometry is now restored to default settings when showing from hidden state on macOS

### Improved

- Better window management on macOS: prevents off-screen windows and inconsistent sizing
- Enhanced user experience with predictable window positioning

## [2.0.1] - 2026-01-01

### Changed

- **BREAKING**: Client private keys are now automatically loaded from `~/id_ed25519.json` instead of being hardcoded
- `keygen` tool now saves keys directly to `~/id_ed25519.json` in user home directory
- Login UI updated to clarify password is for the key file
- All client implementations (Tauri, Web, test tools) now use standardized key file location

### Improved

- Header UI redesign: "Powered by Hughsean" now displays as subtitle below main title
- Enhanced visual hierarchy in application header

### Migration Guide

If you have an existing `client_key.json`, migrate it to the new location:

**Windows:**

```powershell
Move-Item client_key.json $env:USERPROFILE\id_ed25519.json
```

**Linux/macOS:**

```bash
mv client_key.json ~/id_ed25519.json
```

Or generate a new keypair:

```bash
cargo run --bin keygen
```

## [2.0.0] - 2026-01-01

### Added

- 🎉 Initial public release of RemoteHelper v2.0
- End-to-end encrypted communication (X25519 + AES-256-GCM)
- Ed25519 public key authentication
- Real-time hardware monitoring (CPU, RAM, GPU, Network)
- Process management for external programs (frpc)
- Dual client support (Web + Desktop Tauri app)
- Automatic log rotation (10MB threshold)
- Configurable connection limits and timeouts
- Auto-pause monitoring when idle (10s)
- Graceful shutdown with 5s process termination timeout
- Dynamic service registration
- Challenge-response authentication with 30s expiry
- Nonce randomization to prevent replay attacks

### Technical Details

- Rust 2024 Edition
- Tokio async runtime (4 worker threads)
- Arc<RwLock<T>> for shared state
- AtomicUsize for lock-free counters
- Dioxus v0.7 for Web UI
- Tauri v2 for Desktop app
- Chart.js integration for data visualization
- WASM bindings for browser client

### Security

- X25519 Diffie-Hellman key exchange
- AES-256-GCM symmetric encryption
- Ed25519 digital signatures
- PBKDF2 key derivation for encrypted key storage
- 30-second challenge expiry
- Per-message unique nonces
- Connection limit DoS protection

### Documentation

- Comprehensive README.md
- AI-friendly copilot-instructions.md
- MIT License
- Configuration examples in config.toml

### Code Quality

- Passes `cargo clippy --workspace -- -D warnings`
- Formatted with `cargo fmt --all`
- All tests passing
- Zero compilation warnings

---

## Future Enhancements

The following features are planned for future releases:

- Persistent dynamic service storage
- TLS certificate support
- Per-client rate limiting
- Prometheus metrics endpoint
- Multi-GPU monitoring
- Cross-platform support (Linux/macOS)
- WebSocket transport option
- Service dependency management
- Scheduled task support (cron-like)

---

[Unreleased]: https://github.com/Hughsean/RemoteHelper/compare/v4.0.1...HEAD
[4.0.1]: https://github.com/Hughsean/RemoteHelper/compare/v4.0.0...v4.0.1
[4.0.0]: https://github.com/Hughsean/RemoteHelper/compare/v3.0.0...v4.0.0
[3.0.0]: https://github.com/Hughsean/RemoteHelper/compare/v2.3.1...v3.0.0
[2.3.1]: https://github.com/Hughsean/RemoteHelper/releases/tag/v2.3.1
[2.3.0]: https://github.com/Hughsean/RemoteHelper/releases/tag/v2.3.0
[2.0.2]: https://github.com/Hughsean/RemoteHelper/releases/tag/v2.0.2
[2.0.1]: https://github.com/Hughsean/RemoteHelper/releases/tag/v2.0.1
[2.0.0]: https://github.com/Hughsean/RemoteHelper/releases/tag/v2.0.0
