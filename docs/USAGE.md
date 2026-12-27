# cpkg 使用

`cpkg` 管理本仓库发布到 GHCR 的云端包。它不替代 pacman：官方仓库依赖和本地查询、移除操作仍由 pacman 处理。

## 命令

| 命令 | 作用 |
|------|------|
| `cpkg -Sl` | 列出云端包 |
| `cpkg -Si <包>` | 查看包信息 |
| `cpkg -Ss <正则>` | 搜索包名或简介 |
| `cpkg -Qu [包]` | 检查已安装包更新；省略包名时检查全部 |
| `cpkg -S <包...>` | 安装包及云端依赖 |
| `cpkg -S <包>=<版本>` | 安装指定版本 |
| `cpkg -Syu` | 更新已安装的云端包（包含 cpkg 自身），不执行官方仓库升级 |

安装示例：

```sh
cpkg -S clavis-shell
cpkg -S clavis-shell=1.2.3-1
cpkg -Syu
```

安装前会显示事务包和总下载大小，并询问 `[Y/n]`；回车继续，输入 `n` 取消。确认后每个包显示下载进度、速度和预计剩余时间。`--noconfirm` 跳过 cpkg 确认，pacman 仍按自身设置处理安装确认。

普通用户运行 cpkg 即可：包下载并校验后，cpkg 会通过 sudo 执行 `pacman -U`。查询、下载和校验不提权。卸载等本地操作直接运行 pacman；cpkg 不透传这些操作。

## 安装方式

Client-side `cpkg -S clavis-shell` installs the package and `libcava`; the Clavis release includes its native services and compatibility CLI. `cpkg -S clavis-polkit` installs the standalone graphical Polkit agent.

首次安装的云端依赖先用 `pacman -U --asdeps` 单独成为一个事务，然后再安装你请求的包，因此本地数据库会把它们记为「作为依赖安装」，`sudo pacman -Rns clavis-shell` 能连同不再需要的依赖一起清掉。已经被显式安装过的包（以及需要一并升级的已装依赖）留在主事务里处理，安装原因保持不变；若你自行传入 `--asdeps` 或 `--asexplicit`，cpkg 尊重该选择并退回单个事务。需要拆成两次事务时 cpkg 会调用两次 pacman，sudo 凭据缓存通常只需输入一次密码。

**通过 Actions artifact**：从对应构建运行下载包文件，然后安装：

```sh
sudo pacman -U *.pkg.tar.zst
```

Manually install `clavis-shell` and `libcava`. The independent `clavis-polkit` release is optional and installs the Polkit authentication dialog separately.

客户端只支持 Linux x86_64 和 aarch64。多架构版本通过 OCI index 精确选择当前架构，并校验 leaf manifest 的类型、大小和 SHA-256；缺少架构、重复条目或元数据错误会失败，不会选择其他架构。单文件发布仍使用原生 OCI manifest，允许原生架构或 `any` 包。下载文件统一保留标准 `.pkg.tar.zst` 后缀。

**ARM 客户端**：`Build cpkg client` Actions 同时提供 `cpkg-x86_64-linux` 和 `cpkg-aarch64-linux` 原生二进制 artifact。`Build packages` 目前仍只在 x86_64 Arch 容器构建，所以 GHCR 的 `cpkg` 自更新包尚未提供 aarch64；ARM 用户可先使用对应客户端 artifact。其他包是否支持 ARM 取决于各包实际发布的架构。

## 包特定说明

- Cirrus 尚未首发，当前未加入 cpkg 可安装目录。其 x86_64 和 aarch64 Arch 包将只由 CirrusMusic 上游 Release 构建，再经本仓库统一发布器上传；成功发布并确认可匿名拉取后才启用目录条目。本仓库不重编译 Cirrus。
- `dux-files` 运行时依赖官方仓库的 `quickshell` 和 `qt6-declarative`；PDF 预览可选装 `qt6-webengine`。用户服务可用 `systemctl --user enable --now dfiles` 启用。
- `wechat` 仅提供 x86_64 包，由官方 AppImage 重打包，不需要 FUSE。自 `4.1.13-4` 起不再包含 `RadiumWMPF` 小程序运行时。小程序不可用，视频号、部分内嵌网页等共用该运行时的功能也可能受影响。
- 客户端语言按 `LC_ALL`、`LC_MESSAGES`、`LANG` 顺序选择；简体中文 locale 显示中文，其他情况显示英文。

完整包列表见 [PACKAGES.md](../PACKAGES.md)。
