# SniperでのHTTPデバッグ

<!-- {% raw %} so that Pages shows two braces as they are -->

[English](../../guides/http-debugging.md) · [한국어](../../ko/guides/http-debugging.md) · **日本語** · [简体中文](../../zh-cn/guides/http-debugging.md) · [Español](../../es/guides/http-debugging.md)

Sniperはインターセプトプロキシです。このガイドでは、クライアントが送信したリクエストと返ってきたレスポンスを確認する方法、およびリクエストを変更して再送する手順を説明します。デスクトップUIと `sniper-cli` は同じ実行中プロセスを操作します。

インストール方法は [README.ja.md](../../readme/README.ja.md)、設計は [architecture.md](../architecture.md) を参照してください。

## 起動する

`sniper-desktop` はプロキシを同一プロセス内で動かすウィンドウ付きアプリです。`sniper` はウィンドウなしの同一サーバーです。どちらも `127.0.0.1:8080` でプロキシトラフィックを受け付けます。`sniper` は `127.0.0.1:23001` でUIとローカルAPIを提供します。`sniper-desktop` は `SNIPER_UI_ADDR` が未設定の場合、起動ごとに空きポートを割り当て、**Settings ▸ Runtime** の **UI listener** に表示します。

Sniperはデータディレクトリをロックするため、同じディレクトリで2つ目を起動すると `another Sniper runtime is already using data dir ...` で終了します。以下の手順は自身のセッションではなく、専用のディレクトリとポートを指定した使い捨てインスタンスで試してください。この例ではUIが `http://127.0.0.1:18901` で開きます。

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

`capture http list` には `--host`、`--method`、`--status`、`--status-range`、`--mime`、`--since`、`--hide-browser-requests`、`--query`、およびページネーションメタデータ用の `--page` を指定できます。`--query` はリクエストのメタデータ（メソッド、ホスト、パス、ステータス、MIMEタイプ）のみを対象にします。ヘッダーやボディ内の値を探すには `search` を使います。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http search --value A-1 --side request-body
```

一致結果はトランザクション単位でまとまり、各項目に `side`、`offset`、`context` が付きます。結果が空であっても、値が存在しないと断言できるのは `complete` が `true` のときだけです。それ以外は `--max-matches` と `--byte-budget` のどちらに達したかが `stopped_by` に入ります。`unsearchable` は本文を読めなかったトランザクションの数、`partly_searched` は本文がキャプチャ上限で切れているか圧縮されたままのトランザクションの数です。検索は新しいトランザクションから順に行います。`url` の対象は、スキームとホストを含むURL全体です。

UIでは、リクエストかレスポンスの中で4〜200文字の値を選択し、右クリックメニューの **Find "…"** を選びます。現在のフィルタに一致するリクエストのうち、その値を含むものがボディも含めて一覧表示されます。件数の横にある **First in #4** を押すと、その中で最も古いリクエストへ移動するので、値がどこから来たのかが分かります。途中で切れたボディや読めなかったボディは検索できません。その場合はボタンのツールチップに表示されます。一致が多すぎるとき、このボタンは表示されません。

## ファイルを取り込む

HTTPの **⋯ ▸ Import…** は、HARファイルと、Burpの **Save items** で保存したXMLファイルからリクエストを取り込みます（最大64 MiB）。1件が1行になり、元の時刻と `Imported` というメモが付きます。Findings、Map、検索は、キャプチャした行と同じように使えます。レスポンスのない項目はレスポンスのない行になり、読み取れなかった項目の件数はメッセージに表示されます。取り込み時には何も送信しません。CLIでは次のように実行します。`--dry-run` を付けると、取り込まれる内容を先に確認できます。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 capture http import traffic.har --yes
```

HARファイル内のWebSocketメッセージは読み込みません。Javaだけが使うタイムゾーン名も解釈できないため、その時刻はこのコンピューターのタイムゾーンのものとして扱います。

