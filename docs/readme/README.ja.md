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
  <img src="../../web/screenshot.png" width="800" alt="example.comの合成トラフィックを表示したSniperのHTTP履歴。ピン留めセッションと2つのグループを持つセッション一覧、タグ付けされたPOST /v1/cartリクエスト、およびそのリクエストとレスポンスを表示" />
</p>

<p align="center">
  <img src="../../web/screenshot-map.png" width="800" alt="同じトラフィックに対するMapツール。ブラウザとcurlクライアント、各オリジンが示すサーバー・フレームワーク・サインイン情報、およびインスペクタに表示されたwww.example.comのエンドポイント" />
</p>

<p align="center">
  <img src="../../web/architecture.svg" width="800" alt="Sniperの全体構成。ブラウザ、オペレーター、AIエージェントがそれぞれセッションごとのポートを持つMITMプロキシ、デスクトップアプリ、sniper-cli経由で同一のSniperコアに接続し、コアが複数セッションを並行記録してディスクに保存する" />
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
| **Proxy** | HTTP転送、HTTPS MITM、認証付き上流HTTP/SOCKS5プロキシチェーン、永続ルートCA、`https://sniper` 証明書ページ |
| **Browsers** | ワンクリックでプロキシとCAが設定済みのブラウザを起動。AIエージェントからの操作にも対応 |
| **Capture** | HTTP履歴、WebSocketセッション、Interceptキュー、Match & Replaceルール、HTML・画像レスポンスのサンドボックス描画 |
| **TCP** | 非HTTPプロトコル向けリレー。ターゲットへのTCP/UDPリスナー（TLS復号、許可時の他端末アクセス対応）および非TLS/非HTTPのCONNECTトンネルを処理。接続ごとにHex/Textでメッセージ単位に表示・検索でき、Interceptで読み込みデータの保留・編集・転送・破棄、Replayで再送可能（[ガイド](../guides/tcp-relay.md)） |
| **Findings** | 機密データ、CORS、不足ヘッダー、JWTの問題、Service Mapが特定した管理エンドポイントやバックエンドアドレスのパッシブ検査。ホスト・エンドポイント・値ごとに重複排除し、**Rescan** で既存トラフィックを再検査 |
| **Scan ▸ Recon** | スコープ内クローラー、urlscan、Waybackによるセッションごとのエンドポイント探索。外部サービスごとの同意確認と上限設定に対応 |
| **Scan ▸ Active Scan** | Nucleiコミュニティテンプレート。有効化したテンプレートは通信を送らずキャプチャ済みのスコープ内トラフィックを検査し、手動スキャンでは選択したテンプレートを指定ターゲットへ送信 |
| **Known vulnerabilities** | retire.js、CISA KEV、FIRST EPSSのファイルを1日1回取得してローカル照合し、検出されたフロントエンドライブラリのバージョンに対するアドバイザリを表示（確認用の手がかりとしてInfo検出結果とService Mapバッジを付与） |
| **Replay** | キャプチャ済みリクエストの編集・再送、ホストとポートの上書き、レスポンス描画。関連するタブはグループにまとめて折りたためる。**Fields** でスキーマなしのProtobuf、MessagePack、CBOR、gRPCボディを読み取り、Protobuf・MessagePack・CBORのリクエストフィールドを編集可能。ファイルアップロードなどの非テキストボディはBurpのRawビューと同様に1バイト1文字で表示し、未編集バイトはそのまま送信。**Import cURL** は `-F` フォームに対応 |
| **Fuzzer** | マーク位置へのペイロード送信（Sniper / Battering ram方式）。ファイルアップロードなどのバイナリボディにも対応。バックグラウンド実行で進捗表示、Stop、リクエスト間隔設定、一致レスポンスでの停止をサポート |
| **Tools** | デコード、エンコード、ハッシュ計算、JWTインスペクタ、データ変換 |
| **Sessions** | 記録・スコープ・状態を分離したワークスペース。全ツールの横に一覧表示し、ワンクリックで切り替え。各行に受信元、保留リクエスト、実行中・完了ジョブを表示。セッション固有のプロキシポート・ブラウザ・TCPリスナーで他セッションと並行キャプチャ可能。グループ化、ピン留め、並び替え、行下部の表示項目（ドメイン、最終キャプチャ、作成日時、リクエスト数）の選択に対応 |
| **Scope** | キャプチャ済みホスト・パスの横でホストとワイルドカードフィルタを管理。スイッチでScope外へのリクエスト送信も止められます |
| **Map** | キャプチャ済みオリジン、相互関係、提供APIをまとめるパッシブService Map |
| **Agent** | インストール済みのClaude CodeまたはCodexをセッション横のパネルで実行。トラフィックを読み、Replayにリクエストを用意します。送信は1件ずつ許可するか、Scope内に限って任せます（[ガイド](../integrations/agent-panel.md)） |
| **Themes** | 全12テーマ（ダーク7種、ライト5種） |
| **CLI** | スクリプト自動化向けのJSONファーストCLI `sniper-cli` |
| **AI Skills** | `sniper-cli` 上で動作するClaude CodeおよびCodex向けスキル |

