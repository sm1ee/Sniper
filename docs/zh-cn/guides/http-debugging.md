# 使用 Sniper 调试 HTTP

<!-- {% raw %} so that Pages shows two braces as they are -->

[English](../../guides/http-debugging.md) · [한국어](../../ko/guides/http-debugging.md) · [日本語](../../ja/guides/http-debugging.md) · **简体中文** · [Español](../../es/guides/http-debugging.md)

Sniper 是一个拦截代理。本指南说明如何查看客户端经由它发出的请求、收到的响应，以及修改请求后的结果。桌面 UI 与 `sniper-cli` 驱动的是同一个运行中进程。

安装方法见 [README.zh-CN.md](../../readme/README.zh-CN.md)，设计细节见 [architecture.md](../architecture.md)。

## 启动 Sniper

`sniper-desktop` 是带窗口的桌面应用，代理在进程内运行；`sniper` 是无窗口的同一服务端。两者默认在 `127.0.0.1:8080` 接收代理流量。`sniper` 在 `127.0.0.1:23001` 提供 UI 和本地 API；`sniper-desktop` 每次启动默认选取空闲端口（除非设置了 `SNIPER_UI_ADDR`），可在 **Settings ▸ Runtime** 的 **UI listener** 处查看。

Sniper 会锁定其数据目录，若在同一目录启动第二个实例，进程会退出并报错 `another Sniper runtime is already using data dir ...`。请使用独立的数据目录和端口启动临时实例来演练以下步骤，不要动你正在使用的会话。下面的临时实例 UI 位于 `http://127.0.0.1:18901`。

以下命令使用 release 构建：请先在源码检出目录中运行 `cargo build --release --bins`。使用已安装的版本时，把 `./target/release/sniper-cli` 换成 `sniper-cli`；`./target/release/sniper` 在 macOS 上换成 `sniper-server`，在其他系统上换成 `sniper`。

```bash
SNIPER_DATA_DIR=/tmp/sniper-doc-http \
SNIPER_UI_ADDR=127.0.0.1:18901 \
SNIPER_PROXY_ADDR=127.0.0.1:18902 \
  ./target/release/sniper &

until curl -s -o /dev/null -m 1 http://127.0.0.1:18901/api/runtime; do sleep 0.2; done
```

把测试流量发往本地临时服务端，不要发往他人站点：

```bash
cat > /tmp/sniper-doc-http-upstream.py <<'PY'
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json

class Upstream(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def respond(self):
        self.rfile.read(int(self.headers.get("content-length") or 0))
        body = json.dumps({"method": self.command, "path": self.path}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = respond

    def log_message(self, *args):
        pass

ThreadingHTTPServer(("127.0.0.1", 18911), Upstream).serve_forever()
PY
python3 /tmp/sniper-doc-http-upstream.py &
```

## 从另一台机器打开 UI

只要 UI 监听地址不是回环地址（例如 `192.168.1.10`，或监听所有网卡的 `0.0.0.0`），认证就会自动开启：

```bash
SNIPER_DATA_DIR=/tmp/sniper-headless \
SNIPER_UI_ADDR=192.168.1.10:23001 \
  cargo run --bin sniper
```

其他主机上的客户端需要使用 Sniper 启动时打印的一次性引导令牌（bootstrap token）来打开 URL。UI 使用明文 HTTP，跨不可信网络访问时请套用 SSH 隧道或带认证的 TLS 反向代理。

## 将客户端指向 Sniper

在 macOS 或 Windows 的系统网络设置中，或通过浏览器代理扩展，将浏览器的 HTTP 代理设为 `127.0.0.1:8080`。使用 curl 时加上 `-x`：

```bash
unset http_proxy HTTP_PROXY https_proxy HTTPS_PROXY all_proxy ALL_PROXY no_proxy NO_PROXY

curl -s -x http://127.0.0.1:18902 'http://127.0.0.1:18911/api/orders?status=open'
curl -s -x http://127.0.0.1:18902 -X POST http://127.0.0.1:18911/api/orders \
  -H 'content-type: application/json' -d '{"sku":"A-1"}'
```

这一行 `unset` 很关键：如果 `no_proxy` 包含回环地址，curl 会忽略 `-x`，Sniper 将什么也抓不到。

当代理监听在非回环地址时，来自另一台机器的客户端不能访问 Sniper 自身监听的任何端口，包括 UI、代理和已配好代理的浏览器的 DevTools 端口，使用本机的哪个地址都一样。落在这些端口上的主机名同样会被拒绝，例如代理在 8080 时，该客户端访问 `http://example.com:8080` 会失败。若需访问这类站点，请把代理换到其他端口。

<a id="or-open-a-browser-that-is-already-wired"></a>
### 或直接打开已配好代理的浏览器

Sniper 也可以直接启动一个配好代理和证书的浏览器：点击顶栏或空历史记录中的 **Open browser**。旁边的下拉箭头列出已安装的浏览器、标出当前默认项，并提供 **Make default**；**More browsers…** 显示其余浏览器及其安装链接。另有两项复选框仅对本次启动生效：**Let an agent drive it**（`--agent`）和 **Throwaway profile**（`--fresh`，浏览器退出时删除）。

从 CLI 启动：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser open --browser chrome --agent --yes
```

`capture browser list` 列出当前平台上 Sniper 认识的所有浏览器，无论是否已安装。`"default": true` 表示未指定浏览器时会打开的那一个，`"preferred": true` 表示用户保存的偏好；为 false 时字段省略。未安装的浏览器会返回 `"installed": false` 和指向厂商下载页的 `install_url`（对应菜单中的 **Install** 链接）。若缺少依赖项（例如 ego 的命令行工具或 Agent 技能），会附带说明位置的 `hint`。Sniper 绝不会代为安装浏览器或技能。

`capture browser prefer --browser <name|auto> --yes` 按用户保存默认浏览器，`auto`（菜单中的 **Use auto**）用于清除偏好。`--browser` 支持 `chrome`、`edge`、`brave`、`chromium`、`ego`、`aside` 或 `browseros-neo`。未保存偏好时，Sniper 按 ego、Aside、BrowserOS neo、Chrome、Edge、Brave、Chromium 的顺序打开第一个已安装的浏览器。如果保存的浏览器已被卸载，则回退到该顺序，并在 `warnings` 中提示。

为非活动会话打开的浏览器使用自己的配置文件，因此启动时处于未登录状态。开启 **Open browser** 菜单中的 **Share sign-ins**（`capture browser share-sign-ins --enabled true --yes`）后，它会带着所有同类 Sniper 浏览器的 Cookie 启动：在任意一个中登录一次，下一个打开的浏览器也会处于登录状态。多个浏览器有同一个 Cookie 时，使用最后更新的那个。在 Windows 上，以及没有 `sqlite3` 命令的 Linux 上，只使用最后保存 Cookie 的那个浏览器的 Cookie。与两个复选框不同，这个开关会被保存。复制在浏览器启动时进行，来源是磁盘上的 Cookie；Chromium 大约每 30 秒写入一次。之后的登录只留在该窗口中，本地存储不会被复制。默认关闭，因为以两个用户身份测试需要把浏览器分开。`capture browser open` 的结果给出窗口的颜色（`color`、`color_name`），`session port list` 给出每个会话的窗口颜色（`browser_color`、`browser_color_name`）。ego lite 0.6.5 及以后的版本不在窗口上显示颜色；驱动 ego 的 Agent 会改为在任务空间名称中写入会话名。

| 浏览器 | 平台 | Agent 驱动方式 |
|---|---|---|
| Chrome, Edge, Brave, Chromium | macOS, Windows, Linux | DevTools 协议（Playwright、chrome-devtools-mcp） |
| [ego](https://lite.ego.app/) | macOS | ego 自带的 CLI 与 Agent 技能 |
| [Aside](https://aside.com/) | macOS, Windows | Aside 的 CLI REPL |
| [BrowserOS neo](https://docs.browseros.com/neo/install) | macOS, Windows | 其内置 MCP 服务器 |

`capture browser open` 会启动进程，因此需要 `--yes`，或先用 `--dry-run` 预览请求。返回结果会给出连接该浏览器的方式：

```json
{"browser":"chrome","driver":"cdp","control":{"driver":"cdp","endpoint":"http://127.0.0.1:53469"},
 "fresh":false,"pid":39189,"profile_dir":"…/browser-profiles/chrome",
 "proxy":"127.0.0.1:18902","url":"about:blank"}
```

这样启动的浏览器具备以下特性：

- 代理配置与 Sniper 根 CA 仅作用于该浏览器进程，不改动操作系统或任何系统证书库。
- 回环地址也走代理，因此本地应用同样会出现在历史记录中。Chromium 默认直连 `localhost` 和 `127.0.0.1`。
- 使用独立配置文件，与日常浏览器隔离。`--fresh` 使用临时配置文件，浏览器退出时删除。在 macOS 上，仅关闭最后一个窗口并不会退出应用。
- 仅在传入 `--agent` 时开启 DevTools 端口。该端口允许本机任意进程控制已保存登录态的浏览器。对 BrowserOS neo 而言，`--agent` 开启的是它自己的服务端。ego 和 Aside 不开端口，其 `control` 始终返回。

#### 在多次启动间保留登录态

每种浏览器在 `<SNIPER_DATA_DIR>/browser-profiles/<browser>` 下维护一份配置文件。在 Sniper 打开的窗口里登录一次，只要数据目录不变且未传 `--fresh`，后续启动就会复用该登录态。只有开启 **Share sign-ins** 时，Sniper 才会从它的其他配置文件复制登录信息。如果站点反复要求登录，请比对两次启动时 `chrome://version` 中的配置文件路径。

做一次性干净测试时请用 `--fresh`，不会动到已保存的配置文件。若要清除登录态，请在 Sniper 打开的浏览器里清除站点数据；Sniper 本身没有重置按钮。排查反复要求登录的问题时，不要清除站点数据或 Aside 的密码库。

Aside 和 ego 各自有账号与首次启动引导流程：

