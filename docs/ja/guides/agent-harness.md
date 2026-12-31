# エージェントハーネスでのSniper

[English](../../guides/agent-harness.md) · [한국어](../../ko/guides/agent-harness.md) · **日本語** · [简体中文](../../zh-cn/guides/agent-harness.md) · [Español](../../es/guides/agent-harness.md)

このページは、エージェントハーネスにSniperを組み込むべきか判断するための資料です。

## Sniperとは何か

Sniperはローカルのインターセプトプロキシです。テスト対象の横に配置して通信内容を記録し、人間とエージェントの両方に同じAPI経由で同じ記録を提供します。

LLM APIゲートウェイではありません。プロバイダーのAPIキーを保持せず、モデルルーティング、リトライ、トークン計測、利用上限管理も行いません。ハーネスとモデルプロバイダーの間に置いた場合は、単に通信を記録するだけです。リバースプロキシでもホスティング基盤でもなく、**フォワード**プロキシです。クライアントがSniperへ送ったトラフィックを、クライアントが指定したホストへ転送します。

## 3つの入口、1つのコア

[README](../../readme/README.ja.md) に掲載している [`web/architecture.svg`](../../../web/architecture.svg) が全体像です。

- プロキシ経由のトラフィック：ブラウザ、アプリ、サービスがプロキシリスナーを向きます。Sniperは自身のCAでHTTPSを終端するため、コアが平文を読み取れます。
- デスクトップアプリ（`sniper-desktop`）、オペレーター側の入口：Web UIを表示し、同一プロセス内でコアを動かすネイティブウィンドウ。アプリの[Agentパネル](../../integrations/agent-panel.md)（英語）は、セッションの横でコーディングエージェントを実行します。
- `sniper-cli`、エージェント側の入口：**起動中**のインスタンスへループバックHTTP API経由で接続するJSONファーストCLI。

デスクトップアプリとCLIは同じローカルAPIを使うため、同時に同じ記録を参照します。コアは複数のセッションを並行して保持し、それぞれに独立した記録・スコープ・状態を持ちます。メインのプロキシリスナーはそのうち1つへ記録し、他のセッションにも専用プロキシポートを割り当てられる（`sniper-cli session port open`）ため、エージェントとオペレーターが各自のセッションへ同時にキャプチャできます。コアは各セッションをディスク上の個別ディレクトリへ保存します。境界設計の理由は [architecture.md](../architecture.md) で説明しています。

## 実行例

ハーネス用のインスタンスは分離して起動します。Sniperは1つのデータディレクトリにつき1ランタイムしか許可しません。専用の `SNIPER_DATA_DIR` を指定しないと、`another Sniper runtime is already using data dir ...` で起動に失敗するか、他に起動中のプロセスがなければオペレーター自身のセッションに接続してしまいます。

以下のコマンドはリリースビルドを使います。先にソースのチェックアウトで `cargo build --release --bins` を実行し、`sniper-cli` を `./target/release/sniper-cli` に読み替えてください。インストール版を使う場合は、`./target/release/sniper` をmacOSでは `sniper-server`、それ以外では `sniper` に読み替えてください。

```bash
SNIPER_DATA_DIR=/tmp/sniper-doc-harness \
SNIPER_UI_ADDR=127.0.0.1:18927 \
SNIPER_PROXY_ADDR=127.0.0.1:18928 \
  ./target/release/sniper &

# 固定スリープではなくポーリングで待機（無人実行ではタイムアウトを追加）
until curl -s -m 1 -o /dev/null http://127.0.0.1:18927/api/settings; do :; done
```

テスト対象アプリをプロキシへ向けます。以下では `127.0.0.1:18937` の一時的なJSONサーバーへ4件のリクエストを送ります。

```bash
for p in /api/orders /api/profile /api/missing; do
  curl -s -o /dev/null --noproxy "" -x http://127.0.0.1:18928 \
    -H 'authorization: Bearer REDACTED-TEST-VALUE' http://127.0.0.1:18937$p
done
curl -s -o /dev/null --noproxy "" -x http://127.0.0.1:18928 \
  -H 'content-type: application/json' -d '{"item":"demo"}' \
  http://127.0.0.1:18937/api/orders
```

`--noproxy ""` を付けることで、ループバックを含む `no_proxy` 設定によってcurlが `-x` を無視して直接接続する（結果として何もキャプチャされない）事態を防ぎます。

エージェントはCLI経由でキャプチャを読み取ります。フィルタリングはサーバー側で行うため、エージェントは要求した行だけを受け取ります。`--limit` 省略時、1ページは最大5000行です。

```console
$ sniper-cli --api http://127.0.0.1:18927 --output compact capture http list --status-range 4xx --page
{"filtered_total":1,"has_more":false,"hidden_connect_total":null,"items":[{"content_type":"application/json","duration_ms":3,"has_match_replace":false,"has_response":true,"has_user_note":false,"host":"127.0.0.1:18937","id":"81cb7fc3-41b6-47e8-b719-c596e8ae056a","is_websocket":false,"kind":"http","label":"#3 GET 127.0.0.1:18937/api/missing","method":"GET","note_count":0,"path":"/api/missing","request_bytes":0,"response_bytes":22,"scheme":"http","sequence":3,"started_at":"2026-09-17T01:52:05.535326Z","status":404}],"limit":5000,"offset":0,"total":4}
```

