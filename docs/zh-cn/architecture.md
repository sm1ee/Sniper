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
- `src/unread.rs`：会话本应读取其 HTTPS 却未能读取的主机及原因。存储层在新记录到达时更新这些信息。
- `src/graphql.rs`：GraphQL 请求中的操作，包括名称和类型。存储层在记录请求时读取一次；HTTP、Map、Check access 和 Not called 都使用保存下来的结果。
- `src/scanner.rs`：被动漏洞扫描器。
- `src/intercept.rs`、`src/match_replace.rs`：请求拦截队列与 Replace 规则。
- `src/fuzzer.rs`、`src/websocket.rs`：Payload Fuzzer 引擎与 WebSocket 捕获。`src/fuzzer/odd.rs` 找出响应与其他不同的结果。
- `src/import.rs`、`src/import/`：用户导入会话的文件。HAR 文件或 Burp 的 Save items 中的请求像捕获的请求一样写入存储，API 定义或 GraphQL schema 中的端点列入未调用端点的列表。
- `src/access.rs`、`src/access/`、`web/access.js`：Check access。`plan.rs` 为每个端点选择一个请求，`access.rs` 以各个账号发送，`verdict.rs` 借助 `response_changes.rs` 判定响应。`cache.rs` 先以所有者身份请求一个可能被缓存的随机地址，再以未登录状态请求同一地址和一个所有者从未请求过的地址。
- `src/access/change.rs`、`web/check-change.js`：Replay 的 Check change。先以所有者身份查看两次，以另一个账号写入一次，再查看一次。写入是否生效，以所有者得到的内容为准，不看写请求的响应。通过 `src/access/change/also.rs`，写请求还会带上查看结果中有而它没有的字段，例如角色，此时判定针对这些字段。通过 `src/access/change/forged.rs`，写请求按另一个站点的页面能让浏览器发送的形式发送。此时没有判定，只说明写请求得到什么响应、改变了什么，以及这种页面必须知道什么。
- `src/access/around.rs`、`web/around.js`：Try ways around。把被拒绝的 GET 的路径换成其他写法发送，并用同样的写法请求一个不存在的路径。只有两者得到的内容不同，才算绕过。
- `src/access/other_site.rs`、`web/other-site.js`：Try as another site。把已登录的请求按另一个站点的页面会发送的形式发送。综合响应允许的来源（origin）、Cookie 的 `Set-Cookie` 和未登录时的响应，判断这种页面能否得到数据。对于写请求，`src/access/other_site/writes.rs` 会先用 OPTIONS 询问，而写请求最多只发送一次。
- `src/access/token.rs`、`web/check-token.js`：Check token。以 JWT 登录的 GET 换上无人签名的令牌发送。令牌被接受时，还要满足两点才算数：不带令牌得不到这个响应，并且损坏的令牌或不带令牌的请求会被拒绝。
- `src/access/inputs.rs`、`web/inputs.js`：Check inputs。请求中的每个值分别带一个符号和两个相同符号发送。只有不把符号当作普通文本的服务器，才会对两者给出不同的响应。其中的密码或验证码在用户同意后按捕获时的原样发送；如果原样的请求得到的响应与捕获的不同，检查就会结束。如果值被当作路径读取，就请求 `/etc/passwd`，响应中出现该文件即为证据；请求可能修改数据时改用 `/proc/version`，它不会被任何请求改动。在登录请求中，`{"$eq":"bob"}` 这样的运算符要与一个任何数据库都不认识的运算符对照才算数。如果响应会转到某个值，证据是浏览器会前往另一台主机；如果响应头中含有某个值，证据是换行能产生新的响应头。开启 OAST 时，可能是地址的值还会换成 OAST 服务器上的地址发送，收到回调就说明服务器访问了它。XML 正文还会带上 DOCTYPE 发送，其中的实体指向一个系统文件或一个地址：证据是响应中出现该文件，或者收到了回调，而没有任何地方使用的实体所带的地址没有收到回调。
- `src/access/params.rs`：Guess parameters，与 Check inputs 共用对话框。一个请求带上许多名称；某一组得到不同的响应时，不断对半拆分，直到只剩一个。旁边再放一个编造的名称，以确认并非任何名称都有同样的效果。
- `src/at_once.rs`、`web/at-once.js`：Replay 的 Send at once。每个请求都按 Replay 的方式发送，由内置 reqwest 副本中的钩子扣住末尾，直到其他请求都就位。`src/access/change/at_once.rs` 在发送前后查看一个页面，并说明其中改变了什么。
- `src/report.rs`：把发现项写成 Markdown，供 Findings 菜单、`sniper-cli` 和 Agent 使用。
- `src/response_changes.rs`、`web/replay-changes.js`：两个响应之间的差异。Replay 的 Changes 按钮、`sniper-cli` 和 Agent 调用同一个函数；窗口只负责在显示的文本中定位每处差异。
- `src/tcp_capture.rs`、`web/tcp-capture.js`：TCP 与 UDP 中继。每个会话的监听器各自中继到一个目标，默认监听回环，在允许指定设备时可监听所有网卡，并可用 Sniper 的 CA 解密 TLS。代理会把不承载 HTTP 的 CONNECT 隧道交给它，其中使用 TLS 的先解密；透传隧道也交给它（`src/proxy.rs` 中的 `serve_connect_tunnel`）。它按有界预览记录双向读取、为 Intercept 暂留读取片段、支持对话重放，并在会话的 `tcp-history/` 下按连接各存一条记录。
- `src/agent.rs`、`src/agent/`、`web/agent.js`：会话旁运行的 Agent。Sniper 运行已安装的 Claude Code、Codex、OMP 或 OpenCode，并关闭其自带工具；它只能凭该次运行的令牌通过 `sniper-cli mcp` 访问 Sniper。能否发送由服务端根据会话设置、Scope 和用户的答复决定，并在发送前再次检查，见 [Agent panel](../integrations/agent-panel.md)。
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

### 工作区与偏好设置的恢复

加载时按修订号从高到低检查工作区的各份副本，使用第一份有效的。修订号相同时，优先使用 `workspace.json`，其次是 `state.json`，最后是 `snapshot.json` 中的副本。只有在 `workspace.json` 缺失或较旧时，`state.json` 才包含副本。为兼容旧版本，比 `snapshot.json` 更旧的 `state.json` 不参与选择。较新的有效工作区中没有标签页时，仍以它为准，已关闭的标签页不会恢复。

以可写方式加载时，损坏的 `workspace.json` 会先保存为 `.workspace.corrupt-<UUID>.json`，再改用其他副本。只读加载不改动这些文件。读取会话 JSON 文件时发生 I/O 错误，或备份失败时，加载会停止，以免之后的保存覆盖仅存的一份。

`ui-settings.json` 由写入方负责完成整个保存过程：替换文件、更新内存中的值、同步目录。窗口断开连接时也不会中断。目录同步失败会报告给调用方，之后的修改仍以磁盘上已可见的修订号为准。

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

- 请求正文会先完整收集，再转发给上游。gRPC 调用除外，除非 Intercept 或 Replace 规则需要它的正文。
- HTTPS MITM 在客户端侧使用 HTTP/1.1，只提供 HTTP/2 的客户端（如 gRPC 客户端）除外。
- 同一个 HTTP/2 客户端的调用共用一条到服务器的连接。超出服务器上限的调用在这里等待，在得到响应或客户端放弃之前没有记录。
