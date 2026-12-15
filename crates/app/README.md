# RemoteHelper 桌面客户端

客户端使用 GPUI Kit 1.0.0，通过 `client` 和 `common` 连接 RemoteHelper 服务端。主题默认跟随系统。深色模式采用 Windows 11 任务管理器风格，主内容区使用固定深灰底色，窗口磨砂只透过顶部和导航栏。Windows 11 22H2 起优先使用 DWM 桌面亚克力，较早的受支持版本使用 GPUI 原生模糊。macOS 使用原生模糊。材质效果取决于系统的透明度和合成设置。

## 构建和运行

- Windows 10 或更新版本需要 MSVC Rust 工具链、Visual Studio C++ Build Tools 和 `PATH` 上的 CMake。
- macOS 15 或更新版本需要 Xcode Command Line Tools。

工具链的完整要求见 [GPUI Kit 安装指南](https://gpui-kit.com/zh-CN/docs/installation/)。

在仓库根目录运行以下命令。

```sh
cargo run -p App
cargo build --locked --release -p App
cargo test -p App
cargo clippy -p App --no-deps --all-targets -- -D warnings
```

macOS Apple Silicon 上还可以用仓库根目录的 `build.sh` 生成可双击运行的 `dist/RemoteHelper.app`：

```sh
./build.sh              # 构建、ad hoc 签名并打开应用
./build.sh --no-open    # 只构建、不启动
./build.sh --force      # 覆盖已存在的 dist/RemoteHelper.app
```

脚本通过 Cargo 获取客户端版本。客户端和服务端共用根目录 `Cargo.toml` 的 `[workspace.package].version`。在 macOS 上连接局域网主机时，系统会请求「本地网络」权限。

[macOS 构建检查](../../.github/workflows/macos.yml)在 Apple Silicon 上运行 `./build.sh --no-open`，校验应用架构、Info.plist 和 ad hoc 签名。可从 GitHub Actions 手动触发。标签发布也使用该脚本构建应用，再生成磁盘映像。

调试构建的登录页提供「使用模拟数据」。连接远程主机时，可手动选择密钥文件，或使用用户主目录中的 `remotehelper-key.json`。登录成功后，客户端会在系统配置目录的 `remotehelper/login_data.json` 中保存服务器地址和密钥文件路径。每次连接都需输入密钥密码。

开发趋势图时，可运行离线预览，查看两小时的合成历史。在 Windows PowerShell 中运行 `$env:REMOTEHELPER_PREVIEW="1"; cargo run -p App`。在 macOS 终端中运行 `REMOTEHELPER_PREVIEW=1 cargo run -p App`。可选的 `REMOTEHELPER_PREVIEW_FROZEN=1` 会自动缩放到历史窗口，`REMOTEHELPER_PREVIEW_HOVER=1` 会显示读数卡。

## 界面和数据流

`main` 启动进程和网络运行时，`bootstrap` 装配 GPUI 应用，`shell` 管理根视图、导航和底栏。页面在 `views/` 下。

| 文件 | 职责 |
| --- | --- |
| [src/main.rs](src/main.rs) | 进程入口：日志和 Tokio 运行时 |
| [src/bootstrap.rs](src/bootstrap.rs) | GPUI 应用装配：资源、主题、窗口重开（Dock 图标还原）和开窗 |
| [src/shortcuts.rs](src/shortcuts.rs) | macOS 应用菜单、窗口动作和系统快捷键 |
| [src/shell.rs](src/shell.rs) | 页面切换动效、顶部导航、底栏和关窗前页签记忆 |
| [src/theme.rs](src/theme.rs) | 系统主题、配色和原生窗口材质 |
| [src/notifications.rs](src/notifications.rs) | 窗口级提示、警告和错误通知 |
| [src/ui.rs](src/ui.rs) | 面板、字段、提示文字和导航按钮等共用构件 |
| [src/assets.rs](src/assets.rs) | 图标资源和资源加载测试 |
| [src/preview.rs](src/preview.rs) | 调试版离线趋势预览 |
| [src/views/login.rs](src/views/login.rs) | 原生文件选择、登录设置和连接流程 |
| [src/views/dashboard.rs](src/views/dashboard.rs) | 监控指标、刷新间隔菜单和连接状态更新 |
| [src/views/trend/](src/views/trend/mod.rs) | 阶梯图、采样缓冲区、时间桶均值、滚轮缩放和历史滑块 |
| [src/views/services.rs](src/views/services.rs) | 服务列表、启停重启、新增弹窗和远程路径补全 |
| [src/views/settings.rs](src/views/settings.rs) | 外观、启动与监控、本地缓存、远程服务器和关于 |

按钮、输入框、通知和弹窗复用 [GPUI Kit 组件库](https://gpui-kit.com/zh-CN/component/)。网络任务交给 Tokio，结果返回 GPUI 视图后更新状态。提示、警告和错误在窗口右下角展示。新增服务在独立弹窗中填写。页面滑入动效遵循系统的减少动画设置。

深色模式下，单击左上角的菜单按钮可展开或收起导航，主机地址和监控刷新间隔显示在顶部。浅色模式保留顶部导航和底部主机栏。右上角用文字和绿、黄、红三色圆点表示在线、连接中和已断开。打开本地历史时显示「离线历史」。单击刷新间隔可设为 0.5 秒、1 秒、3 秒或暂停。暂停时，连接状态显示最近一次确认的结果。

监控页的 CPU、内存、GPU 配色与图例和曲线一一对应。指标区、图例、导航和主机栏各自缓存，趋势动画无需逐帧重建这些控件。定格后停止跟随实时时钟重绘，窗口失焦时停止请求连续动画帧。服务页使用固定表头和等高虚拟列表，滚动时按可见范围构建服务行。等待服务请求时，按钮保持原有外观并拦截重复点击，鼠标移到按钮上会显示禁止操作光标。

趋势图以直角阶梯显示采样值。拉宽时间范围时，图表根据图宽合并密集采样，悬停卡片显示均值周期。缩回细节范围后显示原始采样。滚轮以指针时刻为锚点缩放，Shift + 滚轮平移。左击主图定格当前区间，右击主图或点击底部箭头恢复实时跟随，主图点击保留当前窗口宽度。主图默认显示最近 5 分钟，按视口查询采样并保留相邻阶梯。底部滑轨显示已缓存历史的概览，新增实时样本时只重算发生变化的时间桶。可拖动选框和手柄，也可点击框外跳转。双击滑轨恢复设置中的默认窗口。交互参考 [Argus](https://github.com/Ray-lea/Argus) 的历史页。

登录前和连接后都可打开「设置」。客户端偏好保存在 `remotehelper/client-preferences.json`，包括主题、磨砂、动画、登录后的起始页和默认刷新间隔。主机指纹、采样与封存、保留策略、时钟状态和管理权限集中在「远程服务器」。

## 发布

[标签发布流程](../../.github/workflows/release.yml)构建 Windows x64 和 macOS Apple Silicon 客户端，并另外发布 Windows x64 服务端压缩包。不再自动发布 Intel Mac 安装包。

| 平台 | 产物 |
| --- | --- |
| Windows x64 | `RemoteHelper-x86_64-pc-windows-msvc.exe` |
| macOS Apple Silicon | `RemoteHelper-aarch64-apple-darwin.dmg` |

macOS 应用包使用 ad hoc 签名，尚未进行 Developer ID 签名或公证。详见[服务端启动与部署](../../README.md)。
