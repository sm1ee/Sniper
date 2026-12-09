# 在 Codex 中使用 Sniper

[English](../../integrations/codex.md) · [한국어](../../ko/integrations/codex.md) · [日本語](../../ja/integrations/codex.md) · **简体中文** · [Español](../../es/integrations/codex.md)

Sniper 自带 Codex 技能 `sniper-operator`，引导 Codex 通过 JSON 命令行工具 `sniper-cli` 而非桌面 UI 驱动运行中的 Sniper 实例。Claude Code 用法见 [claude-code.md](claude-code.md)，[两者差异](#where-codex-and-claude-code-differ)见文末。

## 安装技能

```bash
sniper-cli skills install --codex --dry-run
sniper-cli skills install --codex --yes
```

预演只展示安装计划；`--yes` 写入技能文件并打印路径。若 `CODEX_HOME` 已设置且非空，技能装入 `$CODEX_HOME/skills`，否则装入 `~/.codex/skills`。`--codex-dir` 可覆盖两者。

安装的文件来自二进制中内置的模板副本。桌面应用每次启动都会覆盖默认目录中的副本，使其随 Sniper 更新，但本地修改会丢失。用 `--codex-dir` 安装的副本不会被自动更新，升级 Sniper 后需手动重装。当 `SNIPER_INSTALL_AGENT_SKILLS` 为 `1`、`true` 或 `yes` 时，桌面应用也会在缺失时自动安装该技能。

### 不装 Sniper：npx skills

使用 [skills](https://github.com/vercel-labs/skills) CLI，无需安装 Sniper 即可从本仓库安装同一个文件：

```bash
npx skills add sm1ee/Sniper -g
```

技能会安装到 Codex 读取的 `~/.agents/skills`，而不是 `~/.codex/skills`，因此 `sniper-cli skills status --codex` 看不到它。使用 `npx skills update -g` 更新。两种方式都安装会让 Codex 出现两个同名技能，请只保留一个。

## 将 CLI 指向目标实例

未指定 `--api` 或 `SNIPER_API_ADDR` 时，`sniper-cli` 通过数据目录（默认 `~/.sniper`）查找桌面应用打开的实例。若要驱动测试实例，显式设置地址：

```bash
export SNIPER_API_ADDR=http://127.0.0.1:23001
```

CLI 不会回退到自动发现。若该地址上没有运行 Sniper，命令会返回 `API_UNAVAILABLE` 并以退出码 `6` 失败。

退出码含义：`0` 成功，`1` CLI 错误，`2` 输入错误，`5` API 返回 4xx（如未知记录 ID），`6` API 不可达或返回 5xx。代理最常遇到的 `2` 是 `CONFIRMATION_REQUIRED`，表示执行写操作时既没传 `--dry-run` 也没传 `--yes`。

当 `session list` 等子命令收到 HTTP 错误时，会返回 `HTTP_STATUS_ERROR`，并在 `error.details.status` 中附上状态码。读操作仅在 5xx 时标为 `retryable`。`session create`、`rename`、`switch` 和 `delete` 永远不是 `retryable`，并返回 `outcome: "unknown"`。状态码无法说明变更是否已生效，再次写入前请先运行 `session list` 核对。

## 常用提问方式

按工作流直接提需求，无需背诵参数。

**“代理捕获到什么了？”**

```bash
sniper-cli capture http list --limit 1
```

列表输出不含请求头与正文；单条记录用 `capture http get --id <uuid>` 获取。

**“帮我标记一下那条订单请求。”**

```bash
sniper-cli capture http annotate --id <uuid> --color red --note "id looks enumerable" --dry-run
```

预演会列出确切的 API 调用，方便 Codex 先向你展示将执行的操作。传 `--yes` 后返回更新后的记录摘要。

**“只关注目标站点。”**

```bash
sniper-cli --output compact scope set-scope --pattern '*.example.com' --yes
```

**“在 Replay 里打开这条请求并重发。”** `replay open` 返回供 `replay send` 使用的标签页 `id`。目标覆盖只改变连接地址，不修改请求文本中的 `Host:` 头；当捕获请求的主机是 IP 地址时，目标覆盖会被拒绝。

Findings 和事件日志均为只读：`findings list`、`findings get --id <uuid>`、`findings count` 和 `event-log list` 无需 `--yes`。列表默认返回最新 100 条，传入 `--session-id` 可在不切换活动会话的情况下读取其他会话。

其他操作均可通过 `sniper-cli manifest` 列出，用 `sniper-cli schema input <operation>` 查看其 JSON Schema，用 `sniper-cli examples <operation>` 获取示例输入。`sniper-cli call <operation> --input '<json>'` 可执行任意操作并将结果放在 `data` 字段中；传统子命令则直接返回原始 JSON。详见 [CLI 契约](../guides/cli.md#reads-writes-and-the-manifest)。

## 需要你批准的操作

所有写操作必须带 `--dry-run` 预览或 `--yes` 执行。技能会要求 Codex 先核对预演结果。以下几类操作需要额外谨慎：

- **HTTP 历史保留策略**（`capture http retention set`）默认关闭。按最新保留（keep-newest）模式会永久删除超出软上限的最旧未保护记录，必须明确批准。策略已保存不代表清理已经完成，响应丢失也不代表没有生效，切勿自动重试。见 [保留策略契约](../../integrations/http-history-retention.md)。
- **被动扫描器变更**（`scanner config set-enabled`、`scanner builtin set-enabled`、`scanner custom create`、`update`、`delete`）不会发出网络流量。写冲突不会自动重试，重试前先重读配置。见 [被动扫描器 CLI 契约](../../integrations/passive-scanner.md)。
- **Recon 端点发现**（`recon start`）会爬取已授权目标或查询外部历史服务。先用 `--dry-run` 预览，确认准确的目标、数据源和正数配额后再以 `--yes` 启动。每条 Recon 命令都需要显式指定会话 UUID。查询外部历史与发起新的 urlscan 扫描各自需要单独的信息披露确认。CLI 超时不会取消任务，Stop 也无法撤销已被远端接收的扫描。操作前请先阅读 [Recon CLI 契约](../../integrations/recon.md#cli-and-operator-skill)。
- **Nuclei 模板**：`templates library download` 会连接 GitHub，执行前应先询问。`templates passive set-enabled` 不发送流量。`templates scan start` 会向 Scope 内的目标发送所选模板的请求；应先运行 `templates scan preview`，经确认后用 `--yes` 启动，再用 `templates scan get` 跟进结果。见 [模板契约](../../integrations/nuclei-templates.md)。
- **Socket 对端地址捕获**（`capture http upstream-peer set`）默认关闭。关闭后，已记录的对端信息仍保留在会话文件、导出结果与完整 JSON 记录中。对端可能是代理、CDN 或共享出口，并不能说明源站归属。操作前请先阅读 [捕获、隐私与恢复契约](../../integrations/observed-socket-peer.md)。

## Codex 能看到什么

捕获记录都是真实流量：`capture http get` 原样返回请求头，包括 `Cookie`、`Authorization` 以及正文里的任何令牌。`findings get` 返回的已存证据也可能含同样内容，发现项元数据与事件日志同样可能带敏感信息。`recon list` 包含 URL、原始 URL 写法与证据位置，即使没有捕获正文，也可能暴露路径或查询参数值。所有内容均不做脱敏。Codex 读取的内容会发往模型服务商，也可能写入磁盘上的对话记录或会话文件。技能虽然要求 Codex 概括敏感响应而非直接粘贴，但它仍会先读取这些内容。

请为代理操作单独建一个会话，不要混入真实用户流量的抓包记录。

## 故障排查

| 现象 | 原因与处理 |
| --- | --- |
| 请求成功但什么也没抓到 | `curl -x` 遵循 `no_proxy`（通常包含 `127.0.0.1`），导致发往本地上游的请求绕过代理。检查 `no_proxy` 和 `http_proxy`。 |
| `sniper-cli: command not found` | 该二进制位于应用包内，Sniper 不会擅自修改 shell 配置文件。见 [CLI 指南](../guides/cli.md#getting-it-on-path)。 |
| Codex 未使用该技能 | 检查 `~/.codex/skills/sniper-operator/SKILL.md` 是否存在，并确认 `CODEX_HOME` 没有指向其他目录。 |

<a id="where-codex-and-claude-code-differ"></a>
## Codex 与 Claude Code 的差异

两份技能模板仅在安装示例上不同：前者用 `--codex`，后者用 `--claude`。Codex 默认装入 `~/.codex/skills`（或 `$CODEX_HOME/skills`），Claude Code 默认装入 `~/.claude/skills`（或 `$CLAUDE_HOME/skills`）；分别可用 `--codex-dir` 和 `--claude-dir` 覆盖。`--all` 会同时安装两者，但仍分别写入各自目录。CLI 本身、预演规则、响应信封与退出码对两个代理完全一致。

## 限制

- 大多数命令需要运行中的 `sniper-desktop` 或无界面 `sniper`。`skills install`、`manifest`、`schema` 和 `examples` 例外。
- Sniper 会锁定其数据目录，在同一 `SNIPER_DATA_DIR` 上启动第二个实例会失败。请为代理驱动的实例分配独立的数据目录。
- 本页所列路径为 macOS 路径。Windows 同样提供这三个可执行文件，见 [packaging/windows/README.md](../../../packaging/windows/README.md)。
- 本地 API 对本机客户端不做认证，因此 UI 默认监听回环地址。绑定非回环 `SNIPER_UI_ADDR` 时会对其他主机启用认证（见 [架构设计](../architecture.md)）。请让代理连接回环地址实例。
