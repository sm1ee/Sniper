<p align="center">
  <img src="../../web/sniper-logo-wide.png" width="360" alt="Sniper — macOS・Windows・Linux向けのオープンソースWebプロキシ" />
</p>

<p align="center">
  <strong>macOS・Windows・Linux向けオープンソース Web セキュリティテスト用 Intercepting Proxy</strong><br/>
  One Rust binary, UI built in.
</p>

<p align="center">
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/release-latest-d4a017?style=flat-square&labelColor=1c1c1c" alt="Release" /></a>
  <img src="https://img.shields.io/badge/lang-Rust-orange?style=flat-square&logo=rust" alt="Rust" />
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-macOS-blue?style=flat-square&logo=apple" alt="macOS" /></a>
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-Windows-blue?style=flat-square" alt="Windows" /></a>
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-Debian_13-blue?style=flat-square&logo=debian" alt="Debian 13" /></a>
  <a href="../../LICENSE"><img src="https://img.shields.io/badge/license-MIT-green?style=flat-square" alt="MIT License" /></a>
</p>

<p align="center">
  <a href="../../README.md">English</a> ·
  <a href="README.ko.md">한국어</a> ·
  <strong>日本語</strong> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="README.es.md">Español</a>
</p>

<p align="center">
  <a href="https://smlee.io/Sniper/ja/#sniper-demo"><strong>▶ Live demo を試す</strong></a><br/>
  <sub>インストール不要で、ブラウザ上で Intercept、Replay、Fuzzer などを操作できます。モックデータで動作するため、実際のアプリと異なる場合があります。</sub>
</p>

<p align="center">
  <img src="../../web/screenshot.png" width="800" alt="example.comの合成トラフィックを表示したSniperのHTTP履歴。ピン留めセッションと2つのグループがあるセッション一覧、色とメモを付けたPOST /v1/cartリクエスト、そのリクエストとレスポンスを表示" />
</p>

<p align="center">
  <img src="../../web/screenshot-agent.png" width="800" alt="Agentパネルを開いたHTTP画面。カートについての質問、エージェントが読んだもの、回答、api.example.comへリクエストを送る前に確認するカードを表示" />
</p>

<p align="center">
  <img src="../../web/screenshot-map.png" width="800" alt="同じトラフィックに対するMapツール。ブラウザとcurlクライアント、各オリジンが示すサーバー・フレームワーク・サインイン情報、およびインスペクタに表示されたwww.example.comのエンドポイント" />
</p>

<p align="center">
  <img src="../../web/architecture.svg" width="800" alt="Sniperの全体構成。ブラウザ、オペレーター、AIエージェントが、セッションごとのポートを持つMITMプロキシ、デスクトップアプリ、セッションの横でClaude Code・Codex・OMP・OpenCodeを実行するAgentパネル、sniper-cliを経由して同一のSniperコアに接続し、コアが複数セッションを並行記録してディスクに保存する" />
</p>

---

## Sniperとは

Sniperは、ブラウザとテスト対象サイト間のHTTP・HTTPSトラフィックをキャプチャ、保留、編集、リプレイするプロキシです。UIを内蔵した単一のRustバイナリとしてmacOS、Windows、Linux（Debian 13）で動作します。`sniper-cli` は同じ操作をJSONで実行するため、スクリプトやClaude Code、Codexなどのコーディングエージェントからも利用できます。

## インストール

### macOS

Homebrewでインストールすると、`sniper-cli` も `PATH` に追加されます。

```bash
brew install --cask sm1ee/tap/sniper
```

