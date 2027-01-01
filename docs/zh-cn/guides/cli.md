# 使用 sniper-cli

[English](../../guides/cli.md) · [한국어](../../ko/guides/cli.md) · [日本語](../../ja/guides/cli.md) · **简体中文** · [Español](../../es/guides/cli.md)

`sniper-cli` 通过本地 HTTP API 驱动运行中的 Sniper 并输出 JSON。脚本以及 Claude Code、Codex 等编程 Agent 都可以用它访问与桌面应用相同的捕获流量。

<a id="getting-it-on-path"></a>
## 加入 PATH

macOS 应用包和 Windows 安装包均自带 `sniper-cli`，通过 Homebrew 安装时会自动加入 `PATH`。否则可使用首次启动弹窗或 **Settings ▸ Runtime ▸ Command line** 中的 **Add to PATH**；macOS 上也可用 `SNIPER_INSTALL_CLI_PATH=1 open -a Sniper` 启动。在 macOS 上请先把 `Sniper.app` 移到 Applications 目录再注册，注册会在你的 zsh 配置文件以及已存在的 `~/.bash_profile` 或 `~/.bashrc` 中写入一条记录。在 Windows 上它会将应用目录添加到用户 PATH；移动便携版目录前，请先阅读 [Windows PATH 归属说明](../../../packaging/windows/README.md#cli-and-headless-mode)。完成后重开一个终端。

## 常用命令

```bash
sniper-cli session list
sniper-cli --output compact capture http list --limit 10
sniper-cli --output compact capture http search --value access_token
sniper-cli --output compact capture http get --id <id> --source src/api/orders.ts
sniper-cli capture browser open --yes
sniper-cli capture http import traffic.har --dry-run
sniper-cli capture http import openapi.yaml --base https://example.com/api --dry-run
sniper-cli capture http export 128 131 --out orders.har
sniper-cli capture http replay --id <id> --dry-run
sniper-cli capture http replay --id <id> --yes
sniper-cli scope set-scope --pattern '*.example.com' --yes
sniper-cli scope set-scope --block-out-of-scope true --yes
sniper-cli fuzzer set-template --request-file request.txt --yes
sniper-cli fuzzer set-payloads --file payloads.txt --yes
sniper-cli fuzzer run --yes
sniper-cli findings list --limit 20
sniper-cli findings get --id <finding-uuid>
sniper-cli findings count
sniper-cli findings report <finding-uuid> <finding-uuid>
sniper-cli findings add --record <id or number> --title 'Any order can be read' --severity high --detail 'No owner check.' --yes
sniper-cli findings retest --id <finding-uuid> --yes
sniper-cli findings edit --id <finding-uuid> --severity low --note 'Only staff can reach this page.' --yes
sniper-cli findings hide --id <finding-uuid> --yes
sniper-cli event-log list --limit 20
sniper-cli --output compact tcp list --contains PING
```

`capture http replay` 只在 Replay 标签页中打开请求，不发送任何内容；发送请使用 `replay send`。在 Fuzzer 模板中，要由 payload 替换的内容前后各写一个 `§`。

TCP 与 UDP 中继位于 `sniper-cli tcp` 子命令下，详见 [TCP 与 UDP 中继指南](../../guides/tcp-relay.md)。

## 阻止 Scope 外的请求

`scope set-scope --block-out-of-scope true` 对应 Scope 页面的 **Block out-of-scope requests** 开关。它默认关闭，按会话保存；未设置 Scope 时不阻止任何请求。

开启后，该会话不会连接 Scope 外的任何主机，无论请求来自使用代理的浏览器、Replay、Fuzzer、扫描、Recon，还是 TCP 或 UDP 中继。**Out of scope** 下列出的主机同样会被阻止。Scope 按主机匹配，因此带路径的规则覆盖整个主机。

- 被阻止的请求返回 403 和原因。每个主机的第一条列入 HTTP。
- 被阻止的隧道没有可列出的请求，记入 Logger。
- 判断依据是请求发往的服务器。在 Intercept、Replay 或 Replace 规则中修改 `Host` 不会改变目的地；只有改成 **Out of scope** 中的主机时，请求才会被拒绝。
- 开启开关时已经建立的连接不会断开。
- OAST 服务器、Recon 使用的公共存档和模板下载不是测试目标，不受这个开关影响。

## 为每个会话分配独立代理端口

默认代理监听器只向当前活动会话写入记录。要同时向多个会话抓包（例如按 Agent 或按账号隔离），可以为每个会话开启独立端口。

```bash
sniper-cli session create --name 'agent-a' --no-activate --yes
sniper-cli session port open --id <session-uuid> --yes
curl -x http://127.0.0.1:18081 https://example.com/
sniper-cli capture browser open --session-id <session-uuid> --agent --yes
sniper-cli --output compact capture http list --session-id <session-uuid> --limit 10
sniper-cli session port list
sniper-cli session port close --id <session-uuid> --yes
```

- `--no-activate` 创建会话但不切走主代理监听器的记录目标。
- `session port open` 打印 `proxy_addr`。无论当前活动会话是谁，发往该地址的所有流量都会记入该会话。
- 会话在删除前一直保留其端口号，不会分配给其他会话。端口号从 18081 起分配，且仅监听在 `127.0.0.1`。
- Sniper 重启后所有会话端口默认关闭。重新开启会拿到原端口号。同一时间最多开启 16 个端口。
- 活动会话直接使用主代理监听器，不会另开端口。已有开启端口的会话不能被切换为活动会话或删除，需先关闭端口。否则 `session switch` 和 `session delete` 会返回 409，并说明这一原因。
- `capture browser open --session-id` 会为该会话打开浏览器：自动走其专属端口（若未开则先开启），并使用不与其他会话共享的独立浏览器配置文件。Aside 不支持该方式，因为它的命令无法指定单个窗口。
- `session port list` 会标明每个会话当前是否仍有 Sniper 启动的浏览器在向它发流量（`browser`），即接入该会话接收端口（活动会话为主代理端口，其余为会话独立端口）的浏览器。UI 的会话列表会在端口号前显示一个地球图标。手动配置代理的浏览器不在此列。
- `session port list` 还会列出每个会话已开启的 TCP 与 UDP 中继监听器（`tcp`）：本地端口、目标地址及是否正在运行。会话仅在处于接收状态时运行其监听器。`tcp listeners add --session-id <session-uuid>` 在会话端口关闭时会自动开启该端口，关闭端口则会停止该会话的监听器。
- 在每条命令中用 `--session-id <session-uuid>` 指定目标会话。
- 会话中有任务运行时依然允许写入。无论会话是否处于活动状态，正在执行 Replay 时都不会再让同一会话中的备注修改、工作区保存或另一条 Replay 返回 409。
- `session switch` 只切换主代理监听器，不做其他改动。它会等待原活动会话的任务结束（传入 `--force` 则中止），而切入会话中由 API 启动的任务继续运行。
- UI 可以直接查看任意会话而不切换活动会话。菜单中的 **Record :8080 here** 对应 `session switch`，**Open a port** 对应 `session port open`。
- 会话记录创建者。CLI 会标记调用它的 Agent（Claude Code、Codex 或 `SNIPER_ACTOR`），UI 会话列表在会话名前显示对应标识：Claude 和 Codex 显示图标，其余显示名称；非 Agent 创建的会话不显示标识。
- 会话列表支持将各会话归入分组：可通过会话菜单（**Move to …**、**New group…**）、列表上方的 **New group**，或把会话拖到分组上操作。分组旁的 `+` 在该分组内新建会话。未分组的会话列在 **Default** 下，这是列表对“无分组”的称呼；在 CLI 中，使用这个名称同样表示无分组。对 CLI 而言，分组仅由带有该名称的会话构成，最后一个会话移出后分组即消失；UI 列表则会保留在其中创建或拖动过的空分组。
- 会话与分组的排列顺序、置顶状态、列表排序、行名称下方展示字段以及列表宽度均为 UI 私有配置，CLI 不读取这些信息。

```bash
sniper-cli session create --name 'agent-a' --no-activate --group 'example.com' --yes
sniper-cli session group set --id <session-uuid> --name 'example.com' --yes
sniper-cli session group clear --id <session-uuid> --yes
sniper-cli session group rename --from 'example.com' --to 'example.com prod' --yes
sniper-cli --output compact session group list
```

- `session group list` 输出每个会话的 `group` 和 `created_by`。`session list` 保持原有字段不变。
- `session group rename` 在一次写入中迁移该分组下的所有会话。若目标名称已存在，则并入已有分组。

## Replace 规则与脚本

```bash
sniper-cli --output compact capture auto-replace list --summary
sniper-cli capture auto-replace test --script sign.js --id 128
sniper-cli capture auto-replace add-script sign.js --host api.example.com --used-in proxy,replay --yes
sniper-cli capture auto-replace test --rule sign --id 128 --place replay
sniper-cli capture auto-replace set --file rules.json --dry-run
```

`list` 完整输出规则，格式与 `set` 接受的相同：`set` 会替换整个列表。`list --summary` 为每条规则输出一条简短记录，包括名称、用在哪里、是否启用，以及脚本的第一行。

`add-script` 把一个 JavaScript 文件作为规则加到列表末尾，不改动其他规则。规则名称取自 `--name`，未传入时取自文件名。如果已有同名脚本，则更新它的代码：没有传入的选项保持原样，并且除非传入 `--off`，脚本会启用。新脚本用于代理、Replay 和 Fuzzer；除非 `--used-in` 指定，否则不用于各项检查。用 `-` 代替文件名时，从 stdin 读取代码。

`test` 对一条已捕获的请求及其响应运行一条规则，并显示两者修改前后的内容。它不发送也不保存任何内容。规则可以是已保存的规则（`--rule`）、脚本（`--script`）或 JSON 格式的规则（`--file`）。

错误会指出脚本中的行。在捕获记录中，`notes` 说明哪条规则修改了它、哪个脚本失败及其原因，以及哪个脚本因响应边到达边转发而没有运行。脚本能做什么，见[使用 Sniper 调试 HTTP](http-debugging.md)。

<a id="reads-writes-and-the-manifest"></a>
## 读写规则与 manifest

在 `sniper-cli manifest` 中标为 `side_effect: "write"` 的操作必须带 `--dry-run` 预览或 `--yes` 执行。子命令直接输出 API 的原始 JSON。`call` 可按名称调用 manifest 中的任意操作，并将结果包装在统一信封结构中，实际结果位于 `data` 字段。`--output compact` 输出单行紧凑 JSON。

```bash
sniper-cli manifest
sniper-cli schema input replay.send
sniper-cli examples capture.http.list
sniper-cli --output compact call capture.http.list --input '{"limit":20,"page":true}'
sniper-cli --output compact call replay.send --input '{"tab_id":"<tab-id>"}' --dry-run
sniper-cli --output compact call replay.send --input '{"tab_id":"<tab-id>"}' --yes
printf "%s" "$OAST_TOKEN" | sniper-cli capture oast configure --provider custom --url https://oast.example --token-stdin --yes
```

`replay list` 输出整个 Replay 工作区，包括每个标签页的请求和响应。`replay list --summary` 则为每个标签页只输出一条简短记录：ID、标签名、分组、由谁打开、方法、URL、最近一次的状态码和发送次数。

窗口和其他命令也会保存工作区及其 Replay 标签页。遇到这种情况时，`replay send` 和 `fuzzer run` 会重试；只有它们自己的标签页或草稿被改动时，才会以 `WORKSPACE_CONFLICT` 失败，此时没有发送任何内容。如果请求或攻击已经发出，但工作区无法保存，错误码为 `PARTIAL_APPLY`，响应位于 `error.details.record`（使用 `--async` 时为 `error.details.attack`）。不要因此再次发送。

## Findings 与事件日志

除 `findings add`、`retest`、`check-inputs`、`guess-parameters`、`edit`、`hide` 和 `unhide` 外，`findings` 和 `event-log` 命令只读取数据，不需要 `--yes`。默认读取当前活动会话，传入 `--session-id <uuid>` 可在不切换的前提下读取其他会话；`call` 会在 `meta.session_id` 中返回实际使用的会话 ID。列表默认返回最新的 100 条，`--limit` 必须为正整数，不支持分页。`findings get` 原样返回已捕获的证据且不脱敏，交给 Agent 或保存前请先审阅。

`findings report` 以 Markdown 输出发现项，内容与 [Findings](http-debugging.md#findings-in-the-history) 中的 **Copy report** 相同。从名称看用于登录的值会替换为 `[hidden]`；文件、机密或错误的正文会略去。

`findings add` 为一条已捕获的请求写入你自己的发现项，与请求菜单中的 **Add finding…** 相同。`--control` 指定一条不应出现该问题的已捕获请求，每个 `--shows` 指定响应中能区分两者的一处内容：

```bash
sniper-cli findings add --record 14 --title 'Any order can be read' --severity high \
  --detail 'Another account gets the order.' --control 12 \
  --shows '{"status":200}' --shows '{"text":"\"owner\":\"bob\""}' --yes
```

`text` 是正文中的一段文本，`{"header":{"name":"Location","value":"…"}}` 是响应头中的一段文本。该命令不发送任何请求。如果请求是由序列在其他请求之后发送的，请不要传 `--control`：发现项会包含它之前的步骤，`findings retest` 会重新运行该序列。Findings 把它列在 **You** 下；如果由 Agent 驱动 `sniper-cli`，则列在 **Agent** 下。

`findings retest` 再次发送发现项中的请求，并输出结果：`result` 为 `still_there`、`not_reproduced`、`gone`、`control_same` 或 `signed_out`，`says` 用文字说明同一结果。`sent` 是实际发出的全部请求数，`--dry-run` 说明最多会发送多少个。它适用于带有[对照请求](../../integrations/agent-panel.md#checking-a-finding)的发现项，也适用于带有[步骤](http-debugging.md#a-finding-that-needs-several-requests)的发现项，后者的结果不会是 `gone`。如果请求或它之前的某个步骤可能修改数据（如 POST），需要传入 `--once`，并且每个请求只发送一次。

请求菜单中的各项检查也有对应的命令。以下链接说明每项检查发送什么，以及结果的含义。如果返回内容中有 `says`，它就是文字形式的结果；`finding` 是检查写入的发现项：

- [`findings check-inputs`](http-debugging.md#checking-the-values-of-a-request)：如果请求可能修改数据（如 POST），需要传入 `--can-change`。`values` 中每一项都有 `came`：`reacts`、`nothing` 或 `unclear`。`tries` 和 `addresses` 说明还会发送什么、请求中的密码会带来什么风险，以及哪些内容不会尝试。
- [`findings guess-parameters`](http-debugging.md#guessing-parameters)：`values` 列出有效果的名称，其中 `came` 为 `changes`、`comes_back` 或 `unclear`。`from_the_cache` 是缓存把请求头的值返回给其他人的那条记录。
- [`access check`](http-debugging.md#checking-who-else-gets-the-same) 和 [`access around`](http-debugging.md#trying-ways-around-a-403)：`--dry-run` 给出将发送的请求数。
- [`access other-site`](http-debugging.md#trying-a-request-as-another-site) 和 [`access token`](http-debugging.md#checking-the-token-of-a-request)：`came` 为 `found`、`not_found` 或 `unclear`，`shown_by` 是能证明问题的请求。对于写请求，`asks` 是 OPTIONS 的发送次数，`--ask-only` 则不发送写请求本身。
- [`access change --as-another-site`](http-debugging.md#as-another-site) 没有 `says`，也不写入发现项。`--dry-run` 返回的 `goes` 说明写请求将如何发送、哪些内容不会发送，`went` 说明它实际如何发送。`verdict` 为 `sent`，`why` 和 `changes` 说明结果。

`findings edit` 修改发现项的 `--severity` 和 `--note`；如果发现项是由人或 Agent 添加的，还可以修改 `--title`。没有传入的内容保持不变，传入空的备注会删除备注。`findings get` 在 `original` 中给出修改前的内容。

`findings hide` 把发现项从列表和计数中去掉，重新扫描也不会让它再次出现。`findings list --hidden` 列出已隐藏的发现项，`findings unhide` 恢复其中一条。

## Agent 技能

```bash
sniper-cli skills install --all --dry-run
sniper-cli skills install --all --yes
```

该命令为 Claude Code 和 Codex 安装 `sniper-operator` 技能。`sniper-cli skills status --all` 可检查已安装副本是否与当前版本匹配。桌面应用每次启动都会覆盖默认目录（`~/.claude/skills` 与 `~/.codex/skills`，若设置了 `$CLAUDE_HOME` 或 `$CODEX_HOME` 则为其下的 `skills` 目录）中的文件，因此直接编辑这些副本不会被保留。使用 `--claude-dir` 或 `--codex-dir` 安装的副本不会被覆盖。OpenCode 直接读取 Claude Code 技能，见 [Claude Code 指南](../integrations/claude-code.md#opencode)。

## CLI 契约

- [Recon 端点发现](../../integrations/recon.md)：查看、启动和停止发现任务，需明确确认目标与外部服务。
- [Nuclei 模板](../../integrations/nuclei-templates.md)：模板库、被动模板、手动与自动扫描。
- [Service Map](../../integrations/service-map.md)：由已捕获的各个源（origin）被动生成的地图，以及 `scope service-map` 的返回内容。
- [被动扫描器配置](../../integrations/passive-scanner.md)：开关内置检测项以及管理自定义规则。
- [已保存配置编辑](../../integrations/saved-configuration-edits.md)：修改已保存的拦截规则或 Replay 标签页名称。
- [已保存 Replay 标签页](../../integrations/saved-replay-tabs.md)：关闭、复制与置顶已保存的 HTTP Replay 标签页。
- [Saved data v1](../../integrations/saved-data-v1.md)：需显式启用的 `saved.v1.*` 操作及持久化变更回执。
- [HTTP 历史保留策略](../../integrations/http-history-retention.md)：自动清理，默认关闭；开启后会永久删除最旧的未保护记录。
- [Socket 对端地址捕获](../../integrations/observed-socket-peer.md)：默认关闭；开启后记录后续响应的 socket 对端地址，可能是代理或 CDN。