HTTPSの行も同様の形式で `"scheme":"https"` になります。各トンネルには `"scheme":"tcp"` の `CONNECT` 行も残るため、件数を数える際は考慮してください。

マニフェストで `side_effect: "write"` となっている操作はすべて、`--dry-run` か `--yes` を付けないと `CONFIRMATION_REQUIRED` を返します。`--dry-run` は操作名、解決済みの入力、API呼び出しのプレビューを出力します。エージェントは `--yes` の前にこれをレビュー担当者へ提示してください。

```console
$ sniper-cli --api http://127.0.0.1:18927 --output compact scope set-scope --pattern '127.0.0.1:18937' --dry-run
{"api":{"body":{"scope_patterns":["127.0.0.1:18937"],"session_id":null},"method":"POST","path":"/api/runtime"},"command":"scope set-scope","dry_run":true,"input":{"clear":false,"clear_excludes":false,"excludes":[],"file":null,"patterns":["127.0.0.1:18937"],"session_id":null,"stdin":false},"notes":["Use --yes to apply this side-effecting operation after reviewing the dry-run."],"operation":"scope.set","requires_confirmation":true,"side_effect":"write"}
```

`api.body` が、実際に送信される内容です。ドライランはファイルやstdinを読まないため、そこから渡す行は内容ではなく参照元だけが表示されます。`--pattern` と `--exclude` は、それぞれの一覧全体を置き換えます。ホストを含まないパターンは、何も送信せずに拒否されます。パターンはポートもパスも持ちません。この例は `127.0.0.1` のすべてのポートが対象になり、実際に適用すると、そのことが応答の `note` に入ります。

`--api` の代わりに `SNIPER_API_ADDR=http://127.0.0.1:18927` も使えます。`SNIPER_DATA_DIR=/tmp/sniper-doc-harness` を指定した場合は、CLIがそのディレクトリから実行中のインスタンスを見つけます。

## データ境界

`capture http list` が返すのはメタデータ（メソッド、ホスト、パス、ステータス、サイズ、所要時間、MIMEタイプ）のみです。`capture http get` は完全なレコード（全リクエスト・レスポンスヘッダーとその値、およびボディのプレビュー）を返します。`Authorization` ヘッダー、Cookie、セッショントークン、APIキーもそのまま返り、エージェントが取得した内容はモデルのコンテキストの送り先すべてに渡ります。

キャプチャは `SNIPER_DATA_DIR` 配下のセッションディレクトリに再起動後も残り、`session delete` またはデータディレクトリの削除まで消えません。

オペレーターは次の責務を負います。

- スコープを設定し、ほかのホストに届いてはいけない場合はスコープ外をブロックすること
- エージェントに `list` のみ許可するか `get` まで許可するか決めること
- データディレクトリを共有ストレージに置かないこと
- `--yes` の前に `--dry-run` の計画を確認すること

ループバックのUIリスナー（既定でありハーネス向けの構成）は無認証のため、同じホスト上でプロセスを実行できるものは誰でもキャプチャを読めます。ループバック以外へUIをバインドすると認証が有効になりますが、対象は別ホストからのクライアントのみで、起動時に出力されるワンタイムトークンが必要です。

## Sniperが不要なケース

- クライアントとサーバーの双方を制御でき、ログを仕込める場合。アプリ側の構造化ログのほうが単純でCAも不要です。
- 観測ではなく固定レスポンスが必要な場合。決定論的な応答にはスタブサーバーや記録済みカセットが適します。Sniperは実際の通信を記録するツールであり、モック応答は返しません。
- LLM呼び出しだけを見たい場合。プロバイダーのSDKやゲートウェイがトークン計測付きでリクエスト・レスポンスを記録します。
- HTTPでもWebSocketでもないトラフィックの場合。SniperはほかのTCP・UDPも中継しますが([ガイド](../../guides/tcp-relay.md))、バイトとテキストとして表示するだけです。
- トラフィックを発生させる側がない場合。パッシブキャプチャはクライアントが送った通信を記録するだけです。[Recon](../../integrations/recon.md) で許可済みターゲットをクロールできますが、個別の同意を要する別操作であり、エージェントが不足トラフィックを埋めるために自動起動すべきではありません。

## 制約事項

- ハーネス内ではヘッドレスの `sniper` バイナリ（macOSでは `sniper-server`）を使います。
- `sniper-cli` はインスタンスを起動しません。待ち受けているプロセスがなければ `API_UNAVAILABLE` で終了します。
- 並行して動かすハーネスインスタンスには、それぞれ専用のデータディレクトリとポート対が必要です。
- スコープパターンはスキーム・ポート・パスを除いた裸のホスト名として保存されます（`--pattern '127.0.0.1:18937'` は `127.0.0.1`）。照合時もポート、大文字・小文字、末尾のDNSルートドットは無視されます。
- HTTPSキャプチャにはクライアントがSniperのルートCAを信頼している必要があります。証明書ピンニングを行うクライアントはキャプチャされず失敗します。

エージェントが使うべきCLIインターフェースは、同梱スキルテンプレート [`packaging/skills/claude/sniper-operator/SKILL.md`](../../../packaging/skills/claude/sniper-operator/SKILL.md) を参照してください。これらを変更する前には [AGENTS.md](../../../AGENTS.md) を読んでください。
