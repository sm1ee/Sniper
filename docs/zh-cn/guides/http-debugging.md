# 使用 Sniper 调试 HTTP

[English](../../guides/http-debugging.md) · [한국어](../../ko/guides/http-debugging.md) · [日本語](../../ja/guides/http-debugging.md) · **简体中文** · [Español](../../es/guides/http-debugging.md)

Sniper 是一个拦截代理。本指南说明如何查看客户端经由它发出的请求、收到的响应，以及修改请求后的结果。桌面 UI 与 `sniper-cli` 驱动的是同一个运行中进程。

安装方法见 [README.zh-CN.md](../../readme/README.zh-CN.md)，设计细节见 [architecture.md](../architecture.md)。

## 启动 Sniper

`sniper-desktop` 是带窗口的桌面应用，代理在进程内运行；`sniper` 是无窗口的同一服务端。两者默认在 `127.0.0.1:8080` 接收代理流量。`sniper` 在 `127.0.0.1:23001` 提供 UI 和本地 API；`sniper-desktop` 每次启动默认选取空闲端口（除非设置了 `SNIPER_UI_ADDR`），可在 **Settings ▸ Runtime** 的 **UI listener** 处查看。

Sniper 会锁定其数据目录，若在同一目录启动第二个实例，进程会退出并报错 `another Sniper runtime is already using data dir ...`。请使用独立的数据目录和端口启动临时实例来演练以下步骤，不要动你正在使用的会话。下面的临时实例 UI 位于 `http://127.0.0.1:18901`。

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
from http.server import BaseHTTPRequestHandler, HTTPServer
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

HTTPServer(("127.0.0.1", 18911), Upstream).serve_forever()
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

当代理监听在非回环地址时，来自另一台机器的客户端会被禁止访问 Sniper 本身监听的所有端口——包括 UI、代理以及预设代理浏览器的 DevTools 端口——无论指向本机哪个地址。落在这些端口上的主机名同样会被拒绝，例如代理在 8080 时，该客户端访问 `http://example.com:8080` 会失败。若需访问这类站点，请把代理换到其他端口。

<a id="or-open-a-browser-that-is-already-wired"></a>
### 或直接打开已配好代理的浏览器

Sniper 也可以直接启动一个配好代理和证书的浏览器：点击顶栏或空历史记录中的 **Open browser**。旁边的下拉箭头列出已安装的浏览器、标出当前默认项，并提供 **Make default**；**More browsers…** 显示其余浏览器及其安装链接。另有两项复选框仅对本次启动生效：**Let an agent drive it**（`--agent`）和 退出浏览器时即删除的 **Throwaway profile**（`--fresh`）。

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

每种浏览器在 `<SNIPER_DATA_DIR>/browser-profiles/<browser>` 下维护一份配置文件。在 Sniper 打开的窗口里登录一次，只要数据目录不变且未传 `--fresh`，后续启动就会复用该登录态。Sniper 不会从其他配置文件复制登录信息。如果站点反复要求登录，请比对两次启动时 `chrome://version` 中的配置文件路径。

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
- 新浏览器也会向厂商通信（更新检查、实验配置、崩溃上报），新建配置文件首次启动时尤其明显。在历史记录中按目标主机过滤即可隐藏这些流量。

## 将流量转发到上游代理

在 **Capture → Settings** 中打开 **Proxy chain**，填入上游代理地址（如 `http://127.0.0.1:8081` 或 `socks5h://127.0.0.1:1080`）以及可选的用户名和密码。之后捕获流量、Replay、Fuzzer 和 Sequence 都会经由该代理发出。如果上游代理失败，请求直接失败，Sniper 不会回退为直连。列在 **Connect directly to** 下的主机（Scope 匹配模式，例如 `*.example.com`）将跳过代理链。

该设置按会话保存，密码写入磁盘上的会话文件。`sniper-cli capture proxy` 读取当前配置，`sniper-cli capture proxy --stdin --yes` 从 JSON 覆盖配置，字段包括 `enabled`、`url`、`username`、`password` 和可选的 `bypass_hosts` 数组。

## 查看捕获到的请求

在 UI 中，**Capture** 标签下的 **HTTP** 子标签显示符合当前过滤条件的记录。抓包开关有三种状态：

- **Capturing**：HTTP 捕获已开启。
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

`capture http list` 还支持 `--host`、`--method`、`--status`、`--status-range`、`--mime`、`--since`、`--query`，以及返回分页信息的 `--page`。`--query` 只匹配请求元数据：方法、主机、路径、状态码和 MIME 类型。要在请求/响应头或正文中查找内容，请使用搜索命令：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http search --value A-1 --side request-body
```

命中结果按事务分组，每条附带 `side`、`offset` 和 `context`。仅当 `complete` 为 `true` 时，空结果才代表确实不存在该值；否则 `stopped_by` 会说明是触发了 `--max-matches` 还是 `--byte-budget` 上限。`unsearchable` 是正文无法读取的事务数，`partly_searched` 是正文在捕获上限处被截断或仍处于压缩状态的事务数。搜索从最新的事务开始。

## 查看单条事务详情

在 UI 中点击任意一行即可打开详情面板。从 CLI 查看：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id>
```

