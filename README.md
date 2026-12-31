<p align="center">
  <img src="logo.png" alt="Klado logo" width="96" height="96">
</p>

<h1 align="center">Klado</h1>

<p align="center">
  一个使用 Rust、gpui-pre 和 libgit2 构建的轻量桌面 Git 客户端。
</p>

<p align="center">
  <a href="#下载与安装">下载与安装</a> ·
  <a href="#功能特性">功能特性</a> ·
  <a href="#数据持久化">数据持久化</a> ·
  <a href="#测试">测试</a> ·
  <a href="#许可证">许可证</a>
</p>

## 简介

Klado（原 Khaslana）是一个面向日常开发工作流的桌面 Git 客户端。它使用 `gpui-pre`（Cargo 别名 `gpui`）与 `gpui-kit` 构建原生界面，使用 `git2` / libgit2 执行 Git 操作，并通过系统 Keyring 保存凭据密文。

项目目标不是替代所有 Git CLI 能力，而是把仓库打开、分支切换、暂存提交、远端同步、历史查看、凭据管理、代理设置、子模块更新和常用自动化工作流整合到一个轻量客户端里。

当前界面文案以中文为主，适合在 Windows 桌面环境下开发和使用。

## 下载与安装

从 Khaslana 升级时，使用原来的应用内更新操作。Klado 会自动接续仓库列表、设置、工作流和系统凭据。安装版升级后进入同级 Klado 目录，便携版继续使用当前目录。

从发布页获取最新版本（两个渠道内容一致）：

- CNB（国内推荐）：`https://cnb.cool/suhoan/khaslana-release`
- GitHub Releases：`https://github.com/Neglecton/khaslana/releases`

