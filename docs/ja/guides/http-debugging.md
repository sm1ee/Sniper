# SniperでのHTTPデバッグ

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

Sniperから、プロキシと証明書が設定済みのブラウザを直接開けます。トップバーまたは空の履歴画面にある **Open browser** をクリックします。横の矢印メニューにインストール済みのブラウザが表示され、既定ブラウザの印と **Make default** があります。**More browsers…** で残りのブラウザとインストール用リンクが表示されます。チェックボックスの **Let an agent drive it**（`--agent`）と ブラウザ終了時に削除される **Throwaway profile**（`--fresh`）はその回の起動にのみ適用されます。

CLIからの実行例：

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser open --browser chrome --agent --yes
```

`capture browser list` は、インストール有無にかかわらずそのプラットフォームでSniperが認識する全ブラウザを一覧表示します。`"default": true` は無指定時に開くブラウザ、`"preferred": true` は保存済みの選択を示し、falseの項目は省略されます。未インストールのブラウザには `"installed": false` とベンダーのダウンロードページ `install_url`（メニューの **Install** リンク）が入ります。egoのコマンドやエージェントスキルなど不足している要件がある場合は、確認先を示す `hint` が返ります。Sniperがブラウザやスキルをインストールすることはありません。

`capture browser prefer --browser <name|auto> --yes` はユーザー単位で既定ブラウザを保存し、`auto`（メニューの **Use auto**）で解除します。`--browser` には `chrome`、`edge`、`brave`、`chromium`、`ego`、`aside`、`browseros-neo` を指定できます。未設定時は ego、Aside、BrowserOS neo、Chrome、Edge、Brave、Chromium の順で最初にインストール済みのブラウザを開きます。保存したブラウザがアンインストールされている場合は同じ順でフォールバックし、`warnings` にその旨を出力します。

アクティブでないセッション用に開いたブラウザは専用のプロファイルを使うため、ログアウトした状態で起動します。**Open browser** メニューの **Share sign-ins**（`capture browser share-sign-ins --enabled true --yes`）をオンにすると、同じ種類の Sniper ブラウザすべての Cookie を持って起動します。どれか 1 つでログインすれば、次に開くブラウザもログイン済みになります。同じ Cookie が複数のブラウザにある場合は、最後に更新されたものを使います。Windows と、`sqlite3` コマンドのない Linux では、最後に Cookie を保存したブラウザの分だけを使います。2 つのチェックボックスと違い、このスイッチは保存されます。コピーは起動時にディスク上の Cookie から行います。Chromium は約 30 秒ごとに Cookie をディスクに書き込みます。起動後のログインはそのウィンドウにだけ残り、ローカルストレージはコピーしません。既定はオフです。2 人のユーザーとしてテストするにはブラウザを分ける必要があるためです。`capture browser open` の結果はウィンドウの色（`color`、`color_name`）を示し、`session port list` はセッションごとの色（`browser_color`、`browser_color_name`）を示します。ego lite 0.6.5 以降はウィンドウに色が表示されません。ego を操作するエージェントは代わりにタスクスペース名にセッション名を入れます。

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

各ブラウザのプロファイルは `<SNIPER_DATA_DIR>/browser-profiles/<browser>` に1つ保持されます。Sniperから開いたウィンドウで一度サインインすれば、同じデータディレクトリを使い `--fresh` を付けない限り次回以降もログイン状態が引き継がれます。別プロファイルからログイン情報をコピーすることはありません。サインインを繰り返し求められる場合は、起動間で `chrome://version` のプロファイルパスを比較してください。

一度限りのクリーンなテストには `--fresh` を使います（保存済みプロファイルは維持されます）。ログインを消すには、Sniperが開いたブラウザ内でサイトデータを削除してください。Sniper側に独自のリセット機能はありません。サインインが繰り返される問題の切り分けで、サイトデータやAsideのパスワード保管庫を削除しないでください。

Asideとegoには独自のアカウント画面や初回案内があります。

