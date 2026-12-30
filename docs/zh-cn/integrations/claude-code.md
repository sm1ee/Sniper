# 在 Claude Code 中使用 Sniper

[English](../../integrations/claude-code.md) · [한국어](../../ko/integrations/claude-code.md) · [日本語](../../ja/integrations/claude-code.md) · **简体中文** · [Español](../../es/integrations/claude-code.md)

Claude Code 通过 [`sniper-cli`](../guides/cli.md) 而不是桌面 UI 驱动 Sniper。随附的技能会告知它有哪些命令、写操作必须在 `--yes` 之前先执行 `--dry-run`，以及捕获记录包含真实凭据。

要在 Sniper 内直接向 Claude Code 提问，请使用 [Agent 面板](../../integrations/agent-panel.md)，它不需要安装技能。

## 安装技能

```bash
sniper-cli skills install --claude --dry-run
sniper-cli skills install --claude --yes
```

`--dry-run` 只打印计划；`--yes` 写入技能文件并输出路径。技能默认安装到 `$CLAUDE_HOME/skills`，未设置 `CLAUDE_HOME` 时为 `~/.claude/skills`。`--claude-dir` 可指定其他目录，例如项目内的 `.claude/skills`。

安装的文件是 [`packaging/skills/claude/sniper-operator/SKILL.md`](../../../packaging/skills/claude/sniper-operator/SKILL.md) 的副本。桌面应用每次启动都会覆盖默认目录中的副本，使其随 Sniper 更新，但本地修改会丢失。通过 `--claude-dir` 安装的副本不会被自动更新，升级 Sniper 后需手动重装。`skills install` 不依赖运行中的 Sniper，也不会修改 `PATH`（见 [CLI 指南](../guides/cli.md#getting-it-on-path)）。

### OpenCode

OpenCode 读取同一份技能文件，因此上述安装同样适用。按 [OpenCode 文档](https://opencode.ai/docs/skills/)，它会在 `~/.claude/skills`、`~/.config/opencode/skills` 和 `~/.agents/skills`，以及项目内的 `.claude/skills`、`.opencode/skills` 和 `.agents/skills` 中查找 `<name>/SKILL.md`。如果想单独安装给 OpenCode 而不改动 `~/.claude`：

```bash
sniper-cli skills install --claude --claude-dir ~/.config/opencode/skills --yes
```

同时装进两个目录会出现两个同名技能，OpenCode 可能会提示重复。

## 确认 Claude Code 已加载

```bash
ls ~/.claude/skills/sniper-operator/SKILL.md
claude -p "Answer in one line. Is a skill named sniper-operator available to you?" < /dev/null
```

如果安装前已经打开了 Claude Code 会话，请先重启该会话。

## 将 CLI 指向目标实例

不传 `--api` 时，`sniper-cli` 从数据目录读取 `runtime-state.json`：优先 `$SNIPER_DATA_DIR`，默认是桌面应用的 `~/.sniper`。要连接临时实例，给 CLI 传入同一个数据目录：

```bash
# 从源码检出目录启动一个占用 /tmp/sniper-test 的实例
SNIPER_DATA_DIR=/tmp/sniper-test \
SNIPER_UI_ADDR=127.0.0.1:18903 \
SNIPER_PROXY_ADDR=127.0.0.1:18904 \
  cargo run --bin sniper &

# 将 CLI 指向同一个目录
SNIPER_DATA_DIR=/tmp/sniper-test sniper-cli --output compact session list
```

若该目录没有运行中的实例，CLI 会以退出码 `6` 退出并报错 `could not discover`。已安装的版本也带有无界面服务端：macOS 上为 `sniper-server`，位于应用包内，通过 Homebrew 安装时也在 `PATH` 中；Windows 和 Linux 上为 `sniper`。

传入 `--api http://127.0.0.1:PORT`（或设置同值的 `SNIPER_API_ADDR`）会跳过目录发现并直接探测该地址。只需把端口告诉 Claude Code 一次，它就会在后续调用中带上 `--api`。

## 常用提问方式

**“代理都抓到了什么？”** `capture http list` 只返回元数据，是低开销浏览会话的方式：

```bash
sniper-cli --output compact capture http list --limit 2
```

**“把 Scope 限定在目标站点，过滤掉噪声。”**

```bash
sniper-cli scope set-scope --pattern '*.example.com' --dry-run
sniper-cli --output compact scope set-scope --pattern '*.example.com' --yes
```

Scope 只过滤视图与拦截，不会停止抓包。规则会自动归一化：`127.0.0.1:18913` 会保存为 `127.0.0.1`。要同时阻止发往其他主机的请求，请加上 `--block-out-of-scope true`。

**“把下一条请求拦下来，我先看一眼再放行。”**

```bash
sniper-cli --output compact capture intercept on --yes
sniper-cli --output compact capture intercept list
sniper-cli --output compact capture intercept forward --id <uuid> --yes
```

`intercept_scope_only` 默认为 `true`，因此 Scope 外的请求会直接放行且不报错。请先设好目标 Scope。放行请求后，它的响应接着也会被拦下。可以用 `capture response-intercept list` 和 `capture response-intercept forward --id <uuid> --yes` 放行响应，也可以关闭拦截：`capture intercept off --yes` 会把队列中仍滞留的内容全部放行，行为与 UI 开关一致。

**“把那条 404 请求重发一遍，看看结果是否一致。”**

```bash
sniper-cli --output compact replay open --transaction-id <uuid> --yes
sniper-cli --output compact replay send --tab-id <tab-id> --yes
```

`replay open` 返回包含 `request_text` 以及独立 `target_host`/`target_port` 字段的标签页。目标字段仅控制连接地址，与请求文本中的 `Host:` 头相互独立。`replay send` 返回完整的事务记录，并附带 `"notes": ["Sent from Replay."]`。

`findings list`、`findings get --id <uuid>`、`findings count` 和 `event-log list` 只读取数据，无需 `--yes`。列表默认返回最新 100 条，传入 `--session-id` 可在不切换活动会话的情况下读取其他会话。`findings retest`、`findings check-inputs` 和 `findings guess-parameters` 会发送请求，需要 `--yes`。详见 [CLI 契约](../guides/cli.md#reads-writes-and-the-manifest)。

## 需要你批准的操作

所有写操作必须带 `--dry-run` 预览或 `--yes` 执行。技能会要求 Claude Code 先核对预演结果。以下几类操作需要额外谨慎：

- **HTTP 历史保留策略**（`capture http retention set`）默认关闭。按最新保留（keep-newest）模式会永久删除超出软上限的最旧未保护记录，必须明确批准。策略已保存不代表清理已经完成，响应丢失也不代表没有生效，切勿自动重试。见 [保留策略契约](../../integrations/http-history-retention.md)。
- **被动扫描器变更**（`scanner config set-enabled`、`scanner builtin set-enabled`、`scanner custom create`、`update`、`delete`）不会发出网络流量。写冲突不会自动重试，重试前先重读配置。见 [被动扫描器 CLI 契约](../../integrations/passive-scanner.md)。
- **Recon 端点发现**（`recon start`）会爬取已授权目标或查询外部历史服务。先用 `--dry-run` 预览，确认准确的目标、数据源和正数配额后再以 `--yes` 启动。每条 Recon 命令都需要显式指定会话 UUID。查询外部历史与发起新的 urlscan 扫描各自需要单独的信息披露确认。CLI 超时不会取消任务，Stop 也无法撤销已被远端接收的扫描。操作前请先阅读 [Recon CLI 契约](../../integrations/recon.md#cli-and-operator-skill)。
- **Nuclei 模板**：`templates library download` 会连接 GitHub，执行前应先询问。`templates passive set-enabled` 不发送流量。`templates scan start` 会向 Scope 内的目标发送所选模板的请求；应先运行 `templates scan preview`，经确认后用 `--yes` 启动，再用 `templates scan get` 跟进结果。见 [模板契约](../../integrations/nuclei-templates.md)。
- **Socket 对端地址捕获**（`capture http upstream-peer set`）默认关闭。关闭后，已记录的对端信息仍保留在会话文件、导出结果与完整 JSON 记录中。对端可能是代理、CDN 或共享端点，并不能说明源站归属。操作前请先阅读 [捕获、隐私与恢复契约](../../integrations/observed-socket-peer.md)。

## Agent 能看到什么

`capture http list` 不返回请求头或正文；`capture http get`、`replay open` 和 `replay send` 会原样返回两者。捕获流量里的 Cookie、`Authorization` 请求头和令牌都会进入模型上下文，以及你的 Claude Code 环境保留的任何对话记录或日志。`findings get` 返回的已存证据也可能含同样内容，发现项元数据与事件日志同样可能带敏感信息。`recon list` 包含 URL、原始 URL 写法与证据位置，即使没有捕获正文，也可能暴露路径或查询参数值。Sniper 不做任何脱敏；技能只要求 Agent 概括内容，不要直接粘贴。哪些记录允许 Agent 打开，由你决定。

Agent 看不到桌面窗口；除非传入 `--session-id`，也看不到其他会话的流量。它能看到当前会话的 Replay 工作区：`replay list` 会返回所有标签页的请求文本与发送历史。唯一被掩码返回的只有已配置的 OAST token（显示为 `********`）。

## 故障排查

以下情况都会返回 `API_UNAVAILABLE` 并以退出码 `6` 退出：

- `failed to probe Sniper API at ...`：`--api` 指定的地址上没有运行 Sniper。
- `could not discover Sniper API address`：未传 `--api`，且数据目录当前没有运行实例。
- `Sniper API probe returned 404 Not Found`：`--api` 指向的地址响应了 HTTP，但不是 Sniper。

如果 `sniper-cli` 不在 `PATH` 中，命令会返回退出码 `127`；技能会要求 Agent 如实说明，而不是改去操作 UI。如果 Claude Code 回答 Sniper 相关问题时完全没有调用 `sniper-cli`，说明技能未加载：重新执行安装，再用上面的 `claude -p` 命令验证。

当 `session create`、`rename`、`switch` 或 `delete` 遇到 HTTP 错误时，会返回 `HTTP_STATUS_ERROR` 且 `outcome: "unknown"`。状态码无法说明变更是否已经生效，再次写入前请先用 `session list` 确认。

## 限制

本页所列路径为 macOS 路径。无界面 `sniper` 与 `sniper-desktop` 提供相同的 API。本地 API 按设计绑定在回环地址且不设认证（见 [架构设计](../architecture.md)）。非回环监听的无界面实例会启用一次性引导令牌，但请始终让 Agent 连接回环地址上的实例。
