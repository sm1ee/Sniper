# CodexからのSniper利用

[English](../../integrations/codex.md) · [한국어](../../ko/integrations/codex.md) · **日本語** · [简体中文](../../zh-cn/integrations/codex.md) · [Español](../../es/integrations/codex.md)

SniperにはCodex向けスキル `sniper-operator` が同梱されています。デスクトップUIではなくJSONベースの `sniper-cli` 経由で起動中のSniperを操作する手順をCodexに教えます。Claude Codeについては [claude-code.md](claude-code.md) を参照してください。両者の [差分](#where-codex-and-claude-code-differ) は末尾にまとめています。

## スキルをインストールする

```bash
sniper-cli skills install --codex --dry-run
sniper-cli skills install --codex --yes
```

ドライランは計画だけを表示し、`--yes` でスキルを書き込んでパスを出力します。配置先は `CODEX_HOME` が空でない値で設定されていれば `$CODEX_HOME/skills`、それ以外は `~/.codex/skills` です。`--codex-dir` は両方を上書きします。

インストールされるファイルはバイナリに埋め込まれたテンプレートのコピーです。デスクトップアプリは起動のたびに既定フォルダのコピーを上書きするため、Sniperの更新に追従する代わりにローカル編集は消えます。`--codex-dir` のコピーは更新されないため、更新後に再インストールしてください。`SNIPER_INSTALL_AGENT_SKILLS` が `1`、`true`、`yes` のときは、デスクトップアプリが未配置のスキルも自動でインストールします。

### Sniper なしでインストール: npx skills

[skills](https://github.com/vercel-labs/skills) CLI を使うと、Sniper がなくてもこのリポジトリの同じファイルをインストールできます。

```bash
npx skills add sm1ee/Sniper -g
```

スキルは `~/.codex/skills` ではなく、Codex が読む `~/.agents/skills` に置かれるため、`sniper-cli skills status --codex` には表示されません。更新は `npx skills update -g` で行います。両方の方法でインストールすると Codex に同名のスキルが 2 つできるので、どちらか一方だけを残してください。

## 対象インスタンスを指定する

`--api` や `SNIPER_API_ADDR` がない場合、`sniper-cli` はデータディレクトリ（既定は `~/.sniper`、デスクトップアプリが開いているセッション）経由でインスタンスを検出します。テスト用インスタンスを操作するにはアドレスを指定します。

```bash
export SNIPER_API_ADDR=http://127.0.0.1:23001
```

この指定がある場合、CLIは自動検出にフォールバックしません。そのアドレスにSniperがなければ `API_UNAVAILABLE` と終了コード `6` で失敗します。

終了コード：`0` 成功、`1` CLIエラー、`2` 入力エラー、`5` 不明なレコードIDなどAPIの4xx、`6` API到達不能または5xx。エージェントが最も頻繁に遭遇する `2` は、`--dry-run` も `--yes` も付けずに書き込みを実行したときの `CONFIRMATION_REQUIRED` です。

`session list` などのサブコマンドがHTTPエラーを受けると、`error.details.status` にステータスを入れた `HTTP_STATUS_ERROR` を返します。読み取りで `retryable` が真になるのは5xx時のみです。`session create`、`rename`、`switch`、`delete` は常に `retryable` が偽で、`outcome: "unknown"` を返します。ステータスだけでは変更が適用されたか分からないため、再実行前に `session list` を確認してください。

## 依頼の例

フラグではなく作業内容で依頼します。

**「プロキシは何をキャプチャした？」**

```bash
sniper-cli capture http list --limit 1
```

一覧にヘッダーとボディは含まれません。1件分の詳細を取得するには `capture http get --id <uuid>` を使います。

**「さっきの注文リクエストに目印を付けて。」**

```bash
sniper-cli capture http annotate --id <uuid> --color red --note "id looks enumerable" --dry-run
```

ドライランは実行するAPI呼び出しをそのまま示すため、Codexが実行内容を事前に提示できます。`--yes` を付けると更新後のレコード要約が返ります。

**「対象サイトだけ表示して。」**

```bash
sniper-cli --output compact scope set-scope --pattern '*.example.com' --yes
```

**「そのリクエストをReplayで開いて再送して。」** `replay open` が返すタブ `id` を `replay send` に渡します。ターゲット上書きは接続先のみを変更し、リクエスト本文の `Host:` ヘッダーは変えません。キャプチャ元のホストがIPアドレスの場合は拒否されます。

Findingsとイベントログは読み取り専用のため、`findings list`、`findings get --id <uuid>`、`findings count`、`event-log list` に `--yes` は不要です。一覧は既定で最新100件を返し、`--session-id` で切り替えずに別セッションを読めます。

その他の操作は `sniper-cli manifest` で一覧でき、`sniper-cli schema input <operation>` でJSON Schema、`sniper-cli examples <operation>` で入力例を取得できます。`sniper-cli call <operation> --input '<json>'` で任意の操作を実行すると結果が `data` 配下に返ります（従来のサブコマンドは生JSONを返します）。詳細は [CLI契約](../guides/cli.md#reads-writes-and-the-manifest) を参照してください。

## 承認が必要な操作

すべての書き込みにはプレビュー用の `--dry-run` か適用用の `--yes` が必要です。スキルはCodexに先にドライラン結果を確認させます。次の操作は特に注意が必要です。

- HTTP履歴の保持ポリシー（`capture http retention set`）は既定オフです。最新件数保持はソフト上限を超えた未保護の古い行を完全削除するため、明示的に承認してください。ポリシー保存の完了は削除完了を意味せず、応答が失われても変更されていないとは限りません。自動リトライしないでください（[保持ポリシー契約](../../integrations/http-history-retention.md)）。
- パッシブスキャナーの変更（`scanner config set-enabled`、`scanner builtin set-enabled`、`scanner custom create`、`update`、`delete`）は通信を発生させません。競合した書き込みは自動リトライせず、設定を再取得してからやり直してください（[パッシブスキャナーCLI契約](../../integrations/passive-scanner.md)）。
- Recon探索（`recon start`）は許可済みターゲットをクロールするか、外部の履歴プロバイダーへ問い合わせます。`--dry-run` で確認し、正確なターゲット・ソース・正の予算上限に合意してから `--yes` で開始してください。すべてのRecon呼び出しに明示的なセッションUUIDが必要です。プロバイダー履歴と新規urlscanスキャンには個別の開示確認が要ります。CLIタイムアウトではジョブは止まらず、Stopでも受理済みのリモートスキャンは取り消せません。事前に [Recon CLI契約](../../integrations/recon.md#cli-and-operator-skill) を読んでください。
- Nucleiテンプレート：`templates library download` はGitHubへ通信するため事前確認が必要です。`templates passive set-enabled` は通信を送りません。`templates scan start` は選択テンプレートのリクエストをScope内ターゲットへ送信します。`templates scan preview` を実行して確認し、`--yes` で開始後、`templates scan get` で追跡します（[テンプレート契約](../../integrations/nuclei-templates.md)）。
- 観測ソケットピアの記録（`capture http upstream-peer set`）は既定オフです。オフに戻した後も記録済みの値はセッションファイル、エクスポート、フルレコードJSONに残ります。ピアはプロキシ・CDN・共有エンドポイントの場合があり、オリジンの所有者を示すものではありません。事前に [キャプチャ・プライバシー・復旧契約](../../integrations/observed-socket-peer.md) を読んでください。

## Codexに見えるデータ

キャプチャは実トラフィックです。`capture http get` は `Cookie`、`Authorization`、ボディ内のトークンを含むヘッダーと本文をそのまま返します。`findings get` が返す根拠にも同じ値が含まれ得ますし、検出結果のメタデータやイベントログのメッセージも機密になり得ます。`recon list` にはURL、生のURL表記、根拠の位置が含まれ、ボディがなくてもパスやクエリ値が露出する可能性があります。いずれもマスクされません。Codexが読んだ内容はモデル提供元へ送られ、トランスクリプトやディスク上のセッションファイルにも残る可能性があります。スキルは機密レスポンスを貼り付けず要約するよう指示しますが、Codex自体はそれらを読み取ります。

エージェント作業には専用セッションを使い、実ユーザーのトラフィックを混ぜないでください。

## うまく動かないとき

| 症状 | 原因と対処 |
| --- | --- |
| リクエストは成功するのに何もキャプチャされない | `curl -x` は `no_proxy` に従うため、通常 `127.0.0.1` が含まれておりローカルの上流サーバー宛て通信がプロキシを迂回します。`no_proxy` と `http_proxy` を確認してください。 |
| `sniper-cli: command not found` | バイナリはアプリバンドル内に同梱されており、明示的に実行しない限りSniperはシェル設定を変更しません。[CLIガイド](../guides/cli.md#getting-it-on-path) を参照してください。 |
| Codexがスキルを使わない | `~/.codex/skills/sniper-operator/SKILL.md` の存在と、`CODEX_HOME` が別の場所を指していないか確認してください。 |

<a id="where-codex-and-claude-code-differ"></a>
## CodexとClaude Codeの違い

2つのスキルテンプレートの違いはインストール例のみです（`--claude` ではなく `--codex`）。配置先はCodexが `~/.codex/skills`（または `$CODEX_HOME/skills`）、Claude Codeが `~/.claude/skills`（または `$CLAUDE_HOME/skills`）で、`--codex-dir` と `--claude-dir` で上書きできます。`--all` は両方へ入れますが、同じディレクトリには入れません。CLI、ドライラン規則、エンベロープ、終了コードはどちらも同じです。

## 制約事項

- 大半のコマンドは実行中の `sniper-desktop` またはヘッドレスの `sniper` を必要とします。`skills install`、`manifest`、`schema`、`examples` は不要です。
- Sniperはデータディレクトリをロックするため、同じ `SNIPER_DATA_DIR` で2つ目のインスタンスは起動できません。エージェント用のインスタンスには専用のデータディレクトリを割り当ててください。
- このページのパス表記はmacOS基準です。Windows版も同じく3つの実行ファイルを含みます（[packaging/windows/README.md](../../../packaging/windows/README.md) を参照）。
- ローカルAPIは同一マシン上のクライアントを認証しないため、UIは既定でループバックで待ち受けます。ループバック以外の `SNIPER_UI_ADDR` では他ホストを認証します（[アーキテクチャノート](../architecture.md) を参照）。エージェントはループバック上のインスタンスに向けてください。
