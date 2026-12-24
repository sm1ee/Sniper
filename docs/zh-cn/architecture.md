# Sniper 架构

[English](../architecture.md) · [한국어](../ko/architecture.md) · [日本語](../ja/architecture.md) · **简体中文** · [Español](../es/architecture.md)

## 设计思路

Sniper 是围绕直接抓包设计的本地流量代理：

- 流量从专用代理监听器进入
- 捕获的事务经归一化后写入同一个内存存储
- 独立的 UI/API 监听器负责渲染记录与详情面板
- 本地证书颁发机构通过专用 `sniper` 主机完成信任引导
- 会话注册表按工作区隔离流量、规则与运行时设置
- 新功能应按明确阶段（接入、归一化、拦截、转发、后处理、持久化/发布）接入共享事务模型，而非直接塞进 socket 逻辑

Rust 带来低内存开销与高并发代理 I/O、单文件可部署二进制，以及捕获、存储与 UI/API 之间清晰的类型边界。核心能够承接高吞吐工作流，而无需重写。

| 层级 | 技术选型 |
|---|---|
| 核心 | Rust：代理、MITM、TLS、会话管理 |
| HTTP | `hyper` + `tokio` 异步运行时 |
| TLS | `rustls` + `rcgen` 动态签发证书 |
| UI 服务端 | `axum` 托管内嵌 SPA |
| 前端 | 原生 JS 与 CSS，无框架、无构建步骤 |
| 桌面壳 | 原生 WebView（`wry`） |

## 系统结构

```mermaid
flowchart LR
    Client["浏览器 / CLI / 移动应用"] --> Proxy["代理监听器 (:8080)"]
    Proxy --> Capture["事务归一化"]
    Capture --> Store["活动会话存储"]
    SessionRegistry["会话注册表 + 磁盘快照"] --> Store
    Store --> API["UI/API 监听器 (:23001)"]
    API --> UI["桌面 UI + 会话工作区"]
    Proxy -. 证书引导 .-> SpecialHost["sniper / 证书页面"]
    SpecialHost --> CA["持久化根 CA"]
```

桌面模式下，同一个核心运行在原生窗口背后的单一进程中。内嵌 WebView 连接到自动分配端口的本地 UI/API 监听器，该监听器与代理共享内存环形缓冲区和事件总线。桌面壳在 macOS 上使用 WebKit，在 Windows 上使用 WebView2。WebView2 的配置文件存放在数据目录下，因此把程序装在只读应用目录里也能正常运行。

## 模块划分

- `src/proxy.rs`：接收 HTTP 代理流量，转发明文 HTTP 到上游，终结 `CONNECT` 执行 HTTPS MITM，并在本地终结 `CONNECT sniper:443` 提供证书页面。
- `src/certificate.rs`、`src/special_host.rs`：持久化根 CA，以及提供 PEM 和 DER 下载的 `http://sniper` / `https://sniper` 页面。
- `src/store.rs`：有界事务环形缓冲区，并向 UI 推送实时事件。
- `src/session.rs`：会话元数据与活动工作区；将每个会话的设置、记录、WebSocket、规则和 Fuzzer 记录持久化在 `data_dir/sessions/<session-id>`。
- `src/session_ports.rs`：按会话分配的回环代理端口，无论当前活动会话是谁都直接写入所属会话，从而支持多会话并行抓包。每个已开启端口持有该会话唯一的可写上下文，请求直接使用该上下文。端口号从 18081 起一次性分配，保存在 `session-ports.json` 中直至会话删除。该模块还维护 Sniper 自身监听器的唯一列表，所有防止连接回环回 Sniper 的守卫逻辑都读取此列表。设计细节见 [会话端口设计](../superpowers/specs/2026-11-19-session-proxy-ports-design.md)。
- `src/model.rs`：代理、API 与其他工具共用的事务数据模型。
- `src/scanner.rs`：被动漏洞扫描器。
- `src/intercept.rs`、`src/match_replace.rs`：请求拦截队列与 Replace 规则。
- `src/fuzzer.rs`、`src/websocket.rs`：Payload Fuzzer 引擎与 WebSocket 捕获。
- `src/tcp_capture.rs`、`web/tcp-capture.js`：TCP 与 UDP 中继。每个会话的监听器各自中继到一个目标，默认监听回环，在允许指定设备时可监听所有网卡，并可用 Sniper 的 CA 解密 TLS。代理会将非 TLS 且非 HTTP 的 CONNECT 隧道以及透传隧道交给它（`src/proxy.rs` 中的 `serve_connect_tunnel`）。它按有界预览记录双向读取、为 Intercept 暂留读取片段、支持对话重放，并在会话的 `tcp-history/` 下按连接各存一条记录。
- `src/agent.rs`、`src/agent/run.rs`、`web/agent.js`：会话旁运行的代理程序。Sniper 运行已安装的 Claude Code 或 Codex，并关闭其自带工具；它只能凭该次运行的令牌通过 `sniper-cli mcp` 访问 Sniper。能否发送由服务端根据会话设置、Scope 和用户的答复决定，并在发送前再次检查，见 [Agent panel](../integrations/agent-panel.md)。
- `src/service_map*.rs`、`web/service-map.js`：Service Map，基于当前保留的历史记录按需生成的有界投影；不发起网络探测，也不维护持久化索引，见 [Service Map](../integrations/service-map.md)。
- `src/api.rs`：列表与详情 API、内嵌 UI、根 CA 下载以及非回环 UI 监听器的认证逻辑。
- `src/bin/sniper-desktop.rs`：在单进程中同时运行代理与 UI 监听器，并在原生窗口中打开 UI。
- `src/bin/sniper-cli.rs`：JSON 优先的命令行工具。
- `src/platform.rs`：桌面端、服务端和 CLI 共用的数据目录定位，以及 Windows 文件锁、进程标识与持久化原语。
- `web/`：前端 SPA。窗口展示某个指定会话，无需与代理监听器写入的活动会话一致：读写均按会话 ID 进行，点击会话只改变窗口显示内容，不做其他动作。
- `packaging/macos/`、`packaging/skills/`：`.app` 与 `.dmg` 打包脚本，以及 Claude 和 Codex 技能模板。