| 产物 | 适用 |
| --- | --- |
| `klado-setup-v*` | **推荐**。双击安装到用户目录（`%LOCALAPPDATA%\Programs\Klado`），免管理员权限，自带卸载项；卸载不会删除 `data\` 里的应用数据。 |
| `klado-v*-windows-x86_64.zip` | 进阶用户。解压即用的便携版，应用数据保存在 exe 同级 `data\` 目录，整个目录可搬移。请不要把便携版放在微信/QQ 接收文件或浏览器临时目录里直接运行——这些目录可能被定期清理（应用检测到后会提示并引导移出）。 |

## 功能特性

- 支持多仓库标签页、会话恢复和仓库快速打开。
- 克隆默认递归获取子模块。请选择尚不存在的目标目录，Klado 会先在同一父目录下完成克隆和检查。取消或重试不会删除已有目标。如果取消时仓库已经移到目标目录，Klado 会保留完整仓库，且不自动打开。
- 支持工作区变更查看、暂存、取消暂存、丢弃更改和提交。
- 支持 fetch、pull、push，并显示当前分支 ahead / behind 状态。
- 支持本地分支、远端分支、标签、远端和贮藏管理。
- 支持子模块列表按需加载、同步父仓库记录版本，以及快进到子模块远端最新提交。
- 支持提交历史、提交图、提交文件列表和历史 diff。
- 支持本地 Reflog 查询、操作前后提交预览，以及从完整 OID 创建恢复分支。
- 支持 reset、revert、merge、checkout tag 等常用历史操作。
- 支持冲突识别和冲突处理入口。
- 支持 UTF-8、GB18030 / GBK、Big5 等 diff 编码识别和手动选择。
- 支持 HTTPS 用户名密码 / PAT、SSH Key、SSH agent，并将密文保存到系统 Keyring。
- 支持远端凭据绑定策略，工作流远端步骤可复用同一凭据机制。
- 本机 Git、应用请求和设备 SSH 支持直连、系统代理和自定义代理，可使用 HTTP、HTTPS、SOCKS5 或 SOCKS5H。
- 使用 SQLite 保存应用配置。
- 支持 JSON5 / JSONC 工作流模板，详见 [docs/workflows.md](docs/workflows.md)。

## 功能模块

| 模块 | 说明 |
| --- | --- |
| 仓库 | 打开本地仓库、克隆远端仓库、多标签页、会话恢复、刷新状态。 |
| 工作区 | 查看暂存区和修改区，支持单选、多选、范围选择、暂存、取消暂存、丢弃和提交。 |
| 分支 | 创建、删除、重命名、切换本地分支，支持从远端分支 checkout 并设置 upstream。 |
| 远端 | 管理远端地址，执行 fetch、pull、push，支持删除远端分支。 |
| 子模块 | 克隆时递归拉取子模块，按需查看子模块列表，支持同步记录版本、更新全部子模块到远端最新，以及更新单个子模块到远端最新。 |
| 贮藏 | 创建 stash、查看 stash 文件和 diff、apply、pop、drop。 |
| 历史 | 查看提交列表、提交图、引用标签、提交文件和历史 diff，支持分页加载。 |
| 恢复 | 查询本地 Reflog，检查操作前后的提交，并在保留当前工作区状态的情况下创建恢复分支。 |
| 冲突 | 识别冲突文件，进入冲突处理视图，并提供冲突解决相关操作入口。 |
| 凭据 | 管理 HTTPS / SSH 凭据，支持 Keyring 密文存储、凭据测试和远端绑定策略。 |
| 代理 | 为本机 Git 远端操作、子模块、工作流远端步骤、应用请求和设备 SSH 设置代理与排除规则。 |
| [工作流](docs/workflows.md) | 通过模板描述常用 Git 操作组合，支持变量、输入、预览和远端分支保护。 |

## SHA-1 与 SHA-256 仓库

打开或克隆仓库时，Klado 自动识别 Git 对象格式。Windows 下通过资源管理器用 Klado 打开一个不属于仓库的文件夹，可以在初始化前选择 **SHA-1**（默认）或 **SHA-256**（实验性）。取消会保留原目录。初始化保留现有文件，不自动暂存或提交，也不会转换已有仓库。

- 需要协作时，先确认服务器、其他客户端和子模块都支持相同的对象格式。SHA-1 和 SHA-256 仓库无法直接互相推送或拉取。当前内置的 libgit2 1.9.8 仍将 SHA-256 标为实验性。
- 用 `git rev-parse --show-object-format` 查看仓库格式。完整提交 ID 在 SHA-1 下是 40 位十六进制数，在 SHA-256 下是 64 位。恢复、复制和脚本传参时请使用完整 ID。
- Windows 上，内置库为较长的对象 ID 预留路径空间，两种格式都受影响。普通工作树根路径实测上限为 162 个字符，独立 Git 目录、关联工作树和子模块还取决于各自元数据目录的位置。遇到路径过长提示时，请改用较短的父目录。

## Reflog 与分支恢复

本地 Reflog 记录引用指向的变化，可用于定位误 reset、rebase 等操作后从当前分支历史中消失、但仍保存在本地对象库中的提交。Klado 支持按 HEAD、当前分支、指定本地分支或全部本地来源查看记录，结合时间与关键词筛选，并预览目标提交的文件和 diff，再创建新的本地分支保留该提交。

使用步骤：

1. 打开仓库，进入「提交记录 → 恢复记录」。默认查看当前工作区 HEAD 近 30 天的记录。
2. 选择来源和时间范围，或搜索操作说明、引用、操作者、邮箱及 OID。选中记录后，分别检查「操作前」和「操作后」的完整 OID，确认要恢复哪一侧的提交。
3. 目标提交可用时，点击「查看提交」核对提交信息、文件和 diff。
4. 点击「从此提交创建分支」，填写未被占用的本地分支名称并确认。成功后可点击「查看恢复分支」只读浏览内容；低高度窗口中的同一入口位于「操作」菜单。

恢复只新增分支引用，不覆盖已有分支，不自动切换分支或执行 reset，保留当前 HEAD、索引和工作区修改。Reflog 不是永久备份：对象被清理后无法仅凭日志重建，未提交修改通常也不在记录中。详细用法和支持边界见 [Reflog 与恢复分支](docs/reflog-recovery.md)。

## AI 连接

在「设置 → AI 设置 → 连接」中启用 AI，并选择 OpenAI Chat Completions、OpenAI Responses 或 Anthropic Messages。填写 Base URL、模型和 API Key；地址不需要包含 `/chat/completions`、`/responses` 或 `/messages`，客户端会按所选协议追加。

展开「高级设置」可配置温度（默认 `0.3`）、最大输出（默认 `1000000 tokens`）、请求超时（默认 `60 秒`）和思考强度。思考强度是自由文本，留空时不发送该参数；非空值由模型服务校验，不会自动启用 Anthropic 的 thinking 模式。部分模型不接受自定义温度，例如部分 Claude 模型仅支持 `1`，请按模型要求调整。

高级参数对提交生成、工作流模板生成、代码评审、冲突合并和工作流 Skill 统一生效。最大输出按单次请求或每轮计算。仅新配置和缺少该字段的配置使用默认值，已保存的值保持不变。超过模型上限时，服务可能拒绝请求，请按模型限制调低。合并长文件时，输出预算不足会报截断错误，不会保存部分结果。流式请求的超时表示读取空闲超时，非流式请求表示整体请求超时；Skill 仍保留独立的整体运行预算。

「测试连接」使用当前未保存的表单，不自动保存配置，也不证明模型支持工具调用或任意输出预算。设置保存后会在重启时保留。

## 本地开发

环境要求：

- Rust 1.85+，项目使用 Rust 2024 edition。
- Windows 10 / 11 推荐；其他平台需确认 `gpui-pre`、系统 Keyring 和 libgit2 后端可用性。
- 可访问目标 Git 远端所需的网络和凭据环境。

Windows x64 MSVC 首次构建前准备预编译 OpenSSL：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/prepare-openssl.ps1
```