- SniperはAsideのアカウント画面をスキップしません。Asideはアカウントなしのローカルプロファイルに対応しています（[changelog](https://docs.aside.com/changelog/native)、v1.0.728.1）が、[内蔵AIモデル](https://docs.aside.com/help/ai) にはアカウントが必要です。再起動後にオンボーディングが再表示される場合はバージョンを確認してください（v1.0.922.1で修正済み）。`aside` CLIは別系統でサインインし（`aside account status`）、Sniperはその認証情報に触れません。
- egoのエージェント連携を使う前に、初回オンボーディングを完了させてください。これにより `ego-browser` コマンドが登録されます（[quick start](https://lite.ego.app/document/en/docs/quick-start)）。SniperはegoのSpaceを作成しません。egoの [native API](https://github.com/citrolabs/ego-lite/blob/main/docs/native-bindings-api.md) でSpaceを作るエージェントは、名前が重複し得るため数値IDで参照してください。完了済みのSpaceはユーザーの所有物であり、自動で引き継がないでください。

#### 2つの操作方式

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

#### 再起動・上限・警告

- 同じプロファイルでブラウザが起動中のまま再度開くと、そのブラウザに新しいウィンドウを開きます（`"reused": true`）。
- 起動中のブラウザが別のプロキシ向けに起動されていた場合、または今回要求したDevToolsポートなしで起動されていた場合は拒否され、理由が返ります。ブラウザを完全終了して開き直す（必要なら `--agent` 付き）か、`--agent --fresh` で別インスタンスを開いてください。
- 異なるブラウザは並行起動できます。`--fresh` ブラウザは同時に最大8つまで開けます。
- プロキシがループバック以外で待ち受けている間は、ローカルポートへ転送され得るためDevToolsポートは拒否されます。この検査はブラウザ起動時にのみ行われるため、プロキシをループバック以外へ変更する前にDevToolsポート付きブラウザを終了してください。
- ブラウザの起動失敗や即終了は、出力末尾とともに `warnings`（UIではトースト）へ報告されます。永続プロファイルでは全出力が `sniper-launch.log` に残ります。
- 新規ブラウザは特に初回起動時、ベンダー向け通信（更新、設定、クラッシュ報告）を行います。履歴を対象ホストで絞り込むと非表示にできます。

## 別のプロキシ経由で転送する

**Capture → Settings** で **Proxy chain** を有効にし、上流プロキシ（`http://127.0.0.1:8081` や `socks5h://127.0.0.1:1080` など）と任意のユーザー名・パスワードを入力します。キャプチャ対象トラフィック、Replay、Fuzzer、Sequenceがすべてそこを経由します。上流プロキシが失敗するとリクエストも失敗し、直接接続へフォールバックしません。**Connect directly to** に指定したホスト（`*.example.com` などのスコープパターン）はチェーンを迂回します。

設定はセッション単位で保持され、パスワードはディスク上のセッションファイルに保存されます。`sniper-cli capture proxy` で設定を読み取り、`sniper-cli capture proxy --stdin --yes` で `enabled`、`url`、`username`、`password`、任意の `bypass_hosts` 配列を含むJSONから上書きできます。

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

`capture http list` には `--host`、`--method`、`--status`、`--status-range`、`--mime`、`--since`、`--query`、およびページネーションメタデータ用の `--page` を指定できます。`--query` はリクエストのメタデータ（メソッド、ホスト、パス、ステータス、MIMEタイプ）のみを対象にします。ヘッダーやボディ内の値を探すには `search` を使います。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http search --value A-1 --side request-body
```

一致結果はトランザクション単位でまとまり、各項目に `side`、`offset`、`context` が付きます。結果が空であっても、値が存在しないと断言できるのは `complete` が `true` のときだけです。それ以外は `--max-matches` と `--byte-budget` のどちらに達したかが `stopped_by` に入ります。`unsearchable` は本文を読めなかったトランザクションの数、`partly_searched` は本文がキャプチャ上限で切れているか圧縮されたままのトランザクションの数です。検索は新しいトランザクションから順に行います。

## 1件のトランザクションを読む

UIでは履歴の行をクリックすると詳細パネルが開きます。CLIでは次の通りです。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id>
```

レスポンスには `method`、`scheme`、`host`、`path`、`status`、`duration_ms` に加え、`request` と `response` オブジェクトが含まれます。それぞれに `headers`、`body_preview`、`body_size`、`body_encoding`、`content_type`、`preview_truncated` が入ります。

複数メンバーを持つgzipボディは全体をまとめてデコードします。一部が破損している場合や展開結果が16 MiB上限を超える場合は、不完全な結果ではなくエンコード済みのバイト列をそのまま保持します。`body_size` は転送時のサイズを維持し、デコードされたボディには `decoded_body_size` と `content_decoded` が追加されます。この変更以前に記録されたキャプチャは従来のプレビューを保持するため、残りを見るには再度キャプチャしてください。

## レスポンスを描画する

HTTP履歴、Replay、Fuzzer結果の **Render** タブは、スクリプト・フォーム・リンク・ネットワークアクセスを無効にしたサンドボックスフレーム内でHTMLと画像を描画します。**Settings ▸ Display ▸ Load images, styles and fonts in Render** を有効にすると、ページが参照する画像・スタイルシート・フォントをSniperとプロキシチェーン経由で取得します。これらのリクエストは対象サイトおよびページが参照する外部ホストへ送信され、HTTP履歴には記録されません。スクリプトは一切実行されません。

## 履歴でのFindings表示

HTTP画面の **Findings**（またはFindings画面の **Mark in HTTP**）を有効にすると、検出結果のあるリクエストのNotes欄に重要度バッジが付き、行の色付け（Settings ▸ Display、カラーフィルタで抽出可能）と根拠のハイライトが表示されます。手動で設定したメモやカラータグがある場合はそちらが優先されます。

## ルートCAの信頼と注意点

SniperはTLSを終端してHTTPSを読み取ります。初回起動時にルートCAを1つ生成してデータディレクトリに保存し、トラフィック到着時にホストごとの証明書を署名します。ルート証明書はプロキシ内蔵の `sniper` ホストから取得できます。

```bash
curl -s -x http://127.0.0.1:18902 http://sniper/cert/root.pem -o /tmp/sniper-doc-root-ca.pem
openssl x509 -in /tmp/sniper-doc-root-ca.pem -noout -subject -issuer -dates
```

プロキシ経由のブラウザで `http://sniper`（または `https://sniper`）を開くと **Download PEM** と **Download DER** ボタンがあります。DER形式は `http://sniper/cert/root.der` およびローカルAPIの `/api/certificates/root.der` からも取得できます。デスクトップUIでは **Settings ▸ Runtime ▸ Certificate authority ▸ Open folder** から格納フォルダを開けます。

ルートCAを信頼したマシンは、秘密鍵を持つ者が署名した**あらゆる**ホストの証明書を受け入れます。秘密鍵はデータディレクトリ内に平文で保存されています。テスト用マシンでのみ信頼し、作業が終わったら削除してください。

ルートを信頼しないクライアントはエラーになります。curlでは `SSL certificate problem: self signed certificate in certificate chain` が出ます。1回のcurl実行だけ信頼させるには `--cacert /tmp/sniper-doc-root-ca.pem` を指定します。復号されたHTTPSリクエストは、トンネル用の `CONNECT` 行と並んで通常の履歴に表示されます。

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
- ASCII 以外の名前は、ブラウザーが送る形式で保存されます（`bücher.example.com` は `xn--bcher-kva.example.com`）。
- 1 行に、カンマや空白で区切って複数のホストを書けます。
- ホストを含まない行や、`192.0.2.0/24` のようなネットワークは拒否され、何も保存されません。

APIには `in_scope_only` パラメータがありますが、`capture http list` に該当フラグはないため `--host` で絞り込んでください。

## リクエストを変更してリプレイする

UIでは履歴の行を右クリックして **Send to Replay**（⌘R）を選び、Replayタブで生リクエストを編集して **Send** を押します。CLIでも同じ3ステップです。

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

`replay open` や `replay update` の `--host`、`--port`、`--scheme` は、`Host:` ヘッダーを変えずに送信先だけを変更します。`Host:` がIPアドレスのリクエストを別の送信先へ送れるのはHTTP/1.1だけです。

`--request-file` や `--stdin` で読み込むリクエストにはスキームが含まれません。`--scheme` または `--host` に渡したURLのスキームでそれを指定でき、これはターゲット上書きとは見なされません。`--host` と `--port` がリクエストの `Host:` ヘッダーと一致していれば、`127.0.0.1` への平文HTTP送信も可能です。

`replay open` や `replay update` の `--label` でタブ名を付けられます。複数リクエストを送るエージェントが用途を記録するのに使えます（例：`replay update --tab-id <tab-id> --label "closed orders" --yes`）。`--label ""` で名前を消せます。ラベルのみの更新は保存済みWebSocketタブにも使え、リクエストは送信しません。ラベルの連続空白は圧縮され、最大80文字です。リクエストやターゲットのオプションと併用する場合はHTTPタブである必要があります。

同じコマンドの `--group` は、その名前のグループにタブを入れます。新しい名前ならグループが作られます（例：`replay open --request-file login.txt --group "login" --yes`）。`--group ""` でグループから外します。対象はHTTPタブだけです。アプリでは、タブを右クリックしてグループに移すかドラッグして入れ、グループ名をクリックして折りたたみます。Cmd+クリック（WindowsとLinuxはCtrl+クリック）やShift+クリックで複数のタブを選ぶと、まとめて移せます。

## セッションの保存場所

セッションごとにキャプチャ済みトラフィック、スコープ、Replayタブ、設定が分かれます。保存先はデータディレクトリ配下（既定は `~/.sniper`、または `SNIPER_DATA_DIR`）です。`session list` で各セッションの `storage_path` を確認できます。新規セッションは空で作成され、直ちにアクティブになります。全ツールの左にあるセッション一覧からワンクリックで表示でき、トップバー左端のボタンで折りたためます。名前を変えるにはSession画面でセッション名をダブルクリックするか、一覧で右クリックして **Rename session** を選びEnterを押すか、`session rename --id <id> --name <name> --yes` を実行します。

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  session create --name 'orders-api' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session switch --id <id> --yes
```

データディレクトリには `certificates/`、`sessions/`、`runtime-state.json`、`startup-settings.json`、`ui-settings.json` が置かれます。各セッションディレクトリには `snapshot.json`、`state.json`、`workspace.json`、`transactions.ndjson`、`transactions.meta.ndjson` と2つの `.journal` ファイルが入ります。Sniperは `transactions.ndjson` からバイトオフセット指定でボディを読み戻すため、実行中にこれらのファイルを編集しないでください。

## CLIが返すデータ

キャプチャは送信された内容のまま保存され、マスクは一切行われません。`capture http get` はCookie、`Authorization` ヘッダー、リクエストボディをパイプ先（ログファイル、貼り付け先、コーディングエージェント）へそのまま返します。マシンの外へ何を出してよいかは利用者が判断してください。

ローカルAPIは既定のループバック待受では無認証のため、同じユーザー権限で動く任意のプロセスがキャプチャを読めます。`SNIPER_UI_ADDR` にループバック以外を指定すると、他ホストのクライアントには起動時に出力されるワンタイムのブートストラップトークンが必要になります。

`--api` を省略すると、`sniper-cli` は既定データディレクトリの `runtime-state.json` に書かれたインスタンスへ接続するため、手動起動した別インスタンスとは異なる場合があります。複数インスタンスを起動している場合は `--api` を指定してください。

## このツールができないこと

- プロキシを経由しないクライアントの通信はキャプチャしません。
- 証明書ピンニングを行うアプリはSniperのルートCAを拒否します。**Capture ▸ Settings** の **TLS passthrough** にホストを追加すると、復号せずトンネル通過させます。HTTP履歴のリクエスト数の横にある **hosts not read** には、アプリが証明書を拒否したか接続を切ったホストが並び、そこから通過させることもできます。`sniper-cli capture http unread` でも同じ一覧を出力できます。
- MITM経路のクライアント側はHTTP/1.1で話します。gRPCクライアントのようにHTTP/2だけを提示するクライアントは例外です。そのため、ブラウザのHTTP/2固有の問題の検証には向きません。
- CLIが対応する機能は `sniper-cli manifest` で一覧できます。履歴のインスコープ切替とToolsタブはCLI対象外です。
- Findingsは通過済みトラフィックに対するパッシブ検査の結果であり、自動でクロールやプローブは行いません。各問題はホスト・エンドポイント・値ごとに1件として記録され、最初に検出したリクエストへリンクします。

## 後片付け

使い捨てインスタンスを停止し、キャプチャ・ルートCA・セッションファイルが入った `SNIPER_DATA_DIR` を削除します。データディレクトリ外に書き込むコマンドもあります。`sniper-cli skills install` はClaudeとCodexのスキルディレクトリへ書き込み、`SNIPER_INSTALL_CLI_PATH=1` はシェル設定ファイルを編集します。
