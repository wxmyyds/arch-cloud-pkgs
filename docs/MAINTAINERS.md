# 维护指南

## 手动构建

在 GitHub Actions 的 **Build packages** workflow 中指定包名。验证构建的 `arch-packages-<包名>` artifact 保留 1 天，请及时下载。主线完成全部构建和 GHCR 发布后，独立清理 job 删除本次运行的中转包；失败或取消的运行保留产物至到期，便于诊断和重跑。

`.github/scripts/cleanup-run-artifacts.sh` 仅用于本仓库，固定清理当前运行的 `arch-packages-*` artifact，并拒绝在其他仓库运行。清理在依赖安装、全部构建和发布成功后执行，不删除 GHCR 包、Release 资产或缓存。

特性分支只上传 artifact，不发布 GHCR。手动构建的 `publish` 默认关闭；仅在 `main` 明确开启它才会发布。
`main` 的 push 构建仍在成功后自动发布；特性分支须手动选择包名触发，不构建无关包。

推送包目录或相关构建文件的变更会自动构建受影响的包。构建使用 `archlinux:base-devel`，并运行包元数据检查和 namcap；收集、依赖安装和 artifact 均使用标准 `.pkg.tar.zst`，不再改名。验证以 Actions 为准，不在本机运行 `makepkg`。该操作需要通过 GitHub Actions 执行。

`Build cpkg client` 在 x86_64 和 aarch64 原生 Ubuntu runner 上执行 Rust 格式化、单元测试、Clippy 和编译，并分别上传保留 1 天的客户端二进制。`pkgs/cpkg/PKGBUILD` 声明这两个架构，但 `Build packages` 目前仍只有 x86_64 Arch 包构建；aarch64 客户端先通过二进制 artifact 提供，不能据此宣称云端 cpkg 自更新包或其他第三方包已经支持 ARM。

## 上游更新

`.github/nvchecker.toml` 声明各包的上游版本来源，`.github/workflows/check-updates.yml` 每日 `05:23 UTC` 运行检查。有更新时只触发对应包构建；版本基线仅在所有条目都成功取到版本后推进。

手动运行检查 workflow 时 `dry_run` 默认开启，只报告结果；更新检测报告保留 3 天。构建类包的版本和校验值由对应 `PKGBUILD` 解析并验证；预编译 Arch 包由 `download-release-packages.sh` 根据 `release.json` 解析正式 Release 的 tag、各架构唯一原包和校验清单。nvchecker 结果只用于发现变化。

## 新增或修改包

1. 本仓库负责构建的包在 `pkgs/<包名>/` 添加 `PKGBUILD`；需要构建缓存或额外依赖时添加 `build.conf`。已有 Arch 原包的项目只添加 `release.json`，声明 `repository`、完整 `architectures` 集合、`checksums` 文件名和锚定的 `tag_pattern`，不添加占位 PKGBUILD。Clavis 与 Cirrus 共用现有 workflow 的 Release 导入、校验和发布步骤，不运行 makepkg，不另设构建或发布链路。

   AUR 包 `libcava` 由 `build-aur-package.sh` 现克隆 AUR 的 PKGBUILD 构建，仓库内的 `PKGBUILD` 仅为占位。若要重编并发布新产物（例如运行库 ABI/soname 变化），在 `pkgs/<包名>/pkgrel` 写入目标 pkgrel：脚本先完成源码验证、提取、prepare 与 VCS pkgver 更新，再覆盖克隆出的 PKGBUILD，并用同一已准备的源码快照构建，最终检查产物 pkgrel 必须等于指定值。这样可避免动态 pkgver 变化把 override 重置回 1。AUR 上游 pkgrel 恒为 1，不抬的话会命中已发布的不可变 OCI tag；摘要不同会使发布明确失败，相同摘要的重试才幂等跳过。发布后将新版本同步到 `.github/nvchecker/oldver.json` 的对应条目。
2. 更新 [PACKAGES.md](../PACKAGES.md)；若需通过 cpkg 发布，同时更新 [`cpkg/packages.json`](../cpkg/packages.json)。
3. 若要启用自动上游检测，在 `.github/nvchecker.toml` 添加同名条目，并更新 `.github/nvchecker/oldver.json`。
4. 推送后检查 Actions 构建、包元数据检查和发布状态。

`build.conf` 支持的字段及工具链配置见 [.github/scripts/prepare-toolchain.sh](../.github/scripts/prepare-toolchain.sh)。workflow 脚本应通过 `env:` 接收 GitHub 上下文，不要将 `${{ }}` 直接插入 shell 命令。

## 统一 OCI 发布与外部生产者

唯一发布入口为 `.github/scripts/publish-oci-package.sh <实际包路径> [<实际包路径> ...]`。不再支持 `PACKAGE_FILE` 环境变量。必需环境为 `PACKAGE_NAME`、`GITHUB_REPOSITORY`（源代码所属的调用仓库）；`PUBLISH` 只接受 `true` / `false`，默认 `true`。仅正式发布还需 `GITHUB_ACTOR`、`GITHUB_TOKEN` 和 `curl`；调用 job 授予 `contents: read`、`packages: write`，使用调用仓库自带的 `GITHUB_TOKEN`，无需跨仓库 PAT 或新建 secrets。

发布器使用 Bash、`jq`、`bsdtar`、`zstd` 和标准 coreutils。每个输入必须是实际 zstd 压缩的 `.pkg.tar.zst`，`.PKGINFO` 的包名须等于 `PACKAGE_NAME`，完整 `pkgver`（含 epoch/pkgrel）必须一致，且每个架构只能提供一个包。原生架构支持 `x86_64` / `aarch64`；`any` 只允许单文件发布。会计算每个包及生成元数据的 SHA-256 和大小。