**Import…** はAPI定義も取り込めます。対応する形式はOpenAPI 3、Swagger 2.0、Postmanコレクションで、JSONかYAMLで書かれたものです。定義されたエンドポイントは **Map ▸ APIs ▸ Not called** に入ります（[Service Map](../../integrations/service-map.md#api-lists-and-parameters) を参照）。ファイルからAPIのホストが分からない場合、Sniperはベースアドレスを尋ねます（CLIでは `--base`）。GraphQLスキーマ（イントロスペクションの応答のJSON）も取り込めます。その場合は、GraphQLのアドレスを尋ねます。

## 1件のトランザクションを読む

UIでは履歴の行をクリックすると詳細パネルが開きます。CLIでは次の通りです。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id>
```

レスポンスには `method`、`scheme`、`host`、`path`、`status`、`duration_ms` に加え、`request` と `response` オブジェクトが含まれます。それぞれに `headers`、`body_preview`、`body_size`、`body_encoding`、`content_type`、`preview_truncated` が入ります。

複数メンバーを持つgzipボディは全体をまとめてデコードします。一部が破損している場合や展開結果が16 MiB上限を超える場合は、不完全な結果ではなくエンコード済みのバイト列をそのまま保持します。`body_size` は転送時のサイズを維持し、デコードされたボディには `decoded_body_size` と `content_decoded` が追加されます。0.3.3より前のバージョンで記録されたキャプチャは従来のプレビューを保持するため、残りを見るには再度キャプチャしてください。

## 元のソースコードを読む

アプリ自身のコードが入ったソースマップや、そのソースマップを埋め込んだスクリプトには、HTTPのPrettyとRawの横に **Sources** タブが付きます。アプリのファイルが一覧に並び、選んだファイルの中身が表示されます。ライブラリのファイルは、スイッチをオンにすると一覧に加わります。一覧の中は `↑` と `↓` で移動でき、ペインの下の検索欄は開いているファイルの中を探します。10 MBを超えるボディの場合、Pretty、Raw、Hexに表示されるのは先頭の10 MBです。CLIでは、`--sources` でファイルを一覧し、`--source` で1つを出力します。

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

`changes` には、ステータス、ヘッダー（名前ごと）、ボディの違いが並びます。ボディは、両方がJSONならフィールド単位（`orders[2].owner`）、テキストなら単語単位、バイナリならサイズで比較します。`grpc-status` のようにボディの後に届いたヘッダーは `trailer` として入ります。新しく現れた値には `old` がなく、なくなった値には `new` がありません。`real` は変更の件数です。時刻、UUID、長いランダム値、`Date` ヘッダーのように毎回変わる値は、`"noise": true` 付きで一覧に入りますが、件数には数えません。`stopped` は、ほかにも違いがあり得る理由を示します（`cut_body`、`long_body`、`many_changes`）。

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

**Hide** または `Delete` は、気にする必要のない検出結果を一覧、件数、HTTPの印から外します。閉じた行では、まとまっているすべてを外します。**Rescan** をしても戻りません。非表示にしたものは **⋯ ▸ Hidden** に並び、**Show again** で戻せます。**Clear findings** は、非表示にしたものの記録も消します。

行のメニューの **Copy report** は、検出結果をバグバウンティプログラム向けのMarkdownにまとめます。問題の内容、送信するリクエスト、問題を示すレスポンスの部分、最後のRetestの結果が入ります。閉じた行では、まとまっているものを最大100件まで出力します。サインインに使う値は `[hidden]` に置き換わります。サイトが漏らしたトークンやパスワードも同じで、`ghp_[hidden]` のように種類だけが残ります。ほかの人に送る前に、残りの内容を読んで確認してください。

HTTPやReplayのリクエストのメニューにある **Add finding…** で、自分で見つけた問題を記録できます。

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

HTTP履歴で **⌘E**（WindowsとLinuxは **Ctrl+E**）を押すか、**Filter** の **New from now** にチェックを入れてから、調べたい箇所をクリックします。一覧には、その時点より後に始まったリクエストだけが **Since 21:40** の表示とともに並びます。もう一度押すとその時点から取り直し、Escか × で終わります。この状態はセッションごとに保持され、ウィンドウを閉じると消えます。CLIでは `capture http list --since` に時刻か `30s` のような値を渡します。

## スコープで絞り込む

UIの **Scope** タブでは、キャプチャ済みホスト・パスの横にincludeリストとexcludeリストがあります。HTTP履歴上部の **In scope** ピルで一覧をスコープ内に絞り込めます。CLIでは次の通りです。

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
- パターン内のポートやパスは除去され、`127.0.0.1:18911/api/*` は `127.0.0.1` として保存されます。
- ASCII以外の名前は、ブラウザが送る形式で保存されます（`bücher.example.com` は `xn--bcher-kva.example.com`）。
- 1つの項目に、カンマや空白で区切って複数のホストを書けます。
- ホストを含まない項目や、`192.0.2.0/24` のようなネットワークは拒否され、何も保存されません。

APIには `in_scope_only` パラメータがありますが、`capture http list` に該当フラグはないため `--host` で絞り込んでください。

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

マルチパートアップロードのファイルなど非テキストボディは、ReplayとInterceptでBurpのRawビューと同様に1バイト1文字として表示されます。`filename="a.png"` などを直接書き換えても、触れていないバイトはそのまま送信されます。空のReplayタブやタブメニューの **Import cURL** は `-F` フォームを読み取りますが、ローカルファイルは読まないため `@file` や `<file` で指定されたパートは空になります。

`Content-Type` に `text/plain; charset=euc-kr` のような文字セットの指定があるテキストは、Replay、Intercept、Fuzzer、Sequenceで文字として表示され、その文字セットで送信されます。その文字セットにない文字はUTF-8で送信し、どの文字かをメッセージで知らせます。このようなボディに入れるFuzzerのペイロードはUTF-8になります。

`replay open` や `replay update` の `--host`、`--port`、`--scheme` は、`Host:` ヘッダーを変えずに送信先だけを変更します。`--host` を指定した場合や、Replayタブの入力欄にサーバーを書いた場合は、リクエストの `Host:` がなくても、空でも、サーバーを表さない値でもかまいません。`fuzzer set-template` とFuzzerでも同じです。

`--request-file` や `--stdin` で読み込むリクエストにはスキームが含まれません。`--scheme`、または `--host` に渡したURLのスキームで指定します。これはターゲットの上書きとは見なされません。どちらもなければ、ポートに関係なくHTTPSで送信します。`--host` と `--port` がリクエストの `Host:` ヘッダーと一致していれば、`127.0.0.1` へ平文HTTPで送ることもできます。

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
sniper-cli replay at-once --group "checkout" --dry-run
```

Sniperは各リクエストの末尾だけを送らずに待ち、全部がそろってから一斉に送ります。HTTP/2では1つの接続で最後のフレームをまとめて書き込み、HTTP/1.1では各接続の最後の1バイトを送ります。サーバーが同時に受け付けるHTTP/2リクエストがそれより少ない場合は、その数だけを送り、その旨を結果に表示します。レスポンスは `18 × 200, 2 × 409` のように種類ごとに集計され、押すとその行の1つがHTTPで開きます。10秒待ってもほかがそろわないリクエストは、そのまま末尾を送ります。

### 別のユーザーとして送る

専用セッションのブラウザでユーザーBとしてサインインし、HTTP履歴でそのリクエストの1つを右クリックして **Save sign-in…** を選びます。リクエストのCookieとサインイン用のヘッダーに名前が付き、送信先のホスト用として保存されます。ホストを追加するには、そのホストへのリクエストから同じ名前で保存します。名前は保存元のセッションに属しますが、どのセッションからでも使えます。

Replayでは、PrettyまたはRawのリクエストを右クリックします。**Sign in as** には、そのホスト用に保存した名前が並びます。**Signed out** は、Cookieとサインイン用のヘッダーを外します。レスポンスの上に `user B looks signed out` と表示されたら、そのセッションのブラウザでサインインし直して **Update** を押します。Sniperがサインイン情報を付けるのは、保存したホストへのリクエストだけです。値はセッションのフォルダに保存され、セッションを削除すると一緒に消えます。

アカウントを示すトークン（JWT）が入ったサインイン情報は、そのセッションのブラウザに合わせて自動で更新されます。ブラウザが新しいトークンを受け取ると、Sniperが次にサインイン情報を付けるリクエストからそれを使います。Fuzzerの攻撃や検査の途中でも同じです。それ以外のサインイン情報と、自分で書き換えた値は、変更するまでそのままです。

```bash
sniper-cli sign-in save --request <id> --name "user B" --session-id <session-id> --yes
sniper-cli replay open --transaction-id <transaction-id> --sign-in "user B" --yes
```

`capture http replay`、`replay open`、`replay update`、`fuzzer set-template` には `--sign-in <name>` か `--signed-out` を指定できます。`sign-in list` が出力するのは名前、ホスト、ヘッダー名だけで、値は出力しません。

### GraphQLリクエストを見分ける

GraphQLサービスはすべてのリクエストを1つのパスで受けるため、HTTP履歴ではパスの後に操作名を表示します。例えば `/graphql · query GetOrder` です。ほかに3つの操作があるバッチは `/graphql · query GetOrder +3` になります。操作名は検索欄で探せます。**Map ▸ APIs** では操作ごとに1行になります。名前のない操作は、`query {order, me}` のようにフィールドで表します。以前のバージョンでキャプチャしたリクエストに操作名は付きません。

### ほかのユーザーも同じデータを取得できるか調べる

1人のユーザーとしてサービスをひととおり操作してから、HTTP履歴のリクエストを右クリックして **Check ▸ Check access…** を選びます。対象は、そのリクエストだけか、表示中のすべてかを選べます。次に、対象ホスト用に保存したサインイン情報、**Signed out**、またはその両方を選びます。その下の行に、送信するリクエストの件数が表示されます。**Check** を押すまで何も送りません。

各エンドポイントには、選んだアカウントごとに1回と、キャプチャしたままの内容で2回送ります。この2回の間で違う部分は毎回変わる値なので、違いとして数えません。結果は **Scan ▸ Access** に、アカウントごとの列で表示されます。

| 判定 | レスポンス |
| --- | --- |
| **Same** | 所有者と同じ。ステータスが同じで、意味のある違いがない |
| **Different** | 2xxだが、データが異なる。`/me` など |
| **Refused** | 401、403、サインインページ、所有者には2xxが返る場所での404か405、データのないGraphQLエラー |
| **Unclear** | それ以外。応答がない、途中で切れた、大きすぎる、中身がないなど |

あるアカウントが **Same** で、サインアウト状態ではデータを取得できない行は強調表示されます。サインアウト状態の結果が **Refused**、**Different**、リダイレクト、429以外の4xxのどれかになった行です。これは手がかりにすぎず、全ユーザー向けのデータかもしれません。サインアウト状態も **Same** の場合や、ほぼ同じ内容で **Unclear** の場合、そのページは公開されています。サインインするとページのhead内のリンクが変わるため、公開ページでも完全には一致しないことがあります。セルを押すと、違いに印を付けた2つのレスポンスが表示されます。

送信するのは、GET、HEAD、GraphQLのqueryだけです。エンドポイントごとに、2xxが返った最新のリクエストを1件使います。GraphQLでは、変数に関係なく、操作ごとに1つのエンドポイントとします。保存済みのアカウントも同じエンドポイントを要求していた場合は、アカウントごとに最新の1件を送ります。`route=` や `action=` のような値はページを選ぶものなので、値ごとに別のエンドポイントとします。次のものは送りません。

- 静的ファイル、WebSocket、サインアウト用のパス
- GraphQLのmutationとsubscription、テキストのないGraphQLのPOST（ハッシュだけを送るpersisted query）
- キーやワンタイムコードを含むURL
- Scope外のホスト、サインイン情報のないリクエスト
- Fuzzer、テンプレートスキャン、Sniperの検査が試して2xxが返らなかったものと、**Through a cache** のランダムな名前（そのリクエストだけを選んで検査する場合は送ります）
- **Signed out** がオフのとき、選んだアカウントのどれも保存されていないホスト

所有者のアカウントには重ねて送りません。Sniperが保存済みのアカウントを見分ける手がかりは3つあります。保存した値、その一部でほかの保存済みアカウントにはないもの（`Authorization` のないページのCookieなど）、同じアカウントを示すトークン（JWT）です。トークンは更新前のものでもかまいません。**Update** の前の値は、このようなトークンと一緒にあったものだけを手がかりにします。**Owner** の横に名前がない行は、選んだアカウント自身のリクエストかもしれないので、誰のデータかを確認してください。所有者がサインアウト状態に見える場合や、2xxが返らない場合、GraphQLエラーが返る場合は、行にその旨を表示し、ほかのアカウントには送りません。セッションごとに直近20回の検査を保持します。エンドポイントが合計5,000件を超えると、保持する回数は減ります。送ったリクエストはHTTP履歴に残ります。

```bash
sniper-cli access check --host app.example.com --as "user B" --signed-out --dry-run
sniper-cli access check --host app.example.com --as "user B" --signed-out --yes
sniper-cli access show --id <check-id>
```

この `--dry-run` は、件数、ホスト、使えるアカウントをSniperに問い合わせて表示します。

**Through a cache** は、所有者のページが、誰でも読める場所にキャッシュされないかを調べます。アプリが `/me;x.css` を `/me` と読み、CDNが末尾を見てスタイルシートとして保存すると、そのリンクを開いた人のページがキャッシュに残ります。このチェックボックスは、キャプチャしたそのホストのレスポンスに `Age`、`X-Cache`、`X-Cache-Status`、`CF-Cache-Status` のどれかがある場合だけ表示されます。対象はGETだけで、通常のアドレスではサインアウト状態でデータを取得できなかったものに限ります。

1. 所有者として、ランダムな名前を付けたアドレスへ送ります。`/me/<name>.css` と、名前の前を `;`、`%3b`、`%0a`、`%00`、`%23`、`%3f` に変えた形です。キャプチャ済みのキャッシュヒットから、`/share/` が保存されると分かる場合は、`/share/%2f..%2fme?<name>` も試します。
2. 所有者のデータが返ったら、サインアウト状態で同じアドレスへ送ります。
3. それでもデータが返ったら、所有者が一度も使っていない新しい名前で、サインアウト状態で送ります。

**Cache** 列が **Same** になり、行が強調表示されるのは、2でデータが返り、3では返らなかった場合だけです。このとき `Anybody can read it at /me;<name>.css` と表示されます。3でも返った場合はキャッシュがなくても読めるため、**Unclear** になり、`Open to anybody under this form` と表示されます。サインインページもキャッシュされることがあるので、`X-Cache: HIT` は証拠になりません。パスの先頭部分ごとに、最初のエンドポイントには最大17件を送ります。同じ先頭部分のほかのエンドポイントには、最初の結果で除外できなかった形だけを送ります。判断材料が足りないレスポンスが返った形は、もう一度試します。すべての形を除外した場合は、ダッシュにポインターを合わせるとその旨が表示されます。ダイアログの行に出る件数は最大値です。

キャッシュされると、ランダムな名前でページのコピーがキャッシュに残ります。テスト用のアカウントを使ってください。

```bash
sniper-cli access check --host app.example.com --through-cache --dry-run
sniper-cli access check --host app.example.com --through-cache --yes
```

### 変更が反映されたか確認する

200が返っても、ユーザーBがユーザーAの注文を変更できたとは限りません。書き込みを無視して200を返すサーバーも、書き込んだうえで404を返すサーバーもあります。**Send** の横のメニューにある **Check change…** は、所有者に返る内容で確かめます。POST、PUT、PATCH、DELETEで使えます。

送る値はReplayタブに入力します。**Send as** では、そのホスト用に保存したサインイン情報、**Signed out**、**As written** のどれかを選びます。**As written** は、`is_admin` のようなフィールドを自分で追加した場合に使います。**Look at** では、変更の対象を表示するGETを選びます。HTTPにある同じパスの新しいものが先に、1つ上のパスのものが後に並びます。**Send as** のアカウントが送ったGETは並びません。そのアカウントに以前から見えていた内容からは、他人のデータのことが分からないためです。候補がなければ、対象を表示するページを開いてください。

**Send** を押すと、所有者として2回確認し、書き込みを1回送り、もう一度確認します。変化がなければ2秒後にもう一度確認し、それでも同じ場合に **Unchanged** とします。応答がなくても、書き込みを送り直すことはありません。最初の確認で完全な2xxが返らない場合や、サインアウト状態に見える場合は、書き込みを送りません。所有者がサインインし直す前のGETは、現在保存されているサインイン情報で送り、その旨を結果に表示します。

| 判定 | 意味 |
| --- | --- |
| **Changed** | 所有者に返る内容が `status: "open" → "cancelled"` のように変わったか、404か410になった。書き込みへの応答は判定に使わない |
| **Unchanged** | 書き込みに2xxが返り、所有者に返る内容は同じ |
| **Refused** | 書き込みに401、403、404、405、サインインページ、GraphQLエラーのどれかが返り、所有者に返る内容は同じ |
| **Unclear** | 判断できない。理由も表示される。例：時刻だけが違う、一覧の順序が違う、最後の確認に失敗した、書き込みに202が返ったので後で処理されるかもしれない、送った値がすべて元から入っていた（書き込みが拒否された場合も含む） |

最初の2回の確認の間で違う部分は、閲覧数などの毎回変わる値なので数えません。**Changed** には元の値が表示されますが、Sniperが元に戻すことはありません。**Add finding…** を押すと、その値を入れた検出結果を書き始められます。サインインに使う値は表示しません。送ったリクエストはHTTP履歴に残ります。

```bash
sniper-cli access change --tab-id <tab-id> --as "user B" --dry-run
sniper-cli access change --tab-id <tab-id> --look 118 --as "user B" --yes
```

`--dry-run` は、確認に使えるGETを一覧表示します。`--look` を省略すると、その先頭を使います。

### 403の迂回を試す

403は、アプリの前段にあるプロキシが返していることがよくあります。プロキシとアプリで同じアドレスの読み方が違うと、プロキシが拒否するはずのリクエストにアプリが応答することがあります。HTTP履歴か **Scan ▸ Access** で、401か403が返ったGETまたはHEADを右クリックし、**Check ▸ Try ways around…** を選びます。ダイアログに、送信する最大件数（52件以下）が表示されます。

**Try** を押すと、拒否されたリクエスト、その書き方を変えたもの（最大24通り）、もう一度拒否されたリクエストを、同じサインイン情報で1件ずつ順に送ります。

- パス：末尾に `/`、`/.`、`;`、`;.json`、`.json`、`%20`、`%09` のどれかを付ける。スラッシュを `//`、`/./`、`/x/..;/`、`/x/%2e%2e/` に変える。1文字を `%61` や `%2561` の形にする。大文字にする。パスが `v1` より新しいバージョンなら `v1` に変える。
- `X-Original-URL` と `X-Rewrite-URL` にパスを入れ、`/` へ送る。
- `X-Forwarded-For` など、クライアントのアドレスを示すヘッダーに `127.0.0.1` を入れる。

メソッド、ホスト、`Host` ヘッダーは変えません。2xxが返った方法は、存在しないパスでも1回試し、そちらには別の内容が返る場合だけ有効とします。パスをヘッダーに入れる2つの方法では、存在しないパスへさらに1回送ります。毎回変わるページからは何も分からないためです。そのため、トップページが返っただけのものや、何にでも200を返すアプリは結果に出ません。

| 結果 | 意味 |
| --- | --- |
| **Same as #118** | #118で別のサインイン情報に返ったものと同じ内容 |
| **Same as** のない行 | 迂回できた。ほかのパスでは返らない2xxなので、何が表示されるかを確認する |
| `3 answer so for any path` | 存在しないパスでも同じ内容が返る |
| `2 unclear` | 5xx、応答なし、空の応答、毎回変わるページ、ステータスは200でも本文で拒否しているもの。`sniper-cli` は個別に出力する |

迂回できた方法があれば、最後に拒否されたリクエストを最大8回送ります。複数のサーバーのうち1台だけが何も拒否しないことがあるためです。1回でも拒否されなければ、リクエストを変えなくても拒否されないということなので、結果を出しません。429が返るか、3通り続けて応答がなければ、検査は終わります。送ったリクエストはHTTP履歴に残ります。

```bash
sniper-cli access around --request 12 --dry-run
sniper-cli access around --request 12 --yes
```

<a id="checking-the-values-of-a-request"></a>
### リクエストの値を検査する

HTTP履歴のリクエストを右クリックして **Check ▸ Check inputs…** を選ぶと、サーバーがただのテキストとして扱っていない値を探せます。ダイアログに、対象の値と送信する件数が表示されます。件数は3件と、値ごとに最大16件です。ホストはScopeに入っている必要があります。

対象は、クエリ、フォーム、JSONの値と、パス内のIDで、最大10個です。Cookie、ヘッダー、パスワード、CSRFトークンは対象外です。**Check** を押すと、値ごとに次のものを1件ずつ順に送ります。

| 送るもの | 分かること |
| --- | --- |
| `'` と `''`、`"` と `""`、`\` と `\\` | 1つ目だけ応答が変わる。値がクエリやスクリプトの引用符の中にある |
| 数値の後に `/0` と `/1` | サーバーが値を計算している。引用符のないクエリなど |
| それ以外の値の後に `/*x*/` と `/x*/` | サーバーがコメントを読み飛ばしている。`ORDER BY` など |
| IDの代わりに `x/../1002` | 値が別のリクエストのアドレスに入っている |
| `{{ }}`、`${ }`、`#{ }`、`<%= %>` の中の足し算 | テンプレートエンジンが計算している |
| `<`、`"`、`'` | エスケープされずにページに出る |
| OASTサーバーのアドレス（OASTがオンの間） | サーバーがそのアドレスを開くか、ホスト名を引いている |

反応した値は別の記号でも試し、毎回同じように反応するかを確かめます。エスケープされない出力は、1回の応答で判断します。最後に元のリクエストをもう一度送ります。反応した値があれば最大8回送ります。その後、値は **Findings** に入り、ダイアログの該当行から開けます。2つの応答のステータスが違う場合は、**Retest** も使えます。後の検査で同じ問題がまた見つかると、Retestの結果は **Still there** に置き換わります。**Stop** を押すと検査は終わり、何も記録しません。

アドレスに置き換えるのは、URLかホスト名が入っている値と、`url`、`imageUrl`、`webhook` のように名前からアドレスだと分かる値です。送るのは値ごとに1件で、名前だけがアドレスを示し、値がURLでない場合は2件です。このほかに、アプリが読まない場所にアドレスを入れたものを、検査全体で1件送ります。見つけたアドレスを何でも開くフィルターを、サーバーの反応と間違えないためです。その後、OASTサーバーに10秒間コールバックを問い合わせます。HTTPのコールバックが届けばHigh、DNSのコールバックだけならLowの検出結果になります。プロキシやメールの検査もホスト名を引くからです。そのアドレスへのリダイレクトは数えません。ページを表示したブラウザのように、このマシンからSniperを経由した接続も数えません。後から届いたコールバックは、原因になったリクエストと一緒に **Capture ▸ OAST** に表示されます。この検出結果は **Retest** では確かめられないため、もう一度 **Check inputs…** を選んでください。OASTがオフの間は、試さなかった値がダイアログに表示されます。

`2 values unclear` は、その値について何も記録しなかったことを示します。ページが毎回変わる場合などです。記号に403か406が返った場合は、アプリではなくフィルターの応答と見なします。429か503が返るか、3件続けて応答がなければ、検査は終わります。

POST、PUT、PATCH、DELETEでは、送るリクエストのどれもがデータを変える可能性があり、最大163件、アドレスも送る場合は最大184件になります。**Check** を押す前に、その旨がダイアログに表示されます。

```bash
sniper-cli findings check-inputs --request 12 --dry-run
sniper-cli findings check-inputs --request 12 --yes
sniper-cli findings check-inputs --request 14 --can-change --yes
```

<a id="guessing-parameters"></a>
### パラメータを推測する

エンドポイントは、`debug` や `include_deleted` のように、ページ、スクリプト、応答のどこにも出てこないパラメータを受け取ることがあります。探すには、HTTP履歴のGETかHEADを右クリックして **Check ▸ Guess parameters…** を選びます。**Query** か **Headers** を選ぶと、送る名前の数とリクエストの件数がダイアログに表示されます。ホストはScopeに入っている必要があります。

**Query** では、このセッションに出てきた名前を先に送ります。同じサイトのほかのエンドポイントが受け取るパラメータと、JSON応答のフィールドです。その後に、アプリでよく使われる約1,450個の名前を送ります。**Headers** では、`X-Forwarded-Host` のように、サーバーやフレームワークが読む約100個を送ります。サインインに使う名前と、`delete` のように操作を指示する名前は送りません。

1件のリクエストに多くの名前を入れ、それぞれに `7-k3f0a9c41b7d2e85` のようなランダムな値を付けます。応答が変わると、名前が1つ残るまでグループを半分に分けていきます。残った名前は、架空の名前と比べながら5回試します。5回とも同じ結果になり、架空の名前では何も起きなければ、ダイアログに次のどちらかが表示されます。

- `include_deleted changes the answer`
- `lang comes back in the page`：値がページに出ているので、どうエスケープされるかを確認してください

行を押すと、HTTP履歴でそのリクエストが開きます。**Findings** には、見つかった名前をまとめたInfoの検出結果が、エンドポイントごとに、パラメータとヘッダーで1件ずつ入ります。次に実行すると置き換わります。何も見つからなければ、何も記録しません。組み合わせたときだけ効果がある名前は特定できないため、そのような名前があるかもしれないことを結果に表示します。

広告や順序がランダムな一覧のように、ページが毎回変わる場合は、変わる部分とすべての数字を比較から外し、その旨を結果に表示します。変わらない部分がページの半分に満たなければ、ステータスだけを比べます。知らない名前をすべて拒否するサーバーでは、何も見つけられません。リクエストのアドレスや、受け取った内容をすべてそのまま表示するページでも問題ありません。値が返ってきたと見なすのは、同じリクエストに入れた架空の名前の値より多く出てくる場合だけです。

**Headers** のリクエストでは、アドレスにランダムな名前を付けます。応答がキャッシュに残って、ほかの人に返るのを防ぐためです。429か503が返るか、3件続けて応答がなければ、推測は終わります。サーバーが受け付けるアドレスの長さを調べるリクエストは、この3件に数えません。名前を加えていない元のリクエストに、前段のフィルターのページなど、以前と違うページが返った場合も終わります。このときは、それまでに試した名前の数を結果に表示します。**Stop** を押しても終わります。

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

データディレクトリには `certificates/`、`sessions/`、`runtime-state.json`、`startup-settings.json`、`ui-settings.json` が置かれます。各セッションディレクトリには `snapshot.json`、`state.json`、`workspace.json`、`fuzzer.json`、`transactions.ndjson`、`transactions.meta.ndjson` と2つの `.journal` ファイルが入ります。Sniperは `transactions.ndjson` からバイトオフセット指定でボディを読み戻すため、実行中にこれらのファイルを編集しないでください。

## CLIが返すデータ

キャプチャは送信された内容のまま保存され、マスクは一切行われません。`capture http get` はCookie、`Authorization` ヘッダー、リクエストボディをパイプ先（ログファイル、貼り付け先、コーディングエージェント）へそのまま返します。マシンの外へ何を出してよいかは利用者が判断してください。

ローカルAPIは既定のループバック待受では無認証のため、同じユーザー権限で動く任意のプロセスがキャプチャを読めます。`SNIPER_UI_ADDR` にループバック以外を指定すると、他ホストのクライアントには起動時に出力されるワンタイムのブートストラップトークンが必要になります。

`--api` を省略すると、`sniper-cli` は既定データディレクトリの `runtime-state.json` に書かれたインスタンスへ接続するため、手動起動した別インスタンスとは異なる場合があります。複数インスタンスを起動している場合は `--api` を指定してください。

## このツールができないこと

- プロキシを経由しないクライアントの通信はキャプチャしません。
- 証明書ピンニングを行うアプリはSniperのルートCAを拒否します。**Capture ▸ Settings** の **TLS passthrough** にホストを追加すると、復号せずにトンネルを通過させます。IPアドレスへ接続するクライアントにも、TLSで要求する名前で適用されます。一覧にIPアドレスを書くと、そこにあるすべての名前が通過します。Sniperはこのトンネルを読まないため、**Out of scope** の名前も通過します。HTTP履歴のリクエスト数の横にある **hosts not read** には、アプリが証明書を拒否したか接続を切ったホストが並び、ボタンで1つずつ通過させられます。`sniper-cli capture http unread` でも同じ一覧を出力できます。
- MITM経路のクライアント側はHTTP/1.1で話します。gRPCクライアントのようにHTTP/2だけを提示するクライアントは例外です。そのため、ブラウザのHTTP/2固有の問題の検証には向きません。
- CLIが対応する機能は `sniper-cli manifest` で一覧できます。履歴のインスコープ切替とToolsタブはCLI対象外です。
- パッシブ検査のFindingsは、通過済みのトラフィックだけから得られる結果であり、自動でクロールやプローブは行いません。各問題はホスト・エンドポイント・値ごとに1件として記録され、最初に検出したリクエストへリンクします。

## 後片付け

使い捨てインスタンスを停止し、キャプチャ・ルートCA・セッションファイルが入った `SNIPER_DATA_DIR` を削除します。データディレクトリ外に書き込むコマンドもあります。`sniper-cli skills install` はClaudeとCodexのスキルディレクトリへ書き込み、`SNIPER_INSTALL_CLI_PATH=1` はシェル設定ファイルを編集します。

<!-- {% endraw %} -->