- Sniper 不会跳过 Aside 的账号界面。Aside 支持无账号使用本地配置文件（见 [changelog](https://docs.aside.com/changelog/native) v1.0.728.1），但[其内置 AI 模型](https://docs.aside.com/help/ai)需要账号。如果重启后再次弹出引导，请检查版本：v1.0.922.1 已修复该问题。`aside` CLI 单独登录（`aside account status`），Sniper 不会碰它的凭据。
- 使用 Agent 工作流前先完成 ego 的首次启动引导，该过程会注册 `ego-browser` 命令（见 [quick start](https://lite.ego.app/document/en/docs/quick-start)）。Sniper 不会创建 ego Space。若 Agent 通过 ego 的[原生 API](https://github.com/citrolabs/ego-lite/blob/main/docs/native-bindings-api.md) 创建 Space，应使用数字 ID 寻址，因为名称可能重复。已完成的 Space 归用户所有，不要自动接管。

#### 驱动方式对照

浏览器类型决定 `driver`，返回结果中的 `control` 给出调用方式：

| | `chrome`, `edge`, `brave`, `chromium` | `ego` | `aside` | `browseros-neo` |
|---|---|---|---|---|
| `driver` | `cdp` | `ego-cli` | `aside-cli` | `browseros-mcp` |
| `control` | `{"driver":"cdp","endpoint":"http://127.0.0.1:<port>"}` | `{"driver":"ego-cli","server_name":"…","command":"ego-browser --ego-server-name=… nodejs -e '<script>'"}` | `{"driver":"aside-cli","command":"aside repl '<code>'"}` | `{"driver":"browseros-mcp","endpoint":"http://127.0.0.1:<port>/mcp"}`（配合 `--agent`） |
| Agent 操控能力 | 需自备 CDP 客户端 | 内置 | 内置，经由其 REPL | 内置，经由 MCP |
| 带 `@ref` 快照、交回用户接管、可见光标 | 否 | 是 | 无文档说明 | 无文档说明 |
| 平台 | macOS, Windows, Linux | macOS | macOS, Windows | macOS, Windows |
| 本机前提条件 | 无 | ego lite、其命令行工具及 Agent 技能 | Aside 及其 `aside` 命令 | BrowserOS neo |

未指定具体浏览器就调用打开命令的 Agent 应当读取返回结果里的 `driver` 和 `control`，不要默认假设存在 DevTools 端点。

使用 `cdp` 时，将任意 CDP 客户端连接到 `control.endpoint`，例如 Playwright 的 `connectOverCDP` 或带 `--browserUrl` 的 chrome-devtools-mcp。Sniper 不内置 CDP 客户端。

使用 `ego-cli` 时，配合 ego 自带的 Agent 技能，并在每条 `ego-browser` 命令里传入 `control` 给出的 server name：

```bash
ego-browser --ego-server-name=sniper-18902-3f2a9c1d nodejs -e '
const task = await taskSpace("check the menu");
const page = task.page("p1");
await page.goto("https://example.com/", { timeout: 40000 });
console.log(String(await page.snapshot()));
' 2>&1
```

- 漏掉 server name 会驱动你的日常 ego（用你的个人配置文件且不走代理），导致捕获不到任何流量。ego 的技能文档里没有提这个参数。
- `ego-browser nodejs` 中的 `console.log` 输出到 stderr，stdout 为空。读取输出时请加 `2>&1`；带 `2>/dev/null` 的就绪检查永远不会通过。
- 按人的操作方式点击：先抓快照，按 `@ref` 或 `loc=` 定位器选中元素，调用 `page.click`，再 `waitForURL` 或重新抓快照。直接 `page.goto` 会跳过站点点击脚本，发出的请求并不一致。

使用 `aside-cli` 时，应通过 `aside repl '<code>'` 按确定步骤驱动 Aside，不要调用它自带的助手（`aside "<task>"`、`aside exec`）。`aside` 命令会驱动当前正在运行的任意 Aside 实例，因此先退出其他 Aside，否则不会抓到流量。Sniper 会让 Aside 的共享守护进程（`127.0.0.1:21420`）直连，避免把账号和密码管理器流量混入历史记录。配置文件首次启动时 Aside 不会打开指定页面，再次打开即可显示。

使用 `browseros-mcp` 时，加上 `--agent` 启动，再用 MCP 客户端（Streamable HTTP）连接 `control.endpoint`。不传 `--agent` 时该服务端保持关闭。开启后，该浏览器还会监听所有网卡（默认端口 9010 和 9011）。它始终会在回环地址开启一个 DevTools 端口（默认 9110），Sniper 无法关闭。其页面对该服务端的调用不会进入历史记录。`--fresh` 配置文件可能会返回警告而非 `control`：一旦新版服务端升级过共享的 `~/.browserclaw` 数据库，内置旧版服务端就无法打开它。改用保留新版服务端的持久化配置文件即可。

#### 重复打开、限制与警告

- 在同一配置文件已有浏览器运行时再次打开，会在该实例中新建窗口（`"reused": true`）。
- 如果正在运行的浏览器当时绑定了另一个代理，或未开启你现在请求的 DevTools 端口，本次打开会被拒绝并说明原因。彻底退出浏览器后重新打开（需要端口时加上 `--agent`），或者用 `--agent --fresh` 另开一个独立实例。
- 不同浏览器可并行运行。同时最多打开 8 个 `--fresh` 浏览器。
- 代理监听在非回环地址时，禁止开启 DevTools 端口，因为此类代理可能把外部请求转发到本地端口。该检查仅在打开浏览器时执行，因此在将代理改绑到非回环地址前，请先退出所有开了 DevTools 端口的浏览器。
- 启动失败或立即退出的浏览器会在 `warnings`（UI 中以提示条显示）里附带末尾输出。持久化配置文件会在 `sniper-launch.log` 中保留完整输出。
- 新浏览器还会自行与厂商通信（检查更新和自身的登录状态），多数发生在新配置文件首次启动时。Sniper 启动浏览器时已关闭其中大部分，剩下的由 HTTP 列表隐藏；要查看，请在 **Filter** 下取消勾选 **Hide browser requests**。这类请求的请求头会表明它不是由页面发起的。明文 HTTP 下浏览器不带这些请求头，因此仍会显示少数几条。发往 Scope 所列主机的请求始终显示，Electron 应用的这类请求也一样。
- 如果只想看应用自己做了什么，不看 Sniper 尝试的请求，请在同一处取消勾选 **Show requests sent by checks**。列表就不再显示各项检查、Fuzzer 和 Active Scan 发送的请求。

## 将流量转发到上游代理

在 **Capture → Settings** 中打开 **Proxy chain**，填入上游代理地址（如 `http://127.0.0.1:8081` 或 `socks5h://127.0.0.1:1080`）以及可选的用户名和密码。之后捕获流量、Replay、Fuzzer 和 Sequence 都会经由该代理发出。如果上游代理失败，请求直接失败，Sniper 不会回退为直连。列在 **Connect directly to** 下的主机（Scope 匹配模式，例如 `*.example.com`）将跳过代理链。

该设置按会话保存，密码写入磁盘上的会话文件。`sniper-cli capture proxy` 读取当前配置，`sniper-cli capture proxy --stdin --yes` 从 JSON 覆盖配置，字段包括 `enabled`、`url`、`username`、`password` 和可选的 `bypass_hosts` 数组。

## 将主机连接到另一台服务器

要用站点的域名测试预发布服务器或 CDN 背后的源站，请在 **Capture → Settings** 的 **Connect elsewhere** 下添加该主机。先填主机，写法与 Scope 相同，例如 `app.example.com` 或 `*.example.com`；再填要连接的服务器，例如 `192.0.2.10` 或 `staging.example.com:8443`。不写端口时，沿用请求原来的端口。同一主机以第一个匹配的条目为准，条目中的服务器不会再到列表里查找。

这项设置对会话发出的所有流量生效，但只改变连接。`Host`、TLS 中的名称和证书校验仍以原主机为准。HTTP 中的记录也仍显示原主机，并带有 `Connected to 192.0.2.10:8443` 这样的备注；Replay 的 WebSocket 标签页和 Recon 任务同样如此。Scope 也按原主机判断。配置了代理链时，Sniper 请求它建立到新服务器的隧道，明文 HTTP 也不例外；**Connect directly to** 则按新服务器匹配。TCP 监听器的目标保持不变。

```bash
sniper-cli capture connect-elsewhere set --entry app.example.com=192.0.2.10 --yes
sniper-cli capture connect-elsewhere get
```

`set` 替换整个列表，`--entry` 可以重复传入，`--clear` 清空列表。

## 查看捕获到的请求

在 UI 中，**Capture** 标签下的 **HTTP** 子标签显示符合当前过滤条件的记录。记录时 **Capture** 开关为开启。其他状态显示在开关旁边：

- **Paused**：HTTP 捕获已暂停，流量仍照常通过。
- **Capture unconfirmed**：Sniper 未能确认一次显式切换 Capture 状态的结果，当前可能开启也可能关闭。悬停提示会显示上次确认的状态以及再次点击将发出的请求。Sniper 不会自动重试。

从 CLI 查看：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http list --limit 10
```

返回结果是 JSON 数组。前面发出的两条请求简述如下：

```
#2 POST   http://127.0.0.1:18911/api/orders -> 200 (3 ms)
#1 GET    http://127.0.0.1:18911/api/orders?status=open -> 200 (8 ms)
```

`capture http list` 还支持 `--host`、`--method`、`--status`、`--status-range`、`--mime`、`--since`、`--hide-browser-requests`、`--hide-sent-by-checks`、`--query`，以及返回分页信息的 `--page`。`--query` 只匹配请求元数据：方法、主机、路径、状态码和 MIME 类型。要在请求/响应头或正文中查找内容，请使用搜索命令：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http search --value A-1 --side request-body
```

命中结果按事务分组，每条附带 `side`、`offset` 和 `context`。仅当 `complete` 为 `true` 时，空结果才代表确实不存在该值；否则 `stopped_by` 会说明是触发了 `--max-matches` 还是 `--byte-budget` 上限。`unsearchable` 是正文无法读取的事务数，`partly_searched` 是正文在捕获上限处被截断、仍处于压缩状态或尚未结束的事务数。搜索从最新的事务开始。`--side url` 搜索完整的 URL，包括协议和主机。

在 UI 中，选中请求或响应里一个 4 到 200 个字符的值，在右键菜单中选择 **Find "…"**，即可列出含有该值的所有请求。查找范围是通过当前过滤条件的请求，包括正文。计数旁的 **First in #4** 会打开其中最早的一条，由此可以看出该值从哪里来。被截断或无法读取的正文不在查找范围内，按钮的悬停提示会说明这一点。匹配过多时不显示该按钮。

## 导入文件

HTTP 中的 **⋯ ▸ Import…** 可以导入 HAR 文件或 Burp 的 **Save items** 文件（XML），文件最大 64 MiB。每条请求成为一条记录，保留自己的时间，并带有备注 `Imported`；Findings、Map 和搜索对它的处理与捕获的记录相同。没有响应的条目导入后也没有响应，无法读取的条目计入提示信息。导入不会发送任何请求。在 CLI 中，可先用 `--dry-run` 查看将导入哪些内容：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 capture http import traffic.har --yes
```

HAR 文件中的 WebSocket 消息不会导入。只有 Java 才认识的时区名称无法识别，这类时间按本机时区处理。

**Import…** 也接受 API 定义：OpenAPI 3、Swagger 2.0 或 Postman collection，JSON 和 YAML 均可。其中的端点会列入 **Map ▸ APIs ▸ Not called**（见 [Service map](../../integrations/service-map.md#api-lists-and-parameters)）。如果文件没有写明 API 所在的主机，Sniper 会询问基础地址（CLI 中为 `--base`）。GraphQL schema 也可以导入，即内省查询（introspection）返回的 JSON，此时会询问该 GraphQL 服务的地址。

## 将请求保存为 HAR 文件

请求菜单中的 **Copy or save ▸ Save as HAR** 把该请求及其响应写入一个 HAR 1.2 文件，**⋯ ▸ Save list as HAR** 则写入列表当前显示的全部请求。Sniper 识别出的登录信息会替换为 `[hidden]`，与复制的报告一样；把文件交给别人之前，请先通读一遍。无法在其中查找登录信息的正文会略去，并在文件中注明，包括：既不是文本，也不是图片、音频或字体的正文；超过 5 MB 的正文；以及报告完全不显示的正文。**Save as HAR with sign-ins** 按捕获时的原样保存全部内容。两种文件都不包含 CONNECT 隧道和 WebSocket 消息。在 CLI 中，可以用 HTTP 中的编号或 `capture http list` 的过滤参数指定请求：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 \
  capture http export --host api.example.com --status-range 5xx --out errors.har
```

## 查看单条事务详情

在 UI 中点击任意一行即可打开详情面板。从 CLI 查看：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id>
```

也可以用 HTTP 中该行的编号代替 ID，下文的命令同样适用。

返回对象包含 `method`、`scheme`、`host`、`path`、`status`、`duration_ms`，以及 `request` 和 `response` 对象，各自含 `headers`、`body_preview`、`body_size`、`body_encoding`、`content_type` 和 `preview_truncated`。

在 UI 中，右侧边缘的 **Inspector** 列出查询参数、表单和 Cookie 中的值，以及请求头和响应头。如果某个值是 JSON 或纯文本的 Base64 编码（JWT 也算），它的下方会显示其中的内容。只是可能为 Base64 的值，下方没有这段文字。

包含多个成员的 gzip 正文会整体解压。响应损坏或提前结束时，会解压到能解压的位置，并附上备注。文本超过 16 MiB 时，响应保留原始编码字节；如果响应尚未结束或被截断，则显示文本的开头部分。损坏的请求保留原始编码字节。`body_size` 始终是线上传输大小；解压后的正文会额外带上 `decoded_body_size` 和 `content_decoded`。由 0.3.3 之前的版本捕获的记录保留原有预览，重新抓包即可看到完整解压内容。

## 查看原始源代码

如果 source map 中有应用自己的代码，或者脚本内嵌了这样的 source map，HTTP 和 Replay 中的 Pretty 和 Raw 旁会多出 **Sources** 标签页。它列出应用的文件，并显示你选中的那一个；库文件默认不显示，可用开关打开。按 `↑` 和 `↓` 在列表中移动，面板下方的搜索框在当前打开的文件中查找。正文超过 10 MB 时，Pretty、Raw 和 Hex 只显示前 10 MB。在 CLI 中，`--sources` 列出文件，`--source` 输出其中一个：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id> --sources
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id> --source src/api/orders.ts
```

浏览器只有在打开开发者工具时才会请求 source map。**Map ▸ APIs ▸ Not called ▸ Get them** 或 `scope service-map get-scripts` 会获取已捕获脚本的 source map。

## 比较两个响应

要查看两个事务的响应有何不同，请把较早的一个写在前面：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http compare <transaction-id> <other-transaction-id>
```

`changes` 依次列出状态码、各个响应头和正文的差异。正文都是 JSON 时按字段比较（`orders[2].owner`），都是文本时按单词比较，二进制内容只比较大小。正文之后的响应头（如 `grpc-status`）以 `trailer` 列出。新增的值没有 `old`，消失的值没有 `new`。`real` 是差异的数量。会自行变化的值，例如时间、UUID、nonce、较长的随机值或 `Date` 响应头，也在列表中，但带有 `"noise": true`，不计入 `real`。`stopped` 说明为什么可能还有其他差异：`cut_body`、`long_body` 或 `many_changes`。

## 渲染响应

HTTP 历史、Replay 和 Fuzzer 结果中的 **Render** 标签页会在沙盒 iframe 中渲染 HTML 和图片，默认禁用脚本、表单、链接和网络访问。打开 **Settings ▸ Display ▸ Load images, styles and fonts in Render** 后，它会经由 Sniper 和代理链拉取页面引用的图片、样式表和字体。这些请求会发往目标站点及页面引用的任何其他主机，但不会发往你的 OAST 服务器，也不会记入 HTTP 历史。脚本始终不会执行。

<a id="findings-in-the-history"></a>
## 在历史记录中查看 Findings

在 HTTP 视图打开 **⋯ ▸ Mark findings**（或在 Findings 中打开 **Mark in HTTP**）后，带发现项的请求会在 Notes 列显示严重级别徽章、套用行底色（可在 Settings ▸ Display 调整，且支持按颜色筛选），并高亮证据。你自己设置的备注或颜色标签优先级更高。

在 Findings 列表中，同一主机上的同一问题只占一行，无论在多少个路径上发现；`×42` 表示数量。点击这个数字，或在选中的行上按 `→`，可在下方展开各条，按 `←` 收起。代表这一行的是其中最严重的一条，严重级别相同时取最新的。Agent 或你自己添加的发现项不会合并。

列出的内容见[被动扫描器](../../integrations/passive-scanner.md)，包括源代码、含有密码的配置，以及服务器泄露的系统文件等。

**Error messages** 是服务器出错时返回的内容。严重级别取决于这些内容能被用来做什么：

| 严重级别 | 响应中的内容 |
| --- | --- |
| High | 可以执行代码的控制台（Werkzeug、Rails、开发模式下的 Struts），或显示其他访客请求的页面（`trace.axd`、ELMAH、Symfony profiler） |
| Medium | 显示出错处源代码的框架页面、开发者工具栏、开发服务器（Vite、webpack、Next.js）、堆栈跟踪，或者数据库、模板引擎的错误 |
| Low | 带有服务器路径的错误消息 |

如果错误消息说无法打开某个文件，而这个文件名来自请求，则为 Medium，发现项会写出对应的参数。文章、issue 或 AI 助手只是展示这类文字时，不会产生发现项；把请求内容原样返回的页面也不会。

点击 **Hide** 或按 `Delete`，可以去掉没有意义的发现项：它不再出现在列表、计数和 HTTP 的标记中。在收起的行上操作时，会隐藏该行的全部发现项。**Rescan** 不会让它们重新出现。**⋯ ▸ Hidden** 列出已隐藏的发现项，可用 **Show again** 恢复。**Clear findings** 会把隐藏记录和你对发现项的修改也一并清除。

行菜单和详情旁的 **⋯** 中有 **Edit…**，用于修改发现项的严重级别并添加备注。规则的原文仍显示在备注上方，并附上规则给出的严重级别。对于你或 Agent 添加的发现项，还可以用同样的方法修改标题和正文。列表、HTTP 中的标记和报告都以修改后的内容为准，**Rescan** 也会保留修改。如果规则或某项检查后来给出了另一个严重级别，就显示新的级别，你的备注仍会保留。在终端中：`sniper-cli findings edit --id <finding-uuid> --severity low --note "Only staff can reach this page." --yes`。

行菜单中的 **Copy report** 把发现项写成 Markdown，可提交给漏洞赏金计划。内容包括问题说明、要发送的请求、能证明问题的响应片段，以及上次 Retest 的结果。如果发现项有对照请求，报告也会写入它，并注明两个请求各由谁发送：“What is normal: `GET /orders/1042` as omar gets 404.”在收起的行上会写入其中全部发现项，最多 100 条。从名称看用于登录的值会替换为 `[hidden]`。如果链接的路径中有 `reset`、`verify`、`activate`、`confirm` 或 `password`，它后面的验证码也会替换，`Referer` 和 `Location` 中的链接也一样。看起来不随机的验证码会照常显示，其他链接中的验证码也是如此。请求和响应中隐藏的内容，只要不少于 8 个字符，在发现项的标题和说明中也会隐藏。如果 Findings 在该响应中列出了文件、机密、源代码、错误、注释或密码表单，报告会略去响应正文，因为其中可能还有其他密码；如果规则知道所在的行，会写出行号。发给别人之前，请先检查其余内容。

HTTP 或 Replay 的请求菜单中有 **Add finding…**，用于记录你自己的发现。

<a id="a-finding-that-needs-several-requests"></a>
### 需要多个请求的发现项

有些漏洞要先发送其他请求才会显现，例如先把商品加入购物车，再修改它的价格。把这些请求作为一个序列发送，然后在 **Results** 中右键点击显示问题的那一步，或在 HTTP 中右键点击该步骤响应里选中的文本，选择 **Add finding…**。发现项包含到这一步为止的所有请求。**Shown by** 填写响应中的一段文本，默认是你选中的内容。

填写了这段文本，发现项就有 **Retest**。它按序列当前保存的内容运行到这一步，每个请求发送一次。如果其中有请求可能修改数据（如 POST），它会先列出这些请求并征求确认；如果序列在此期间又被保存过，会再次征求确认。

| 显示内容 | 含义 |
| --- | --- |
| Still there | 该步骤的响应中有这段文本。即使应用已修复，之前的运行在服务器上造成的改动也可能让它出现，因此请先撤销这些改动 |
| Not shown now (403) | 响应中没有这段文本。这里没有与任何对照作比较，因此请先查看响应，再判断是否已修复 |
| Signed out | 服务器的响应与未登录时相同 |

**Retest** 也可能得不出结论。这时它会说明原因，上次的结果保持不变：

- 该步骤之前的某个请求失败，或得到的状态码与添加发现项时不同；
- 服务器无法访问或繁忙；
- 响应中没有这段文本，而序列中已缺少该步骤之前的某个请求。

如果序列或该步骤已被删除，或者该步骤的方法或主机已经改变，就不发送任何内容。点击显示结果的那一行可打开序列。

**Copy report** 把这些请求写成带编号的步骤，每一步都附上状态码，以及后面的步骤从其响应中取用的值的名称。如果某个值在序列中的名称表明它用于登录，例如 `token`，这个值也会隐藏。

## 信任根 CA 及其影响

Sniper 通过终结 TLS 来读取 HTTPS 流量。它在首次运行时生成一个根 CA，保存在数据目录中，并在流量到达时动态为每个主机签发证书。可通过代理内置主机 `sniper` 获取根证书：

```bash
curl -s -x http://127.0.0.1:18902 http://sniper/cert/root.pem -o /tmp/sniper-doc-root-ca.pem
openssl x509 -in /tmp/sniper-doc-root-ca.pem -noout -subject -issuer -dates
```

在走代理的浏览器中打开 `http://sniper`（或 `https://sniper`），页面提供 **Download PEM** 和 **Download DER** 按钮。DER 格式也可从 `http://sniper/cert/root.der` 或本地 API 的 `/api/certificates/root.der` 下载。在桌面 UI 中，**Settings ▸ Runtime ▸ Certificate authority ▸ Open folder** 可直接打开存放证书的目录。

任何信任该根 CA 的设备都会接受持有其私钥者为*任意*主机签发的证书，而该私钥明文存放在你的数据目录中。只在测试机上信任它，测试结束后及时移除。

不信任该根证书的客户端会连接失败；curl 会报错 `SSL certificate problem: self signed certificate in certificate chain`。传入 `--cacert /tmp/sniper-doc-root-ca.pem` 可仅针对单条 curl 命令信任根 CA。解密后的 HTTPS 请求会像普通请求一样显示在历史记录中，旁边伴随一条对应隧道的 `CONNECT` 记录。

## 只看一次点击发出的请求

在 HTTP 历史中按 **⌘E**（Windows/Linux 为 **Ctrl+E**），或在 **Filter** 下勾选 **New from now**，然后在页面上点击。列表只显示此后开始的请求，旁边标有 **Since 21:40**。再按一次重新计时，按 Esc 或点击旁边的 × 结束。每个会话各有自己的起点，保留到窗口关闭为止。在 CLI 中，`capture http list --since` 接受 `30s`、`1h`，或带时区的时间，例如 `2026-12-30T21:40:00+09:00`。

## 按 Scope 过滤

在 UI 中，**Scope** 标签页在已捕获主机和路径旁列出包含规则与排除规则。请求菜单中的 **Add host to Scope** 把该请求的主机加入已保存的包含规则，只有当两个列表都没有涵盖该主机时才会出现。HTTP 历史上方的 **In scope** 按钮让列表只显示 Scope 内的记录。从 CLI 配置：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  scope set-scope --pattern '127.0.0.1' --dry-run
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  scope set-scope --pattern '127.0.0.1' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact scope get-scope
```

所有写命令都支持 `--dry-run`：打印即将发起的 API 调用，在输出中标明 `"dry_run":true`，不改动任何状态。传 `--yes` 才会实际执行。

Scope 只匹配主机名：

- `*.example.com` 匹配该域名及其所有子域名。
- `log-*.example.com` 为通配符模式（glob）。
- `api.example.com` 为精确匹配。
- 规则中的端口和路径会被丢弃：`127.0.0.1:18911/api/*` 实际保存为 `127.0.0.1`，并覆盖它的所有端口和路径。输入框下方会说明这一点，`set-scope` 则在 `note` 中说明。
- 非 ASCII 名称按浏览器发送的形式保存：`bücher.example.com` 保存为 `xn--bcher-kva.example.com`。
- 一条规则可以包含多个主机，用逗号或空格分隔。
- 不含主机的规则以及 `192.0.2.0/24` 这样的网段会被拒绝，此时不保存任何内容。

本地 API 支持用 `in_scope_only` 筛选，但 `capture http list` 没有对应参数，请改用 `--host` 过滤。

## 用 Replace 规则修改消息

**Capture ▸ Replace** 中是在传输途中修改消息的规则。每条规则在请求或响应的某一部分中查找文本或正则表达式，并替换成其他内容。**Host and path** 让规则只用于某些地址，**Note and color** 给规则修改过的记录加上标记。**Test** 按编辑器中的当前内容运行规则，无论是否已保存，并显示它会改动什么。它使用在 HTTP 中选中的请求；没有选中时，使用适用于该规则的最新请求。它不发送任何请求，也不新增记录。

### 规则用在哪里

**Used in** 中有四个可勾选的位置。新规则会全部勾选。

| 勾选项 | 谁的请求 |
| --- | --- |
| **Proxy** | 浏览器、应用和其他客户端经代理发送的请求 |
| **Replay** | Replay、Send at once、Sequence 和 Agent |
| **Fuzzer** | Fuzzer |
| **Checks** | Check access 和其他各项检查、Retest、Active Scan 以及 Get scripts |

检查根据返回的内容作出判断。勾选 **Checks** 后，它判断的就是被你的规则改过的响应：如果脚本把 403 改成 200，Check access 会说另一个账号能拿到数据。因此，规则改为脚本时，**Checks** 会取消勾选。如果没有这条规则服务器就不接受请求（例如规则负责签名），请为它勾选 **Checks**。

<a id="a-rule-as-a-script"></a>
### 用脚本编写规则

将 **Target** 设为 **Script**，即可用 JavaScript 编写规则。脚本包含两个函数中的一个或两个，**Examples** 提供五个可作为起点的示例。下面的脚本为每个请求签名：

```js
const key = "my-key";

function onRequest(request) {
  request.headers["X-Timestamp"] = String(Date.now());
  request.headers["X-Signature"] = hmacSha256(key, request.method + request.path + request.body);
}
```

下面的脚本把登录得到的令牌用到之后的请求中：

```js
let token = null;

function onResponse(response, request) {
  if (request.path === "/login") token = JSON.parse(response.body).access_token;
}

function onRequest(request) {
  if (token) request.headers["Authorization"] = "Bearer " + token;
}
```

| | 脚本可以使用的内容 |
| --- | --- |
| `request` | `method`、`path`（含查询参数）、`headers`、文本形式的 `body` 和 `bytes`，可读可写。`scheme`、`host` 和 `port` 只读：任何规则都不会把请求转到另一台服务器。在 `onResponse` 中，它是已发出的请求，只读 |
| `response` | `status`、`headers`、`body` 和 `bytes`，可读可写。压缩的正文会先解压 |
| `headers` | `headers["x-sign"]` 不区分大小写，不存在时为 `null`。还有 `delete headers["x-sign"]`、`headers.add(name, value)`、`headers.all(name)` 和 `for (const [name, value] of headers)` |
| `return reply({ status, headers, body })` | 用于 `onRequest`：由 Sniper 响应，不发送任何内容 |
| `return drop()` | 用于 `onRequest`：不发送任何内容，客户端从 Sniper 得到 403，与 Intercept 中的 **Drop** 相同。在 Replay 中，错误信息会写明规则名 |
| `md5` `sha1` `sha256` `sha512` | `sha256(data)` 返回十六进制，也可用 `sha256(data, "base64")` 和 `"bytes"` |
| `hmacSha1` `hmacSha256` `hmacSha512` | `hmacSha256(key, data)`，第三个参数的取值与上面相同 |
| `aesEncrypt` `aesDecrypt` | `aesEncrypt({ mode: "cbc", key, iv, data, as: "base64" })`，也支持 `ecb` 和 `gcm`。GCM 的认证标签位于数据末尾 |
| `base64Encode` `base64UrlEncode` `hexEncode` | 以及对应的 `…Decode`，后者返回字节：`toText(base64Decode(text))`。也可以使用 `atob` 和 `btoa` |
| `toBytes` `toText` `URLSearchParams` `uuid()` | 作用如其名称所示 |
| `console.log` | 输出显示在 **Test** 中，以及该记录的备注中 |

数据和密钥可以是文本或字节（`Uint8Array`）。函数外的变量会在消息之间保留其值，直到你保存了不同的代码或关闭会话。

脚本失败时，消息按原样继续传输，记录中会说明原因和出错的行。脚本没能运行时也是如此：

- 每次调用最多 1 秒、64 MB。如果一条消息等待前面的调用超过 5 秒，就不经脚本继续传输。
- 正文最大 16 MB，而且响应必须有结束：没有长度的响应如果 10 秒后仍未结束，就不经脚本继续传输，server-sent events 也是如此。WebSocket 和 gRPC 不经脚本处理。
- 每个会话最多可启用 20 个脚本，每个脚本的代码最大 256 KB。
- 不能使用文件、网络、定时器和 import。
- 在 Fuzzer、各项检查和 Send at once 中，`reply` 和 `drop` 会成为该请求的错误，而不是服务器的响应。

## 修改并重放请求

在 UI 中右键点击历史记录的一行，选择 **Send to Replay**（⌘R），在 Replay 标签页编辑原始请求，点击 **Send**。从第二次发送起，响应上方的 **Changes** 会标出与上一次响应的不同之处，也可在其菜单中改为与第一次响应比较。CLI 对应同样的三步：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  replay open --transaction-id <transaction-id> --yes

printf 'GET /api/orders?status=closed HTTP/1.1\r\nhost: 127.0.0.1:18911\r\naccept: */*\r\n\r\n' \
  > /tmp/sniper-doc-http-replay.txt
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  replay update --tab-id <tab-id> --request-file /tmp/sniper-doc-http-replay.txt --yes

./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  replay send --tab-id <tab-id> --yes
```

`replay open` 返回新标签页的 `id` 以及从捕获记录取出的目标地址，UI 中会同步出现该标签页。每次发送都会在历史记录中新增一行。

对于 multipart 文件上传等非文本正文，Replay 和 Intercept 会按每字节一个字符显示（与 Burp 的 Raw 视图一致）。原地修改 `filename="a.png"`，其余未动字节会原封不动发出。Replay 中没有标签页时的空白界面和请求的右键菜单里都有 **Import cURL**，它支持解析 `-F` 表单，但不读取本地文件，因此 `@file` 或 `<file` 形式的分段内容会保持为空。

`Content-Type` 注明了字符集的文本，例如 `text/plain; charset=euc-kr`，在 Replay、Intercept、Fuzzer 和 Sequence 中按文本显示，并以该字符集发送。字符集中没有的字符按 UTF-8 发送，并有提示指出是哪个字符。Fuzzer 的 payload 以 UTF-8 写入这类正文。

在 `replay open` 和 `replay update` 上传入 `--host`、`--port`、`--scheme` 可在不改动请求 `Host:` 头的情况下修改连接目的地。使用 `--host` 时，请求可以没有 `Host:`，也可以让它为空，或填写不是服务器名称的内容；在 Replay 标签页的字段中填写了服务器时也是如此。`fuzzer set-template` 和 Fuzzer 中的请求同样适用。

通过 `--request-file` 或 `--stdin` 读入的请求本身不含协议方案（scheme）。此时传入 `--scheme`，或给 `--host` 传入带协议的 URL，只是补全协议而非覆盖目标。两者都不传时，无论端口是多少，都使用 HTTPS，因此发往使用明文 HTTP 的本地服务器时，请传入 `--scheme http`。

在 `replay open` 和 `replay update` 中使用 `--label` 可以给标签页命名，方便连续发送多个测试请求的 Agent 标注每条请求的用途：`replay update --tab-id <tab-id> --label "closed orders" --yes`。传入 `--label ""` 清除名称。仅修改标签名的操作也适用于已保存的 WebSocket 标签页，不会发送请求。标签名会折叠连续空白并限制在 80 个字符以内。将 `--label` 与修改请求或目标的参数合用时，标签页必须是 HTTP 标签页。

同样的命令加上 `--group` 会把标签页放进该名称的分组，名称不存在时会新建分组：`replay open --request-file login.txt --group "login" --yes`。传入 `--group ""` 会把标签页移出分组。仅支持 HTTP 标签页。在应用中，右键点击标签页即可移入分组，也可以直接拖进去；点击分组名可折叠。用 Cmd+点击（Windows 和 Linux 为 Ctrl+点击）或 Shift+点击可选中多个标签页一起移动。

### 使用不同的 Host

要查看服务器如何处理不属于它的 `Host`，修改这个请求头即可。可以在 Replay、Fuzzer 或 Sequence 中修改，可以修改 Intercept 拦下的请求，也可以使用 Replace 规则。请求仍发往原来的服务器，TLS 中也仍是该服务器的名称，只有 `Host` 变了。HTTP/2 中它叫 `:authority`。HTTP 将该请求列在原服务器下，详情中显示实际发出的 `Host`。如果规则添加了第二个 `Host`，两个都会发出；HTTP/2 下只发出第一个，并在记录中注明。

目标是 IP 地址且使用 HTTPS 时有所不同：TLS 会请求 `Host` 中的名称。向 CDN 背后的服务器请求某个站点时，就用这种方法。WebSocket 标签页也是如此。

WebSocket 标签页按你写的内容发送 **Handshake headers**，每个冒号后有一个空格。Sniper 不能读取压缩帧，因此会去掉 `Sec-WebSocket-Extensions`；缺少升级所需的请求头（如 `Sec-WebSocket-Key`）时会补上。标签页会在请求头下方列出这些改动。

### 让多个请求同时到达

只能兑换一次的优惠券，如果两个请求都赶在检查与写入之间到达，就可能兑换两次。**Send** 旁菜单中的 **Send at once…** 会把标签页中的请求发送 2 到 50 次，默认 20 次。标签页分组菜单中的同名项会把组内每个标签页各发送一次。使用 CLI：

```bash
sniper-cli replay at-once --tab-id <tab-id> --count 20 --dry-run
sniper-cli replay at-once --tab-id <tab-id> --count 20 --look 118 --yes
sniper-cli replay at-once --group "checkout" --dry-run
```

Sniper 先扣住每个请求的末尾，等其他请求都就位后再一起放出。HTTP/2 下，各请求的最后一帧在同一条连接上一次写出；HTTP/1.1 下，放出的是每条连接的最后一个字节。如果服务器能同时接受的 HTTP/2 请求较少，就只发送它允许的数量，并在结果中说明。响应按类型计数，例如 `18 × 200, 2 × 409`；点击其中一类，可在 HTTP 中打开该类的一条记录。末尾等待满 10 秒的请求不再等其他请求，直接发出。

只看响应无法判断是否存在竞态：对于只计一次的点赞，二十个 200 也是正常的。**Look at** 用来选择一个能显示这些请求效果的 GET（例如显示余额的页面），或一个 GraphQL 查询。捕获到的这个请求必须带有 Cookie 或其他登录信息，并且得到 2xx。它在这些请求之前发送两次，两秒后再发送一次，结果会写明它显示的内容：`10 of 10 gave 200. balance: 100 → -500.` 前两次查看之间的差异不计入，但数字除外：`stock: 497 → 96, by itself -1 each time`。来自缓存的页面为 **Unclear**。Sniper 不给出判定，因为它不知道多少次才算正确。默认选中的是同一路径或上一级路径的最新 GET，并且来自发送这些请求的账号。选择 **None** 时，只发送这些请求。如果第一次查看失败，这些请求一个也不发送。`--dry-run` 列出可供查看的请求。

### 以另一个用户的身份发送

为用户 B 单独开一个会话，在该会话的浏览器中登录，再到 HTTP 历史中右键点击其中一条请求，选择 **Save sign-in…**。该请求的 Cookie 和登录请求头会以一个名称保存，只用于该请求发往的主机。从发往另一台主机的请求再次保存同一名称，即可加入那台主机。名称属于保存它的会话，但所有会话都能使用。

在 Replay 中，右键点击 Pretty 或 Raw 中的请求：**Sign in as** 列出为该主机保存的名称，**Signed out** 去掉 Cookie 和登录请求头。在 WebSocket 标签页中，这两项在 **Connect** 旁的菜单里，用于它的握手请求。响应上方出现 `user B looks signed out` 时，请在那个会话的浏览器中重新登录，然后点击 **Update**。Sniper 只在发往已保存主机的请求中使用登录信息。这些值存放在会话的目录中，随会话一起删除。

如果登录信息中的令牌写明了账号（JWT），它会自动跟随那个会话的浏览器：浏览器拿到新令牌后，Sniper 下一次用该登录发送请求时就会使用新令牌，Fuzzer 攻击或检查进行到一半时也是如此。其他登录信息，以及你手动改过的值，都不会自动更新，只有你自己修改时才会变。

检查较早的 GET 或 HEAD 时，会使用同一账号最新的令牌发送，对话框会写出所用登录的名称。前提是 HTTP 中有发放旧令牌的那个响应。**Retest** 也是如此，条件是发现项中的令牌已过期；如果有对照请求，它也必须是用同一个令牌登录的。这时结果会写明 `with a newer token`。其他请求都按捕获时的原样发送：会写入数据或退出登录的请求、带有曾尝试过的令牌的请求、关于令牌的发现项，以及地址中也带有令牌的请求。如果检查结束时已处于退出登录状态，而 HTTP 中有更新的登录信息，但 Sniper 无法确认它属于同一账号，就会指出那条请求：请先看清它是谁的，再点击 **Update**。

有些令牌每次都带有一个新的值，例如 Entra ID 和 Keycloak 的令牌，因此看不出它们属于同一账号。带有这种令牌的较早请求按捕获时的原样发送，也不会提示有更新的令牌：请用保存的登录发送该请求，再检查新发出的那条。

```bash
sniper-cli sign-in save --request <id> --name "user B" --session-id <session-id> --yes
sniper-cli replay open --transaction-id <transaction-id> --sign-in "user B" --yes
```

`capture http replay`、`replay open`、`replay update` 和 `fuzzer set-template` 支持 `--sign-in <name>` 或 `--signed-out`。`sign-in list` 显示名称、主机和请求头的名称，从不显示值。

### 区分 GraphQL 请求

GraphQL 服务的所有请求都发往同一个路径，因此 HTTP 历史会在路径后写出操作名：`/graphql · query GetOrder`；一次批量请求还带有另外三个操作时，写作 `/graphql · query GetOrder +3`。搜索框可以搜到操作名，**Map ▸ APIs** 中每个操作占一行。没有名称的操作用它的字段表示，例如 `query {order, me}`。旧版本捕获的请求没有操作名。

<a id="checking-who-else-gets-the-same"></a>
### 检查还有谁能得到相同的数据

**Check access** 找出会把一个用户的数据交给其他账号或未登录者的端点。先以一个用户走一遍服务，再在 HTTP 历史中右键点击请求，选择 **Check ▸ Check access…**，可以只检查这一条，也可以检查当前显示的全部请求。为这些主机保存的登录和 **Signed out** 默认已勾选，请取消勾选不应检查的身份。对话框会显示点击 **Check** 后将发送多少个请求。

它向 Scope 内的主机发送 GET、HEAD 和 GraphQL 查询，最多检查 2,000 个端点：每个端点取最近一条得到 2xx 的请求，以所有者身份发送两次，再以每个所选身份各发送一次。以下内容不会发送：

- GraphQL 的 mutation、退出登录的路径，以及带有密钥或一次性验证码的 URL。
- 静态文件、WebSocket、没有登录信息的请求、只含查询哈希的 GraphQL POST，以及 Sniper 自己尝试过但没有得到 2xx 的请求。

**Scan ▸ Access** 为每个账号显示一列：

| 判定 | 响应 |
| --- | --- |
| **Same** | 所有者的数据：状态码相同，也没有计入比较的差异 |
| **Different** | 返回 2xx，但数据不同，例如 `/me` 的响应 |
| **Refused** | 401、403、404、405、登录页，或不带数据的 GraphQL 错误 |
| **Unclear** | 其他所有情况：没有响应、响应被截断，或响应中没有内容 |

所有者自己的两次响应之间的差异不计入比较。点击单元格可查看两个响应，差异已标出：按 `←` 和 `→` 切换到相邻账号，按 `↑` 和 `↓` 切换到相邻行。

如果某个账号得到 **Same**，该行会突出显示，除非未登录时也能拿到数据。这只是一条线索：数据可能本来就面向所有用户。如果未登录也得到 **Same**，或得到的内容几乎相同，说明页面是公开的。**Owner** 没有名称时，请留意那是谁的数据，它可能属于你勾选的某个账号。如果所有者看起来已退出登录，或没有得到 2xx，就不再以其他身份发送。突出显示的行排在最前，其中账号很少能得到的内容又排在前面：同事的账号几乎在每个端点都会得到相同的数据。

每个会话保留最近 20 次检查；端点总数超过 5,000 时保留得更少。这项检查和下面各项检查的请求都在 HTTP 历史中。

在下面各项检查或 **Send at once** 的结果中点击一行，会打开对应的请求。此时 Capture 的标签页旁会出现 **Back to Check inputs**（其他检查则显示相应的名称），点击它可回到原来的结果，直到另一项检查开始或你切换会话为止。

可以使用 `sniper-cli`，也可以交给 [Agent](../../integrations/agent-panel.md#what-it-may-send)：

```bash
sniper-cli access check --host app.example.com --as "user B" --signed-out --dry-run
sniper-cli access check --host app.example.com --as "user B" --signed-out --yes
sniper-cli access show --id <check-id>
```

**Through a cache** 检查缓存是否把所有者的页面存放在任何人都能读取的地址。例如，应用把 `/me;x.css` 当作 `/me`，而 CDN 会缓存所有以 `.css` 结尾的地址。只有该主机的某个已捕获响应带有缓存的响应头（如 `Age`、`X-Cache` 或 `CF-Cache-Status`）时，才会显示这个复选框。

**如果缓存保存了页面，所有者的页面就会有一份副本以随机名称留在缓存中，因此请使用测试账号。**

对于未登录时拿不到数据的每个 GET，最多发送 17 个请求：先以所有者身份请求带随机名称的变体地址，例如 `/me/<name>.css`、`/me;<name>.css` 或 `/me%0a<name>.css`，再以未登录状态请求同一地址。如果这次也得到数据，**Cache** 列显示 **Same**，该行突出显示：`Anybody can read it at /me;<name>.css`。如果未登录状态换一个新名称也能得到数据，说明不经过缓存也能读取，结果为 **Unclear**。

```bash
sniper-cli access check --host app.example.com --through-cache --dry-run
sniper-cli access check --host app.example.com --through-cache --yes
```

### 检查修改是否生效

返回 200 并不能证明用户 B 改动了用户 A 的订单：有的服务器忽略写入却返回 200，有的执行了写入却返回 404。**Check change…** 会以所有者的身份查看结果。它在 Replay 中 **Send** 旁的菜单里，适用于 POST、PUT、PATCH 和 DELETE。

1. 在 Replay 标签页中填好要发送的值。
2. **Send as**：为该主机保存的登录、**Signed out**、**As written**（用于你自己添加的字段），或 [**Another site**](#as-another-site)。
3. **Look at**：能看到该对象的 GET 或 GraphQL 查询。如果是转账，而结果显示在 `/me` 中，就选择 `/me`；列表中没有时，请先在应用中打开它的页面。

**Send** 先以所有者身份查看两次，发送写请求，再查看一次；如果没有变化，两秒后再查看一次。写请求只发送一次，没有收到响应时也不会重发；如果发送前的查看失败，或看起来已退出登录，就不发送写请求。**改动会保留**：结果会写出旧值，但 Sniper 不会把它改回去。

| 判定 | 含义 |
| --- | --- |
| **Changed** | 所有者现在得到的内容不同了，例如 `status: "open" → "cancelled"`，或变成 404 或 410，不论写请求得到什么响应 |
| **Unchanged** | 写请求得到 2xx，所有者得到的内容不变 |
| **Refused** | 写请求得到 401、403、404、405、登录页或 GraphQL 错误，所有者得到的内容不变 |
| **Unclear** | 结果会附上原因：写请求得到 202、302 或 500；最后一次查看失败；或者发送的每个值原本就已存在 |

会自行变化的内容，例如浏览计数，不计入比较；如果这样的数字在写请求之后变化的幅度大得多，结果为 **Unclear**。用于登录的值不会显示。**Add finding…** 用这个改动新建一条发现项。

**Also send** 添加应用的所有表单中都没有的字段，因为有些服务器会保存收到的任何内容。它列出查看结果中有而写请求中没有的字段，例如 `role` 或 `price`。为某个字段填入另一个值，它就会随写请求的正文发送。只有表单中原本就有列表时，才能向表单加入列表，写法沿用原来的 `tags[]` 或重复两次的 `tags`。此时 **Look at** 会切换到发送写请求的账号自己的页面，判定只针对添加的字段：

- **Changed**：查看结果中，原来的值变成了你填入的那个值：`role: "member" → "admin"`。
- **Unchanged**：该字段仍是原来的值，并且查看结果中有写请求的另一个新值，或者所查看的是发送者自己的页面，显示的正是 PUT 或 PATCH 修改的那个对象。
- **Unclear**：查看结果中没有该字段，或看不到写请求中的其他任何内容；服务器把它改成了别的值；或者你填入的值原本就已存在，或只出现在新增的内容中。

**Leave out** 去掉写请求中的某一项再发送，以了解服务器是否要求它，例如防伪造令牌、`approved_by` 或 `price`。它按名称列出正文的字段、查询参数、应用自己的请求头和 Cookie；如果名称本身可能是机密，则显示为 `part 2 of the body` 这样的形式。这时，**Changed** 表示写请求没有这一项也能生效。**如果去掉用来指明对象的内容（例如 `id`），写请求改动的可能不止那一个对象，** 因此请慎重选择。一次写请求只能添加字段或去掉某一项，不能两者同时进行。

```bash
sniper-cli access change --tab-id <tab-id> --as "user B" --dry-run
sniper-cli access change --tab-id <tab-id> --look 118 --as "user B" --yes
sniper-cli access change --tab-id <tab-id> --look 118 --also role=admin --yes
sniper-cli access change --tab-id <tab-id> --look 118 --leave-out approved_by --yes
```

`--dry-run` 列出可供查看的请求，不传 `--look` 时使用其中第一个。Agent 也能做这项检查。

<a id="as-another-site"></a>
#### 以另一个站点的身份发送

**Send as** 中的 **Another site** 显示：如果任意站点的页面让用户的浏览器发送这个写请求，会发生什么（CSRF）。它适用于以 Cookie 登录的 POST。

**写请求会发送一次，它造成的改动会保留。** 请求带有浏览器从另一个站点发送时会附上的 Cookie，`Origin` 为另一个站点，以表单提交时则为 `null`，没有 `Referer`。查询参数和正文按你写的内容发送，其中的防伪造（CSRF）令牌也会发送。JSON 以 `text/plain` 发送，应用自己的请求头不发送。**这时，只读取 JSON 的服务器会看到空正文，可能把删除一项当成删除全部。**

以下情况不发送任何内容：

- PUT、PATCH 或 DELETE，或者正文既不是表单，也不是纯文本或 JSON，因为浏览器会先询问服务器是否允许（预检请求）。
- HTTP 中的记录表明，写请求的登录 Cookie 带有 `SameSite=Lax` 或 `Strict`。
- 写请求带有这种页面不能发送的请求头，而缺少它时服务器可能会多做一些事，例如 `Idempotency-Key`、`If-Match` 或改写方法的请求头。

这里不给出判定，也不会自动写入发现项。结果会说明：

- 写请求得到的响应：`The write answers 302 to /account.`
- 改变了什么：`email: ada@example.com → eve@example.com`，或 `Nothing changed in /account.`；标有 `The page showed it once` 的改动在两秒后已经消失。
- 这种页面必须知道什么，或不能发送什么：`"_token" went out with its value and was not tried without it. It went without x-team.`

可能是机密的新值（例如恢复码）显示为 `(hidden)`。要看到它的内容，请打开最后一次查看的那条请求。

如果内容有改变，而这种页面不需要知道任何机密，那么任何站点都能造成这一改动：**Add finding…** 会新建一条发现项，严重级别由你选择。要了解服务器是否要求随请求发送的令牌，请在结果下方选择 **Leave out…**，再点击 **Send**：同一个写请求会去掉令牌，再发送一次。如果第一次已经改变了内容，请先在标签页中填入其他值，因为查看结果无法把同样的改动显示两次。

```bash
sniper-cli access change --tab-id <tab-id> --as-another-site --dry-run
sniper-cli access change --tab-id <tab-id> --as-another-site --yes
sniper-cli access change --tab-id <tab-id> --as-another-site --leave-out _token --yes
```

不传 `--look` 时，使用一条已捕获的 GET，它显示的正是该请求要修改的内容。如果 HTTP 中没有这样的 GET，就不发送任何内容：请先在浏览器中打开那个页面，或指定另一个 GET。

<a id="trying-ways-around-a-403"></a>
### 尝试绕过 403

403 往往来自应用前面的代理，而代理和应用对同一个地址的理解可能不同。**Try ways around** 检查应用是否会响应本该被代理拒绝的请求。在 HTTP 历史或 **Scan ▸ Access** 中，右键点击得到 401 或 403 的 GET 或 HEAD，选择 **Check ▸ Try ways around…**。主机必须在 Scope 内。

**Try** 发送被拒绝的请求，以及它的其他写法（最多 24 种）。这些请求逐一发送，使用相同的登录，最多 52 个：

- 路径：在末尾加上 `/`、`;`、`.json` 或 `%20`；把斜杠换成 `//`、`/./` 或 `/x/..;/`；把一个字母写成 `%61`；改用大写字母；把较新的版本号换成 `v1`；以及类似的写法。
- 用 `X-Original-URL` 和 `X-Rewrite-URL` 带上该路径，请求本身发往 `/`。
- 把说明客户端地址的请求头（如 `X-Forwarded-For`）设为 `127.0.0.1`。

方法、主机和 `Host` 保持不变。某种写法得到 2xx 时，还要用同样的写法请求一个不存在的路径，两者得到的内容不同才算数。

| 结果 | 含义 |
| --- | --- |
| **Same as #118** | 响应与另一个登录在 #118 中得到的相同 |
| 已列出，但没有上述标记 | 已绕过。请查看它显示了什么，再选择 **Add finding…** |
| `3 answer so for any path` | 不存在的路径也得到相同的响应 |
| `2 unclear` | 5xx、没有响应、响应为空、每次都不同的页面，或状态码为 200 的拒绝。`sniper-cli` 会写出是哪些写法 |

有写法绕过时，会再发送被拒绝的请求，最多八次。如果它也能通过，说明服务器已不再拒绝该请求，就不给出结果。收到 429 时检查结束，连续三种写法没有响应时也会结束。

可以使用 `sniper-cli`，也可以交给 Agent：

```bash
sniper-cli access around --request 12 --dry-run
sniper-cli access around --request 12 --yes
```

<a id="trying-a-request-as-another-site"></a>
### 以另一个站点的身份尝试请求

任何站点的页面都能让浏览器带着用户的 Cookie 发送请求。**Try as another site** 检查这种页面是否还能读取响应（CORS），或打开 WebSocket。在 HTTP 历史中右键点击已登录且得到 2xx 的 GET，或状态码为 101 的 WebSocket，选择 **Check ▸ Try as another site…**。CORS 发现项的 **⋯** 菜单中也有这一项。主机必须在 Scope 内。POST、PUT、PATCH 和 DELETE 见[下文](#a-write-as-another-site)。

**Try** 最多发送 15 个请求：原样的请求、未登录的请求，以及去掉应用自行添加的请求头、像是由以下某个页面发出的请求：

- 任意其他站点，以及沙盒 iframe（`null`）。
- 名称与该站点相似的站点：`https://app.example.com.<random>.example.net`、`https://<random>example.com` 或 `https://appxexample.com`。
- 另一个子域名，以及通过 http 访问的该站点本身。

如果响应是脚本，例如 JSONP 或 `var user = {…}`，还会以加载脚本的方式请求它，因为任何页面都能运行它。对于 WebSocket，只发送握手请求，不发送任何帧；Sniper 会监听一秒。

如果这种页面能得到用户自己的数据，而未登录时得不到，就会列为发现项：

- **High**：任意其他站点，包括只是名称相似的站点。
- **Medium**：HTTP 历史中找不到响应所需 Cookie 的 `Set-Cookie`，因此无法知道浏览器是否会发送它。
- **Low**：子域名或通过 http 访问的页面，或者未登录时的响应只有某个 true 或 false 不同。

它无法判断的情况：

- 带有 `SameSite=Lax` 或 `Strict`、没有 `SameSite`，或带有 `Partitioned` 的 Cookie 不会发送，与 Chrome 的做法一致。如果响应需要它，最多只能发现子域名的问题。
- 如果 WebSocket 在未登录时表现相同，结果不明确：它可能是公开的，也可能稍后才登录。如果它对另一个站点返回的内容不同或更少，结果也不明确。
- 以其他方式开头的脚本，例如 `var isLoggedIn = true;`，不会尝试：如果它的 Cookie 会一起发送，结果不明确。
- 只靠请求头登录的请求不会发送。除 `Basic`、`Digest`、`NTLM` 和 `Negotiate` 外，浏览器不会自行添加这种请求头，而这项检查也不尝试这四种。

收到 429 或 503 时检查结束。**Retest** 可用于这类发现项。

可以使用 `sniper-cli`，也可以交给 Agent：

```bash
sniper-cli access other-site --request 12 --dry-run
sniper-cli access other-site --request 12 --yes
```

<a id="a-write-as-another-site"></a>
#### 以另一个站点的身份发送写请求

POST、PUT、PATCH 或 DELETE 可能修改数据，因此**最多只发送一次**。在此之前，Sniper 会像浏览器那样，针对上述每个来源用 OPTIONS 询问服务器。这不会改动任何内容。写请求以服务器允许的第一个来源发送。

- 如果服务器一个来源都不允许，浏览器就不会发送写请求，Sniper 也不会。只有正文为表单或纯文本、又不带应用自己的请求头的 POST 不需要询问，无论如何都会发送。
- 其他 POST 也可以由页面以这种方式发送，即作为纯文本，并且不带应用的请求头。服务器是否接受这样的请求没有尝试过，因此结果不明确。
- 写请求保留原有的全部内容，因为缺少指明对象的内容时，它改动的可能不止那一个对象。浏览器不会发送的 Cookie 不发送，对话框会在开始前写出它的名称，`--dry-run` 返回的 `goes` 也会写出。
- 满足以下三点时列为发现项：写请求的响应也允许该来源；除时间或随机值外，响应与你当时得到的相同；HTTP 中有同一写请求在未登录时被拒绝的记录。严重级别为 **Medium**；如果是子域名、通过 http 访问的页面，或响应中只有某个 true 或 false，则为 **Low**。这类发现项没有 **Retest**，因为那会把写请求再发送一次。
- 这项检查不会以未登录状态发送写请求。如果 HTTP 中没有这样的拒绝记录，结果不明确，因为可能任何人都能得到该响应。如果 HTTP 中未登录时的响应与此相同，就不发送任何内容。
- 地址、正文或请求头（如 `X-CSRF-Token`）中的令牌也会一起发送。这时结果不明确，并会写出该令牌的名称，因为这种页面必须知道它。

**Leave the POST out** 只用 OPTIONS 询问。这时，被允许的来源只是一条线索，不是发现项。这项检查的结果只针对响应；写请求是否生效，请用 [Check change](#as-another-site) 检查。

```bash
sniper-cli access other-site --request 21 --ask-only --yes
```

<a id="checking-the-token-of-a-request"></a>
### 检查请求中的令牌

**Check token** 检查服务器是否接受无人签名的 JWT。右键点击以 JWT 登录且得到 2xx 的 GET 或 HEAD（JWT 在请求头或 Cookie 中），选择 **Check ▸ Check token…**。在 Replay 中，它在 **Send** 旁的菜单里。主机必须在 Scope 内。对话框会说明最多发送多少个请求。

**Check** 先发送原样的请求、去掉其他可能用于登录的内容的请求，以及不带令牌的请求。然后发送带有伪造令牌的请求，并再次发送带有原令牌的请求：

| 令牌 | 发现项 |
| --- | --- |
| 签名中有一个比特被改动 | JWT accepted with a broken signature（Medium） |
| 没有签名；`alg` 为 `none`、`None`、`NONE` 或 `nOnE` | JWT accepted without a signature（High） |
| 原为 RS、PS 或 ES，改用公钥以 HS256 签名 | JWT accepted with the public key as its secret（High） |
| 多一个声明（claim），签名仍是原来的 | 无 |

如果某个伪造的令牌两次都得到与原令牌相同的内容，而不带令牌的请求得不到，就会列为发现项。如果签名被破坏的令牌也被接受，就不再尝试表中接下来的两种。报告 JWT accepted with a broken signature 之前，请先查看响应中是否有属于该用户的内容：对所有持有令牌的人都相同的页面，也会出现这种结果。

公钥取自 HTTP 历史：该站点或签发者的 JWKS、证书或 PEM。如果结果说明没有尝试公钥，请打开提供公钥的地址，例如签发者的 JWKS，然后重新检查。

一次检查只针对一个请求，而同一主机的另一个文件夹可能使用另一套校验。结果下方会列出 HTTP 中还有哪些位置带有同一账号的令牌，最多三处：`The same token also signs in /api/v1 (12 requests). Not checked there.` 点击它可打开其中一条请求。

它不做的事：

- 不发送以他人名义伪造的令牌：不校验签名的应用可能会创建或修改那个人的账号。
- 令牌旁的其他 Cookie 或请求头如果也可能用于登录，且值不少于八个字符，就绝不会与伪造的令牌一起发送。如果响应需要它，结果不明确。
- 有多个令牌时最多尝试三个，其余的列在 `Not tried` 之后。
- 以下情况不会开始检查：令牌已过期，而请求中还有其他内容可能用来更新它；令牌与这样的内容在同一个 Cookie 中；或者令牌也出现在地址中。

如果只有多一个声明的令牌被接受，或者原令牌在最后被拒绝，结果也不明确。收到 429 或 503 时检查结束。

如果令牌是用众所周知的密钥签名的，例如公开示例中的密钥，结果也会说明这一点。发现项会写出请求头或 Cookie 的名称以及各个声明，但绝不包含令牌本身。**Retest** 能区分问题已修复和令牌已过期。

可以使用 `sniper-cli`，也可以交给 Agent：

```bash
sniper-cli access token --request 12 --dry-run
sniper-cli access token --request 12 --yes
```

<a id="checking-the-values-of-a-request"></a>
### 检查请求中的值

**Check inputs** 找出请求中哪些值被服务器当成了文本以外的内容，例如查询、模板、路径或地址的一部分。在 HTTP 历史中右键点击请求，选择 **Check ▸ Check inputs…**。主机必须在 Scope 内。对话框会列出这些值，并说明将发送多少个请求。

点击 **Check** 之前请注意：

- **它可能修改数据。** 检查 POST、PUT、PATCH 或 DELETE 时，每个请求都可能修改数据。由此创建的内容会留在服务器上，结果会说明有多少个响应是 201。
- **它可能锁定账号。** 请求中的密码、PIN 或验证码会按捕获时的原样反复发送，而它们现在可能已经不正确。
- 检查登录请求时，每个改动了值的请求都是一次失败的登录。如果服务器按 IP 地址统计失败次数，即使密码正确，也可能封锁你的地址。

请求中有密码、PIN 或验证码时，如果捕获的响应是 4xx，或者没有捕获到响应，就不发送任何内容；如果第一个响应与捕获的不同，检查就会结束。

检查的值来自查询参数、表单、JSON 和 XML，以及路径中的 ID，合计最多 10 个。XML 中的值以路径为名称：`order/item` 是文本，`order/@id` 是属性；SOAP 中的路径从 Body 内开始。如果值位于 `<key>` 之后（如 plist），路径中写的是它的位置，例如 `dict/string[2]`，因为键名可能是机密。Cookie 和请求头不尝试。以下内容也不尝试，对话框会写出它们，例如 `Not tried: pin`：

- 从名称看是密码、PIN、一次性验证码、API 密钥或令牌的值。
- 登录请求中除用户名以外的所有值。
- XML 中 `signOn` 或 `checkPassword` 这类操作的 `arg0`、`arg1` 等值。对于其他操作，对话框会说明这些值没有名称，因为其中可能有密码。
- 可能修改数据的请求中四到八位的数字，除非从名称看它表示数量。
- JSON 中的数字，以及 multipart 表单中的所有值。
- SOAP 的 Header，以及自带 DTD、使用 UTF-8 以外的编码或有错误的 XML 正文。

原样的请求发送三次，页面会自行变化时发送六次；有值产生反应后，最多再发送七次。每个值最多发送 18 个改动了该值的请求，在带密码的登录中为 22 个；如果还要把它当作路径（16 个）、重定向（11 个）、响应头（3 个）或你的 OAST 服务器上的地址（2 个，整次检查再加 1 个；该地址被访问过时再加 4 个）来尝试，会发送更多。XML 正文最多再发送 11 个请求，开启 OAST 时还要再加 3 到 7 个。如果请求可能修改数据、写有用户名，或带有密码、验证码或密钥，每发送两个改动了值的请求，还会再发送一次原样的请求。

| 发送的内容 | 能发现什么 |
| --- | --- |
| `'` 和 `''`、`"` 和 `""`、`\` 和 `\\` | Medium：该值位于查询或脚本的引号之间 |
| 在数字后加 `/0` 和 `/1` | High：服务器计算了该值，没有加引号的查询就会这样 |
| 在其他值后加 `/*x*/` 和 `/x*/` | High：服务器跳过了注释，例如在 `ORDER BY` 中 |
| 把 ID 换成 `x/../1002` | Medium：该值被放进了另一个请求的地址 |
| 写在 `{{ }}`、`${ }`、`#{ }` 和 `<%= %>` 中的算式 | High：模板引擎计算了它 |
| 在带密码的登录中，把用户名换成 `{"$eq":"bob"}` 或 `name[$eq]=bob` | High：MongoDB 之类的数据库读取了运算符，因此用 `$ne` 不需要用户名就能登录 |
| `<`、`"`、`'` 和 `</script` | Medium：它们未经转义就出现在返回的页面中。XML 中不尝试 |
| 把路径换成 `/etc/passwd`、`win.ini` 或 `/proc/version` | High：服务器会打开指定文件夹以外的文件 |
| 把响应会转到的地址换成 `example.com` 上的地址 | Low，在登录请求中为 Medium：该值写什么站点，就重定向到什么站点 |
| 换行，后面跟一个响应头 | Medium：它成为响应中的一个响应头 |
| 你的 OAST 服务器上的地址 | High：服务器访问了该地址。Low：它只解析了主机名 |
| 在 XML 正文中加入 `DOCTYPE`，其中的实体指向 `/etc/passwd` 或 `win.ini`，或你的 OAST 服务器上的地址 | High：解析器会打开外部实体（XXE）。Low：它只解析了主机名 |

最后五项只在适用时发送：

- **路径**：该值看起来像路径，例如 `invoice.pdf`，或名称是 `file` 之类。如果请求可能改动该文件，就换成 `/proc/version`，它不会被任何请求改动。
- **重定向** 或 **响应头**：捕获的响应会让浏览器转到该值，或在响应头中含有该值。Sniper 不会打开该地址。
- **OAST** 已开启，并且该值是地址，或名称是 `webhook` 之类。检查会等待回调 10 秒。收到回调后，会再尝试该地址两次，每次 10 秒，同时发送一个不应有人访问的地址作为对照，因为过滤器可能会依次访问它看到的所有地址。更晚收到的回调在 **Capture ▸ OAST** 中。
- **`DOCTYPE`**：正文是 XML。先发送带有编造单词的实体，每次替换一个值，最多五个。只有这个单词出现在响应中时，才会请求文件。必须得到文件的内容或收到访问，才会列为发现项。另有一个地址放在正文没有使用的实体中，用来识别会访问所有地址的过滤器。服务器填入这个单词本身不是问题，结果会说明这一点。

`$eq` 不会在其他请求中发送：只接受文本的应用可能忽略整个过滤条件，原本关闭一个账号的请求就会关闭所有账号。要尝试它，请在 Replay 中写 `name[$eq]=bob`。

每次都以同样方式产生反应的值会列入 **Findings**，点击对话框中对应的行即可打开。其他结果：

| 结果 | 含义 |
| --- | --- |
| `Nothing reacted` | 该值仍可能不安全：应用对失败的查询和没有结果的查询，可能给出同样的响应 |
| `2 values unclear` | 没有写入任何内容，例如页面自行变化太多，或防火墙代替应用作出了响应 |
| `Each request got 401`，或 `the request as it is gets another answer now` | 会话已结束、链接已被使用，或服务器阻止了检查。请重新捕获该请求 |
| `The server refuses a DOCTYPE` | 实体无法进入。拒绝它的可能是前面的防火墙 |
| `file is read as a path` | 服务器把它当作路径读取，但没有返回文件夹以外的文件。没有写入任何内容 |

收到 429 或 503 时检查结束，连续三个请求没有响应时也会结束。点击 **Stop** 后，只有此前已经发现的文件、重定向或响应头会列入 **Findings**。

**Retest** 适用于两个响应的状态码不同的发现项，以及模板、文件、重定向和响应头的发现项。其他情况请重新选择 **Check inputs…**。对于 POST，只发送能触发该问题的那个请求，而且只发送一次，因此显示 **Gone** 时，可能只是会话已结束，而响应与捕获的相似；显示 **Still there** 时，也可能是服务器每次都出错，并返回同样的响应。

使用 `sniper-cli` 时，`--yes` 也表示同意再次发送密码；如果请求可能修改数据，还需要传入 `--can-change`。Agent 只能检查 GET 或 HEAD。

```bash
sniper-cli findings check-inputs --request 12 --dry-run
sniper-cli findings check-inputs --request 12 --yes
sniper-cli findings check-inputs --request 14 --can-change --yes
```

<a id="guessing-parameters"></a>
### 猜测参数

**Guess parameters** 查找端点接受、但页面、脚本和响应中都没有出现过的参数名，例如 `debug` 或 `include_deleted`。在 HTTP 历史中右键点击 GET 或 HEAD，选择 **Check ▸ Guess parameters…**，再选择 **Query** 或 **Headers**。主机必须在 Scope 内。对话框会说明将发送多少个名称、用多少个请求。

- **Query** 先尝试本会话从该站点得知的名称，然后是应用中常见的约 1,450 个名称。`debug`、`is_admin` 等 32 个开关型参数还会以 `1` 和 `true` 发送。
- **Headers** 尝试服务器和框架会读取的约 100 个请求头，例如 `X-Forwarded-Host`。缓存不会把这些响应留给其他人。
- 如果查询参数的值是字段列表，例如 `expand=tags,uploader`，还会加上已捕获 JSON 响应中的其他字段（最多 30 个）发送。对话框会说明加到哪个参数。
- 用于登录的名称，以及 `delete` 这类表示操作的名称，都不会发送。

一个请求带上许多名称，每个名称都有一个随机值，例如 `7-k3f0a9c41b7d2e85`。应用可能会为你的账号保存 `lang` 或 `per_page` 这类参数的值。请求中的密码、PIN 或验证码每次都会发送，可能锁定账号，与 [Check inputs](#checking-the-values-of-a-request) 相同。

一个名称必须五次都有同样的效果，而单独放在另一个请求中的编造名称没有效果，才算数。点击它所在的行，可在 HTTP 历史中打开对应的请求；查询参数的名称旁有 **Check inputs**，可用该请求继续检查。在终端中，使用 `sniper-cli findings check-inputs --request`，并传入该名称的 `number`。可能的结果有：

- `include_deleted changes the answer`，或 `debug=1 changes the answer`。
- `lang comes back in the page`：它的值出现在页面中，请查看该值是如何转义的。
- `expand also takes owner: password_hash, totp_secret and 4 more fields`：列表中加上 `owner` 后，响应会出现这些字段。它们的值在点击该行打开的请求中。
- `X-Forwarded-Prefix comes back in the page, and the cache gives that page to others`：如果响应显示有缓存，会把该请求头再发送一次，地址中带有随机名称；然后在未登录状态下不带该请求头请求同一地址，而缓存仍返回了含有该值的页面。

**Findings** 中有一条 Info 发现项列出查询参数的全部名称，另有一条列出请求头的名称。缓存会给其他人的页面另有一条 Medium 发现项。以后再次运行时，只要没有中途停止，新结果就会替换同类的发现项。

它无法判断的情况：

- 只有放在一起才有效果的名称不会列出。可能有这样的名称时，结果会说明。
- 如果页面会自行变化，变化的部分和所有数字都不计入比较。如果页面中保持不变的部分不到一半，就只比较状态码。
- 如果服务器拒绝所有不认识的名称，则什么也找不到。
- 对于列表，只报告出现在该字段之下，或该字段的 ID 所指对象的列表中的新字段。应用放在别处的字段不会报告。
- 如果响应显示有缓存，会先确认缓存是否区分地址中的名称，不区分时运行就会结束。需要多次请求后才保存的缓存，或轮流响应的多个缓存，仍可能把对猜测的响应返回给其他人。

收到 429 或 503 时运行结束；连续三个请求没有响应，或得到的页面与之前不同（例如防火墙返回的页面）时，也会结束。

可以使用 `sniper-cli`，也可以交给 Agent：

```bash
sniper-cli findings guess-parameters --request 12 --dry-run
sniper-cli findings guess-parameters --request 12 --yes
sniper-cli findings guess-parameters --request 12 --in headers --yes
```

### 查找触发回调的请求

开启 OAST 后（**Capture ▸ Settings ▸ OAST**），在 Replay 或 Fuzzer 中右键点击请求，选择 **Insert OAST payload**，新的 payload 会插入光标处，或替换选中的内容。收到回调后，在 **Capture ▸ OAST** 中选中它。数据上方会显示携带该 payload 的请求，例如 `Sent in #123 POST /api/import`，点击即可打开。payload 发送过多次时，每次占一行。BOAST 只给每个会话一个 ID，因此使用它时会列出带有该会话任一 payload 的所有请求。

## 会话在磁盘上的存储位置

每个会话独立保存捕获流量、Scope、Replay 标签页与设置。会话存放在数据目录下：默认为 `~/.sniper`，或由 `SNIPER_DATA_DIR` 指定。`session list` 显示每个会话的 `storage_path`。新建会话初始为空，并立即成为活动会话。位于各工具左侧的会话列表支持单击打开会话，顶栏最左端的按钮可将其收起。重命名会话可在 Session 页面双击名称，或在列表中右键选择 **Rename session** 后按回车，也可执行 `session rename --id <id> --name <name> --yes`。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  session create --name 'orders-api' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session switch --id <id> --yes
```

数据目录包含 `certificates/`、`sessions/`、`runtime-state.json`、`startup-settings.json` 和 `ui-settings.json`。每个会话目录包含 `snapshot.json`、`state.json`、`workspace.json`、`fuzzer.json`、`transactions.ndjson`、`transactions.meta.ndjson` 以及两个 `.journal` 文件。用到相应功能时，保存的登录在 `sign-ins.json` 中，Agent 面板的对话在 `agent.json` 中，中继的连接在 `tcp-history/` 中。Sniper 按字节偏移量从 `transactions.ndjson` 回读正文，因此切勿在 Sniper 运行期间直接编辑这些文件。

## CLI 返回的数据

捕获记录按原样存储，不做任何脱敏。`capture http get` 会把 Cookie、`Authorization` 请求头和请求正文交给接收其输出的任何对象，例如日志文件、粘贴的片段或编程 Agent。哪些数据可以离开本机，由你自己决定。

本地 API 在默认回环地址上不设认证，因此以你当前用户身份运行的任何进程都能读取捕获内容。如果 `SNIPER_UI_ADDR` 绑定了非回环地址，其他主机上的客户端需要提供 Sniper 启动时打印的一次性引导令牌。

不传 `--api` 时，`sniper-cli` 会连接数据目录中 `runtime-state.json` 指向的实例：设置了 `$SNIPER_DATA_DIR` 时使用该目录，否则使用默认目录，而默认目录中的实例未必是你启动的那一个。同时运行多个实例时，请显式传入 `--api`。

## 能力边界

- Sniper 只能捕获走代理的客户端流量。
- 启用证书固定（certificate pinning）的应用会拒绝 Sniper 的根 CA。在 **Capture ▸ Settings** 的 **TLS passthrough** 中加入其主机名，即可不解密直接透传。客户端直接连接 IP 地址时也有效，按它在 TLS 中请求的名称匹配。列表中写 IP 地址时，该地址上的所有名称都会透传，包括 **Out of scope** 中的，因为 Sniper 不读取这条隧道。HTTP 历史中请求数旁的 **hosts not read** 会列出应用拒绝证书或断开连接的主机，每个主机都有一个透传按钮。`sniper-cli capture http unread` 输出同一列表。
- MITM 路径面向客户端侧使用 HTTP/1.1，只提供 HTTP/2 的客户端（如 gRPC 客户端）除外。因此不适合排查浏览器的 HTTP/2 专有问题。
- `sniper-cli manifest` 列出 CLI 支持的全部操作；历史视图的 In scope 开关和 Tools 标签页不在其中。
- 被动扫描的 Findings 只来自已捕获的流量，不会自行爬取或探测目标。同一主机、端点或值的同类问题只列出一条，并链接到首次出现的请求。

## 清理环境

停止临时实例并删除对应的 `SNIPER_DATA_DIR`，即可清除其抓包记录、根 CA 和会话文件。少数命令会写入数据目录之外：`sniper-cli skills install` 会写入 Claude 和 Codex 的技能目录，`SNIPER_INSTALL_CLI_PATH=1` 会修改你的 shell 配置文件。

<!-- {% endraw %} -->
