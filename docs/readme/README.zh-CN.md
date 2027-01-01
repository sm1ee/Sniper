<p align="center">
  <img src="../../web/sniper-logo-wide.png" width="360" alt="Sniper — 面向 macOS 与 Windows 的开源 Web 代理" />
</p>

<p align="center">
  <strong>面向 macOS、Windows 和 Linux 的开源 Web 安全测试 Intercepting Proxy</strong><br/>
  One Rust binary, UI built in.
</p>

<p align="center">
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/release-latest-d4a017?style=flat-square&labelColor=1c1c1c" alt="Release" /></a>
  <img src="https://img.shields.io/badge/lang-Rust-orange?style=flat-square&logo=rust" alt="Rust" />
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-macOS-blue?style=flat-square&logo=apple" alt="macOS" /></a>
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-Windows-blue?style=flat-square" alt="Windows" /></a>
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-Debian_13-blue?style=flat-square&logo=debian" alt="Debian 13" /></a>
  <a href="../../LICENSE"><img src="https://img.shields.io/badge/license-MIT-green?style=flat-square" alt="MIT License" /></a>
</p>

<p align="center">
  <a href="../../README.md">English</a> ·
  <a href="README.ko.md">한국어</a> ·
  <a href="README.ja.md">日本語</a> ·
  <strong>简体中文</strong> ·
  <a href="README.es.md">Español</a>
</p>

<p align="center">
  <a href="https://smlee.io/Sniper/zh-cn/#sniper-demo"><strong>▶ 试用 Live demo</strong></a><br/>
  <sub>无需安装，直接在浏览器中体验 Intercept、Replay、Fuzzer 等功能。演示使用模拟数据，可能与实际应用有所不同。</sub>
</p>

<p align="center">
  <img src="../../web/screenshot.png" width="800" alt="Sniper 使用合成 example.com 流量的 HTTP 历史视图：含一个置顶会话和两个分组的会话列表、一条带颜色和备注的 POST /v1/cart 请求及其请求与响应" />
</p>

<p align="center">
  <img src="../../web/screenshot-agent.png" width="800" alt="打开 Agent 面板的 HTTP 视图：关于购物车的提问、Agent 读取的内容、它的回答，以及向 api.example.com 发送请求前询问的卡片" />
</p>

<p align="center">
  <img src="../../web/screenshot-map.png" width="800" alt="同一流量下的 Map 工具：浏览器与 curl 客户端、商店各源站及其显示的服务端、框架和登录方式，以及检查器中 www.example.com 的端点列表" />
</p>

<p align="center">
  <img src="../../web/architecture.svg" width="800" alt="Sniper 各组件协作方式：浏览器、操作员和 AI Agent 分别经由支持按会话分配端口的 MITM 代理、桌面应用、在会话旁运行 Claude Code、Codex、OMP 或 OpenCode 的 Agent 面板，以及 sniper-cli 访问同一个 Sniper 核心，核心并行记录多个会话并将每个会话写入磁盘" />
</p>

---

## Sniper 是什么？

Sniper 用于捕获、拦下、编辑和重放浏览器与测试目标站点之间的 HTTP 和 HTTPS 流量。它作为单个内置界面的 Rust 二进制文件运行在 macOS、Windows 和 Linux（Debian 13）上。`sniper-cli` 以 JSON 方式提供同样的操作，脚本以及 Claude Code、Codex 等编程代理都可以调用。

## 安装

### macOS

用 Homebrew 安装，同时会把 `sniper-cli` 加入 `PATH`：

```bash
brew install --cask sm1ee/tap/sniper
```

