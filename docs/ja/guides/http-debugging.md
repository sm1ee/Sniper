# SniperでのHTTPデバッグ

<!-- {% raw %} so that Pages shows two braces as they are -->

[English](../../guides/http-debugging.md) · [한국어](../../ko/guides/http-debugging.md) · **日本語** · [简体中文](../../zh-cn/guides/http-debugging.md) · [Español](../../es/guides/http-debugging.md)

Sniperはインターセプトプロキシです。このガイドでは、クライアントが送信したリクエストと返ってきたレスポンスを確認する方法、およびリクエストを変更して再送する手順を説明します。デスクトップUIと `sniper-cli` は同じ実行中プロセスを操作します。

インストール方法は [README.ja.md](../../readme/README.ja.md)、設計は [architecture.md](../architecture.md) を参照してください。

## 起動する

`sniper-desktop` はプロキシを同一プロセス内で動かすウィンドウ付きアプリです。`sniper` はウィンドウなしの同一サーバーです。どちらも `127.0.0.1:8080` でプロキシトラフィックを受け付けます。`sniper` は `127.0.0.1:23001` でUIとローカルAPIを提供します。`sniper-desktop` は `SNIPER_UI_ADDR` が未設定の場合、起動ごとに空きポートを割り当て、**Settings ▸ Runtime** の **UI listener** に表示します。

Sniperはデータディレクトリをロックするため、同じディレクトリで2つ目を起動すると `another Sniper runtime is already using data dir ...` で終了します。以下の手順は自身のセッションではなく、専用のディレクトリとポートを指定した使い捨てインスタンスで試してください。この例ではUIが `http://127.0.0.1:18901` で開きます。

以下のコマンドはリリースビルドを使います。先にソースのチェックアウトで `cargo build --release --bins` を実行してください。インストール版を使う場合は、`./target/release/sniper-cli` を `sniper-cli` に、`./target/release/sniper` をmacOSでは `sniper-server`、それ以外では `sniper` に読み替えてください。

```bash
SNIPER_DATA_DIR=/tmp/sniper-doc-http \
SNIPER_UI_ADDR=127.0.0.1:18901 \
SNIPER_PROXY_ADDR=127.0.0.1:18902 \
  ./target/release/sniper &

until curl -s -o /dev/null -m 1 http://127.0.0.1:18901/api/runtime; do sleep 0.2; done
```

テストトラフィックは他者のサイトではなく、一時的なローカルサーバーへ送ります。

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

## 別のマシンからUIを開く

UIアドレスにループバック以外（`192.168.1.10` や全インターフェース対象の `0.0.0.0` など）を指定すると認証が有効になります。

```bash
SNIPER_DATA_DIR=/tmp/sniper-headless \
SNIPER_UI_ADDR=192.168.1.10:23001 \
  cargo run --bin sniper
```

他ホストのクライアントは、Sniperが起動時に出力するワンタイムのブートストラップトークン付きURLを開きます。UIは平文HTTPのため、信頼できないネットワーク経由ではSSHトンネルか認証付きTLSリバースプロキシを使ってください。

## クライアントをプロキシに向ける

macOS・Windowsのシステムネットワーク設定、またはブラウザのプロキシ拡張機能でHTTPプロキシを `127.0.0.1:8080` に設定します。curlでは `-x` を使います。

```bash
unset http_proxy HTTP_PROXY https_proxy HTTPS_PROXY all_proxy ALL_PROXY no_proxy NO_PROXY

curl -s -x http://127.0.0.1:18902 'http://127.0.0.1:18911/api/orders?status=open'
curl -s -x http://127.0.0.1:18902 -X POST http://127.0.0.1:18911/api/orders \
  -H 'content-type: application/json' -d '{"sku":"A-1"}'
```

`unset` は重要です。`no_proxy` にループバックが含まれているとcurlが `-x` を無視し、Sniperには何も記録されません。

プロキシがループバック以外で待ち受けている場合、別マシンからのクライアントはSniper自身が待ち受けているすべてのポート（UI、プロキシ、設定済みブラウザのDevToolsポート）への接続を拒否されます（このマシンの全アドレスが対象）。同じポート番号を指定したホスト名への接続も拒否されるため、Sniperのプロキシが8080番にある間、別マシンからは `http://example.com:8080` へ接続できません。そのようなサイトへアクセスするにはプロキシを別ポートへ移してください。

<a id="or-open-a-browser-that-is-already-wired"></a>
### 設定済みのブラウザを開く

Sniperから、プロキシと証明書が設定済みのブラウザを直接開けます。トップバーまたは空の履歴画面にある **Open browser** をクリックします。横の矢印メニューにインストール済みのブラウザが表示され、既定ブラウザの印と **Make default** があります。**More browsers…** で残りのブラウザとインストール用リンクが表示されます。チェックボックスの **Let an agent drive it**（`--agent`）と **Throwaway profile**（`--fresh`、ブラウザの終了時に削除）は、その回の起動にだけ適用されます。

CLIからの実行例：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser open --browser chrome --agent --yes
```

`capture browser list` は、インストール有無にかかわらずそのプラットフォームでSniperが認識する全ブラウザを一覧表示します。`"default": true` は無指定時に開くブラウザ、`"preferred": true` は保存済みの選択を示し、falseの項目は省略されます。未インストールのブラウザには `"installed": false` とベンダーのダウンロードページ `install_url`（メニューの **Install** リンク）が入ります。egoのコマンドやエージェントスキルなど不足している要件がある場合は、確認先を示す `hint` が返ります。Sniperがブラウザやスキルをインストールすることはありません。

`capture browser prefer --browser <name|auto> --yes` はユーザー単位で既定ブラウザを保存し、`auto`（メニューの **Use auto**）で解除します。`--browser` には `chrome`、`edge`、`brave`、`chromium`、`ego`、`aside`、`browseros-neo` を指定できます。未設定時は ego、Aside、BrowserOS neo、Chrome、Edge、Brave、Chromium の順で最初にインストール済みのブラウザを開きます。保存したブラウザがアンインストールされている場合は同じ順でフォールバックし、`warnings` にその旨を出力します。

アクティブでないセッション用に開いたブラウザは専用のプロファイルを使うため、サインアウトした状態で起動します。**Open browser** メニューの **Share sign-ins**（`capture browser share-sign-ins --enabled true --yes`）をオンにすると、同じ種類のSniperブラウザすべてのCookieを持って起動します。どれか1つでサインインすれば、次に開くブラウザもサインイン済みになります。同じCookieが複数のブラウザにある場合は、最後に更新されたものを使います。Windowsと、`sqlite3` コマンドのないLinuxでは、最後にCookieを保存したブラウザの分だけを使います。2つのチェックボックスと違い、このスイッチは保存されます。コピーは起動時にディスク上のCookieから行います。ChromiumがCookieをディスクに書き込むのは約30秒ごとです。起動後のサインインはそのウィンドウにだけ残り、ローカルストレージはコピーしません。2人のユーザーとしてテストするにはブラウザを分ける必要があるため、既定はオフです。`capture browser open` の結果はウィンドウの色（`color`、`color_name`）を示し、`session port list` はセッションごとの色（`browser_color`、`browser_color_name`）を示します。ego lite 0.6.5以降はウィンドウに色が表示されません。egoを操作するエージェントは、代わりにタスクスペースにセッション名を付けます。

| ブラウザ | プラットフォーム | エージェントからの操作手段 |
|---|---|---|
| Chrome, Edge, Brave, Chromium | macOS, Windows, Linux | DevToolsプロトコル（Playwright, chrome-devtools-mcp） |
| [ego](https://lite.ego.app/) | macOS | ego独自のCLIとエージェントスキル |
| [Aside](https://aside.com/) | macOS, Windows | AsideのCLI REPL |
| [BrowserOS neo](https://docs.browseros.com/neo/install) | macOS, Windows | 専用MCPサーバー |

`capture browser open` はプロセスを起動するため、`--yes`（リクエスト確認のみなら `--dry-run`）が必要です。レスポンスに接続方法が返ります。

```json
{"browser":"chrome","driver":"cdp","control":{"driver":"cdp","endpoint":"http://127.0.0.1:53469"},
 "fresh":false,"pid":39189,"profile_dir":"…/browser-profiles/chrome",
 "proxy":"127.0.0.1:18902","url":"about:blank"}
```

起動したブラウザには次が適用されます。

- そのブラウザプロセスのみにプロキシとSniperのルートCAを適用。OSや証明書ストアには何も追加しません。
- ループバック通信もプロキシ経由にするため、ローカルアプリも履歴に記録されます（Chromiumは既定で `localhost` と `127.0.0.1` を直接接続します）。
- 普段使いとは別の専用プロファイルを使用。`--fresh` ではブラウザ終了時に削除される使い捨てプロファイルを使います（macOSでは最後のウィンドウを閉じてもアプリ自体は終了しません）。
- `--agent` を付けた場合のみDevToolsポートを開放。このポート経由で任意のローカルプロセスがログイン済みブラウザを操作できます。BrowserOS neoでは代わりに独自のサーバーが有効になります。egoとAsideにはポートがなく、`control` は常に返ります。

#### 起動をまたいでログインを保持する

各ブラウザのプロファイルは `<SNIPER_DATA_DIR>/browser-profiles/<browser>` に1つ保持されます。Sniperから開いたウィンドウで一度サインインすれば、同じデータディレクトリを使い `--fresh` を付けない限り次回以降もログイン状態が引き継がれます。ほかのSniperプロファイルからログイン情報をコピーするのは、**Share sign-ins** がオンの間だけです。サインインを繰り返し求められる場合は、起動間で `chrome://version` のプロファイルパスを比較してください。

一度限りのクリーンなテストには `--fresh` を使います（保存済みプロファイルは維持されます）。ログインを消すには、Sniperが開いたブラウザ内でサイトデータを削除してください。Sniper側に独自のリセット機能はありません。サインインが繰り返される問題の切り分けで、サイトデータやAsideのパスワード保管庫を削除しないでください。

Asideとegoには独自のアカウント画面や初回案内があります。