脚本从 [TaurusTLS OpenSSL Distribution](https://github.com/TaurusTLS-Developers/OpenSSL-Distribution/releases/tag/v3.5.9) 下载固定的 OpenSSL 3.5.9，校验 SHA-256 后解压到 `target/deps/`，不安装到系统。`.cargo/config.toml` 指向包内的静态库，供内置 libssh2 支持 Ed25519、ECDSA 和 RSA-SHA2；不从源码编译 OpenSSL。发布程序无需额外安装 OpenSSL 或携带其 DLL，分发时保留 `OPENSSL-LICENSE.txt`。需要自备库时，可用目标前缀环境变量覆盖目录，库必须与 x64 MSVC、静态 CRT 匹配。

本地运行：

```powershell
cargo run
```

构建发布版本：

```powershell
cargo build --release
```

Windows 下项目会通过 `.cargo/config.toml` 为 `x86_64-pc-windows-msvc` 启用静态 CRT 链接，发布给未安装 VC++ 运行库的机器时可减少 `VCRUNTIME140_1.dll` 缺失问题。

构建后的主程序位于：

```text
target/release/klado.exe
```

如需极致优化的发布级构建（fat LTO + 单编译单元，编译显著变慢）：

```powershell
cargo build --profile release-perf
```

产物位于 `target/release-perf/klado.exe`，官方发布流程（`.github/workflows/release.yml`）即使用该 profile。

本地一键打包安装器（自动完成 release 构建、组装打包目录并调用 Inno Setup 编译 setup，需本机安装 [Inno Setup 7](https://jrsoftware.org/isdl.php)）：

```powershell
cargo setup
```

产物位于 `dist\klado-setup-v<版本>-windows-x86_64.exe`。

## 数据持久化

Klado 使用 `directories::ProjectDirs::from("", "", "Klado")` 获取系统配置目录，并将应用数据保存到 SQLite 数据库：

```text
klado.sqlite3
```

SQLite 中保存：

- 已打开仓库会话和当前激活仓库。
- diff 编码偏好。
- 远端凭据绑定策略。
- 网络代理设置。
- 凭据记录索引。

凭据密文不会写入 SQLite，而是保存在系统 Keyring 中；SQLite 只保存非敏感索引和匹配信息。

## 配置

### 凭据

Klado 支持三类凭据策略：

- 自动匹配：根据远端 URL 和凭据记录自动选择可用凭据。
- 不使用凭据：对指定远端跳过已保存凭据。
- 绑定指定记录：为仓库远端固定使用某条凭据记录。

HTTPS 凭据支持用户名 + 密码 / PAT。SSH 凭据支持私钥、passphrase 和 SSH agent。测试凭据时，请选择需要登录才能读取的仓库。仓库允许匿名读取时，Klado 会提示未能验证所选凭据。

「设置 → SSH 管理」集中管理托管 SSH 密钥和主机信任。可以生成 Ed25519 密钥、复制公钥并将它添加到 Git 平台，也可以从这里新建 SSH 凭据。在「凭据管理」的 SSH 表单和远程设备的私钥表单中都能直接选用托管密钥。生成密钥无需安装 `ssh`、`ssh-keygen` 或启动 SSH agent。

私钥和 `.pub` 公钥保存在当前应用数据目录的 `ssh/keys/<key-id>/` 中。推荐设置私钥口令，无口令需要显式选择。私钥不写入 SQLite，保存口令使用系统 Keyring。取消表单、删除凭据或移除设备都会保留密钥。删除托管密钥前须先解除凭据和设备对它的引用。

没有 `known_hosts` 时，首次 SSH 连接会显示远端主机与 SHA256 指纹。请通过独立可信渠道核验后选择信任并保存；应用将主机信任记录保存在自身数据库，不写入系统 `known_hosts`。已信任主机更换密钥时会阻止连接，必须先独立核验，再管理旧信任记录。已有系统 `known_hosts` 仅只读检查；无法安全识别的格式会报错，不会静默绕过。应用的信任记录不会同步给外部 OpenSSH。

添加 HTTPS 凭据时可通过浏览器一键登录 GitHub / Gitee 自动获取登录名与令牌，免去手动录入 PAT。GitHub 走 OAuth Device Flow，无需额外服务即可使用；Gitee 走授权码流，因公开分发的客户端不能内置 `client_secret`，需要自部署一个持有 secret 的 broker，部署步骤见独立仓库 [khaslana-broker](https://github.com/Neglecton/khaslana-broker)。未部署 broker 时 Gitee 一键登录不可用，但仍可手动填写 PAT。

### 连接远程设备

从仓库下拉菜单或空工作区选择「连接远程设备」。设备需要允许 SSH 执行命令，登录账号须能从 `PATH` 运行 Git。Windows 使用系统 PowerShell，Linux 和 NAS 使用 POSIX `sh`。

1. **连接设备**。选择已有设备，或填写主机、端口和用户名。可用密码、本机私钥或托管密钥登录。查看「通过代理连接」开关和线路说明，确认连接方式后点击「连接」。首次连接请通过独立渠道核对主机指纹。连接成功后自动保存设备资料和手动选择的代理偏好。只有勾选记住时，密码或私钥口令才会存入本机系统 Keyring。
2. **选择远程仓库**。从主目录逐层浏览，或输入 `D:\projects\app`、`/srv/projects/app` 等绝对路径。按 Enter 或点击「前往」浏览目录，点击「打开仓库」打开当前路径。即使无权列出主目录，也可直接填写已知仓库路径并打开。浏览优先使用 SFTP，设备未启用 SFTP 时使用只读目录命令。

可以返回连接设置，断开或移除已有设备。移除设备会清理本机保存的关联记录、标签和该设备的专属凭据，保留远程文件、共享密钥及主机信任。

**写操作直接作用于设备上的原仓库。** 打开前请确认设备和仓库可信。可以查看未跟踪文件、已暂存和未暂存的差异、提交历史及每次提交的文件变更。支持整文件暂存和取消暂存、提交、提交并推送、切换已有本地分支、获取、拉取和推送。切换分支和拉取要求工作区干净（包括未跟踪文件），拉取只允许快进。分支分叉、冲突、进行中的合并或变基、子模块提交变化请先在设备上处理。

在工作区或提交记录的「差异选项」中可以切换全文、忽略空白或选择文本编码。编码偏好按设备和工作树分别保存。

重新启动 Klado 后，远程仓库标签会以离线状态恢复。点击「重新连接」可回到对应的设备和工作树。设备改名会保留关联，修改主机、端口或用户名则按新设备保存。

提交使用设备上的 Git 身份和钩子。访问 `origin` 等上游时，设备上的 Git 需要配置好非交互凭据、主机信任和网络访问。Klado 不会将本机私钥或托管平台令牌转发给设备。断线后请重连并核对提交记录、上游和工作区状态，Klado 不会自动重复执行写操作。

### 网络代理

在「设置 → 网络代理」中选择模式，填写地址和排除规则。「测试代理」用当前草稿连接本机仓库的 Git 远端，并说明本次线路。测试不会保存草稿或断开设备。点击「保存」后新设置生效，已有设备可能需要重新连接。

| 模式 | 连接方式 |
| --- | --- |
| 不使用代理 | 显式直连。Windows 上如果无法排除机器级 WinHTTP 代理的影响，Klado 会阻止本机 Git HTTP(S) 直连并提示检查。 |
| 使用系统代理 | 本机 Git 优先读取 Git 配置，其次读取代理环境变量。应用请求读取代理环境变量。设备 SSH 检查 Git `http.proxy` 和 `http_proxy`、`https_proxy`、`all_proxy` 环境变量（含大写形式），优先选用 SOCKS5 或 SOCKS5H，其次是 HTTP，最后是 HTTPS。同类代理按上述来源顺序选择，任一非空配置无效都会阻止连接。 |
| 自定义代理 | HTTP 和 HTTPS 两栏都可填写 `http://` 或 `https://` 地址。SOCKS5 栏支持 `socks5://` 和 `socks5h://`。代理用户名和密码随 URL 保存在本机配置中，特殊字符需使用百分号编码。 |

自定义模式下，只填一个代理地址即可供本机 Git、设备 SSH 和应用请求使用。填写多个地址时，Klado 按下表的**目标协议**从左到右选择第一个已填写的栏位。代理使用的协议由所选 URL 的前缀决定。配置错误会报错，连接失败不会换用其他代理或改为直连。

| 目标协议 | 代理栏位优先顺序 |
| --- | --- |
| HTTP | HTTP → SOCKS5 → HTTPS |
| HTTPS | HTTPS → HTTP → SOCKS5 |
| SSH（本机 Git 和远程设备） | SOCKS5 → HTTP → HTTPS |

**不使用代理的地址**支持换行或逗号分隔。可以填写单个 IPv4 或 IPv6 地址、CIDR 网段、完整域名和 `*.example.com`。通配符只匹配子域，根域请另填 `example.com`。匹配时忽略端口。网段只匹配直接填写的 IP，Klado 不会为了判断是否直连而解析设备域名。

新数据库预填 `localhost`、`127.0.0.0/8`、`::1`、`10.0.0.0/8`、`172.16.0.0/12`、`192.168.0.0/16`、`fc00::/7`。**升级时已有配置不会自动添加这些排除规则**。要启用推荐规则，请点击「添加推荐项」并保存。可以删除单条规则或清空，重启后仍保留你的选择。

- **本机 Git** 的 HTTP、HTTPS 和 SSH 远端均可使用 HTTP、HTTPS、SOCKS5 或 SOCKS5H 代理。代理连接和凭据测试会拦截跨源跳转。使用系统代理时，即使只更换了仓库路径，如果新路径需要不同的代理，Klado 也会停止连接。遇到这类提示，请将 Git 远端改为最终地址。
- **HTTP 和 HTTPS 代理**通过 `CONNECT` 建立隧道，代理必须允许目标主机和端口。如果代理只放行 443 端口，访问 HTTPS 仓库可能成功，访问默认使用 22 端口的 SSH 仓库或 80 端口的 HTTP 仓库仍可能被拒绝。使用 HTTPS 代理访问 HTTPS 目标时，Klado 会分别验证代理和目标的证书。
- **SOCKS5 和 SOCKS5H** 的区别在于谁解析目标域名。`socks5://` 由本机解析，`socks5h://` 由代理解析。本机 Git 和设备 SSH 使用任一种代理时，都按实际目标主机和端口验证 SSH 主机密钥。
- **设备 SSH** 默认开启「通过代理连接」，可为单台设备手动关闭。快捷重连遵循已保存的偏好和当前代理设置。命中排除规则、全局关闭或未配置代理时，开关暂时显示关闭，原有手动偏好保持不变。
- **应用请求**包括 OAuth、AI、更新和浏览器组件下载，按实际目标选择 HTTP、HTTPS、SOCKS5 或 SOCKS5H 代理。内置 Edge 仅支持一个免认证代理，HTTP 和 HTTPS 不能分设不同代理。系统浏览器、外部工具、自定义 MCP 和设备上的 Git 各自使用原有网络设置。

## 开发命令

格式化：

```powershell
cargo fmt
```

检查：

```powershell
cargo check
```

运行：

```powershell
cargo run
```

开启性能日志运行：

```powershell
$env:KHASLANA_PERF_LOG='1'
cargo run
```

性能日志会输出仓库打开、metadata、status、历史分页、diff 解码等阶段耗时，字段包含阶段名、耗时和关键数量信息。定位大仓库卡顿时，建议先开启该日志；需要进一步分析时，Windows 可结合 Windows Performance Analyzer / PerfView，Rust 层可用 `cargo flamegraph` 或 `samply` 采样。

## 测试

运行全部测试：

```powershell
cargo test
```

运行指定测试：

```powershell
cargo test toolbar
cargo test submodule
cargo test proxy
```

## 许可证

Klado 使用 [Apache License 2.0](LICENSE) 开源协议。