返回对象包含 `method`、`scheme`、`host`、`path`、`status`、`duration_ms`，以及 `request` 和 `response` 对象，各自含 `headers`、`body_preview`、`body_size`、`body_encoding`、`content_type` 和 `preview_truncated`。

包含多个成员的 gzip 正文会整体解压。若其中某个成员损坏，或解压结果超出 16 MiB 上限，Sniper 会保留原始编码字节而不返回截断结果。`body_size` 始终是线上传输大小；解压后的正文会额外带上 `decoded_body_size` 和 `content_decoded`。在此改动之前捕获的记录保留原有预览，重新抓包即可看到完整解压内容。

## 渲染响应

HTTP 历史、Replay 和 Fuzzer 结果中的 **Render** 标签页会在沙盒 iframe 中渲染 HTML 和图片，默认禁用脚本、表单、链接和网络访问。打开 **Settings ▸ Display ▸ Load images, styles and fonts in Render** 后，它会经由 Sniper 和代理链拉取页面引用的图片、样式表和字体。这些请求会发往目标站点及页面引用的任何其他主机，且不会记入 HTTP 历史。脚本始终不会执行。

## 在历史记录中查看 Findings

在 HTTP 视图打开 **Findings**（或在 Findings 中打开 **Mark in HTTP**）后，带发现项的请求会在 Notes 列显示严重级别徽章、套用行底色（可在 Settings ▸ Display 调整，且支持按颜色筛选），并高亮证据。你自己设置的备注或颜色标签优先级更高。

## 信任根 CA 及其影响

Sniper 通过终结 TLS 来读取 HTTPS 流量。它在首次运行时生成一个根 CA，保存在数据目录中，并在流量到达时动态为每个主机签发证书。可通过代理内置主机 `sniper` 获取根证书：

```bash
curl -s -x http://127.0.0.1:18902 http://sniper/cert/root.pem -o /tmp/sniper-doc-root-ca.pem
openssl x509 -in /tmp/sniper-doc-root-ca.pem -noout -subject -issuer -dates
```

在走代理的浏览器中打开 `http://sniper`（或 `https://sniper`），页面提供 **Download PEM** 和 **Download DER** 按钮。DER 格式也可从 `http://sniper/cert/root.der` 或本地 API 的 `/api/certificates/root.der` 下载。在桌面 UI 中，**Settings ▸ Runtime ▸ Certificate authority ▸ Open folder** 可直接打开存放证书的目录。

任何信任该根 CA 的设备都会接受持有其私钥者为*任意*主机签发的证书，而该私钥明文存放在你的数据目录中。只在测试机上信任它，测试结束后及时移除。

不信任该根证书的客户端会连接失败；curl 会报错 `SSL certificate problem: self signed certificate in certificate chain`。传入 `--cacert /tmp/sniper-doc-root-ca.pem` 可仅针对单条 curl 命令信任根 CA。解密后的 HTTPS 请求会像普通请求一样显示在历史记录中，旁边伴随一条对应隧道的 `CONNECT` 记录。

## 按 Scope 过滤

在 UI 中，**Scope** 标签页在已捕获主机和路径旁列出包含规则与排除规则。HTTP 历史上方的 **In scope** 按钮用于将表格过滤到作用域内。从 CLI 配置：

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
- 规则中的端口和路径会被丢弃：`127.0.0.1:18911/api/*` 实际保存为 `127.0.0.1`。
- 非 ASCII 名称按浏览器发送的形式保存：`bücher.example.com` 保存为 `xn--bcher-kva.example.com`。
- 一行可以写多个主机，用逗号或空格分隔。
- 不含主机的行以及 `192.0.2.0/24` 这样的网段会被拒绝，此时不保存任何内容。

本地 API 支持用 `in_scope_only` 筛选，但 `capture http list` 没有对应参数，请改用 `--host` 过滤。

## 修改并重放请求

在 UI 中右键点击历史记录的一行，选择 **Send to Replay**（⌘R），在 Replay 标签页编辑原始请求，点击 **Send**。CLI 对应同样的三步：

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

对于 multipart 文件上传等非文本正文，Replay 和 Intercept 会按每字节一个字符显示（与 Burp 的 Raw 视图一致）。原地修改 `filename="a.png"`，其余未动字节会原封不动发出。空白 Replay 标签页和标签菜单中的 **Import cURL** 支持解析 `-F` 表单；它不读取本地文件，因此 `@file` 或 `<file` 形式的分段内容会保持为空。