または [Releases](https://github.com/sm1ee/Sniper/releases/latest) から最新の `.dmg` をダウンロードし、Sniperをアプリケーションフォルダへドラッグします。リリース版はアドホック署名のみで公証（notarize）されていないため、初回起動時にシステム設定 ▸ プライバシーとセキュリティで **このまま開く（Open Anyway）** が必要になる場合があります。

### Windows

[Releases](https://github.com/sm1ee/Sniper/releases/latest) から最新の `-setup.exe` をダウンロードして実行するか、ポータブル版の `.zip` を展開して `sniper-desktop.exe`（Windows x64）を開きます。リリース版はコード署名されていないため、実行前に付属の `.sha256` と `Get-FileHash` で照合してください。WebView2とランタイムの前提条件、HTTPS証明書、ソースからのビルドについては [Windowsセットアップ](../../packaging/windows/README.md) を参照してください。

### Linux

v0.3.1以降、x86_64のX11環境におけるDebian 13（trixie）をサポートしています。[最新リリース](https://github.com/sm1ee/Sniper/releases/latest) から `.deb` またはポータブル版の `.tar.gz` をダウンロードし、付属の `.sha256` で検証してください。Ubuntuやその他のディストリビューション・Debianバージョン、ARM、ネイティブWayland、XWaylandはサポート対象外です。GTK 3およびWebKitGTK 4.1の要件とソースからのビルド手順は [Linuxインストール](../../packaging/linux/README.md) に記載しています。

### ウィンドウなしで起動

ヘッドレスサーバーはウィンドウを開かずにプロキシを起動し、`http://127.0.0.1:23001` でUIを提供します。実行ファイルはmacOSが `sniper-server`（アプリ内に同梱、Homebrew導入時は `PATH` 経由で利用可）、WindowsとLinuxが `sniper` です。`sniper-cli` はデータディレクトリ経由で起動中のサーバーを検出します。フォアグラウンドで動作するため、バックグラウンド実行は手動で行います。

```bash
nohup sniper-server > ~/sniper-server.log 2>&1 &
```

1つのデータディレクトリを同時に使えるランタイムは1つだけです。デスクトップアプリと並行して起動する場合は、別の `SNIPER_DATA_DIR` を指定してください。

### ソースからビルド

```bash
cargo run --bin sniper-desktop   # デスクトップアプリ
cargo run --bin sniper           # ヘッドレスプロキシ + UIサーバー
cargo run --bin sniper-cli       # CLI
cargo test                       # テスト
node --test tests/*.test.cjs      # フィクスチャのみのフロントエンド回帰テスト (Node.js 18+)
./packaging/macos/release-macos.sh   # macOS .app + .dmg
```

## クイックスタート

1. Sniperをダウンロードして起動します。
2. トップバーの **Open browser** をクリックします。このブラウザはSniperをプロキシに設定済みで、Sniperの証明書も信頼しています（[対応ブラウザ一覧](../ja/guides/http-debugging.md#or-open-a-browser-that-is-already-wired)）。普段のブラウザを使う場合は、HTTPプロキシ（SOCKSではなく）を `127.0.0.1:8080` に設定し、`https://sniper` を開いてルートCAをダウンロード・信頼させてください。
3. 対象サイトを閲覧すると、リクエストがHTTP履歴に表示されます。

既定値：プロキシは `127.0.0.1:8080`、ヘッドレスサーバーのUIは `127.0.0.1:23001`。

## 主な機能

| カテゴリ | 内容 |
|---|---|
| **Proxy** | HTTP転送、HTTPS MITM、gRPC呼び出し、認証付き上流HTTP/SOCKS5プロキシチェーン、永続ルートCA、`https://sniper` 証明書ページ。**Connect elsewhere** は、リクエストとTLSの名前をそのままにして、ホストを別のサーバーへ接続 |
| **Browsers** | ワンクリックでプロキシとCAが設定済みのブラウザを起動。AIエージェントからの操作にも対応 |
| **Capture** | HTTP履歴、フレームを検索できるWebSocketセッション、Interceptキュー、HTML・画像レスポンスのサンドボックス描画。**hosts not read** はHTTPSを読み取れなかったホストとその理由を一覧表示。**Import…** はHARファイルやBurpで保存したリクエストを取り込み、**Save as HAR** はSniperが把握しているログイン情報を隠したHARファイルを書き出す。**Replace** はルールでメッセージを変更する。検索と置換のほか、署名、復号、応答、破棄ができるJavaScriptの [スクリプト](../ja/guides/http-debugging.md#a-rule-as-a-script) も使える |
| **TCP** | 非HTTPプロトコル向けリレー。ターゲットへのTCP/UDPリスナー（TLS復号、許可時の他端末アクセス対応）およびHTTPを運ばないCONNECTトンネル（TLSなら復号）を処理。接続ごとにHex/Textでメッセージ単位に表示・検索でき、Interceptで読み込みデータの保留・編集・転送・破棄、Replayで再送可能（[ガイド](../guides/tcp-relay.md)） |
| **Findings** | 機密データ、公開されたソースコードとファイル、言語ごとのエラーとデバッグ画面、CORS、不足ヘッダー、JWTの問題、Service Mapが特定した管理エンドポイントやバックエンドアドレスのパッシブ検査。サイト・ホスト・エンドポイント・値ごとに1件だけ記録し、同じホストの同じ問題は展開できる1行にまとめる。**Rescan** で既存トラフィックを再検査。リクエストのメニューの **Check inputs…** は、値ごとに無害な記号を送り、サーバーが正しく扱えない値を示す。サーバーのファイルを開く値、別サイトへリダイレクトする値、レスポンスヘッダーを作る値、データベースの演算子として読まれる値も見つける。**Guess parameters…** はGETに約1,450個のパラメーター名か104個のヘッダーを試し、応答が変わるものを示す。**Add finding…** は自分で見つけたものを書き留める。**Copy report** はfindingをリクエスト付きのレポートにし、サインイン情報は除く |
| **Scan ▸ Recon** | スコープ内クローラー、urlscan、Waybackによるセッションごとのエンドポイント探索。外部サービスごとの同意確認と上限設定に対応 |
| **Scan ▸ Active scan** | Nucleiコミュニティテンプレート。有効化したテンプレートは通信を送らずキャプチャ済みのスコープ内トラフィックを検査し、手動スキャンでは選択したテンプレートを指定ターゲットへ送信 |
| **Scan ▸ Access** | リクエストのメニューの **Check access…** は、そのリクエスト、または一覧のエンドポイントごとに1件を、別のアカウントとサインアウト状態で送信し、誰が同じデータを受け取るかを示す。送信するのはGET、HEAD、GraphQLのqueryのみ。**Through a cache** は、キャッシュが自分のページを誰にでも渡すかも調べる。401や403の行の **Try ways around…** は、アドレスを最大24通りの別の書き方で送り、拒否を抜けたものだけを示す。**Try as another site…** は、別サイトのページが自分のCookieでレスポンスを読めるかを、**Check token…** は、誰も署名していないJWTをサーバーが受け入れるかを示す |
| **Sign-ins** | **Save sign-in…** はリクエストのCookieとサインイン用ヘッダーを名前付きで保存。Replay、Check access、`sniper-cli`、エージェントがその名前でアカウントを使う |
| **Known vulnerabilities** | retire.js、CISA KEV、FIRST EPSSのファイルを1日1回取得してローカル照合し、検出されたフロントエンドライブラリのバージョンに対するアドバイザリを表示（確認用の手がかりとしてInfo検出結果とService Mapバッジを付与） |
| **Replay** | キャプチャ済みリクエストの編集・再送、ホストとポートの上書き、レスポンス描画。HTTP/1.xでは書いたとおりにすべてのバイトを送信。**Changes** は前のレスポンスとの違いを表示。関連するタブはグループにまとめて折りたためる。Send横のメニューの **Send at once…** は、1つのリクエストを最大50回、またはグループの各タブを1回ずつ、同じ瞬間に届くように送信し、その前後にページが示す値も表示。同じメニューの **Check change…** は、書き込みリクエストを別のアカウントまたは別サイトとして1回だけ送信し、その後に所有者へ返るデータが変わったかどうかを表示。その中の **Also send** は `role` のようにページに見えるフィールドを加えて送り、サーバーが受け入れたかを示す。**Fields** でProtobuf（スキーマなし）、MessagePack、CBOR、gRPC、gRPC-Webボディを読み取り、Protobuf・MessagePack・CBORのリクエストフィールドを編集可能。**GraphQL** はリクエストのクエリを改行付きで変数とともに表示し、編集内容を書き戻す。ファイルアップロードなどの非テキストボディはBurpのRawビューと同様に1バイト1文字で編集し、未編集バイトはそのまま送信。EUC-KRなど型に示された文字セットのテキストは、テキストとして編集しその文字セットで送信。**Import cURL** は `-F` フォームに対応 |
| **Fuzzer** | マーク位置へのペイロード送信（Sniper、Battering ram、位置ごとにリストを持つPitchfork）。ファイルアップロードなどのバイナリボディにも対応。バックグラウンド実行で進捗表示、Stop、リクエスト間隔設定、一致レスポンスでの停止をサポート。Oddで並べ替えると他と違う応答が先頭に並び、レスポンス内の値を選ぶと全結果のその値を列に表示 |
| **Tools** | デコード、エンコード、ハッシュ計算、JWTの読み取りと署名、データ変換 |
| **Sessions** | 記録・スコープ・状態を分離したワークスペース。全ツールの横に一覧表示し、ワンクリックで切り替え。各行に受信元、保留リクエスト、実行中・完了ジョブを表示。セッション固有のプロキシポート・ブラウザ・TCPリスナーで他セッションと並行キャプチャ可能。グループ化、ピン留め、並び替え、行下部の表示項目（ドメイン、最終キャプチャ、作成日時、リクエスト数）の選択に対応 |
| **Scope** | キャプチャ済みホスト・パスの横でホストとワイルドカードフィルタを管理。スイッチで他のホストへのリクエスト送信も止められる |
| **Map** | キャプチャ済みオリジン、相互関係、提供APIをまとめるパッシブService Map。**Not called** は、キャプチャしたスクリプト・フォーム・OpenAPI文書、GraphQLスキーマ、または取り込んだAPI定義に名前があり、リクエストが送られていないエンドポイントを一覧表示。**Get them** は、アプリが名前を挙げただけで読み込んでいないスクリプトとそのソースマップを取得。GraphQLはオペレーションごとに1行 |
| **Agent** | インストール済みのClaude Code、Codex、OMP、OpenCodeをセッション横のパネルで実行。やることを伝えると、トラフィックを読み、リクエストを送り、ブラウザでページを開き、Scope、Sequence、Fuzzerなどの画面を代わりに操作する。変更と送信は1件ずつ許可するか、Scope内の送信を任せる（[ガイド](../integrations/agent-panel.md)） |
| **Themes** | 全12テーマ（ダーク7種、ライト5種） |
| **CLI** | スクリプト自動化向けのJSONファーストCLI `sniper-cli` |
| **AI Skills** | `sniper-cli` 上で動作するClaude CodeおよびCodex向けスキル |

## スクリーンショット

いずれもSniper v0.5.5で `example.com` の合成トラフィックをキャプチャした画面です。

### Session

1画面でセッションのサイズ、リクエスト、Findings、スコープ、ピン留め、ルール、スキャン状況を確認できます。隣のタブには全セッションの一覧テーブルがあります。セッション一覧上部の歯車アイコンから開きます。

<p align="center">
  <img src="../assets/sniper-v0.5.5-session.jpg" width="800" alt="セッション一覧の横に表示されたSession画面。開いているセッションのリクエスト数、Findings、最終キャプチャ、サイズ、Scope、主要ホスト、印を付けたリクエスト、手動スキャン、重要度別Findingsを表示。一覧にはピン留めセッション、2つのグループ、Default、各セッションの受信ポートを表示" />
</p>

### Replay

キャプチャしたリクエストを編集して再送し、レスポンスを並べて確認します。**Changes** は前のレスポンスとの違いを表示します。

<p align="center">
  <img src="../assets/sniper-v0.5.5-replay.jpg" width="800" alt="Ordersグループの2つのタブとエージェントが開いたタブがあるReplay画面。左にクーポンを変えたPOST /v1/cartリクエスト、右に変わった2つの値を示した201 JSONレスポンスを表示" />
</p>

### Scan ▸ Active scan

指定したターゲットに対してNucleiテンプレートを実行します。一致項目を開くと根拠となった通信が表示されます。

<p align="center">
  <img src="../assets/sniper-v0.5.5-scan.jpg" width="800" alt="Scan ▸ Active scan画面。8個のテンプレートによるadmin.example.comの手動スキャンが完了して4件が一致し、一致した/actuator/envのリクエストとレスポンスを表示" />
</p>

### Scan ▸ Access

別のアカウントとサインアウト状態でリクエストを送り、誰が同じデータを受け取るかを確認します。

<p align="center">
  <img src="../assets/sniper-v0.5.5-access.jpg" width="800" alt="Scan ▸ Access画面。Aliceの9つのエンドポイントをBobとサインアウト状態で確認した結果。BobはAliceの注文とその請求書で同じデータを受け取り、両方のレスポンスを並べて表示" />
</p>

### Intercept

送信前のリクエストを保留して編集し、転送または破棄します。

<p align="center">
  <img src="../assets/sniper-v0.5.5-intercept.jpg" width="800" alt="3件のリクエストを保留しているIntercept画面。POST /v1/cartを開き、ヘッダーとJSONボディを編集でき、DropボタンとForwardボタンを表示" />
</p>

### Fuzzer

マークした位置にペイロードリストを送信し、ステータスコード・長さ・応答時間を比較します。
貼り付け方、値のマーク方法、送信前プレビューの手順は [Fuzzerクイックスタート（韓国語）](../guides/fuzzer-assisted-workflow.ko.md) を参照してください。

<p align="center">
  <img src="../assets/sniper-v0.5.5-fuzzer.jpg" width="800" alt="注文番号をマークしたFuzzer画面とOdd順に並べた結果。他より長い応答が先頭、次に404が並び、各注文の顧客名を列に表示" />
</p>

### Findings

パッシブ検査とテンプレート一致の結果を表示し、根拠部分をハイライトします。エージェントの検出結果は再送でき、**Retest** がまだ残っているかを示します（[方法](../integrations/agent-panel.md#checking-a-finding)）。

<p align="center">
  <img src="../assets/sniper-v0.5.5-findings.jpg" width="800" alt="重大なものから並ぶFindings画面。3か所で見つかった同じ問題は×3の付いた1行になり、エージェントの検出結果を「Reproduced 3 of 3」とともに開いて、レスポンス内の一致部分をハイライト表示" />
</p>

### Map ▸ Flow

1つのオリジンに対するリクエストをページ読み込み単位で時系列に表示します。

<p align="center">
  <img src="../assets/sniper-v0.5.5-flow.jpg" width="800" alt="Map ▸ Flow画面。クライアント、www.example.com、api.example.com、auth.example.org、static.example.netをレーンとして配置し、ページ読み込みごとのリクエストとリダイレクトを時系列で描画" />
</p>

### Tools

JWTを貼り付けるとJWTツールが開き、デコードしたヘッダーとクレーム、入力した鍵で署名したトークン、<code>alg: none</code> バリアントを表示します。

<p align="center">
  <img src="../assets/sniper-v0.5.5-tools.jpg" width="800" alt="JWTを貼り付けたTools画面。デコード済みのヘッダーとクレーム、下に入力した鍵で署名したトークン、alg noneバリアントを表示" />
</p>

## CLIとAIエージェント

`sniper-cli` は起動中のSniperに対して全操作をJSONで実行します。書き込み操作はプレビューに `--dry-run`、適用に `--yes` が必要です。

```bash
sniper-cli --output compact capture http list --limit 10
sniper-cli capture http replay --id <id> --dry-run
sniper-cli skills install --all --yes
```

最後のコマンドでClaude CodeとCodex用の `sniper-operator` スキルをインストールします。PATH設定、マニフェスト、各CLI契約の詳細は [sniper-cliの使い方](../ja/guides/cli.md) を参照してください。

## ドキュメント

| ガイド | 内容 |
| --- | --- |
| [SniperでのHTTPデバッグ](../ja/guides/http-debugging.md) | 起動手順、設定済みブラウザ、別端末からのUI接続、プロキシチェーン、Render、スコープ、Replay |
| [sniper-cliの使い方](../ja/guides/cli.md) | PATH設定、日常コマンド、読み書き操作、エージェントスキル、CLI契約 |
| [Service Map](../integrations/service-map.md) | キャプチャ済みオリジン・クライアント・提供APIのパッシブマップ |
| [Recon](../integrations/recon.md) | エンドポイント探索、外部サービスへの同意確認、上限設定 |
| [Nucleiテンプレート](../integrations/nuclei-templates.md) | パッシブテンプレート、手動・自動スキャン、実行されない処理 |
| [既知の脆弱性](../integrations/known-vulnerabilities.md) | データファイル、取得タイミング、バージョン照合、Findings |
| [エージェントハーネスでのSniper](../ja/guides/agent-harness.md) | ハーネス内でのSniperの役割と入出力の境界 |
| [Claude CodeからのSniper利用](../ja/integrations/claude-code.md) | スキルの導入、動作確認、依頼例 |
| [CodexからのSniper利用](../ja/integrations/codex.md) | Codexでの同手順と差分 |
| [Agent panel](../integrations/agent-panel.md) | セッション横で使うClaude Code、Codex、OMP、OpenCode：送信できる範囲、外部へ出るデータ（英語） |
| [デコード値プレビュー](../decoded-preview.md) | エディタを離れずにエンコード済みトークンを確認 |
| [アーキテクチャ](../ja/architecture.md) | 設計方針、技術スタック、各モジュールの役割 |
| [コントリビューション](../../AGENTS.md) | ビルド、テスト、守るべき不変条件 |

## ライセンス

[MIT](../../LICENSE)