## UI 访问控制

本机 UI 客户端默认受信任，因此桌面壳和 `sniper-cli` 无需凭据。非回环 UI 监听器在提供静态资源或 API 路由之前，会先认证来自其他主机的客户端。引导令牌在内存中生成，仅在启动时打印一次，首次使用后立即作废，并换发一枚随服务端进程生命周期失效的 `HttpOnly`、`SameSite` 会话 Cookie。

## 持久化机制

文件内容在替换前都会落盘同步（fsync）。Unix 同时同步父目录；Windows 没有等价操作，改用 write-through 重命名。在 Windows 上，日志（journal）工作线程在确认命令前会先关闭句柄，因为未关闭的日志句柄会阻止删除会话时重命名其目录。日志轮转使用单独的可写句柄，因为追加模式句柄无法截断文件。快照重写会在替换目标文件前关闭源读取句柄。

### 中断的会话删除

删除会话时，会先把存储目录移入 `.deleted-<session UUID>-<UUID>` 隔离目录，再提交注册表的墓碑记录。如果 Sniper 在两步之间结束，或注册表写入与回滚同时失败，注册表仍会列着该会话。这次删除从未提交，下次启动时会把目录放回原处。如果该会话已经又有了自己的目录，则保留该目录，被移走的那份会作为恢复的会话出现。已提交的删除所留下的隔离目录会被清理。

当注册表缺失、损坏或不完整时，无法判断删除是否已提交。此时启动会拒绝运行，并且不做任何更改。恢复时，请先停止 Sniper 并备份整个 `sessions` 目录。然后，若要保留该会话，把隔离目录改名为 `<session UUID>`；否则把它移到别处。

某个会话打不开不会影响其他会话。如果它是活动会话，Sniper 会改用在它之前最后打开的会话启动。窗口加载时会说明这一点，Logger 中也会写明打不开的会话名称。除非期间激活了别的会话，下次启动时会先重新尝试打开它。

## HTTP 历史搜索

桌面端历史视图读取分页时会带上 `search_headers=true`，使快速搜索和高级搜索也能匹配完整的请求头与响应头名称和值。匹配不会跨过元数据与头部之间的边界。未开启区分大小写时，普通头部匹配忽略 ASCII 大小写。存储在不加载正文的情况下，为每条记录缓存一份保留大小写的头部文本和一份 ASCII 小写化文本，内存与传输开销与头部大小成正比。UI 分页接口和实时摘要都会携带该文本。经认证的 UI 事件流携带完整请求/响应头，因为 UI 在本地执行行过滤。该文本从不落盘、也不写入事件日志；默认的列表接口仍只返回元数据。

## 引导与信任流程

```mermaid
flowchart LR
    User["浏览器或设备上的用户"] --> Proxy["Sniper 代理"]
    Proxy --> Special["http://sniper 或 https://sniper"]
    Special --> Download["下载 PEM / DER 根 CA"]
    Download --> Trust["在系统或浏览器中信任证书"]
    Trust --> MITM["对目标主机执行 HTTPS MITM"]
```

Sniper 生成一枚本地根 CA 并在重启间复用。GUI 与 `sniper` 主机均提供导出，信任后即可对任意主机执行 HTTPS MITM。

## 已知权衡

- 请求正文会先完整收集，再转发给上游。
- HTTPS MITM 在客户端侧使用 HTTP/1.1，只提供 HTTP/2 的客户端（如 gRPC 客户端）除外。
