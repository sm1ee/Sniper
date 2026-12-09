# Claude CodeからのSniper利用

[English](../../integrations/claude-code.md) · [한국어](../../ko/integrations/claude-code.md) · **日本語** · [简体中文](../../zh-cn/integrations/claude-code.md) · [Español](../../es/integrations/claude-code.md)

Claude CodeはUIではなく [`sniper-cli`](../guides/cli.md) 経由でSniperを操作します。同梱スキルには、コマンドの使い方、書き込み時に `--yes` の前に `--dry-run` が必要なこと、およびキャプチャに実際の認証情報が含まれることが記載されています。

## スキルをインストールする

```bash
sniper-cli skills install --claude --dry-run
sniper-cli skills install --claude --yes
```

`--dry-run` は計画だけを表示し、`--yes` でスキルを書き込んでパスを出力します。配置先は `$CLAUDE_HOME/skills`、`CLAUDE_HOME` が未設定なら `~/.claude/skills` です。`--claude-dir` でプロジェクト配下の `.claude/skills` など別フォルダも指定できます。

インストールされるファイルは [`skills/sniper-operator/SKILL.md`](../../../skills/sniper-operator/SKILL.md) のコピーです。デスクトップアプリは起動のたびに既定フォルダのコピーを上書きするため、Sniperの更新に追従する代わりにローカル編集は消えます。`--claude-dir` で配置したコピーは更新されないため、Sniper更新後に再インストールしてください。`skills install` の実行にSniperの起動は不要で、`PATH` も変更しません（[CLIガイド](../guides/cli.md#getting-it-on-path) を参照）。

### Sniper なしでインストール: npx skills

[skills](https://github.com/vercel-labs/skills) CLI を使うと、Sniper がなくてもこのリポジトリの同じファイルをインストールできます。

```bash
npx skills add sm1ee/Sniper -g
```

スキルは `~/.agents/skills` に置かれ、`~/.claude/skills` にリンクされます。更新は `npx skills update -g` で行います。同じマシンでデスクトップアプリを起動すると、リンク先が同じファイルなので、このコピーも起動時に更新されます。

### OpenCode

OpenCodeも同じスキルを読み込むため、上記の手順でそのまま使えます。[OpenCodeのドキュメント](https://opencode.ai/docs/skills/) によると、`~/.claude/skills`、`~/.config/opencode/skills`、`~/.agents/skills` およびプロジェクト内の `.claude/skills`、`.opencode/skills`、`.agents/skills` から `<name>/SKILL.md` を探します。`~/.claude` に触れずOpenCode専用のコピーを置くには次のように実行します。

```bash
sniper-cli skills install --claude --claude-dir ~/.config/opencode/skills --yes
```

両方に入れると同名スキルが2つ存在することになり、OpenCodeが警告する場合があります。

## Claude Codeでの認識を確認する

```bash
ls ~/.claude/skills/sniper-operator/SKILL.md
claude -p "Answer in one line. Is a skill named sniper-operator available to you?" < /dev/null
```

インストール前に開いていたClaude Codeセッションがある場合は再起動してください。

## 対象インスタンスを指定する

`--api` を省略すると、`sniper-cli` はデータディレクトリ（`$SNIPER_DATA_DIR`、既定はデスクトップアプリの `~/.sniper`）にある `runtime-state.json` を読み込みます。検証用インスタンスを使う場合は、そのインスタンスに指定したデータディレクトリをCLIにも渡します。

```bash
# ソースチェックアウトから /tmp/sniper-test を使用するインスタンスを起動
SNIPER_DATA_DIR=/tmp/sniper-test \
SNIPER_UI_ADDR=127.0.0.1:18903 \
SNIPER_PROXY_ADDR=127.0.0.1:18904 \
  cargo run --bin sniper &

# 同じディレクトリをCLIに向ける
SNIPER_DATA_DIR=/tmp/sniper-test sniper-cli --output compact session list
```

そのディレクトリを使うインスタンスが動いていない場合、CLIは `could not discover` を出して終了コード `6` で終了します。macOSでヘッドレスの `sniper` バイナリが得られるのはソースチェックアウトからのみで、アプリバンドルに含まれるのは `sniper-desktop` と `sniper-cli` です。

`--api http://127.0.0.1:PORT` または同じ値の `SNIPER_API_ADDR` を指定すると、自動検出を飛ばしてそのアドレスへ直接接続します。Claude Codeにポートを一度伝えれば、以降の呼び出しで `--api` を付けて実行します。

## 依頼の例

**「プロキシは何をキャプチャした？」** `capture http list` はメタデータだけを返すため、セッション全体を手早く確認できます。

```bash
sniper-cli --output compact capture http list --limit 2
```

**「対象だけにスコープを絞ってノイズを除いて。」**

```bash
sniper-cli scope set-scope --pattern '*.example.com' --dry-run
sniper-cli --output compact scope set-scope --pattern '*.example.com' --yes
```

スコープは表示と保留のフィルタであり、キャプチャ自体は止めません。パターンは正規化され、`127.0.0.1:18913` は `127.0.0.1` として保存されます。

**「次のリクエストを送信前に保留して見せて。」**

```bash
sniper-cli --output compact capture intercept on --yes
sniper-cli --output compact capture intercept list
sniper-cli --output compact capture intercept forward --id <uuid> --yes
```

`intercept_scope_only` の既定値は `true` のため、スコープ外のリクエストはエラーを出さずそのまま通過します。先にスコープを設定してください。`capture intercept off` はUIのスイッチと同様に、保留中のリクエストをすべて転送します。

**「さっきの404を再送して再現するか確認して。」**

```bash
sniper-cli --output compact replay open --transaction-id <uuid> --yes
sniper-cli --output compact replay send --tab-id <tab-id> --yes
```

`replay open` は `request_text` と独立した `target_host` / `target_port` を持つタブを返します。ターゲットは接続先のみを指し、リクエスト本文の `Host:` ヘッダーとは独立しています。`replay send` は `"notes": ["Sent from Replay."]` が付いた完全なトランザクションレコードを返します。

Findingsとイベントログは読み取り専用のため、`findings list`、`findings get --id <uuid>`、`findings count`、`event-log list` に `--yes` は不要です。一覧は既定で最新100件を返し、`--session-id` で切り替えずに別セッションを読めます。詳細は [CLI契約](../guides/cli.md#reads-writes-and-the-manifest) を参照してください。

## 承認が必要な操作

すべての書き込みにはプレビュー用の `--dry-run` か適用用の `--yes` が必要です。スキルはClaude Codeに先にドライラン結果を確認させます。次の操作は特に注意が必要です。

- HTTP履歴の保持ポリシー（`capture http retention set`）は既定オフです。最新件数保持はソフト上限を超えた未保護の古い行を完全削除するため、明示的に承認してください。ポリシー保存の完了は削除完了を意味せず、応答が失われても変更されていないとは限りません。自動リトライしないでください（[保持ポリシー契約](../../integrations/http-history-retention.md)）。
- パッシブスキャナーの変更（`scanner config set-enabled`、`scanner builtin set-enabled`、`scanner custom create`、`update`、`delete`）は通信を発生させません。競合した書き込みは自動リトライせず、設定を再取得してからやり直してください（[パッシブスキャナーCLI契約](../../integrations/passive-scanner.md)）。
- Recon探索（`recon start`）は許可済みターゲットをクロールするか、外部の履歴プロバイダーへ問い合わせます。`--dry-run` で確認し、正確なターゲット・ソース・正の予算上限に合意してから `--yes` で開始してください。すべてのRecon呼び出しに明示的なセッションUUIDが必要です。プロバイダー履歴と新規urlscanスキャンには個別の開示確認が要ります。CLIタイムアウトではジョブは止まらず、Stopでも受理済みのリモートスキャンは取り消せません。事前に [Recon CLI契約](../../integrations/recon.md#cli-and-operator-skill) を読んでください。
- Nucleiテンプレート：`templates library download` はGitHubへ通信するため事前確認が必要です。`templates passive set-enabled` は通信を送りません。`templates scan start` は選択テンプレートのリクエストをScope内ターゲットへ送信します。`templates scan preview` を実行して確認し、`--yes` で開始後、`templates scan get` で追跡します（[テンプレート契約](../../integrations/nuclei-templates.md)）。
- 観測ソケットピアの記録（`capture http upstream-peer set`）は既定オフです。オフに戻した後も記録済みの値はセッションファイル、エクスポート、フルレコードJSONに残ります。ピアはプロキシ・CDN・共有エンドポイントの場合があり、オリジンの所有者を示すものではありません。事前に [キャプチャ・プライバシー・復旧契約](../../integrations/observed-socket-peer.md) を読んでください。

## エージェントに見えるデータ

`capture http list` はヘッダーやボディを返しませんが、`capture http get`、`replay open`、`replay send` はどちらもそのまま返します。キャプチャ内のCookie、`Authorization` ヘッダー、トークンはモデルのコンテキストに入り、Claude Code設定で保存されるトランスクリプトやログにも残ります。`findings get` が返す根拠にも同じ値が含まれ得ますし、検出結果のメタデータやイベントログのメッセージも機密になり得ます。`recon list` にはURL、生のURL表記、根拠の位置が含まれ、ボディがなくてもパスやクエリ値が露出する可能性があります。Sniperはこれらを一切マスクせず、スキルがエージェントに貼り付けではなく要約を促すだけです。どのキャプチャをエージェントに読ませるかは利用者が判断してください。

`--session-id` を渡さない限りエージェントは別セッションのトラフィックを見ず、デスクトップウィンドウの内容も見えません。ただしReplayワークスペースは見えます。`replay list` は全タブのリクエスト本文と送信履歴を返します。マスクされて返る（`********`）のは設定済みのOASTトークンだけです。

## うまく動かないとき

次のエラーはいずれも `API_UNAVAILABLE` を返し、終了コード `6` で終了します。

- `failed to probe Sniper API at ...`：`--api` のアドレスでSniperが動いていません。
- `could not discover Sniper API address`：`--api` 未指定かつ、データディレクトリを使用中のインスタンスがありません。
- `Sniper API probe returned 404 Not Found`：`--api` のアドレスはHTTP応答しますがSniperではありません。

`sniper-cli` が `PATH` にない場合は終了コード `127` になり、スキルはUIへ逃げずその旨を報告するよう指示しています。Claude Codeが `sniper-cli` を実行せずにSniper関連の質問へ答える場合、スキルが読み込まれていません。インストールをやり直し、前述の `claude -p` チェックを実行してください。

`session create`、`rename`、`switch`、`delete` がHTTPエラーを受けた場合、`outcome: "unknown"` 付きの `HTTP_STATUS_ERROR` を返します。このステータスだけでは変更が反映されたか判別できないため、再実行前に `session list` で状態を確認してください。

## 制約事項

このページのパス表記はmacOS基準です。ヘッドレスの `sniper` バイナリは `sniper-desktop` と同じAPIを提供します。ローカルAPIは設計上ループバックにバインドされ無認証です（[アーキテクチャ](../architecture.md)）。リモートのヘッドレスリスナーにはブートストラップトークンが付きますが、エージェントはループバック上のインスタンスに向けてください。
