# 在 Agent Harness 中使用 Sniper

[English](../../guides/agent-harness.md) · [한국어](../../ko/guides/agent-harness.md) · [日本語](../../ja/guides/agent-harness.md) · **简体中文** · [Español](../../es/guides/agent-harness.md)

本文供评估是否将 Sniper 纳入 Agent Harness 的工程师参考。

## Sniper 的定位

Sniper 是一个本地拦截代理。它部署在待测对象一侧，记录经过网络的实际流量，并通过同一个 API 向人和 Agent 提供同一份记录。

它不是 LLM API 网关：不保管服务商密钥，不做模型路由、重试、token 计量或费用上限控制；放在 Harness 和模型服务商之间时，它只负责记录这些调用。它也不是反向代理或托管平台。它是一个*正向*代理：客户端把流量发给 Sniper，Sniper 再转发到客户端指定的目标主机。

## 三条入口，一个核心

[README](../../readme/README.zh-CN.md) 中展示的 [`web/architecture.svg`](../../../web/architecture.svg) 给出了整体结构：

- 代理流量：浏览器、应用或服务指向代理监听器。Sniper 用自带 CA 终结 HTTPS，核心由此读取明文。
- 桌面应用（`sniper-desktop`），即操作员视图：原生窗口承载 Web UI，并在同一进程内运行核心。应用中的 [Agent 面板](../../integrations/agent-panel.md)（英文）在会话旁运行编码 Agent。
- `sniper-cli`，即 Agent 视图：JSON 优先的命令行工具，通过回环 HTTP API 与*运行中*的实例通信。

桌面应用和 CLI 共用同一个本地 API，因此实时看到完全一致的记录。核心并行维护多个会话，每个会话拥有独立的记录、Scope 和状态。默认代理监听器写入活动会话，其他任意会话都可以开启专属代理端口（`sniper-cli session port open`），让 Agent 和操作员同时向各自会话抓包。核心将每个会话写入磁盘上的独立目录。各边界的划分原因见 [docs/architecture.md](../architecture.md)。

## 完整示例

为 Harness 启动隔离实例。Sniper 每个数据目录只允许运行一个实例；不单独指定 `SNIPER_DATA_DIR` 时，新实例要么拒绝启动（`another Sniper runtime is already using data dir ...`），要么在无其他实例运行时直接连上操作员的真实会话。

以下命令使用 release 构建：请先在源码检出目录中运行 `cargo build --release --bins`，并把 `sniper-cli` 换成 `./target/release/sniper-cli`。使用已安装的版本时，`./target/release/sniper` 在 macOS 上换成 `sniper-server`，在其他系统上换成 `sniper`。

```bash
SNIPER_DATA_DIR=/tmp/sniper-doc-harness \
SNIPER_UI_ADDR=127.0.0.1:18927 \
SNIPER_PROXY_ADDR=127.0.0.1:18928 \
  ./target/release/sniper &

# 轮询而非固定 sleep；无人值守运行时请加上超时限制
until curl -s -m 1 -o /dev/null http://127.0.0.1:18927/api/settings; do :; done
```

将待测应用指向代理。下面向位于 `127.0.0.1:18937` 的本地临时 JSON 服务发送 4 条请求：

```bash
for p in /api/orders /api/profile /api/missing; do
  curl -s -o /dev/null --noproxy "" -x http://127.0.0.1:18928 \
    -H 'authorization: Bearer REDACTED-TEST-VALUE' http://127.0.0.1:18937$p
done
curl -s -o /dev/null --noproxy "" -x http://127.0.0.1:18928 \
  -H 'content-type: application/json' -d '{"item":"demo"}' \
  http://127.0.0.1:18937/api/orders
```

`--noproxy ""` 可防止针对回环地址的 `no_proxy` 配置让 curl 忽略 `-x` 改为直连，否则什么也抓不到。

Agent 通过 CLI 读取捕获结果。过滤在服务端完成，Agent 只会收到符合过滤条件的记录。不传 `--limit` 时，单页最多返回 5000 条：

```console
$ sniper-cli --api http://127.0.0.1:18927 --output compact capture http list --status-range 4xx --page
{"filtered_total":1,"has_more":false,"hidden_connect_total":null,"items":[{"content_type":"application/json","duration_ms":3,"has_match_replace":false,"has_response":true,"has_user_note":false,"host":"127.0.0.1:18937","id":"81cb7fc3-41b6-47e8-b719-c596e8ae056a","is_websocket":false,"kind":"http","label":"#3 GET 127.0.0.1:18937/api/missing","method":"GET","note_count":0,"path":"/api/missing","request_bytes":0,"response_bytes":22,"scheme":"http","sequence":3,"started_at":"2026-09-17T01:52:05.535326Z","status":404}],"limit":5000,"offset":0,"total":4}
```