- 单文件仍以现有的 `v<编码pkgver>` tag 发布原生 OCI manifest，保留已有 cpkg 自更新路径。
- 多文件先按摘要上传各架构 leaf manifest，再以相同版本 tag 发布 OCI index；描述符使用 `linux/amd64` 与 `linux/arm64`，不创建额外可见的架构版本 tag。
- 版本 tag 已存在时，只有根 manifest/index 摘要完全相同才可幂等跳过；任何不同摘要（包括架构集合或元数据变化）都失败，必须抬版本或 pkgrel。
- `PUBLISH=false` 完成全部包验证、leaf/index 生成和 SHA-256 计算，输出一行 JSON 验证报告后退出；不访问网络、不请求 token、不需要认证。仓库现有构建流程在不发布时也执行这个相同入口。

Cirrus 的 x86_64 / aarch64 Arch 包只在 `wxmyyds/CirrusMusic` 的 Release 中构建。本仓库通过 `pkgs/cirrus/release.json` 声明上游和完整架构集合，由 `download-release-packages.sh` 使用 Actions 自带的 `GITHUB_TOKEN` 查询并固定最新正式 tag，再下载 `SHA256SUMS.txt` 和各架构唯一原包。令牌只用于 GitHub API 请求，不发送到 Release 资产下载地址。Clavis 的单架构原包也使用同一个导入器，配置位于 `pkgs/clavis-shell/release.json`；旧的专用下载脚本和占位 PKGBUILD 已移除。

导入器逐一核对 SHA-256、`.PKGINFO` 的包名、版本和架构；缺少架构、重复资产或两架构版本/pkgrel 不一致均失败。两架构必须一次交给现有 `publish-oci-package.sh`，生成一个版本对应的 OCI index，不能分两次向同一个不可变版本 tag 发布。包字节、pkgrel 与上游声明的 Qt 精确版本、FFmpeg SONAME 依赖保持不变；依赖已漂移时应由上游重新发布原包，不能修改包元数据放宽限制。

Cirrus 的双架构原包已通过 Actions 验证并正式发布，两个架构均已确认可匿名拉取，现已加入 `cpkg/packages.json`；用户可通过 `cpkg -S cirrus` 获取本机架构。新增其他导入包也应先完成正式发布和匿名下载核验，再添加客户端目录条目；未首发的包不提前进入可安装目录。Cirrus 不在上游另接第二条 OCI 发布链路。

验证必须在 Actions 覆盖：两架构真实包的无凭据验证、单文件 manifest 与多文件 index 生成、版本编码、压缩/名称/版本/架构重复拒绝、客户端 index 选择及错误拒绝，以及包安装链路。Rust 格式化/测试/Clippy/编译和任何包构建均不在本机执行；该操作需要通过 GitHub Actions 执行。正式 GHCR 写入还需检验调用仓库 `GITHUB_TOKEN` 的包权限、同摘要重试与不同摘要拒绝，不能以本地静态检查代替。

## 相关文档

Clavis Polkit 直接接收公开 [wxmyyds/clavis-polkit](https://github.com/wxmyyds/clavis-polkit)
正式 Release 的 `clavis-polkit-<version>-<pkgrel>-x86_64.pkg.tar.zst`。配置位于
`pkgs/clavis-polkit/release.json`，与 Clavis Shell 共用校验、artifact 和 OCI 发布入口；
仅保留 Arch 原包与其 SHA-256 清单，不在云端重编或修改包内容。

最新正式 Release 的 `clavis-shell-<version>-<pkgrel>-x86_64.pkg.tar.zst`。
`download-release-packages.sh` 按其 `release.json` 先固定 tag，再下载唯一匹配包及 `SHA256SUMS`，
校验 SHA-256、`.PKGINFO` 的包名、完整版本与架构，随后复用现有 namcap、artifact
和 OCI 发布流程。包字节和 pkgrel 保持上游原样，不克隆源码、不重打包，
无 Release、缺少资产或校验不一致均直接失败，不回退到源码或 Check artifact。

`clavis_ref` 源码分支入口及其 Clavis 运行依赖安装链路已删除；源码修改和验证
在 fork 中完成。libcava 独立构建；仅选择 Clavis 不会再连带重建运行依赖。M3Shapes 已在 Clavis 内置，
云仓不再单独维护或发布其外部库包。

上游检测改为跟踪 fork 的 latest release。迁移时移除旧 main 提交形式的 Clavis
版本基线，不填入虚构的正式版本。首次启用应先在 fork 发布包含预编译包的
正式 Release，再在本仓库运行 `Build packages`，选择
`clavis-shell` 并保持 `publish=false` 验证；正式 GHCR 发布仍遵循主线的发布开关。
从旧源码构建版本迁移时，cpkg 不会强制降级；正式日期版本需高于已安装版本。

歌词使用 Cirrus 上游 Unix socket v1 协议；字段和发现清单见
[Cirrus now-playing](https://github.com/wxmyyds/CirrusMusic/tree/master/tools/now-playing)。
验证需覆盖逐字数据保留、B 站字幕、关闭导出清理和无鼠标交互的自动换句。
只有发现清单会从运行时目录读取，歌词正文通过 socket 获取，不使用歌词文件或联网脚本。
桌面验证需安装 Cirrus 和 Clavis 两个新包并重启进程；QML 热重载不能替换原生歌词库。

- [包清单](../PACKAGES.md)
- [cpkg 使用说明](USAGE.md)
- [Clavis Shell fork](https://github.com/wxmyyds/quickshell)