在 `replay open` 和 `replay update` 上传入 `--host`、`--port`、`--scheme` 可在不改动请求 `Host:` 头的情况下修改连接目的地。`Host:` 为 IP 地址的请求只能通过 HTTP/1.1 发往其他目标。

通过 `--request-file` 或 `--stdin` 读入的请求本身不含协议方案（scheme）。此时传入 `--scheme`，或给 `--host` 传入带协议的 URL，只是补全协议而非覆盖目标。只要 `--host` 和 `--port` 与请求中的 `Host:` 头一致，这类请求就可以通过明文 HTTP 发往 `127.0.0.1`。

在 `replay open` 和 `replay update` 中使用 `--label` 可以给标签页命名，方便连续发送多个测试请求的 Agent 标注每条请求的用途：`replay update --tab-id <tab-id> --label "closed orders" --yes`。传入 `--label ""` 清除名称。仅修改标签名的操作也适用于已保存的 WebSocket 标签页，不会发送请求。标签名会折叠连续空白并限制在 80 个字符以内。将 `--label` 与请求正文或目标参数合用时，目标必须是 HTTP 标签页。

同样的命令加上 `--group` 会把标签页放进该名称的分组，名称不存在时会新建分组：`replay open --request-file login.txt --group "login" --yes`。传入 `--group ""` 会把标签页移出分组。仅支持 HTTP 标签页。在应用中，右键点击标签页即可移入分组，也可以直接拖进去；点击分组名可折叠。用 Cmd+点击（Windows 和 Linux 为 Ctrl+点击）或 Shift+点击可选中多个标签页一起移动。

## 会话在磁盘上的存储位置

每个会话独立保存捕获流量、Scope、Replay 标签页与设置。会话存放在数据目录下：默认为 `~/.sniper`，或由 `SNIPER_DATA_DIR` 指定。`session list` 显示每个会话的 `storage_path`。新建会话初始为空，并立即成为活动会话。位于各工具左侧的会话列表支持单击打开会话，顶栏最左端的按钮可将其收起。重命名会话可在 Session 页面双击名称，或在列表中右键选择 **Rename session** 后按回车，也可执行 `session rename --id <id> --name <name> --yes`。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  session create --name 'orders-api' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session switch --id <id> --yes
```

数据目录包含 `certificates/`、`sessions/`、`runtime-state.json`、`startup-settings.json` 和 `ui-settings.json`。每个会话目录包含 `snapshot.json`、`state.json`、`workspace.json`、`transactions.ndjson`、`transactions.meta.ndjson` 以及两个 `.journal` 文件。Sniper 按字节偏移量从 `transactions.ndjson` 回读正文，因此切勿在 Sniper 运行期间直接编辑这些文件。

## CLI 返回的数据

捕获记录按原样存储，不做任何脱敏。`capture http get` 会把 Cookie、`Authorization` 请求头和请求正文交给任何接收其输出的对象——日志文件、粘贴片段或编程代理。哪些数据可以离开本机，由你自己决定。

本地 API 在默认回环地址上不设认证，因此以你当前用户身份运行的任何进程都能读取捕获内容。如果 `SNIPER_UI_ADDR` 绑定了非回环地址，其他主机上的客户端需要提供 Sniper 启动时打印的一次性引导令牌。

不传 `--api` 时，`sniper-cli` 会连接默认数据目录中 `runtime-state.json` 指向的实例，这未必是你刚启动的那一个。同时运行多个实例时，请显式传入 `--api`。

## 能力边界

- Sniper 只能捕获走代理的客户端流量。
- 启用证书固定（certificate pinning）的应用会拒绝 Sniper 的根 CA。在 **Capture ▸ Settings** 的 **TLS passthrough** 中加入其主机名，即可不解密直接透传。HTTP 历史中请求数旁的 **hosts not read** 会列出应用拒绝证书或断开连接的主机，并可在那里直接透传。`sniper-cli capture http unread` 输出同一列表。
- MITM 路径面向客户端侧使用 HTTP/1.1，只提供 HTTP/2 的客户端（如 gRPC 客户端）除外。因此不适合排查浏览器的 HTTP/2 专有问题。
- `sniper-cli manifest` 列出 CLI 支持的全部操作；历史视图的 In scope 开关和 Tools 标签页不在其中。
- Findings 仅来自对已捕获流量的被动扫描，不会自行爬取或探测目标。同一主机、端点或值的同类问题只列出一条，并链接到首次出现的请求。

## 清理环境

停止临时实例并删除对应的 `SNIPER_DATA_DIR`，即可清除其抓包记录、根 CA 和会话文件。少数命令会写入数据目录之外：`sniper-cli skills install` 会写入 Claude 和 Codex 的技能目录，`SNIPER_INSTALL_CLI_PATH=1` 会修改你的 shell 配置文件。