HTTPS 记录结构相同，`"scheme"` 为 `"https"`。每条隧道还会多出一条 `"scheme":"tcp"` 的 `CONNECT` 记录，统计条数时要考虑在内。

manifest 中标为 `side_effect: "write"` 的操作，如果不传 `--dry-run` 或 `--yes`，都会返回 `CONFIRMATION_REQUIRED`。`--dry-run` 输出操作名、解析后的输入以及 API 调用预览；Agent 在执行 `--yes` 前应先交给审阅者确认：

```console
$ sniper-cli --api http://127.0.0.1:18927 --output compact scope set-scope --pattern '127.0.0.1:18937' --dry-run
{"api":{"body":{"scope_patterns":["127.0.0.1:18937"],"session_id":null},"method":"POST","path":"/api/runtime"},"command":"scope set-scope","dry_run":true,"input":{"clear":false,"clear_excludes":false,"excludes":[],"file":null,"patterns":["127.0.0.1:18937"],"session_id":null,"stdin":false},"notes":["Use --yes to apply this side-effecting operation after reviewing the dry-run."],"operation":"scope.set","requires_confirmation":true,"side_effect":"write"}
```

`api.body` 就是这次调用要发送的内容。预演不会读取文件或 stdin，因此来自这两处的规则只标明来源，不显示内容。`--pattern` 和 `--exclude` 各自替换对应的整个列表；不含主机的规则会在发送之前被拒绝。规则不含端口和路径：这条规则覆盖 `127.0.0.1` 的所有端口，实际执行时，返回内容会在 `note` 中说明这一点。

除了 `--api`，CLI 也接受 `SNIPER_API_ADDR=http://127.0.0.1:18927`，或者 `SNIPER_DATA_DIR=/tmp/sniper-doc-harness`（从该目录自动发现运行中的实例）。

## 数据边界

`capture http list` 只返回元数据：方法、主机、路径、状态码、大小、耗时与 MIME 类型。`capture http get` 返回完整记录：全部请求与响应头（含值）以及正文预览。`Authorization` 请求头、Cookie、会话令牌和 API 密钥都会完整返回，Agent 拉取的一切内容都会流向模型上下文所到之处。

捕获记录持久保存在 `SNIPER_DATA_DIR` 下的会话目录中，重启后仍然存在，直到执行 `session delete` 或删除数据目录为止。

操作员需要负责以下事项：

- 配置 Scope；如果不允许访问其他主机，则阻止 Scope 之外的请求
- 决定只给 Agent 开放 `list` 还是同时开放 `get`
- 避免将数据目录放在共享存储上
- 在传 `--yes` 之前先审阅 `--dry-run` 计划

回环地址上的 UI 监听器（默认配置，也是 Harness 的合适选择）不设认证，因此同机上任何可运行进程的对象都能读取捕获内容。将 UI 绑定到非回环地址只会为其他主机上的客户端启用认证，它们需要提供 Sniper 启动时打印的一次性引导令牌。

## 何时不需要 Sniper

- 两端代码都由你控制且可直接打日志。在客户端或服务端记录结构化请求日志更简单，也不需要配置 CA。
- 你需要固定响应而非实况观测。桩服务（stub server）或录制的 cassette 才能保证确定性；Sniper 记录真实流量，不会替你构造固定应答。
- 你只关心 LLM 调用。各模型 SDK 与网关已自带请求/响应日志与 token 统计。
- 流量既不是 HTTP 也不是 WebSocket。Sniper 也能中继其他 TCP 和 UDP([指南](../../guides/tcp-relay.md))，但只以字节和文本显示。
- 没有客户端在产生流量。被动抓包只能记录客户端发出的内容。[Recon](../../integrations/recon.md) 可爬取已授权目标，但属于单独授权的操作，Agent 不应自行启动它来补齐流量。

## 限制

- 在 Harness 中使用无界面 `sniper` 二进制（macOS 上为 `sniper-server`）。
- `sniper-cli` 不会自动拉起实例；没有监听者时会返回 `API_UNAVAILABLE` 并退出。
- 并行运行的 Harness 实例必须各自使用独立的数据目录和端口对。
- Scope 规则只保留纯主机名，去掉协议、端口与路径：`--pattern '127.0.0.1:18937'` 会保存为 `127.0.0.1`。匹配时同样忽略端口、大小写以及末尾的 DNS 根点。
- HTTPS 抓包要求客户端信任 Sniper 的根 CA。启用证书固定的客户端会连接失败，无法被捕获。

Agent 应当使用的 CLI 接口见随附技能模板 [`packaging/skills/claude/sniper-operator/SKILL.md`](../../../packaging/skills/claude/sniper-operator/SKILL.md)。修改这部分实现前，请先阅读 [AGENTS.md](../../../AGENTS.md)。