## スクリーンショット

いずれもSniper v0.4.0で `example.com` の合成トラフィックをキャプチャした画面です。

### Session

1画面でセッションのサイズ、リクエスト、Findings、スコープ、ピン留め、ルール、スキャン状況を確認できます。隣のタブには全セッションの一覧テーブルがあります。セッション一覧上部の歯車アイコンから開きます。

<p align="center">
  <img src="../assets/sniper-v0.4.0-session.jpg" width="800" alt="セッション一覧の横に表示されたSession画面。現在のセッションのリクエスト数、Findings、最終キャプチャ、サイズ、スコープ、主要ホスト、ピン留めされたReplayタブ、Replaceルール、手動スキャン、重要度別Findingsを表示。一覧にはピン留めセッション、2つのグループ、Default、各セッションの受信ポートを表示" />
</p>

### Replay

キャプチャしたリクエストを編集して再送し、レスポンスを並べて確認します。

<p align="center">
  <img src="../assets/sniper-v0.4.0-replay.jpg" width="800" alt="Cart total checkという名前のピン留めタブを開いたReplay画面。左にPOST /v1/cartリクエスト、右に201 JSONレスポンスを表示" />
</p>

### Scan ▸ Active Scan

指定したターゲットに対してNucleiテンプレートを実行します。一致項目を開くと根拠となった通信が表示されます。

<p align="center">
  <img src="../assets/sniper-v0.4.0-scan.jpg" width="800" alt="Scan ▸ Active Scan画面。ライブラリ内の14,224件のNucleiテンプレート、admin.example.comに対する完了済み手動スキャンと3件の一致、一致した/actuator/healthのリクエストとレスポンスを表示" />
</p>

### Intercept

送信前のリクエストを保留して編集し、転送または破棄します。

<p align="center">
  <img src="../assets/sniper-v0.4.0-intercept.jpg" width="800" alt="セッション一覧を閉じたIntercept画面。リクエストキューでPOST /v1/cartリクエストを保留し、ヘッダーとJSONボディを編集中で、DropボタンとForwardボタンを表示" />
</p>

### Fuzzer

マークした位置にペイロードリストを送信し、ステータスコード・長さ・応答時間を比較します。
貼り付け方、値のマーク方法、送信前プレビューの手順は [Fuzzerクイックスタート（韓国語）](../guides/fuzzer-assisted-workflow.ko.md) を参照してください。

<p align="center">
  <img src="../assets/sniper-v0.4.0-fuzzer.jpg" width="800" alt="pageパラメータをマークしたFuzzer画面とステータス順に並べた結果。クォート系ペイロードは500、その他は400を返却" />
</p>

### Findings

パッシブ検査とテンプレート一致の結果を表示し、根拠部分をハイライトします。

<p align="center">
  <img src="../assets/sniper-v0.4.0-findings.jpg" width="800" alt="パッシブ検査とテンプレート一致のFindings画面。Spring Bootのヘルスエンドポイントを選択し、レスポンス内の一致語句をハイライト表示" />
</p>

### Map ▸ Flow

1つのオリジンに対するリクエストをページ読み込み単位で時系列に表示します。

<p align="center">
  <img src="../assets/sniper-v0.4.0-flow.jpg" width="800" alt="Map ▸ Flow画面。クライアント、www.example.com、api.example.com、auth.example.orgをレーンとして配置し、ページ読み込みごとのリクエストとリダイレクトを時系列で描画" />
</p>

### Tools

JWTを貼り付けるとJWTツールが自動で開き、ヘッダーとクレームをデコードして <code>alg: none</code> バリアントを生成します。

<p align="center">
  <img src="../assets/sniper-v0.4.0-tools.jpg" width="800" alt="JWTを貼り付けたTools画面。JWTツールが自動で開き、デコード済みのヘッダー・クレームとalg noneバリアントを表示" />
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
| [Agent panel](../integrations/agent-panel.md) | セッション横で使うClaude Code・Codex：送信できる範囲、外部へ出るデータ（英語） |
| [デコード値プレビュー](../decoded-preview.md) | エディタを離れずにエンコード済みトークンを確認 |
| [アーキテクチャ](../ja/architecture.md) | 設計方針、技術スタック、各モジュールの役割 |
| [コントリビューション](../../AGENTS.md) | ビルド、テスト、守るべき不変条件 |

## ライセンス

[MIT](../../LICENSE)