- SniperはAsideのアカウント画面をスキップしません。Asideはアカウントなしのローカルプロファイルに対応しています（[changelog](https://docs.aside.com/changelog/native)、v1.0.728.1）が、[内蔵AIモデル](https://docs.aside.com/help/ai) にはアカウントが必要です。再起動後にオンボーディングが再表示される場合はバージョンを確認してください（v1.0.922.1で修正済み）。`aside` CLIは別系統でサインインし（`aside account status`）、Sniperはその認証情報に触れません。
- egoのエージェント連携を使う前に、初回オンボーディングを完了させてください。これにより `ego-browser` コマンドが登録されます（[quick start](https://lite.ego.app/document/en/docs/quick-start)）。SniperはegoのSpaceを作成しません。egoの [native API](https://github.com/citrolabs/ego-lite/blob/main/docs/native-bindings-api.md) でSpaceを作るエージェントは、名前が重複し得るため数値IDで参照してください。完了済みのSpaceはユーザーの所有物であり、自動で引き継がないでください。

#### ブラウザごとの操作方式

ブラウザに応じて `driver` が決まり、レスポンスの `control` に接続方法が入ります。

| | `chrome`, `edge`, `brave`, `chromium` | `ego` | `aside` | `browseros-neo` |
|---|---|---|---|---|
| `driver` | `cdp` | `ego-cli` | `aside-cli` | `browseros-mcp` |
| `control` | `{"driver":"cdp","endpoint":"http://127.0.0.1:<port>"}` | `{"driver":"ego-cli","server_name":"…","command":"ego-browser --ego-server-name=… nodejs -e '<script>'"}` | `{"driver":"aside-cli","command":"aside repl '<code>'"}` | `{"driver":"browseros-mcp","endpoint":"http://127.0.0.1:<port>/mcp"}`（`--agent` 指定時） |
| エージェント操作 | 別途用意したCDPクライアント | 組み込み | 組み込み（REPL経由） | 組み込み（MCP経由） |
| `@ref` 付きスナップショット、ユーザー引き継ぎ、可視カーソル | なし | あり | 記載なし | 記載なし |
| プラットフォーム | macOS, Windows, Linux | macOS | macOS, Windows | macOS, Windows |
| マシン上の前提 | なし | ego lite、コマンド、エージェントスキル | Asideと `aside` コマンド | BrowserOS neo |

ブラウザ名を指定せずに起動するエージェントは、DevToolsエンドポイントを決め打ちせず、レスポンスの `driver` と `control` を読んでください。

`cdp` では、Playwrightの `connectOverCDP` や `--browserUrl` を付けた `chrome-devtools-mcp` など、任意のCDPクライアントを `control.endpoint` へ接続します。Sniperには同梱されていません。

`ego-cli` ではego自身のエージェントスキルを使い、すべての `ego-browser` コマンドに `control` のサーバー名を渡します。

```bash
ego-browser --ego-server-name=sniper-18902-3f2a9c1d nodejs -e '
const task = await taskSpace("check the menu");
const page = task.page("p1");
await page.goto("https://example.com/", { timeout: 40000 });
console.log(String(await page.snapshot()));
' 2>&1
```

- サーバー名を省略すると普段のego（プロキシなし）が操作され、何もキャプチャされません。egoのスキルにはこのフラグの記載がありません。
- `ego-browser nodejs` 内の `console.log` はstderrへ出力されstdoutは空になります。`2>&1` で読み取ってください。`2>/dev/null` を使う準備完了チェックは成功しません。
- 人間と同様にクリック操作を行います。スナップショットを取得し、`@ref` または `loc=` ロケータで要素を選んで `page.click` し、`waitForURL` または再スナップショットを実行します。`page.goto` ではクリック時のサイト側スクリプトが走らず、別のリクエストになります。

`aside-cli` では、Aside自身のアシスタント（`aside "<task>"`、`aside exec`）ではなく、`aside repl '<code>'` で決定的なステップを実行します。`aside` コマンドは起動中のどのAsideにも接続するため、事前に他のAsideを終了しないと何もキャプチャされません。SniperはAsideの共有デーモン（`127.0.0.1:21420`）への通信を直接通すため、アカウントやパスワード管理の通信は履歴に入りません。プロファイルの初回起動時は指定ページが開かないため、再度開いてください。

`browseros-mcp` では `--agent` を付けて起動し、MCPクライアント（Streamable HTTP）を `control.endpoint` へ接続します。`--agent` なしではサーバーが起動しません。有効時はすべてのネットワークインターフェース（既定ポート9010と9011）でも待ち受けます。またループバック上でDevToolsポート（既定9110）を常に開きますが、Sniper側で無効化はできません。ページからこのサーバーへの呼び出しは履歴に入りません。`--fresh` プロファイルでは `control` の代わりに警告が返ることがあります。新しいサーバーが共有データベース `~/.browserclaw` を更新した後は同梱サーバーがそれを開けないためです。新しいサーバーを保持する永続プロファイルを使ってください。

#### もう一度開くとき・上限・警告

- 同じプロファイルでブラウザが起動中のまま再度開くと、そのブラウザに新しいウィンドウを開きます（`"reused": true`）。
- 起動中のブラウザが別のプロキシ向けに起動されていた場合、または今回要求したDevToolsポートなしで起動されていた場合は拒否され、理由が返ります。ブラウザを完全終了して開き直す（必要なら `--agent` 付き）か、`--agent --fresh` で別インスタンスを開いてください。
- 異なるブラウザは並行起動できます。`--fresh` ブラウザは同時に最大8つまで開けます。
- プロキシがループバック以外で待ち受けている間は、ローカルポートへ転送され得るためDevToolsポートは拒否されます。この検査はブラウザ起動時にのみ行われるため、プロキシをループバック以外へ変更する前にDevToolsポート付きブラウザを終了してください。
- ブラウザの起動失敗や即終了は、出力末尾とともに `warnings`（UIではトースト）へ報告されます。永続プロファイルでは全出力が `sniper-launch.log` に残ります。
- 新しいブラウザは、主に新規プロファイルの初回起動時に、ベンダーとも通信します（更新や独自のサインイン状態など）。Sniperはその大半を止めた状態で起動し、残りはHTTPの一覧で非表示にします。表示するには **Filter** の **Hide browser requests** のチェックを外します。非表示にするのは、ページが出したものではないとヘッダーから分かるリクエストです。平文HTTPではブラウザがこのヘッダーを付けないため、一部は表示されたままになります。Scopeに書いたホスト宛てのリクエストと、Electronアプリのリクエストは常に表示されます。
- Sniperが試したものを除いて、アプリが送ったものだけを読むには、同じ場所の **Show requests sent by checks** のチェックを外します。検査、Fuzzer、Active Scanが送ったリクエストが一覧から外れます。

## 別のプロキシ経由で転送する

**Capture → Settings** で **Proxy chain** を有効にし、上流プロキシ（`http://127.0.0.1:8081` や `socks5h://127.0.0.1:1080` など）と任意のユーザー名・パスワードを入力します。キャプチャ対象トラフィック、Replay、Fuzzer、Sequenceがすべてそこを経由します。上流プロキシが失敗するとリクエストも失敗し、直接接続へフォールバックしません。**Connect directly to** に指定したホスト（`*.example.com` などのスコープパターン）はチェーンを迂回します。

設定はセッション単位で保持され、パスワードはディスク上のセッションファイルに保存されます。`sniper-cli capture proxy` で設定を読み取り、`sniper-cli capture proxy --stdin --yes` で `enabled`、`url`、`username`、`password`、任意の `bypass_hosts` 配列を含むJSONから上書きできます。

## ホストを別のサーバーへつなぐ

ステージングサーバーやCDNの背後にあるオリジンを、サイトの名前のままテストするには、**Capture → Settings** の **Connect elsewhere** にホストを追加します。ホストはScopeと同じ形式（`app.example.com` や `*.example.com`）で、接続先は `192.0.2.10` や `staging.example.com:8443` のように書きます。接続先のポートを省略すると、元のポートのまま接続します。1つのホストに複数の項目が一致する場合は、先頭の項目を使います。接続先に書いたサーバーをもう一度この一覧で探すことはありません。

変わるのは接続先だけで、セッションが送るすべての通信に適用されます。`Host`、TLSのサーバー名、証明書の検証は元のホストのままです。HTTPの行も元のホストで表示され、`Connected to 192.0.2.10:8443` のようなメモが付きます。ReplayのWebSocketタブとReconジョブにも同じメモが付きます。Scopeも元のホストで判定します。プロキシチェーンには、平文HTTPの場合も新しいサーバーへのトンネルを要求します。**Connect directly to** と照合するのも新しいサーバーです。TCPリスナーのターゲットは変わりません。

```bash
sniper-cli capture connect-elsewhere set --entry app.example.com=192.0.2.10 --yes
sniper-cli capture connect-elsewhere get
```

`set` は一覧全体を置き換えます。`--entry` は繰り返し指定でき、`--clear` は一覧を空にします。

## リクエストの到着を確認する

UIでは **Capture** タブの **HTTP** サブタブに、現在のフィルタに一致する記録が表示されます。記録中は **Capture** スイッチがオンです。それ以外の状態はスイッチの横に次のように表示されます。

- **Paused**：HTTPキャプチャが無効。トラフィック自体は通過します。
- **Capture unconfirmed**：明示的なキャプチャ切替の結果を確認できず、記録のオン／オフが不明な状態。ツールチップに最後に確認された状態と次のクリックで送る要求が表示されます。自動リトライは行いません。

CLIでの確認：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http list --limit 10
```

JSON配列が返ります。先ほどの2件のリクエストを要約すると次の通りです。

```
#2 POST   http://127.0.0.1:18911/api/orders -> 200 (3 ms)
#1 GET    http://127.0.0.1:18911/api/orders?status=open -> 200 (8 ms)
```

`capture http list` には `--host`、`--method`、`--status`、`--status-range`、`--mime`、`--since`、`--hide-browser-requests`、`--hide-sent-by-checks`、`--query`、およびページネーションメタデータ用の `--page` を指定できます。`--query` はリクエストのメタデータ（メソッド、ホスト、パス、ステータス、MIMEタイプ）のみを対象にします。ヘッダーやボディ内の値を探すには `search` を使います。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http search --value A-1 --side request-body
```

一致結果はトランザクション単位でまとまり、各項目に `side`、`offset`、`context` が付きます。結果が空であっても、値が存在しないと断言できるのは `complete` が `true` のときだけです。それ以外は `--max-matches` と `--byte-budget` のどちらに達したかが `stopped_by` に入ります。`unsearchable` は本文を読めなかったトランザクションの数、`partly_searched` は本文がキャプチャ上限で切れているか、圧縮されたままか、まだ受信中のトランザクションの数です。検索は新しいトランザクションから順に行います。`url` の対象は、スキームとホストを含むURL全体です。

UIでは、リクエストかレスポンスの中で4〜200文字の値を選択し、右クリックメニューの **Find "…"** を選びます。現在のフィルタに一致するリクエストのうち、その値を含むものがボディも含めて一覧表示されます。件数の横にある **First in #4** を押すと、その中で最も古いリクエストへ移動するので、値がどこから来たのかが分かります。途中で切れたボディや読めなかったボディは検索できません。その場合はボタンのツールチップに表示されます。一致が多すぎるとき、このボタンは表示されません。

## ファイルを取り込む

HTTPの **⋯ ▸ Import…** は、HARファイルと、Burpの **Save items** で保存したXMLファイルからリクエストを取り込みます（最大64 MiB）。1件が1行になり、元の時刻と `Imported` というメモが付きます。Findings、Map、検索は、キャプチャした行と同じように使えます。レスポンスのない項目はレスポンスのない行になり、読み取れなかった項目の件数はメッセージに表示されます。取り込み時には何も送信しません。CLIでは次のように実行します。`--dry-run` を付けると、取り込まれる内容を先に確認できます。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 capture http import traffic.har --yes
```

HARファイル内のWebSocketメッセージは読み込みません。Javaだけが使うタイムゾーン名も解釈できないため、その時刻はこのコンピューターのタイムゾーンのものとして扱います。

**Import…** はAPI定義も取り込めます。対応する形式はOpenAPI 3、Swagger 2.0、Postmanコレクションで、JSONかYAMLで書かれたものです。定義されたエンドポイントは **Map ▸ APIs ▸ Not called** に入ります（[Service Map](../../integrations/service-map.md#api-lists-and-parameters) を参照）。ファイルからAPIのホストが分からない場合、Sniperはベースアドレスを尋ねます（CLIでは `--base`）。GraphQLスキーマ（イントロスペクションの応答のJSON）も取り込めます。その場合は、GraphQLのアドレスを尋ねます。

## リクエストをHARファイルに保存する

リクエストのメニューの **Copy or save ▸ Save as HAR** は、そのリクエストとレスポンスをHAR 1.2のファイルに書き出します。**⋯ ▸ Save list as HAR** は、一覧に表示されているものをすべて書き出します。サインインに使うとSniperが判断した値は、コピーしたレポートと同じように `[hidden]` に置き換わります。ほかの人に渡す前に、ファイルを読んで確認してください。そのような値を探せないボディは省き、その旨をファイルに記録します。省くのは、テキスト、画像、音声、フォントのどれでもないもの、5 MBを超えるもの、レポートにも内容を載せないものです。**Save as HAR with sign-ins** は、すべてをキャプチャしたまま書き出します。どちらの場合も、CONNECTトンネルとWebSocketのメッセージは入りません。CLIでは、HTTPに表示される行の番号か、`capture http list` のフィルタで対象を指定します。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 \
  capture http export --host api.example.com --status-range 5xx --out errors.har
```

## 1件のトランザクションを読む

UIでは履歴の行をクリックすると詳細パネルが開きます。CLIでは次の通りです。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id>
```

IDの代わりに、HTTPに表示される行の番号も使えます。以下のコマンドでも同じです。

レスポンスには `method`、`scheme`、`host`、`path`、`status`、`duration_ms` に加え、`request` と `response` オブジェクトが含まれます。それぞれに `headers`、`body_preview`、`body_size`、`body_encoding`、`content_type`、`preview_truncated` が入ります。

UIでは、右端の **Inspector** に、クエリ、フォーム、Cookieの値とヘッダーが並びます。値がJSONかプレーンテキストをBase64にしたもの（JWTを含む）なら、その下に中身が表示されます。Base64かどうかがはっきりしない値には表示されません。

複数メンバーを持つgzipボディは全体をまとめてデコードします。破損したレスポンスや途中で終わったレスポンスは、読めるところまでデコードし、その旨をメモで示します。テキストが16 MiBを超えるレスポンスは、エンコード済みのバイト列のまま保持します。ただし、受信中の間と、途中で切れた場合は、テキストの先頭を表示します。破損したリクエストは、エンコード済みのバイト列のまま保持します。`body_size` は転送時のサイズを維持し、デコードされたボディには `decoded_body_size` と `content_decoded` が追加されます。0.3.3より前のバージョンで記録されたキャプチャは従来のプレビューを保持するため、残りを見るには再度キャプチャしてください。

## 元のソースコードを読む

アプリ自身のコードが入ったソースマップや、そのソースマップを埋め込んだスクリプトには、HTTPとReplayのPrettyとRawの横に **Sources** タブが付きます。アプリのファイルが一覧に並び、選んだファイルの中身が表示されます。ライブラリのファイルは、スイッチをオンにすると一覧に加わります。一覧の中は `↑` と `↓` で移動でき、ペインの下の検索欄は開いているファイルの中を探します。10 MBを超えるボディの場合、Pretty、Raw、Hexに表示されるのは先頭の10 MBです。CLIでは、`--sources` でファイルを一覧し、`--source` で1つを出力します。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id> --sources
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id> --source src/api/orders.ts
```

ブラウザがソースマップを要求するのは、開発者ツールを開いている間だけです。**Map ▸ APIs ▸ Not called ▸ Get them** か `scope service-map get-scripts` を使うと、キャプチャしたスクリプトのソースマップを取得できます。

## 2つのレスポンスを比較する

2つのトランザクションのレスポンスの違いを調べるには、古い方を先に指定します。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http compare <transaction-id> <other-transaction-id>
```

`changes` には、ステータス、ヘッダー（名前ごと）、ボディの違いが並びます。ボディは、両方がJSONならフィールド単位（`orders[2].owner`）、テキストなら単語単位、バイナリならサイズで比較します。`grpc-status` のようにボディの後に届いたヘッダーは `trailer` として入ります。新しく現れた値には `old` がなく、なくなった値には `new` がありません。`real` は変更の件数です。時刻、UUID、nonce、長いランダム値、`Date` ヘッダーのように毎回変わる値は、`"noise": true` 付きで一覧に入りますが、件数には数えません。`stopped` は、ほかにも違いがあり得る理由を示します（`cut_body`、`long_body`、`many_changes`）。

## レスポンスを描画する

HTTP履歴、Replay、Fuzzer結果の **Render** タブは、スクリプト・フォーム・リンク・ネットワークアクセスを無効にしたサンドボックスフレーム内でHTMLと画像を描画します。**Settings ▸ Display ▸ Load images, styles and fonts in Render** を有効にすると、ページが参照する画像・スタイルシート・フォントをSniperとプロキシチェーン経由で取得します。これらのリクエストは対象サイトおよびページが参照する外部ホストへ送信されますが、自分のOASTサーバーへは送信されません。HTTP履歴には記録されません。スクリプトは一切実行されません。

<a id="findings-in-the-history"></a>
## 履歴でのFindings表示

HTTP画面の **⋯ ▸ Mark findings**（またはFindings画面の **Mark in HTTP**）を有効にすると、検出結果のあるリクエストのNotes欄に重要度バッジが付き、行の色付け（Settings ▸ Display、カラーフィルタで抽出可能）と根拠のハイライトが表示されます。手動で設定したメモやカラータグがある場合はそちらが優先されます。

Findingsの一覧では、同じホストの同じ問題は、見つかったパスの数にかかわらず1行にまとまります。`×42` はその件数です。件数を押すか、行を選択して `→` を押すと下に展開し、`←` で閉じます。まとめた行には、最も重要度の高いもののうち最新のものが表示されます。エージェントや自分が追加したものはまとめません。

一覧に出るのは、ソースコード、パスワードの入った設定、サーバーが返してしまったシステムのファイルなどです。詳細は [パッシブスキャナー](../../integrations/passive-scanner.md) を参照してください。

**Error messages** は、サーバーが処理に失敗したときに返す内容です。重要度は、それを使って何ができるかで決まります。

| 重要度 | レスポンスに含まれていたもの |
| --- | --- |
| High | コードを実行できるコンソール（Werkzeug、Rails、開発モードのStruts）か、ほかの訪問者のリクエストが見えるページ（`trace.axd`、ELMAH、Symfonyのプロファイラー） |
| Medium | エラー箇所の前後のソースコードを表示するフレームワークのページ、開発者向けのツールバー、開発用サーバー（Vite、webpack、Next.js）、スタックトレース、データベースやテンプレートエンジンのエラー |
| Low | サーバー上のパスを含むエラーメッセージ |

リクエストで指定したファイルを開けなかった、というエラーはMediumです。検出結果には、そのパラメータの名前が入ります。エラーの文面を載せているだけの記事やIssue、アシスタントの回答は検出しません。送った内容をそのまま返すページも検出しません。

**Hide** または `Delete` は、気にする必要のない検出結果を一覧、件数、HTTPの印から外します。閉じた行では、まとまっているすべてを外します。**Rescan** をしても戻りません。非表示にしたものは **⋯ ▸ Hidden** に並び、**Show again** で戻せます。**Clear findings** は、非表示にしたものの記録も、検出結果に加えた変更も消します。

行のメニューと、詳細の横の **⋯** にある **Edit…** で、検出結果の重要度を変え、メモを付けられます。ルールの文面は、ルールが付けた重要度とともに、メモの上に残ります。自分やエージェントが追加した検出結果では、タイトルと本文も同じように変更できます。変更は一覧、HTTPの印、レポートに反映され、**Rescan** をしても残ります。その後、ルールか検査がその検出結果に別の重要度を付けると、その重要度が表示されます。メモはそのまま残ります。CLIでは `sniper-cli findings edit --id <finding-uuid> --severity low --note "Only staff can reach this page." --yes` を実行します。

行のメニューの **Copy report** は、検出結果をバグバウンティプログラム向けのMarkdownにまとめます。問題の内容、送信するリクエスト、問題を示すレスポンスの部分、最後のRetestの結果が入ります。対照リクエスト付きの検出結果では、それも誰として送ったかとともに「What is normal: `GET /orders/1042` as omar gets 404.」のように入ります。閉じた行では、まとまっているものを最大100件まで出力します。サインインに使うと名前から分かる値は `[hidden]` に置き換わります。パスの中で `reset`、`verify`、`activate`、`confirm`、`password` のどれかの後に続くリンクのコードも同じで、`Referer` と `Location` の中でも置き換わります。ランダムに見えないコードと、それ以外のリンクのコードは、そのまま表示されます。リクエストとレスポンスで隠した値は、8文字以上なら、検出結果のタイトルと本文でも隠します。Findingsがそのレスポンスにファイル、シークレット、ソースコード、エラー、コメント、パスワードのフォームのどれかを見つけている場合、レポートにボディは入りません。ほかにもパスワードが含まれている可能性があるためです。その場合、ルールが行を特定していれば、行番号を示します。ほかの人に送る前に、残りの内容を読んで確認してください。

HTTPやReplayのリクエストのメニューにある **Add finding…** で、自分で見つけた問題を記録できます。

<a id="a-finding-that-needs-several-requests"></a>
### 複数のリクエストが必要な検出結果

商品をカートに入れてから価格を書き換えるなど、問題を示すリクエストの前に、別のリクエストが必要なことがあります。その場合は、一連のリクエストをシーケンスとして送ります。次に、**Results** でそのステップを右クリックするか、HTTPでそのレスポンスのテキストを選択して右クリックし、**Add finding…** を選びます。検出結果には、そのステップまでのすべてのリクエストが入ります。**Shown by** には、レスポンスに含まれるテキストを指定します。最初は、選択したテキストが入っています。

このテキストを指定した検出結果では、**Retest** を使えます。今保存されているシーケンスをそのステップまで実行し、各リクエストを1回ずつ送ります。POSTのようにデータを変える可能性があるリクエストが含まれる場合は、それを一覧で示し、送る前に確認を求めます。その間にシーケンスが保存し直された場合は、もう一度確認を求めます。

| 表示 | 意味 |
| --- | --- |
| Still there | ステップのレスポンスにそのテキストがある。以前の実行でサーバー上のデータが変わっていると、修正済みのアプリでも表示されることがあるため、先に元へ戻しておく |
| Not shown now (403) | そのテキストがない。何とも比較していないため、修正されたと判断する前にレスポンスを確認する |
| Signed out | サーバーが、サインインしていない相手への応答を返した |

**Retest** で答えが出ないこともあります。その場合は理由を表示し、前回の結果はそのまま残ります。

- それより前のリクエストが失敗したか、検出結果を追加したときと違うステータスが返った場合
- サーバーが停止しているか、混み合っている場合
- テキストが見つからず、前にあったリクエストがシーケンスからなくなっている場合

シーケンスかステップが削除されている場合や、ステップのメソッドかホストが変わっている場合は、何も送りません。結果の行を押すと、シーケンスが開きます。

**Copy report** では、リクエストが番号付きの手順になります。それぞれに、ステータスと、後のリクエストがその応答から受け取る値の名前が付きます。`token` のように、シーケンスでの名前からサインインに使うと分かる値も隠します。

## ルートCAの信頼と注意点

SniperはTLSを終端してHTTPSを読み取ります。初回起動時にルートCAを1つ生成してデータディレクトリに保存し、トラフィック到着時にホストごとの証明書を署名します。ルート証明書はプロキシ内蔵の `sniper` ホストから取得できます。

```bash
curl -s -x http://127.0.0.1:18902 http://sniper/cert/root.pem -o /tmp/sniper-doc-root-ca.pem
openssl x509 -in /tmp/sniper-doc-root-ca.pem -noout -subject -issuer -dates
```

プロキシ経由のブラウザで `http://sniper`（または `https://sniper`）を開くと **Download PEM** と **Download DER** ボタンがあります。DER形式は `http://sniper/cert/root.der` およびローカルAPIの `/api/certificates/root.der` からも取得できます。デスクトップUIでは **Settings ▸ Runtime ▸ Certificate authority ▸ Open folder** から格納フォルダを開けます。

ルートCAを信頼したマシンは、秘密鍵を持つ者が署名した**あらゆる**ホストの証明書を受け入れます。秘密鍵はデータディレクトリ内に平文で保存されています。テスト用マシンでのみ信頼し、作業が終わったら削除してください。

ルートを信頼しないクライアントはエラーになります。curlでは `SSL certificate problem: self signed certificate in certificate chain` が出ます。1回のcurl実行だけ信頼させるには `--cacert /tmp/sniper-doc-root-ca.pem` を指定します。復号されたHTTPSリクエストは、トンネル用の `CONNECT` 行と並んで通常の履歴に表示されます。

## 1回のクリックで送られたものだけを見る

HTTP履歴で **⌘E**（WindowsとLinuxは **Ctrl+E**）を押すか、**Filter** の **New from now** にチェックを入れてから、調べたい箇所をクリックします。一覧には、その時点より後に始まったリクエストだけが **Since 21:40** の表示とともに並びます。もう一度押すとその時点から取り直し、Escか × で終わります。この状態はセッションごとに保持され、ウィンドウを閉じると消えます。CLIでは `capture http list --since` に `30s`、`1h`、または `2026-12-30T21:40:00+09:00` のようなタイムゾーン付きの時刻を渡します。

## スコープで絞り込む

UIの **Scope** タブでは、キャプチャ済みホスト・パスの横にincludeリストとexcludeリストがあります。リクエストのメニューの **Add host to Scope** は、そのホストを保存済みのincludeリストに追加します。どちらのリストにも当てはまらないホストの場合だけ表示されます。HTTP履歴上部の **In scope** ピルで一覧をスコープ内に絞り込めます。CLIでは次の通りです。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  scope set-scope --pattern '127.0.0.1' --dry-run
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  scope set-scope --pattern '127.0.0.1' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact scope get-scope
```

すべての書き込みコマンドは `--dry-run` を受け付けます。実行予定のAPI呼び出しを表示して `"dry_run":true` を出力し、状態は変えません。適用するには `--yes` を付けます。

スコープはホスト名のみに一致します。

- `*.example.com` はそのドメインと配下のすべてのサブドメインに一致。
- `log-*.example.com` はグロブ一致。
- `api.example.com` は完全一致。
- パターン内のポートやパスは除去され、`127.0.0.1:18911/api/*` は `127.0.0.1` として保存されます。対象は、そのホストのすべてのポートとパスです。このことは、入力欄の下と、`set-scope` の `note` に表示されます。
- ASCII以外の名前は、ブラウザが送る形式で保存されます（`bücher.example.com` は `xn--bcher-kva.example.com`）。
- 1つの項目に、カンマや空白で区切って複数のホストを書けます。
- ホストを含まない項目や、`192.0.2.0/24` のようなネットワークは拒否され、何も保存されません。

APIには `in_scope_only` パラメータがありますが、`capture http list` に該当フラグはないため `--host` で絞り込んでください。

<a id="changing-messages-with-replace-rules"></a>
## Replaceルールでメッセージを変更する

**Capture ▸ Replace** には、通過するメッセージを変更するルールがあります。ルールは、リクエストまたはレスポンスの1つの部分からテキストか正規表現に一致する箇所を探し、別のテキストに置き換えます。**Host and path** で対象のアドレスを絞り込み、**Note and color** でルールが変更した行に印を付けられます。**Test** は、保存済みかどうかに関係なく、エディターにある今の内容のルールを実行し、何が変わるかを表示します。対象はHTTPで選択しているリクエストで、なければルールの対象になる最新のリクエストです。何も送信せず、行も追加しません。

<a id="where-a-rule-is-used"></a>
### ルールを使う場所

**Used in** には、4つの場所それぞれのチェックボックスがあります。新しいルールでは、すべてにチェックが入っています。

| チェック | 対象のリクエスト |
| --- | --- |
| **Proxy** | ブラウザ、アプリ、その他のクライアントがプロキシ経由で送るもの |
| **Replay** | Replay、Send at once、Sequence、エージェント |
| **Fuzzer** | Fuzzer |
| **Checks** | Check accessなどの検査、Retest、Active Scan、Get scripts |

検査は、返ってきた内容で判定します。**Checks** にチェックを入れると、ルールが変更したレスポンスで判定します。スクリプトが403を200に変えると、Check accessは、ほかのアカウントがデータを取得できると表示します。そのため、ルールをスクリプトにすると **Checks** はオフになります。署名を付けるルールのように、それがないとサーバーがリクエストを受け付けない場合は、チェックを入れてください。

<a id="a-rule-as-a-script"></a>
### スクリプトのルール

**Target** で **Script** を選ぶと、ルールをJavaScriptで書けます。スクリプトには2つの関数の一方または両方を書きます。**Examples** には、出発点として使える例が5つあります。次の例は、各リクエストに署名します。

```js
const key = "my-key";

function onRequest(request) {
  request.headers["X-Timestamp"] = String(Date.now());
  request.headers["X-Signature"] = hmacSha256(key, request.method + request.path + request.body);
}
```

次の例は、サインインで受け取ったトークンを、その後のリクエストに付けます。

```js
let token = null;

function onResponse(response, request) {
  if (request.path === "/login") token = JSON.parse(response.body).access_token;
}

function onRequest(request) {
  if (token) request.headers["Authorization"] = "Bearer " + token;
}
```

| | スクリプトで使えるもの |
| --- | --- |
| `request` | `method`、クエリを含む `path`、`headers`、テキストの `body`、`bytes` は、読み書きできます。`scheme`、`host`、`port` は読み取り専用です。ルールでリクエストの送信先サーバーは変わりません。`onResponse` では、実際に送ったリクエストを表し、読み取り専用です |
| `response` | `status`、`headers`、`body`、`bytes` を読み書きできます。圧縮されたボディは、先に展開されます |
| `headers` | `headers["x-sign"]` は大文字と小文字を区別せず、ヘッダーがなければ `null` です。`delete headers["x-sign"]`、`headers.add(name, value)`、`headers.all(name)`、`for (const [name, value] of headers)` も使えます |
| `return reply({ status, headers, body })` | `onRequest` で使います。Sniperが応答し、何も送信しません |
| `return drop()` | `onRequest` で使います。何も送信せず、Interceptの **Drop** と同じように、クライアントにはSniperが403を返します。Replayではエラーにルール名が出ます |
| `md5` `sha1` `sha256` `sha512` | `sha256(data)` は16進数を返します。`sha256(data, "base64")` や `"bytes"` も指定できます |
| `hmacSha1` `hmacSha256` `hmacSha512` | `hmacSha256(key, data)`。3つ目の値は上と同じです |
| `aesEncrypt` `aesDecrypt` | `aesEncrypt({ mode: "cbc", key, iv, data, as: "base64" })`。`ecb` と `gcm` も使えます。GCMのタグは、データの末尾に付きます |
| `base64Encode` `base64UrlEncode` `hexEncode` | それぞれに対応する `…Decode` もあり、バイト列を返します（例：`toText(base64Decode(text))`）。`atob` と `btoa` も使えます |
| `toBytes` `toText` `URLSearchParams` `uuid()` | 名前のとおりです |
| `console.log` | **Test** の結果と、行のノートに表示されます |

データと鍵は、テキストかバイト列（`Uint8Array`）です。関数の外にある変数は、別のコードを保存するかセッションを閉じるまで、次のメッセージにも値を引き継ぎます。

スクリプトが失敗すると、メッセージは元のまま先へ進み、理由とエラーのある行番号が履歴の行に表示されます。次のようにスクリプトが実行されない場合も同じです。

- 1回の呼び出しの上限は、1秒と64 MBです。前の呼び出しが終わるのを5秒を超えて待ったメッセージは、スクリプトなしで先へ進みます。
- ボディの上限は16 MBです。また、レスポンスには終わりが必要です。長さの指定がなく、10秒たっても終わらないレスポンスは、スクリプトなしで先へ進みます。Server-Sent Eventsも同じです。WebSocketとgRPCは対象外です。
- 1つのセッションでオンにできるスクリプトは20個までで、コードは1つにつき256 KBまでです。
- ファイル、ネットワーク、タイマー、importは使えません。
- Fuzzer、検査、Send at onceでは、`reply` と `drop` はサーバーの応答ではなく、そのリクエストのエラーになります。

## リクエストを変更してリプレイする

UIでは履歴の行を右クリックして **Send to Replay**（⌘R）を選び、Replayタブで生リクエストを編集して **Send** を押します。2回目の送信からは、レスポンスの上の **Changes** で直前のレスポンスとの違いに印が付きます。最初のレスポンスと比べるには、そのメニューで切り替えます。CLIでも同じ3ステップです。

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

`replay open` はタブの `id` とキャプチャ元の接続先を返し、UIにも同じタブが表示されます。送信するたびに履歴へ新しい行が追加されます。

マルチパートアップロードのファイルなど非テキストボディは、ReplayとInterceptでBurpのRawビューと同様に1バイト1文字として表示されます。`filename="a.png"` などを直接書き換えても、触れていないバイトはそのまま送信されます。空のReplay画面やリクエストの右クリックメニューにある **Import cURL** は `-F` フォームを読み取りますが、ローカルファイルは読まないため `@file` や `<file` で指定されたパートは空になります。

`Content-Type` に `text/plain; charset=euc-kr` のような文字セットの指定があるテキストは、Replay、Intercept、Fuzzer、Sequenceで文字として表示され、その文字セットで送信されます。その文字セットにない文字はUTF-8で送信し、どの文字かをメッセージで知らせます。このようなボディに入れるFuzzerのペイロードはUTF-8になります。

`replay open` や `replay update` の `--host`、`--port`、`--scheme` は、`Host:` ヘッダーを変えずに送信先だけを変更します。`--host` を指定した場合や、Replayタブの入力欄にサーバーを書いた場合は、リクエストの `Host:` がなくても、空でも、サーバーを表さない値でもかまいません。`fuzzer set-template` とFuzzerでも同じです。

`--request-file` や `--stdin` で読み込むリクエストにはスキームが含まれません。`--scheme`、または `--host` に渡したURLのスキームで指定します。これはターゲットの上書きとは見なされません。どちらもなければ、ポートに関係なくHTTPSで送信します。平文HTTPのローカルサーバーへ送る場合は、`--scheme http` を付けてください。

`replay open` や `replay update` の `--label` でタブ名を付けられます。複数リクエストを送るエージェントが用途を記録するのに使えます（例：`replay update --tab-id <tab-id> --label "closed orders" --yes`）。`--label ""` で名前を消せます。ラベルのみの更新は保存済みWebSocketタブにも使え、リクエストは送信しません。ラベルの連続空白は圧縮され、最大80文字です。リクエストやターゲットのオプションと併用する場合はHTTPタブである必要があります。

同じコマンドの `--group` は、その名前のグループにタブを入れます。新しい名前ならグループが作られます（例：`replay open --request-file login.txt --group "login" --yes`）。`--group ""` でグループから外します。対象はHTTPタブだけです。アプリでは、タブを右クリックしてグループに移すかドラッグして入れ、グループ名をクリックして折りたたみます。Cmd+クリック（WindowsとLinuxはCtrl+クリック）やShift+クリックで複数のタブを選ぶと、まとめて移せます。

### 別のHostを送る

サーバーが自分のものではない `Host` をどう扱うかを見るには、ヘッダーを書き換えます。Replay、Fuzzer、Sequence、Interceptで保留したリクエスト、Replaceルールのどれでも変更できます。リクエストは元のサーバーへ送られ、TLSのサーバー名も元のままです。変わるのは `Host` だけで、HTTP/2では `:authority` がこれに当たります。HTTPの一覧には元のサーバーの行として表示され、詳細で実際に送った `Host` を確認できます。ルールで2つ目の `Host` を追加すると、両方を送ります。HTTP/2では最初の1つだけを送り、その旨が行に表示されます。

送信先がIPアドレスの場合、HTTPSでは動作が変わります。TLSのサーバー名に `Host` の名前を使うため、CDNの背後にあるサーバーに直接サイトを要求できます。WebSocketタブも同じです。

WebSocketタブは、**Handshake headers** を書いたとおりに送ります。ただし、コロンの後には空白が1つ入ります。Sniperは圧縮フレームを読めないため、`Sec-WebSocket-Extensions` を外します。`Sec-WebSocket-Key` など、アップグレードに必要なヘッダーがなければ追加します。変更した内容は、タブのヘッダーの下に表示されます。

### 複数のリクエストを同時に送る

1回しか使えないはずのクーポンも、確認と書き込みの間に2つのリクエストが重なると、2回使えてしまうことがあります。**Send** の横のメニューにある **Send at once…** は、タブのリクエストを2〜50回（既定は20回）同時に送ります。タブグループのメニューにある同じ項目は、グループの各タブを1回ずつ送ります。CLIでは次のように実行します。

```bash
sniper-cli replay at-once --tab-id <tab-id> --count 20 --dry-run
sniper-cli replay at-once --tab-id <tab-id> --count 20 --look 118 --yes
sniper-cli replay at-once --group "checkout" --dry-run
```

Sniperは各リクエストの末尾だけを送らずに待ち、全部がそろってから一斉に送ります。HTTP/2では1つの接続で最後のフレームをまとめて書き込み、HTTP/1.1では各接続の最後の1バイトを送ります。サーバーが同時に受け付けるHTTP/2リクエストがそれより少ない場合は、その数だけを送り、その旨を結果に表示します。レスポンスは `18 × 200, 2 × 409` のように種類ごとに集計され、押すとその行の1つがHTTPで開きます。10秒待ってもほかがそろわないリクエストは、そのまま末尾を送ります。

レスポンスだけでは、競合が起きたかどうかは分かりません。「いいね」を20回送ってすべてに200が返っても、1回しか数えられていなければ正常です。**Look at** では、残高のように、リクエストの結果を表示するGETかGraphQLのqueryを選びます。選べるのは、Cookieなどのサインイン情報付きでキャプチャされ、2xxが返ったものだけです。Sniperは送信前に2回、送信の2秒後に1回それを確認し、`10 of 10 gave 200. balance: 100 → -500.` のように、確認した内容を結果に表示します。最初の2回の間で違う部分は除きますが、数値は `stock: 497 → 96, by itself -1 each time` のように表示します。キャッシュから返ったページは **Unclear** になります。何回が正しいのかをSniperは知らないため、判定は出しません。初期状態では、リクエストを送るアカウントのGETのうち、同じパスか1つ上のパスの最新のものが選ばれています。**None** を選ぶと、確認なしで送ります。最初の確認に失敗した場合、リクエストは1件も送りません。`--dry-run` は、確認に使えるリクエストを一覧表示します。

### 別のユーザーとして送る

専用セッションのブラウザでユーザーBとしてサインインし、HTTP履歴でそのリクエストの1つを右クリックして **Save sign-in…** を選びます。リクエストのCookieとサインイン用のヘッダーに名前が付き、送信先のホスト用として保存されます。ホストを追加するには、そのホストへのリクエストから同じ名前で保存します。名前は保存元のセッションに属しますが、どのセッションからでも使えます。

Replayでは、PrettyまたはRawのリクエストを右クリックします。**Sign in as** には、そのホスト用に保存した名前が並びます。**Signed out** は、Cookieとサインイン用のヘッダーを外します。WebSocketタブでは **Connect** の横のメニューに同じ項目があり、ハンドシェイクに使われます。レスポンスの上に `user B looks signed out` と表示されたら、そのセッションのブラウザでサインインし直して **Update** を押します。Sniperがサインイン情報を付けるのは、保存したホストへのリクエストだけです。値はセッションのフォルダに保存され、セッションを削除すると一緒に消えます。

アカウントを示すトークン（JWT）が入ったサインイン情報は、そのセッションのブラウザに合わせて自動で更新されます。ブラウザが新しいトークンを受け取ると、Sniperが次にサインイン情報を付けるリクエストからそれを使います。Fuzzerの攻撃や検査の途中でも同じです。それ以外のサインイン情報と、自分で書き換えた値は、変更するまでそのままです。

以前にキャプチャしたGETかHEADを検査すると、同じアカウントの最新のトークンを付けて送り、そのサインイン情報の名前をダイアログに表示します。それには、古いトークンを発行したレスポンスがHTTP履歴に必要です。**Retest** も、検出結果のトークンの期限が切れていて、対照リクエストが同じトークンでサインインしていた場合は、最新のトークンを使います。このとき、結果に `with a newer token` と表示されます。それ以外は、キャプチャしたとおりに送ります。書き込みやサインアウトをするリクエスト、検査で試したトークン、トークンについての検出結果、アドレスにもトークンが入っているリクエストがこれに当たります。検査がサインアウト状態で終わり、同じアカウントのものか判断できない新しいサインイン情報がHTTP履歴にある場合は、そのリクエストを示します。誰のものかを確認してから **Update** を押してください。

Entra IDやKeycloakのトークンのように、毎回変わる値が入っているトークンからは、同じアカウントのものかどうかが分かりません。そのようなトークンが付いた以前のリクエストは、キャプチャしたとおりに送り、新しいトークンがあることも表示しません。先にサインイン情報を付けて送り、そのリクエストを検査してください。

```bash
sniper-cli sign-in save --request <id> --name "user B" --session-id <session-id> --yes
sniper-cli replay open --transaction-id <transaction-id> --sign-in "user B" --yes
```

`capture http replay`、`replay open`、`replay update`、`fuzzer set-template` には `--sign-in <name>` か `--signed-out` を指定できます。`sign-in list` が出力するのは名前、ホスト、ヘッダー名だけで、値は出力しません。

### GraphQLリクエストを見分ける

GraphQLサービスはすべてのリクエストを1つのパスで受けるため、HTTP履歴ではパスの後に操作名を表示します。例えば `/graphql · query GetOrder` です。ほかに3つの操作があるバッチは `/graphql · query GetOrder +3` になります。操作名は検索欄で探せます。**Map ▸ APIs** では操作ごとに1行になります。名前のない操作は、`query {order, me}` のようにフィールドで表します。以前のバージョンでキャプチャしたリクエストに操作名は付きません。

<a id="checking-who-else-gets-the-same"></a>
### ほかのユーザーも同じデータを取得できるか調べる

**Check access** は、あるユーザーのデータを、ほかのアカウントやサインアウト状態の相手にも返してしまうエンドポイントを探します。1人のユーザーとしてサービスをひととおり操作してから、HTTP履歴のリクエストを右クリックして **Check ▸ Check access…** を選びます。対象は、そのリクエストだけか、表示中のすべてかを選べます。対象ホスト用に保存したサインイン情報と **Signed out** には、最初からチェックが入っています。送信に使わないものは、チェックを外してください。**Check** を押すと送信される件数が、ダイアログに表示されます。

Scope内のホストへのGET、HEAD、GraphQLのqueryを、最大2,000個のエンドポイントに送ります。エンドポイントごとに2xxが返った最新のリクエストを使い、所有者として2回、チェックを入れた項目ごとに1回送ります。次のものは送りません。

- GraphQLのmutation、サインアウト用のパス、キーやワンタイムコードを含むURL
- 静的ファイル、WebSocket、サインイン情報のないリクエスト、クエリのハッシュだけを送るGraphQLのPOST、Sniper自身が試して2xxが返らなかったもの

**Scan ▸ Access** には、アカウントごとの列が表示されます。

| 判定 | レスポンス |
| --- | --- |
| **Same** | 所有者のデータ。ステータスが同じで、意味のある違いがない |
| **Different** | 2xxだが、データが異なる。`/me` のように、アカウントごとに内容が違う場合など |
| **Refused** | 401、403、404、405、サインインページ、データのないGraphQLエラーのどれか |
| **Unclear** | それ以外。応答がない、途中で切れた、中身がないなど |

所有者として送った2回の間で違う部分は、違いとして数えません。セルを押すと、違いに印を付けた2つのレスポンスが表示されます。`←` と `→` で隣のアカウントへ、`↑` と `↓` で隣の行へ移ります。

どれかのアカウントが **Same** になった行は、強調表示されます。ただし、サインアウト状態でもデータが返る行は強調表示されません。強調表示は手がかりにすぎず、全ユーザー向けのデータかもしれません。サインアウト状態でも **Same** か、ほぼ同じ内容が返る場合、そのページは公開されています。**Owner** に名前がない行は、誰のデータかを確認してください。チェックを入れたアカウント自身のものかもしれません。所有者がサインアウト状態に見える場合や、2xxが返らない場合は、ほかのアカウントとしても、サインアウト状態でも送りません。強調表示される行は、一覧の先頭に並びます。その中では、アカウントがめったに取得できないものが先に来ます。同僚のアカウントなら、ほとんどのエンドポイントで同じデータを取得できるためです。

セッションごとに直近20回の検査を保持します。エンドポイントが合計5,000件を超えると、保持する回数は減ります。この検査と、以下で説明する検査で送ったリクエストは、HTTP履歴に残ります。

以下の検査や **Send at once** の結果で行を押すと、そのリクエストが開きます。このときCaptureのタブの横に **Back to Check inputs** のように元の検査の名前が付いたボタンが表示され、押すと結果が元のまま再び表示されます。このボタンは、別の検査を始めるか、セッションを切り替えるまで使えます。

`sniper-cli` で実行するか、[エージェント](../../integrations/agent-panel.md#what-it-may-send) に依頼します。

```bash
sniper-cli access check --host app.example.com --as "user B" --signed-out --dry-run
sniper-cli access check --host app.example.com --as "user B" --signed-out --yes
sniper-cli access show --id <check-id>
```

**Through a cache** は、所有者のページが、誰でも読める場所にキャッシュされないかを調べます。例えば、アプリが `/me;x.css` を `/me` と読み、CDNが `.css` で終わるものを何でも保存する場合です。このチェックボックスは、キャプチャしたそのホストのレスポンスに `Age`、`X-Cache`、`CF-Cache-Status` などのキャッシュのヘッダーがある場合だけ表示されます。

**ページがキャッシュされると、そのアカウントのページのコピーが、ランダムな名前でキャッシュに残ります。テスト用のアカウントを使ってください。**

サインアウト状態でデータを取得できなかったGETごとに、最大17件を送ります。まず所有者として、`/me/<name>.css`、`/me;<name>.css`、`/me%0a<name>.css` のようにランダムな名前を付けたアドレスへ送り、次にサインアウト状態で同じアドレスへ送ります。そこでもデータが返ると、**Cache** が **Same** になって行が強調表示され、`Anybody can read it at /me;<name>.css` と表示されます。まだ使っていない新しい名前でもサインアウト状態でデータが返る場合は、キャッシュがなくても読めるため、**Unclear** になります。

```bash
sniper-cli access check --host app.example.com --through-cache --dry-run
sniper-cli access check --host app.example.com --through-cache --yes
```

### 変更が反映されたか確認する

200が返っても、ユーザーBがユーザーAの注文を変更できたとは限りません。書き込みを無視して200を返すサーバーも、書き込んだうえで404を返すサーバーもあります。**Check change…** は、所有者に返る内容で確かめます。Replayの **Send** の横のメニューにあり、POST、PUT、PATCH、DELETEで使えます。

1. 送る値をReplayタブに入力します。
2. **Send as** で送り方を選びます。そのホスト用に保存したサインイン情報、**Signed out**、自分でフィールドを追加した場合の **As written**、[**Another site**](#as-another-site) があります。
3. **Look at** で、変更の対象を表示するGETかGraphQLのqueryを選びます。送金のように結果が `/me` に出る場合は、それを選びます。一覧になければ、先にアプリでそのページを開いてください。

**Send** を押すと、所有者として2回確認し、書き込みを送り、もう一度確認します。変化がなければ、2秒後にもう一度確認します。書き込みを送るのは1回だけで、応答がなくても送り直しません。書き込み前の確認が失敗した場合や、サインアウト状態に見える場合は、書き込みを送りません。**変更はそのまま残ります。** 結果に元の値は表示されますが、Sniperが元に戻すことはありません。

| 判定 | 意味 |
| --- | --- |
| **Changed** | 所有者に返る内容が `status: "open" → "cancelled"` のように変わったか、404か410になった。書き込みへの応答は判定に使わない |
| **Unchanged** | 書き込みに2xxが返り、所有者に返る内容は同じ |
| **Refused** | 書き込みに401、403、404、405、サインインページ、GraphQLエラーのどれかが返り、所有者に返る内容は同じ |
| **Unclear** | 判断できない。理由も表示される。例：書き込みに202、302、500が返った、最後の確認に失敗した、送った値がすべて元から入っていた |

閲覧数のように、書き込みと関係なく変わる値は、変化として数えません。そのような数値がいつもより大きく動いた場合は、**Unclear** になります。サインインに使う値は表示しません。**Add finding…** を押すと、変更の内容を入れた検出結果を書き始められます。

**Also send** は、アプリのどのフォームにもないフィールドを追加します。送られたものを何でも保存するサーバーがあるためです。`role` や `price` のように、確認した内容にはあり、書き込みにはないフィールドが一覧に並びます。別の値を入力すると、そのフィールドを書き込みのボディに入れて送ります。フォーム形式のボディにリストを入れられるのは、`tags[]` や2つの `tags` のように、元からリストがある場合だけです。**Look at** は、書き込みを送るアカウントのページに切り替わります。判定の対象は、追加したフィールドだけです。

- **Changed**：別の値があった場所に、入力した値がそのまま入っている。例：`role: "member" → "admin"`
- **Unchanged**：フィールドの値は元のまま。加えて、書き込んだほかの新しい値が確認した内容に出ているか、確認したページが、PUTかPATCHで変更する対象そのものを表示する、送信者自身のページである。
- **Unclear**：次のどれか。確認した内容にそのフィールドがないか、書き込んだほかの値が何も出ていない。サーバーが別の値に変えた。入力した値が元から入っていたか、新しく増えた項目にしか入っていない。

**Leave out** は、書き込みに含まれるものを1つだけ外して送り、サーバーがそれを要求するかを調べます。CSRFトークン、`approved_by`、`price` などです。一覧には、ボディのフィールド、クエリの値、アプリ独自のヘッダー、Cookieが名前で並びます。名前が秘密の可能性がある場合は、`part 2 of the body` のように表示します。この場合の **Changed** は、それがなくても書き込みが反映されるという意味です。**`id` のように対象を指定するものを外すと、書き込みがその1件以外も変更することがあります。** 外すものは慎重に選んでください。1回の書き込みでできるのは、フィールドの追加か、1つを外すことのどちらかだけです。

```bash
sniper-cli access change --tab-id <tab-id> --as "user B" --dry-run
sniper-cli access change --tab-id <tab-id> --look 118 --as "user B" --yes
sniper-cli access change --tab-id <tab-id> --look 118 --also role=admin --yes
sniper-cli access change --tab-id <tab-id> --look 118 --leave-out approved_by --yes
```

`--dry-run` は、確認に使えるリクエストを一覧表示します。`--look` を省略すると、その先頭を使います。エージェントもこの検査を実行できます。

<a id="as-another-site"></a>
#### 別のサイトとして送る

**Send as** の **Another site** は、無関係のサイトのページが、ユーザーのブラウザにこの書き込みを送らせると何が起きるか（CSRF）を示します。CookieでサインインしているPOSTで使えます。

**書き込みは実際に1回送られ、変更はそのまま残ります。** 書き込みには、そのようなページからブラウザが送るCookieと、別のサイトの `Origin`（フォームの場合は `null`）が付きます。`Referer` は付きません。クエリとボディは、CSRFトークンも含めて、書いたとおりに送ります。JSONは `text/plain` として送り、アプリ独自のヘッダーは外します。**そのため、JSONだけを読むサーバーにはボディが空に見え、1件の削除を全件の削除と受け取ることがあります。**

次の場合は、何も送りません。

- PUT、PATCH、DELETEの場合と、ボディがフォーム、`text/plain`、JSON以外の形式の場合。ブラウザが先にサーバーへ許可を求めるためです。
- HTTP履歴で、サインイン用のCookieに `SameSite=Lax` か `Strict` が付いている場合。
- そのようなページからは送れないヘッダーがあり、それがないとサーバーがより多くのことを実行しうる場合。`Idempotency-Key`、`If-Match`、メソッドを上書きするヘッダーなどです。

判定は出さず、検出結果も自動では記録しません。結果には次の内容が表示されます。

- 書き込みへの応答：`The write answers 302 to /account.`
- 変わった内容：`email: ada@example.com → eve@example.com` か `Nothing changed in /account.` のどちらか。`The page showed it once` とある場合、その変更は2秒後には消えていました。
- そのようなページが知っておく必要があるものと、送れないもの：`"_token" went out with its value and was not tried without it. It went without x-team.`

リカバリーコードのように、秘密の可能性がある新しい値は `(hidden)` と表示されます。値を見るには、**Look at** で最後に確認したときのレスポンスを開きます。

何かが変わり、そのようなページが知っておくべき秘密が何もなければ、どのサイトからでもこの変更ができます。**Add finding…** で検出結果を書き始め、重要度は自分で選びます。一緒に送ったトークンをサーバーが要求するかどうかを調べるには、結果の下の **Leave out…** を選んでから **Send** を押します。同じ書き込みが、トークンなしでもう1回送られます。最初の書き込みで何かが変わった場合は、先にタブの値を別のものに書き換えてください。同じ変更をもう一度送っても、確認した内容には変化が出ないためです。

```bash
sniper-cli access change --tab-id <tab-id> --as-another-site --dry-run
sniper-cli access change --tab-id <tab-id> --as-another-site --yes
sniper-cli access change --tab-id <tab-id> --as-another-site --leave-out _token --yes
```

`--look` を省略すると、リクエストが変更する対象を表示する、キャプチャ済みのGETを使います。HTTP履歴にそのGETがなければ、何も送りません。先にブラウザでそのページを開くか、別のGETを指定してください。

<a id="trying-ways-around-a-403"></a>
### 403の迂回を試す

403は、アプリの前段にあるプロキシが返していることがよくあり、プロキシとアプリで同じアドレスの読み方が違うことがあります。**Try ways around** は、プロキシが拒否するはずのリクエストにアプリが応答するかを調べます。HTTP履歴か **Scan ▸ Access** で、401か403が返ったGETまたはHEADを右クリックし、**Check ▸ Try ways around…** を選びます。ホストはScopeに入っている必要があります。

**Try** を押すと、拒否されたリクエストと、その書き方を変えたもの（最大24通り）を、同じサインイン情報で1件ずつ順に送ります。送信するのは最大52件です。

- パス：末尾に `/`、`;`、`.json`、`%20` のどれかを付ける。スラッシュを `//`、`/./`、`/x/..;/` に変える。1文字を `%61` の形にする。大文字にする。`v1` より新しいバージョンを `v1` に変える。ほかにも似た書き方を試す。
- `X-Original-URL` と `X-Rewrite-URL` にパスを入れ、`/` へ送る。
- `X-Forwarded-For` など、クライアントのアドレスを示すヘッダーに `127.0.0.1` を入れる。

メソッド、送信先のホスト、`Host` ヘッダーは変えません。2xxが返っても、迂回できたと見なすのは、存在しないパスを同じ方法で送ると別の内容が返る場合だけです。

| 結果 | 意味 |
| --- | --- |
| **Same as #118** | #118で別のサインイン情報に返ったものと同じ内容 |
| **Same as** のない行 | 迂回できた。何が表示されるかを確認してから **Add finding…** を選ぶ |
| `3 answer so for any path` | 存在しないパスでも同じ内容が返る |
| `2 unclear` | 5xx、応答なし、空の応答、毎回変わるページ、ステータス200での拒否のどれか。どの書き方かは `sniper-cli` で分かる |

迂回できた方法があれば、拒否されたリクエストをさらに最大8回送ります。これも通った場合は、何もしなくても拒否されなくなったということなので、結果を出しません。429が返るか、3通り続けて応答がなければ、検査は終わります。

`sniper-cli` で実行するか、エージェントに依頼します。

```bash
sniper-cli access around --request 12 --dry-run
sniper-cli access around --request 12 --yes
```

<a id="trying-a-request-as-another-site"></a>
### 別のサイトからのリクエストを試す

どのサイトのページも、ユーザーのCookieが付いたリクエストをブラウザに送らせることができます。**Try as another site** は、そのようなページが応答も読めるか（CORS）、またはWebSocketを開けるかを調べます。HTTP履歴で、2xxが返ったサインイン状態のGETか、ステータスが101のWebSocketを右クリックし、**Check ▸ Try as another site…** を選びます。CORSの検出結果の **⋯** メニューにもあります。ホストはScopeに入っている必要があります。POST、PUT、PATCH、DELETEについては、[下の項目](#a-write-as-another-site) を参照してください。

**Try** を押すと、最大15件を送ります。元のリクエスト、サインアウト状態のリクエスト、そして、次のページから送られる形にしてアプリ独自のヘッダーを外したリクエストです。

- 無関係のサイトと、サンドボックス内のフレーム（`null`）
- 対象のサイトに似た名前のサイト：`https://app.example.com.<random>.example.net`、`https://<random>example.com`、`https://appxexample.com`
- 別のサブドメインと、`http://` で開いた対象のサイト自身

JSONPや `var user = {…}` のように応答がスクリプトの場合は、スクリプトとしても要求します。スクリプトはどのページでも実行できるためです。WebSocketではハンドシェイクだけを送り、フレームは送りません。Sniperは1秒間、サーバーからのメッセージを待ちます。

そのようなページにユーザー自身のデータが返り、サインアウト状態では返らない場合に、検出結果になります。

- **High**：無関係のサイト。対象のサイトに似た名前のサイトも含む。
- **Medium**：応答に必要なCookieの `Set-Cookie` がHTTP履歴にない場合。ブラウザがそのCookieを送るかどうかが分からないため。
- **Low**：サブドメインか `http://` のページの場合。または、サインアウト状態との違いがtrueかfalseだけの場合。

この検査には、次の制限があります。

- `SameSite` が `Lax` か `Strict` のCookie、`SameSite` のないCookie、`Partitioned` のCookieは、Chromeが付けないので、この検査でも付けません。応答にそのCookieが必要な場合、見つかるとしても、サブドメインから読める問題だけです。
- サインアウト状態でも同じように動くWebSocketは、`unclear` になります。公開されているのか、接続した後でサインインするのかを区別できないためです。別のサイトに違う内容を返すものや、一部しか返さないものも `unclear` です。
- `var isLoggedIn = true;` のように、ほかの形で始まるスクリプトは試しません。Cookieが一緒に送られる場合、結果は `unclear` になります。
- ヘッダーだけでサインインするリクエストは送りません。そのようなヘッダーを、ブラウザが自動で付けることはないためです。例外は `Basic`、`Digest`、`NTLM`、`Negotiate` で、ブラウザが自動で付けますが、この検査では試しません。

429か503が返ると、検査は終わります。この検出結果には **Retest** を使えます。

`sniper-cli` で実行するか、エージェントに依頼します。

```bash
sniper-cli access other-site --request 12 --dry-run
sniper-cli access other-site --request 12 --yes
```

<a id="a-write-as-another-site"></a>
#### 別のサイトからの書き込みを試す

POST、PUT、PATCH、DELETEはデータを変える可能性があるため、送るのは **最大1回** です。その前にSniperは、ブラウザと同じように、上に挙げたオリジンのそれぞれについてOPTIONSでサーバーに許可を求めます。これは何も変更しません。書き込みは、サーバーが最初に許可したオリジンから送ります。

- サーバーがどのオリジンも許可しない場合、ブラウザは書き込みを送らず、Sniperも送りません。許可を求める必要がないのは、ボディがフォームか `text/plain` で、アプリ独自のヘッダーがないPOSTだけです。これは、どの場合も送ります。
- それ以外のPOSTも、ページからは同じ方法で送れます。`text/plain` にして、アプリ独自のヘッダーを外せばよいためです。サーバーがそれを受け付けるかは試していないので、結果は `unclear` になります。
- 書き込みの内容は何も外しません。対象を指定するものがないと、その1件以外も変更することがあるためです。ブラウザが送らないCookieは外し、その名前を開始前にダイアログに表示します。`--dry-run` では `goes` に入ります。
- 検出結果になるのは、書き込みへの応答もそのオリジンを許可し、時刻やランダムな値を除いて自分に返ったものと同じで、さらに、同じ書き込みがサインアウト状態で拒否された記録がHTTP履歴にある場合です。重要度は **Medium** です。サブドメインか `http://` のページの場合と、応答の内容がtrueかfalseだけの場合は **Low** になります。**Retest** は使えません。書き込みをもう一度送ることになるためです。
- この検査は、サインアウト状態では書き込みを送りません。拒否された記録がHTTP履歴になければ、誰にでも同じ応答が返る可能性があるため、結果は `unclear` になります。サインアウト状態でも同じ応答が返った記録がHTTP履歴にあれば、何も送りません。
- アドレス、ボディ、`X-CSRF-Token` などのヘッダーに入ったトークンも、一緒に送ります。そのようなページはトークンを知っている必要があるため、結果は `unclear` になり、トークンの名前が表示されます。

**Leave the POST out** を選ぶと、OPTIONSで許可を求めるだけになります。この場合、許可されたオリジンは手がかりにとどまり、検出結果にはなりません。結果が示すのは、応答についてだけです。書き込みが反映されたかどうかは、[Check change](#as-another-site) で調べます。

```bash
sniper-cli access other-site --request 21 --ask-only --yes
```

<a id="checking-the-token-of-a-request"></a>
### リクエストのトークンを検査する

**Check token** は、誰も署名していないJWTをサーバーが受け付けるかを調べます。ヘッダーかCookieのJWTでサインインしていて、2xxが返ったGETかHEADを右クリックし、**Check ▸ Check token…** を選びます。Replayでは **Send** の横のメニューにあります。ホストはScopeに入っている必要があります。ダイアログに、送信する最大件数が表示されます。

**Check** を押すと、元のリクエスト、ほかにサインインに使われうるものを外したリクエスト、トークンのないリクエストを送ります。続いて、偽造したトークンのリクエストを送り、署名済みのトークンのリクエストももう一度送ります。

| トークン | 検出結果 |
| --- | --- |
| 署名を1ビットだけ変えたもの | JWT accepted with a broken signature（Medium） |
| 署名のないもの。`alg` を `none`、`None`、`NONE`、`nOnE` にしたもの | JWT accepted without a signature（High） |
| RS、PS、ESのトークンを、公開鍵を使ってHS256で署名したもの | JWT accepted with the public key as its secret（High） |
| クレームを1つ追加し、署名は元のままのもの | なし |

偽造したトークンで、署名済みのトークンと同じ内容が2回返り、トークンなしでは返らない場合に、検出結果になります。壊れた署名が受け付けられた場合、その下の2つは試しません。壊れた署名の問題を報告する前に、応答にユーザー本人のデータが含まれているかを確認してください。トークンがあれば誰にでも同じ内容を返すページでも、同じ結果になるためです。

公開鍵は、HTTP履歴にある対象サイトか発行者のJWKS、証明書、PEMから取ります。公開鍵を試せなかったと結果に表示されたら、発行者のJWKSなど、鍵のあるアドレスを開いてから、もう一度検査します。

1回の検査の対象は、1つのリクエストだけです。同じホストでも、別のフォルダでは別の仕組みがトークンを検証していることがあります。HTTP履歴で同じアカウントのトークンが使われているほかの場所は、結果の下に最大3つ、`The same token also signs in /api/v1 (12 requests). Not checked there.` のように表示されます。押すと、そのリクエストの1つが開きます。

この検査には、次の制限があります。

- ほかのユーザーの名前を入れたトークンは送りません。署名を確認しないアプリでは、そのアカウントが作られたり変更されたりすることがあるためです。
- 一緒に送られるCookieやヘッダーのうち、値が8文字以上で、サインインにも使われうるものは、偽造したトークンと一緒には決して送りません。応答にそれが必要な場合、結果は `unclear` になります。
- トークンが複数ある場合、試すのは最大3つです。残りの名前は `Not tried` の後に表示されます。
- トークンの期限が切れていて、それを更新しうるものが一緒にある場合は、検査を始めません。期限が切れていなくても、トークンとそれを更新しうるものが1つのCookieに入っている場合や、トークンがアドレスにも入っている場合は始めません。

クレームを追加したトークンだけが受け付けられた場合や、最後に署名済みのトークンが拒否された場合も、結果は `unclear` になります。429か503が返ると、検査は終わります。

公開されている例など、既知のシークレットで署名されたトークンの場合は、そのことも結果に表示されます。検出結果には、ヘッダーかCookieの名前とクレームが入りますが、トークンが入ることはありません。**Retest** は、修正されたのか、トークンの期限が切れたのかを見分けます。

`sniper-cli` で実行するか、エージェントに依頼します。

```bash
sniper-cli access token --request 12 --dry-run
sniper-cli access token --request 12 --yes
```

<a id="checking-the-values-of-a-request"></a>
### リクエストの値を検査する

**Check inputs** は、リクエストの値のうち、サーバーがただのテキストとして扱っていないものを探します。データベースへのクエリ、テンプレート、パス、アドレスの一部になっている値です。HTTP履歴のリクエストを右クリックして **Check ▸ Check inputs…** を選びます。ホストはScopeに入っている必要があります。ダイアログに、対象の値の名前と送信する件数が表示されます。

**Check** を押す前に、次の点を確認してください。

- **データを変える可能性があります。** POST、PUT、PATCH、DELETEでは、送るリクエストのどれもがデータを変える可能性があります。作られたものはサーバーに残ります。201が返った回数は、結果に表示されます。
- **アカウントがロックされる可能性があります。** リクエストに含まれるパスワード、PIN、コードは、キャプチャしたままの値で何度も送られます。その値は、今では間違っているかもしれません。
- サインインのリクエストでは、値を変えたものはすべてサインインの失敗になります。失敗をIPアドレスごとに数えるサーバーは、パスワードが正しくても、そのIPアドレスを締め出すことがあります。

リクエストにパスワード、PIN、コードが含まれていて、キャプチャした応答が4xxの場合や、応答がない場合は、何も送りません。最初の応答がキャプチャしたものと違う場合も、そこで検査を終えます。

対象は、クエリ、フォーム、JSON、XMLの値と、パス内のIDで、合わせて最大10個です。XMLの値の名前にはパスを使います。`order/item` はテキスト、`order/@id` は属性で、SOAPのパスはボディの中から始まります。plistのように `<key>` の後にある値は、キーが秘密の可能性があるため、`dict/string[2]` のように位置で表します。Cookieとヘッダーは試しません。次のものも試さず、`Not tried: pin` のようにダイアログに名前を表示します。

- 名前から分かるパスワード、PIN、ワンタイムコード、APIキー、トークン。
- サインインのリクエストでは、ユーザー名以外のすべて。
- XMLの `signOn` や `checkPassword` のような操作の `arg0`、`arg1` など。ほかの操作では、値を表す名前がないことをダイアログに表示します。その中にパスワードがあるかもしれないためです。
- データを変える可能性があるリクエストでは、4〜8桁の数値。ただし、数量などを表すと名前から分かるものは試します。
- JSONの数値と、マルチパートフォームのすべての値。
- SOAPのヘッダーと、独自のDTDを持つXML、UTF-8以外のエンコーディングのXML、誤りのあるXMLのボディ。

元のリクエストは3回送ります。ページが毎回変わる場合は6回です。反応した値があれば、さらに最大7回送ります。このほかに、値を変えたリクエストを、値ごとに最大18件、パスワードのあるサインインでは最大22件送ります。値をパスとしても試す場合は16件、リダイレクトは11件、ヘッダーは3件、OASTサーバーのアドレスは2件（呼び出された場合はさらに4件）増え、検査全体でもう1件増えます。XMLのボディでは最大11件、OASTがオンの間はさらに3〜7件増えます。データを変える可能性があるリクエストや、ユーザー名、パスワード、コード、キーを含むリクエストでは、値を変えたリクエストを2件送るたびに、元のリクエストももう1回送ります。

| 送るもの | 分かること |
| --- | --- |
| `'` と `''`、`"` と `""`、`\` と `\\` | Medium：値がクエリやスクリプトの引用符の中にある |
| 数値の後に `/0` と `/1` | High：サーバーが値を計算している。引用符のないクエリなど |
| それ以外の値の後に `/*x*/` と `/x*/` | High：サーバーがコメントを読み飛ばしている。`ORDER BY` など |
| IDの代わりに `x/../1002` | Medium：値が別のリクエストのアドレスに入っている |
| `{{ }}`、`${ }`、`#{ }`、`<%= %>` の中の計算式 | High：テンプレートエンジンが計算している |
| パスワードのあるサインインで、ユーザー名の代わりに `{"$eq":"bob"}` か `name[$eq]=bob` | High：MongoDBなどのデータベースが演算子として読んでいる。`$ne` を使えば、ユーザー名を知らなくてもサインインできる |
| `<`、`"`、`'`、`</script` | Medium：値がエスケープされずにページに出る。XMLでは試さない |
| パスの代わりに `/etc/passwd`、`win.ini`、`/proc/version` | High：サーバーが、想定されたフォルダの外のファイルを開いている |
| 応答のリダイレクト先になっている値の代わりに `example.com` のアドレス | Low、サインインではMedium：値に書いたどのサイトへもリダイレクトする |
| 改行と、その後に続くヘッダー | Medium：そのヘッダーが応答のヘッダーとして返る |
| OASTサーバーのアドレス | High：サーバーがそのアドレスを開いている。Low：ホスト名を引いているだけ |
| XMLのボディに付けた `DOCTYPE`。エンティティが `/etc/passwd`、`win.ini`、OASTサーバーのアドレスのどれかを指すもの | High：パーサーが外部エンティティを開いている（XXE）。Low：ホスト名を引いているだけ |

最後の5つは、当てはまる場合にだけ送ります。

- **パス**：値が `invoice.pdf` のようにパスに見えるか、`file` のような名前の場合に試します。リクエストがそのファイルを変えうる場合は、何からも変更されない `/proc/version` を使います。
- **リダイレクト** と **ヘッダー**：キャプチャした応答がブラウザをその値へ移動させるか、ヘッダーにその値を含む場合に試します。Sniperがそのアドレスを開くことはありません。
- **OAST**：OASTがオンで、値がアドレスか、`webhook` のような名前の場合に試します。検査はコールバックを10秒間待ちます。届いた場合は、そのアドレスをさらに2回、どこからも呼び出されないはずのアドレスと並べて試し、それぞれ10秒間待ちます。見つけたアドレスを何でも、後から順番に呼び出すフィルターがあるためです。後から届いたコールバックは **Capture ▸ OAST** に表示されます。
- **`DOCTYPE`**：ボディがXMLの場合に試します。まず、架空の単語が入ったエンティティを、最大5つの値に1つずつ入れて送ります。ファイルを要求するのは、その単語が応答に出た場合だけです。検出結果になるのは、ファイルの内容が返るか、サーバーがアドレスを呼び出した場合だけです。アドレスを何でも呼び出すフィルターは、ボディで使っていないエンティティに入れたアドレスで見分けます。サーバーが単語を展開すること自体は問題ではなく、結果にもそう表示されます。

`$eq` は、パスワードのあるサインイン以外では送りません。テキストを期待するアプリは絞り込みの条件をまるごと無視することがあり、1つのアカウントを閉じるリクエストが、すべてのアカウントを閉じてしまうためです。試すには、Replayで `name[$eq]=bob` と書きます。

毎回同じように反応した値は **Findings** に入り、ダイアログの該当行から開けます。ほかの結果は次のとおりです。

| 結果 | 意味 |
| --- | --- |
| `Nothing reacted` | 値が安全とは限らない。失敗したクエリに、結果がないときと同じ応答を返すアプリもある |
| `2 values unclear` | 検出結果には記録しない。ページが毎回大きく変わる場合や、WAFなどのファイアウォールがアプリの代わりに応答する場合など |
| `Each request got 401` か `the request as it is gets another answer now` | サインインのセッションが切れたか、リンクが使用済みか、サーバーが検査をブロックしている。もう一度キャプチャする |
| `The server refuses a DOCTYPE` | エンティティは使えない。前段のファイアウォールが拒否している可能性もある |
| `file is read as a path` | サーバーは値をパスとして読んでいるが、フォルダの外のファイルは返さなかった。検出結果には記録しない |

429か503が返るか、3件続けて応答がなければ、検査は終わります。**Stop** を押した場合に **Findings** に入るのは、それまでに見つかったファイル、リダイレクト、ヘッダーだけです。

**Retest** を使えるのは、2つの応答のステータスが違った場合と、テンプレート、ファイル、リダイレクト、ヘッダーの場合です。それ以外は、もう一度 **Check inputs…** を選んでください。POSTの場合、Retestは問題が見つかったリクエストだけを1回送り、比較用のリクエストは送りません。そのため **Gone** は、サインインのセッションが切れていて、その応答がキャプチャしたものに似ているだけかもしれません。**Still there** は、サーバーが毎回同じ応答で失敗しているだけかもしれません。

`sniper-cli` の `--yes` は、パスワードをもう一度送ることへの同意も兼ねます。データを変える可能性があるリクエストには `--can-change` も必要です。エージェントが検査できるのは、GETとHEADだけです。

```bash
sniper-cli findings check-inputs --request 12 --dry-run
sniper-cli findings check-inputs --request 12 --yes
sniper-cli findings check-inputs --request 14 --can-change --yes
```

<a id="guessing-parameters"></a>
### パラメータを推測する

**Guess parameters** は、`debug` や `include_deleted` のように、エンドポイントが受け取るのに、ページ、スクリプト、応答のどこにも出てこない名前を探します。HTTP履歴のGETかHEADを右クリックして **Check ▸ Guess parameters…** を選び、次に **Query** か **Headers** を選びます。ホストはScopeに入っている必要があります。ダイアログに、送る名前の数とリクエストの件数が表示されます。

- **Query** では、このセッションに出てきたそのサイトの名前を先に送り、その後にアプリでよく使われる約1,450個を送ります。`debug` や `is_admin` など32個のフラグは、値を `1` と `true` にしたものも送ります。
- **Headers** では、`X-Forwarded-Host` のように、サーバーやフレームワークが読む約100個を送ります。応答がキャッシュに残って、ほかの人に返ることはありません。
- `expand=tags,uploader` のように、クエリの値がフィールドの一覧なら、キャプチャしたJSON応答のほかのフィールドも最大30個まで加えて送ります。どの値に加えるかはダイアログに表示されます。
- サインインに使う名前と、`delete` のように操作を指示する名前は送りません。

1件のリクエストに多くの名前を入れ、それぞれに `7-k3f0a9c41b7d2e85` のようなランダムな値を付けます。アプリが、`lang` や `per_page` のような名前の値を、サインイン中のアカウントに保存することがあります。リクエストに含まれるパスワード、PIN、コードは毎回送られるため、[Check inputs](#checking-the-values-of-a-request) と同じく、アカウントがロックされる可能性があります。

効果があると見なすのは、5回とも同じ変化が起き、架空の名前を入れた別のリクエストでは何も起きなかった名前だけです。結果の行を押すと、HTTP履歴でリクエストが開きます。クエリの名前の横にある **Check inputs** を押すと、そのリクエストで検査を続けられます。CLIでは、その名前の `number` を `sniper-cli findings check-inputs --request` に指定します。結果には次のものがあります。

- `include_deleted changes the answer` か `debug=1 changes the answer`
- `lang comes back in the page`：値がページに出ているので、どうエスケープされるかを確認してください
- `expand also takes owner: password_hash, totp_secret and 4 more fields`：一覧に `owner` を加えると、応答にこれらのフィールドが出ます。値は、この行から開くリクエストにあります
- `X-Forwarded-Prefix comes back in the page, and the cache gives that page to others`：応答にキャッシュの形跡があれば、このヘッダーを、ランダムな名前の入ったアドレスにもう一度送ります。続けて同じアドレスを、サインアウトした状態でヘッダーなしで要求したところ、キャッシュがその値の入ったページを返した、という意味です

**Findings** には、クエリの名前をすべてまとめたInfoの検出結果が1件と、ヘッダーの名前をまとめたものが1件入ります。キャッシュがほかの人に返すページは、別のMediumの検出結果になります。次の実行を途中で止めなければ、同じ種類の検出結果が置き換わります。

この推測には、次の制限があります。

- 組み合わせたときだけ効果がある名前は特定できません。そのような名前があるかもしれない場合は、結果に表示します。
- ページが毎回変わる場合は、変わる部分とすべての数字を比較から外します。変わらない部分がページの半分に満たなければ、ステータスだけを比べます。
- 知らない名前をすべて拒否するサーバーでは、何も見つけられません。
- 一覧については、そのフィールドの下か、そのフィールドのIDが指すものの一覧に新しく出たフィールドだけを示します。アプリがほかの場所に入れたフィールドは示しません。
- 応答にキャッシュの形跡があれば、キャッシュがアドレスの中の名前を区別するかどうかを先に確かめ、区別しなければ実行を終えます。何度も要求されてから保存するキャッシュや、交代で応答する複数のキャッシュでは、推測への応答がほかの人に返ることがあります。

429か503が返るか、3件続けて応答がなければ、推測は終わります。WAFなどのファイアウォールのページのように、それまでと違うページが返った場合も終わります。

`sniper-cli` で実行するか、エージェントに依頼します。

```bash
sniper-cli findings guess-parameters --request 12 --dry-run
sniper-cli findings guess-parameters --request 12 --yes
sniper-cli findings guess-parameters --request 12 --in headers --yes
```

### コールバックの原因になったリクエストを探す

OASTがオンのとき（**Capture ▸ Settings ▸ OAST**）、ReplayかFuzzerでリクエストを右クリックして **Insert OAST payload** を選ぶと、新しいペイロードがカーソルの位置に入ります。選択範囲があれば、それと置き換わります。コールバックが届いたら、**Capture ▸ OAST** で選択します。データの上に、ペイロードを送ったリクエストが `Sent in #123 POST /api/import` のように表示され、押すとそのリクエストが開きます。ペイロードを複数回送った場合は、その回数だけ行が並びます。BOASTのIDはセッションごとに1つなので、そのセッションのペイロードを含むリクエストがすべて並びます。

## セッションの保存場所

セッションごとにキャプチャ済みトラフィック、スコープ、Replayタブ、設定が分かれます。保存先はデータディレクトリ配下（既定は `~/.sniper`、または `SNIPER_DATA_DIR`）です。`session list` で各セッションの `storage_path` を確認できます。新規セッションは空で作成され、直ちにアクティブになります。全ツールの左にあるセッション一覧からワンクリックで表示でき、トップバー左端のボタンで折りたためます。名前を変えるにはSession画面でセッション名をダブルクリックするか、一覧で右クリックして **Rename session** を選びEnterを押すか、`session rename --id <id> --name <name> --yes` を実行します。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  session create --name 'orders-api' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session switch --id <id> --yes
```

データディレクトリには `certificates/`、`sessions/`、`runtime-state.json`、`startup-settings.json`、`ui-settings.json` が置かれます。各セッションディレクトリには `snapshot.json`、`state.json`、`workspace.json`、`fuzzer.json`、`transactions.ndjson`、`transactions.meta.ndjson` と2つの `.journal` ファイルが入ります。使用している場合は、保存したサインイン情報が `sign-ins.json` に、Agentパネルの会話が `agent.json` に、リレーした接続が `tcp-history/` に入ります。Sniperは `transactions.ndjson` からバイトオフセット指定でボディを読み戻すため、実行中にこれらのファイルを編集しないでください。

## CLIが返すデータ

キャプチャは送信された内容のまま保存され、マスクは一切行われません。`capture http get` はCookie、`Authorization` ヘッダー、リクエストボディをパイプ先（ログファイル、貼り付け先、コーディングエージェント）へそのまま返します。マシンの外へ何を出してよいかは利用者が判断してください。

ローカルAPIは既定のループバック待受では無認証のため、同じユーザー権限で動く任意のプロセスがキャプチャを読めます。`SNIPER_UI_ADDR` にループバック以外を指定すると、他ホストのクライアントには起動時に出力されるワンタイムのブートストラップトークンが必要になります。

`--api` を省略すると、`sniper-cli` はデータディレクトリの `runtime-state.json` に書かれたインスタンスへ接続します。データディレクトリは、`$SNIPER_DATA_DIR` が設定されていればその値、なければ既定のものです。既定の場合、自分で起動したインスタンスとは異なることがあります。複数インスタンスを起動している場合は `--api` を指定してください。

## このツールができないこと

- プロキシを経由しないクライアントの通信はキャプチャしません。
- 証明書ピンニングを行うアプリはSniperのルートCAを拒否します。**Capture ▸ Settings** の **TLS passthrough** にホストを追加すると、復号せずにトンネルを通過させます。IPアドレスへ接続するクライアントにも、TLSで要求する名前で適用されます。一覧にIPアドレスを書くと、そこにあるすべての名前が通過します。Sniperはこのトンネルを読まないため、**Out of scope** の名前も通過します。HTTP履歴のリクエスト数の横にある **hosts not read** には、アプリが証明書を拒否したか接続を切ったホストが並び、ボタンで1つずつ通過させられます。`sniper-cli capture http unread` でも同じ一覧を出力できます。
- MITM経路のクライアント側はHTTP/1.1で話します。gRPCクライアントのようにHTTP/2だけを提示するクライアントは例外です。そのため、ブラウザのHTTP/2固有の問題の検証には向きません。
- CLIが対応する機能は `sniper-cli manifest` で一覧できます。履歴のインスコープ切替とToolsタブはCLI対象外です。
- パッシブ検査のFindingsは、通過済みのトラフィックだけから得られる結果であり、自動でクロールやプローブは行いません。各問題はホスト・エンドポイント・値ごとに1件として記録され、最初に検出したリクエストへリンクします。

## 後片付け

使い捨てインスタンスを停止し、キャプチャ・ルートCA・セッションファイルが入った `SNIPER_DATA_DIR` を削除します。データディレクトリ外に書き込むコマンドもあります。`sniper-cli skills install` はClaudeとCodexのスキルディレクトリへ書き込み、`SNIPER_INSTALL_CLI_PATH=1` はシェル設定ファイルを編集します。

<!-- {% endraw %} -->