也可以从 [Releases](https://github.com/sm1ee/Sniper/releases/latest) 下载最新的 `.dmg`，将 Sniper 拖进 Applications。发布包为临时签名（ad-hoc signed），未经公证，首次启动时可能需要在“系统设置 ▸ 隐私与安全性”里点击 **仍要打开（Open Anyway）**。

### Windows

从 [Releases](https://github.com/sm1ee/Sniper/releases/latest) 下载最新的 `-setup.exe` 并运行，或解压便携版 `.zip` 后打开 `sniper-desktop.exe`（Windows x64）。发布包未做代码签名，运行前先用 `Get-FileHash` 核对同级的 `.sha256` 文件。[Windows 安装说明](../../packaging/windows/README.md) 涵盖 WebView2 与运行库依赖、HTTPS 证书以及源码构建。

### Linux

自 v0.3.1 起支持 x86_64 + X11 下的 Debian 13 (trixie)。从 [最新发布页](https://github.com/sm1ee/Sniper/releases/latest) 下载 `.deb` 或便携版 `.tar.gz`，并核对对应的 `.sha256`。不支持 Ubuntu、其他发行版与其他 Debian 版本、ARM、原生 Wayland 及 XWayland。[Linux 安装说明](../../packaging/linux/README.md) 列出了 GTK 3 和 WebKitGTK 4.1 依赖以及源码构建方式。

### 无界面模式

无界面服务端不打开窗口，直接运行代理并在 `http://127.0.0.1:23001` 提供 UI：macOS 上为 `sniper-server`（位于应用包内，用 Homebrew 安装后会加入 `PATH`），Windows 和 Linux 上为 `sniper`。`sniper-cli` 通过数据目录发现它。进程默认在前台运行，需要后台驻留时自行放入后台：

```bash
nohup sniper-server > ~/sniper-server.log 2>&1 &
```

同一个数据目录同一时间只能运行一个实例。若要与桌面应用并行运行，请单独指定 `SNIPER_DATA_DIR`。

### 从源码构建

```bash
cargo run --bin sniper-desktop   # 桌面应用
cargo run --bin sniper           # 无界面代理 + UI 服务端
cargo run --bin sniper-cli       # CLI
cargo test                       # 测试
node --test tests/*.test.cjs      # 仅使用测试固件的前端回归测试（Node.js 18+）
./packaging/macos/release-macos.sh   # macOS .app + .dmg
```

## 快速上手

1. 下载并打开 Sniper。
2. 点击顶栏的 **Open browser**。打开的浏览器已将流量指向 Sniper 并信任 Sniper 的证书（[支持的浏览器列表](../zh-cn/guides/http-debugging.md#or-open-a-browser-that-is-already-wired)）。若使用自己的浏览器，请将其 HTTP 代理（非 SOCKS）设为 `127.0.0.1:8080`，然后访问 `https://sniper` 下载并信任根 CA。
3. 正常浏览，请求就会出现在 HTTP 历史记录中。

默认地址：代理监听 `127.0.0.1:8080`，无界面服务端的 UI 监听 `127.0.0.1:23001`。

## 功能一览

| 分类 | 功能说明 |
|---|---|
| **Proxy** | HTTP 转发、HTTPS MITM、gRPC 调用、带认证的上游 HTTP/SOCKS5 代理链、持久化根 CA、`https://sniper` 证书页面。**Connect elsewhere** 把某个主机连接到另一台服务器，请求和 TLS 中的名称保持不变 |
| **Browsers** | 一键启动已配置代理和 CA 的浏览器，也可交由 AI Agent 驱动 |
| **Capture** | HTTP 历史记录、可搜索帧的 WebSocket 会话、拦截队列，以及在沙盒中渲染 HTML 和图片响应。**hosts not read** 列出 Sniper 无法读取其 HTTPS 的主机及原因。**Import…** 导入 HAR 文件或从 Burp 保存的请求，**Save as HAR** 将请求保存为 HAR 文件，并隐藏 Sniper 已知的登录信息。**Replace** 按规则修改消息：查找并替换，或用 JavaScript [脚本](../zh-cn/guides/http-debugging.md#a-rule-as-a-script)签名、解密、直接响应或丢弃 |
| **TCP** | 非 HTTP 协议中继：指向目标的 TCP 或 UDP 监听器，支持 TLS 解密，开启后可接受其他设备接入，同时接管不承载 HTTP 的 CONNECT 隧道（使用 TLS 的先解密）。每条连接可按 Hex 或 Text 以对话形式查看，支持分段与搜索；Intercept 可拦下、编辑、放行或丢弃读取内容，Replay 可重发对话（[指南](../guides/tcp-relay.md)） |
| **Findings** | 针对敏感数据、泄露的源代码与文件、各语言的错误与调试页面、CORS、缺失响应头、JWT 问题，以及 Service Map 识别出的管理端点与后端地址进行被动检测。每个站点、主机、端点或值同类问题只记一条，同一主机上的同类问题合并为一行，可展开；**Rescan** 可重扫已捕获流量。请求菜单中的 **Check inputs…** 在每个值中发送无害的符号，并列出服务器处理出错的值，包括会打开服务器文件、重定向到其他站点、写入响应头或被当作数据库运算符的值。**Guess parameters…** 在 GET 请求中尝试约 1450 个参数名或 104 个请求头，并列出会改变响应的名称。**Add finding…** 记下你自己发现的问题。**Copy report** 把一条发现连同其请求写成报告，并去掉登录信息 |
| **Scan ▸ Recon** | 按会话发现端点：支持限定作用域的爬虫、urlscan 和 Wayback，外部服务逐一授权确认，支持设置上限 |
| **Scan ▸ Active scan** | Nuclei 社区模板：已启用的模板直接检查已捕获的作用域内流量，不发出请求；手动扫描将所选模板发往指定目标 |
| **Scan ▸ Access** | 请求菜单中的 **Check access…** 以你的其他账号和未登录状态发送该请求，或为列表中每个端点各发送一条，并指出谁得到相同的数据。只发送 GET、HEAD 和 GraphQL 查询。**Through a cache** 还会检查缓存是否把你的页面交给任何人。对 401 或 403 的请求，**Try ways around…** 用最多 24 种其他写法发送该地址，只列出绕过拒绝的写法。**Try as another site…** 说明其他站点的页面能否用你的 Cookie 读取响应，**Check token…** 说明服务器是否接受无人签名的 JWT |
| **Sign-ins** | **Save sign-in…** 将请求中的 Cookie 和登录请求头以名称保存。Replay、Check access、`sniper-cli` 和 Agent 都可用该名称使用这个账号 |
| **Known vulnerabilities** | 前端库已知漏洞通告：每日拉取一次 retire.js、CISA KEV 和 FIRST EPSS 数据并在本地匹配检测到的版本，以 Info 发现项和 Service Map 标记呈现，作为待复核线索 |
| **Replay** | 编辑并重发任意已捕获请求，覆盖目标主机与端口，渲染响应。HTTP/1.x 下每个字节都按你写的发送。**Changes** 标出与上一次响应的不同之处。相关标签页可归入可折叠的分组。Send 旁菜单中的 **Send at once…** 将一个请求最多发送 50 次，或将分组中的每个标签页各发送一次，使它们同时到达，并说明页面在发送前后显示的内容。同一菜单中的 **Check change…** 以另一个账号或另一个站点的身份将写请求发送一次，并说明之后返回给所有者的数据是否改变。其中的 **Also send** 会加入页面上显示的字段（如 `role`），并说明服务器是否接受。**Fields** 可解析 Protobuf（无需 schema）、MessagePack、CBOR、gRPC 和 gRPC-Web 正文，并可编辑 Protobuf、MessagePack 和 CBOR 请求字段。**GraphQL** 按原有换行显示请求的查询及变量，并将修改写回请求。文件上传等非文本正文采用单字符对应单字节方式编辑（与 Burp 的 Raw 视图一致），未改动的字节原样发送。类型中注明字符集（如 EUC-KR）的文本按文本编辑，并以该字符集发送。**Import cURL** 支持解析 `-F` 表单 |
| **Fuzzer** | 向标记位置批量发送 payload 列表（Sniper、Battering ram，或每个位置各有列表的 Pitchfork），也支持文件上传等二进制正文内部位置；后台运行并显示进度，支持 **Stop**、请求间隔延迟和命中响应即停。按 Odd 排序可先看到与其他不同的响应；在一个响应中选中某个值，即可用一列显示每个结果的该值 |
| **Tools** | 编解码、哈希、JWT 读取与签名、数据转换 |
| **Sessions** | 独立工作区，各自保存记录、Scope 和状态，常驻各工具左侧：单击即可切换查看，行内显示流量来源、待处理拦截数以及运行中或已完成的任务。单个会话可启用独立代理端口，与其他会话并行抓包，并拥有独立的浏览器和 TCP 监听器。列表支持分组、置顶和排序，行名称下方可自选展示内容：域名、最后捕获时间、创建时间、请求数 |
| **Scope** | 在已捕获主机与路径旁配置主机和通配符过滤规则，并可用开关阻止发往 Scope 外的请求 |
| **Map** | 基于已捕获流量被动构建 Service Map，呈现各源站、关联关系与提供的 API。**Not called** 列出已捕获的脚本、表单和 OpenAPI 文档、GraphQL schema，或导入的 API 定义中提到、但没有请求访问过的端点；**Get them** 获取应用提到但没有加载的脚本及其 source map。每个 GraphQL 操作单独占一行 |
| **Agent** | 在会话旁的面板中运行已安装的 Claude Code、Codex、OMP 或 OpenCode。告诉它要做什么：它会读取流量、发送请求、在浏览器中打开页面，并替你使用 Scope、Sequence、Fuzzer 等界面。每次更改和发送由你批准，或允许它在 Scope 内发送（[指南](../integrations/agent-panel.md)） |
| **Themes** | 12 套主题：7 套深色，5 套浅色 |
| **CLI** | `sniper-cli`，面向脚本的 JSON 优先命令行接口 |
| **AI Skills** | 基于 `sniper-cli` 的 Claude Code 与 Codex 技能 |

## 界面截图

以下截图均采自 Sniper v0.5.5，使用合成的 `example.com` 流量。

### Session

单页汇总会话的体积、请求数、发现项、Scope、置顶标签、规则与扫描任务，旁边标签页列出所有会话总览。点击会话列表上方的齿轮图标即可打开。

<p align="center">
  <img src="../assets/sniper-v0.5.5-session.jpg" width="800" alt="会话列表旁的 Session 页面：当前打开会话的请求数、Findings、最后捕获时间与体积、Scope、最活跃主机、已标记的请求、手动扫描以及按严重级别分类的 Findings。列表包含一个置顶会话、两个分组和 Default，并标出各会话监听的端口" />
</p>

### Replay

编辑已捕获的请求、再次发送，并在右侧对照查看响应。**Changes** 标出与上一次响应的不同之处。

<p align="center">
  <img src="../assets/sniper-v0.5.5-replay.jpg" width="800" alt="Replay 中 Orders 分组的两个标签页和 Agent 打开的一个标签页：左侧为换了优惠券的 POST /v1/cart 请求，右侧为 201 JSON 响应，标出变化的两个值" />
</p>

### Scan ▸ Active scan

对指定目标运行 Nuclei 模板；命中项会连同验证该结果的完整请求与响应一并展开。

<p align="center">
  <img src="../assets/sniper-v0.5.5-scan.jpg" width="800" alt="Scan ▸ Active scan：用八个模板对 admin.example.com 的手动扫描已完成并命中 4 项，展示命中的 /actuator/env 请求与响应" />
</p>

### Scan ▸ Access

以其他账号和未登录状态发送请求，查看谁得到相同的数据。

<p align="center">
  <img src="../assets/sniper-v0.5.5-access.jpg" width="800" alt="Scan ▸ Access：以 Bob 和未登录状态检查 Alice 的九个端点。Bob 在 Alice 的一个订单及其发票上得到相同的数据，两个响应并排打开" />
</p>

### Intercept

在请求发出前将其拦下，编辑后选择放行或丢弃。

<p align="center">
  <img src="../assets/sniper-v0.5.5-intercept.jpg" width="800" alt="Intercept 拦下三条请求：POST /v1/cart 已打开，请求头与 JSON 正文可编辑，配有 Drop 和 Forward 按钮" />
</p>

### Fuzzer

向标记位置发送 payload 列表，对照状态码、响应长度与耗时。
[Fuzzer 快速上手（한국어）](../guides/fuzzer-assisted-workflow.ko.md) 演示了粘贴请求、标记参数位置以及发送前预览的流程。

<p align="center">
  <img src="../assets/sniper-v0.5.5-fuzzer.jpg" width="800" alt="Fuzzer 中标记了订单号，结果按 Odd 排序：比其他更长的响应在最前，其后是 404，并用一列显示每个订单的客户" />
</p>

### Findings

汇总被动检测与模板扫描的命中结果，并高亮对应的证据片段。Agent 的发现可以再次发送：**Retest** 会说明问题是否仍然存在（[方法](../integrations/agent-panel.md#checking-a-finding)）。

<p align="center">
  <img src="../assets/sniper-v0.5.5-findings.jpg" width="800" alt="从最严重开始排列的 Findings：在三处发现的同一问题合并为标有 ×3 的一行，并打开 Agent 的一条发现，显示“Reproduced 3 of 3”，响应中高亮了匹配内容" />
</p>

### Map ▸ Flow

按页面加载批次、依时间顺序展示单个源站的请求流向。

<p align="center">
  <img src="../assets/sniper-v0.5.5-flow.jpg" width="800" alt="Map ▸ Flow：客户端、www.example.com、api.example.com、auth.example.org 和 static.example.net 分为泳道，按时间顺序绘制每次页面加载的请求与重定向" />
</p>

### Tools

粘贴 JWT 即打开 JWT 工具：解码后的 header 与 claims、用你输入的密钥签名的令牌，以及现成的 <code>alg: none</code> 变体。

<p align="center">
  <img src="../assets/sniper-v0.5.5-tools.jpg" width="800" alt="粘贴 JWT 后的 Tools 界面：解码后的 header 和 claims、用下方输入的密钥签名的令牌，以及 alg none 变体" />
</p>

## CLI 与 AI Agent

`sniper-cli` 对运行中的 Sniper 执行各项操作并输出 JSON。所有写操作必须带 `--dry-run` 预览或带 `--yes` 执行。

```bash
sniper-cli --output compact capture http list --limit 10
sniper-cli capture http replay --id <id> --dry-run
sniper-cli skills install --all --yes
```

最后一条命令会为 Claude Code 和 Codex 安装 `sniper-operator` 技能。[使用 sniper-cli](../zh-cn/guides/cli.md) 介绍了 PATH 配置、manifest 及各项 CLI 契约。

## 文档

| 文档 | 内容 |
| --- | --- |
| [使用 Sniper 调试 HTTP](../zh-cn/guides/http-debugging.md) | 启动 Sniper、预设代理浏览器、跨机访问 UI、代理链、Render、Scope 与 Replay |
| [使用 sniper-cli](../zh-cn/guides/cli.md) | PATH 配置、常用命令、读写规则、Agent 技能与 CLI 契约 |
| [Service Map](../integrations/service-map.md) | 基于已捕获源站、客户端及 API 被动生成的服务拓扑 |
| [Recon](../integrations/recon.md) | 端点发现、外部服务授权确认与限额设置 |
| [Nuclei templates](../integrations/nuclei-templates.md) | 被动模板、手动与自动扫描，以及不会执行的操作 |
| [Known vulnerabilities](../integrations/known-vulnerabilities.md) | 数据文件来源、拉取时机、版本匹配方式与发现项说明 |
| [在 Agent Harness 中使用 Sniper](../zh-cn/guides/agent-harness.md) | Sniper 在 Agent Harness 中的定位以及数据边界 |
| [在 Claude Code 中使用 Sniper](../zh-cn/integrations/claude-code.md) | 安装技能、验证生效以及常用提问方式 |
| [在 Codex 中使用 Sniper](../zh-cn/integrations/codex.md) | 面向 Codex 的配置与用法 |
| [Agent panel](../integrations/agent-panel.md) | 会话旁的 Claude Code、Codex、OMP 或 OpenCode：可发送的范围、离开本机的数据（英文） |
| [解码值预览](../decoded-preview.md) | 无需离开编辑器直接查看编码后的 token |
| [架构设计](../zh-cn/architecture.md) | 设计动机、技术栈与各模块职责 |
| [参与贡献](../../AGENTS.md) | 构建、测试以及不能破坏的不变量 |

## 许可证

[MIT](../../LICENSE)
