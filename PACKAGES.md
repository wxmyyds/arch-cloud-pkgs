# 已收录包

本清单记录仓库当前维护的包、上游来源和打包方式。`cpkg` 云端可查询包与依赖关系以 [`cpkg/packages.json`](cpkg/packages.json) 为准。

预编译 Arch 包通过 `pkgs/<包名>/release.json` 接入统一 Release 导入流程，保留上游原包字节和 pkgrel；本仓库不重建这些包。Cirrus 支持 x86_64 / aarch64，`cpkg` 按当前架构选择对应原包。

| 包名 | 上游 | 说明 |
|------|------|------|
| cpkg | [本仓库](https://github.com/wxmyyds/arch-cloud-pkgs) | GHCR 云端包客户端；[查询、事务摘要和下载进度](docs/USAGE.md)采用 pacman 风格，由本仓库从当前提交构建并发布。用 `cpkg -S cpkg` 安装，之后可用 `cpkg -Syu` 自更新。目前云端包为 x86_64；客户端 Actions 另提供 aarch64 原生二进制 artifact |
| wechat | [腾讯微信](https://linux.weixin.qq.com/) | Tencent WeChat for Linux without the Mini Programs runtime. Repackaged from the official x86_64 AppImage. The build verifies the full payload SHA-256 before removing `RadiumWMPF`. No FUSE, AppArmor setup or SUID sandbox is required. |
| adb | [Google SDK Platform-Tools](https://developer.android.com/tools/releases/platform-tools) | 从 Google 官方稳定版 Linux x86_64 ZIP 重打包，按 SDK 索引校验 SHA-1。只安装 `/usr/bin/adb` 和许可声明，不含 `fastboot`；与 Arch 的 `android-tools` 互斥，不能满足 `scrcpy` 等对该包的依赖。USB 设备规则可选装 `android-udev`。首次发布并确认 GHCR 可匿名拉取后再加入 `cpkg` 可安装目录 |
| google-chrome | [Google](https://www.google.com/chrome) | Google 官方 Chrome .deb 重打包；版本与 SHA256 从官方 apt 索引动态解析并由 makepkg 落地校验，打包逻辑对齐 AUR 同名包。`paru -Syu` 提示同版本“升级”时跳过 |
| cirrus | [wxmyyds/CirrusMusic](https://github.com/wxmyyds/CirrusMusic) | 网易云音乐第三方客户端；直接导入最新正式 Release 的 x86_64 / aarch64 `.pkg.tar.zst` 原包，校验 `SHA256SUMS.txt` 与 `.PKGINFO`，两架构以同一 OCI index 发布。保留上游 Qt 精确版本和 FFmpeg SONAME 依赖，不重编、不修改包元数据；已加入 `cpkg` 可安装目录，使用 `cpkg -S cirrus` 安装 |
| clavis-polkit | [wxmyyds/clavis-polkit](https://github.com/wxmyyds/clavis-polkit) | 获取正式 Release 的 Arch 原包并校验 `SHA256SUMS` 与 `.PKGINFO`，作为独立 Polkit 图形认证代理发布到 GHCR；Qt 6 MD3E 界面，不代替系统授权策略 |
| clavis-shell | [wxmyyds/quickshell](https://github.com/wxmyyds/quickshell) | 直接获取自维护 fork 最新正式 Release 的 x86_64 `.pkg.tar.zst` 原包，校验 `SHA256SUMS` 与 `.PKGINFO` 后发布到 GHCR；M3Shapes 和系统服务均已内置；通过 Cirrus 上游 Unix socket v1 接口获取歌词与时序，其他播放器可提供 MPRIS `xesam:asText` 纯文本；歌词区仅显示并自动换句，不读歌词文件/缓存或联网搜索 |
| libcava | [AUR](https://aur.archlinux.org/packages/libcava) | Cava shared library；从 AUR PKGBUILD 云端构建，Clavis Shell 运行库。重编需抬 `pkgs/libcava/pkgrel`（AUR 的 pkgrel 恒为 1，否则不同摘要命中已存在的不可变 OCI tag 会失败） |
| neriplayer | [cwuom/NeriPlayer-Desktop](https://github.com/cwuom/NeriPlayer-Desktop) | 多源在线播放音乐客户端（Tauri 2 + Vue 3 + Rust 音频引擎，内置 FFmpeg 解码库）。跟踪 `NeriPlayer-<appver>` 最新 Release，下载官方 amd64 deb 重打包；tag、资产名、metadata 应用版本与 deb control 必须一致，版本保留构建 epoch，SHA256 从 `SHA256SUMS.txt` 校验 |
| dux-files | [duxlabs-dev/dux-files](https://github.com/duxlabs-dev/dux-files) | Dux Labs 的 Wayland 文件管理器（Quickshell UI + Go daemon，UI 经 go:embed 内嵌）。取官方预编译 linux-amd64 二进制重打包；运行时依赖官方仓库的 `quickshell` |
| misterdownloadmanager | [anefzaoui/misterdownloadmanager](https://github.com/anefzaoui/misterdownloadmanager) | Mister Download Manager 下载管理器；跟踪最新正式 Release，取官方 Linux x86_64 deb 重打包，按 `SHA256SUMS.txt` 校验并核对 deb 包名、版本与架构；保留 GUI、CLI、MCP、浏览器扩展和系统级 native messaging 清单。文件选择需要桌面环境的 portal 后端，Vulkan 渲染器可选；已加入 `cpkg` 可安装目录，使用 `cpkg -S misterdownloadmanager` 安装（仅 x86_64） |
