# sniper-cliの使い方

[English](../../guides/cli.md) · [한국어](../../ko/guides/cli.md) · **日本語** · [简体中文](../../zh-cn/guides/cli.md) · [Español](../../es/guides/cli.md)

`sniper-cli` は、起動中のSniperをローカルHTTP API経由で操作し、結果をJSONで出力します。スクリプトやClaude Code・Codexなどのコーディングエージェントから、デスクトップアプリと同じキャプチャ済みトラフィックを扱えます。

<a id="getting-it-on-path"></a>
## PATHへの追加

`sniper-cli` はmacOSアプリとWindowsパッケージに同梱されており、Homebrewでの導入時は自動で `PATH` に入ります。それ以外の場合は、初回起動時または **Settings ▸ Runtime ▸ Command line** の **Add to PATH** を使うか、macOSなら `SNIPER_INSTALL_CLI_PATH=1 open -a Sniper` で起動します。macOSでは先に `Sniper.app` をアプリケーションフォルダへ移動してください。登録するとzshプロファイル、および既存の `~/.bash_profile` か `~/.bashrc` に1行追加されます。WindowsではアプリフォルダをユーザーPATHに追加します。ポータブルフォルダを移動する前に [WindowsにおけるPATH管理](../../../packaging/windows/README.md#cli-and-headless-mode) を確認してください。設定後は新しいターミナルを開きます。

## 日常コマンド

```bash
sniper-cli session list
sniper-cli --output compact capture http list --limit 10
sniper-cli --output compact capture http search --value access_token
sniper-cli capture browser open --yes
sniper-cli capture http replay --id <id> --dry-run
sniper-cli capture http replay --id <id> --yes
sniper-cli scope set-scope --pattern '*.example.com' --yes
sniper-cli scope set-scope --block-out-of-scope true --yes
sniper-cli fuzzer run --yes
sniper-cli findings list --limit 20
sniper-cli findings get --id <finding-uuid>
sniper-cli findings count
sniper-cli event-log list --limit 20
sniper-cli --output compact tcp list --contains PING
```

TCP・UDPリレーは `sniper-cli tcp` 配下にあります。詳細は [TCP・UDPリレーガイド](../../guides/tcp-relay.md) を参照してください。

## Scope外リクエストのブロック

`scope set-scope --block-out-of-scope true` はScope画面の **Block out-of-scope requests** スイッチと同じです。既定はオフで、セッションごとに保存され、Scopeが空なら何も止めません。オンにすると、ブラウザ、Replay、Fuzzer、スキャン、Recon、TCP・UDPリレーのいずれもScope外のホストへ接続しません。除外したホストも対象外として扱います。止めたリクエストには理由を付けて403を返し、ホストごとに最初の1件をHistoryに残します。止めたトンネルはLoggerに残ります。オンにする前から開いている接続は切りません。

## セッションごとのプロキシポート

プロキシリスナーはアクティブな1つのセッションへ記録します。エージェント単位やアカウント単位など複数セッションへ同時にキャプチャしたい場合は、各セッションに専用ポートを割り当てます。

```bash
sniper-cli session create --name 'agent-a' --no-activate --yes
sniper-cli session port open --id <session-uuid> --yes
curl -x http://127.0.0.1:18081 https://example.com/
sniper-cli capture browser open --session-id <session-uuid> --agent --yes
sniper-cli --output compact capture http list --session-id <session-uuid> --limit 10
sniper-cli session port list
sniper-cli session port close --id <session-uuid> --yes
```

- `--no-activate` はプロキシリスナーの記録先を変えずにセッションを作成します。
- `session port open` は `proxy_addr` を出力します。どのセッションがアクティブであっても、そのアドレスへ送った通信はそのセッションへ記録されます。
- セッションは削除されるまで同じポート番号を保持し、他セッションには割り当てられません。番号は18081から始まり、`127.0.0.1` のみで待ち受けます。
- Sniper再起動直後はポートはすべて閉じています。再度開けば同じ番号が使われます。同時に開けるのは最大16ポートです。
- アクティブセッションはメインのプロキシリスナーを使うため専用ポートを持ちません。ポートが開いているセッションには切り替えも削除もできないため、先にポートを閉じてください。閉じていないと `session switch` や `session delete` は409を返します。CLIはそのステータスしか表示しないため `session port list` で確認してください。
- `capture browser open --session-id` はそのセッション専用のブラウザを開きます。ポートが閉じていれば自動で開き、他セッションと共有しないブラウザプロファイルを使います。Asideは単一ウィンドウへ向けられないため、この方法では開けません。
- `session port list` は、Sniperが開いたブラウザがそのセッションへ送信中で動作中かどうかを `browser` に示します。対象はアクティブセッションのメインポート、またはセッション専用ポートに設定されたブラウザです。UIのセッション一覧ではポートの前に地球アイコンが付きます。手動でプロキシ設定したブラウザは検知されません。
- `session port list` は各セッションで有効なTCP・UDPリレーリスナーも `tcp` に表示します（ローカルポート、ターゲット、稼働状態）。セッションは受信可能な間だけリスナーを動かします。`tcp listeners add --session-id <session-uuid>` はポートが閉じていれば自動で開き、ポートを閉じるとリスナーも停止します。
- 各コマンドで対象セッションを `--session-id <session-uuid>` で明示します。
- セッションは内部で処理が走っている間も書き込み可能です。アクティブかどうかに関係なく、Replay送信中でもメモ追記、ワークスペース保存、2件目のReplayが409になることはありません。
- `session switch` はプロキシリスナーの向き先だけを切り替えます。離れるセッションの進行中処理を待機し、`--force` 指定時は打ち切ります。切り替え先セッションでAPIから開始済みの処理は継続します。
- UIはアクティブ切替なしでセッションを表示できます。UI上の「Record :8080 here」が `session switch`、「Open a port」が `session port open` に相当します。
- セッションには作成元が記録されます。CLIは実行元のエージェント（Claude Code、Codex、または `SNIPER_ACTOR`）を記録し、UIのセッション一覧ではセッション名の前に表示します（ClaudeとCodexはアイコン、それ以外は名前）。エージェントなしで作成したセッションには何も付きません。
- セッション一覧ではグループ整理ができます。セッションのメニュー（**Move to …**、**New group…**）、一覧上部の **New group**、またはグループへのドラッグで分類でき、グループの `+` からそのグループ内にセッションを作成できます。無所属セッションは **Default** 配下に表示されますが、これはUI側の表示名でありCLIで設定するグループではありません。CLIにとってグループとはその名前を持つセッション群であり、最後の1件が外れると消滅します。UI側では、作成・ドラッグした空のグループも保持します。
- セッションとグループの並び順、ピン留め、ソート順、行下部の表示項目、一覧の幅はUI専用の設定であり、CLIは参照しません。

```bash
sniper-cli session create --name 'agent-a' --no-activate --group 'example.com' --yes
sniper-cli session group set --id <session-uuid> --name 'example.com' --yes
sniper-cli session group clear --id <session-uuid> --yes
sniper-cli session group rename --from 'example.com' --to 'example.com prod' --yes
sniper-cli --output compact session group list
```

- `session group list` は各セッションの `group` と `created_by` を出力します。`session list` の出力フィールドは従来どおりです。
- `session group rename` はそのグループの全セッションを1回の書き込みで移動します。移動先のグループ名がすでに存在する場合はそこへ統合されます。

<a id="reads-writes-and-the-manifest"></a>
## 読み取り・書き込みとマニフェスト

`sniper-cli manifest` で `side_effect: "write"` となっている操作は、プレビューに `--dry-run`、適用に `--yes` が必要です。通常のサブコマンドはAPIの生JSONを出力します。`call` はマニフェスト上の任意の操作を名前指定で実行し、エンベロープで包んで `data` に結果を返します。`--output compact` で1行JSONになります。

```bash
sniper-cli manifest
sniper-cli schema input replay.send
sniper-cli examples capture.http.list
sniper-cli --output compact call capture.http.list --input '{"limit":20,"page":true}'
sniper-cli --output compact call replay.send --input '{"tab_id":"<tab-id>"}' --dry-run
sniper-cli --output compact call replay.send --input '{"tab_id":"<tab-id>"}' --yes
printf "%s" "$OAST_TOKEN" | sniper-cli capture oast configure --provider custom --url https://oast.example --token-stdin --yes
```

## Findingsとイベントログ

`findings` と `event-log` コマンドは、`findings retest`、`hide`、`unhide` を除いて読み取りだけのため `--yes` は不要です。既定ではアクティブセッションを読み、`--session-id <uuid>` を付けると切り替えずに別セッションを読めます。`call` 実行時は使用したIDが `meta.session_id` に返ります。一覧は既定で最新100件を返し、`--limit` は正の整数である必要があります（ページングはありません）。`findings get` はキャプチャ時の根拠をマスクせずそのまま返すため、エージェントへ渡す前や保存前に内容を確認してください。

## エージェントスキル

```bash
sniper-cli skills install --all --dry-run
sniper-cli skills install --all --yes
```

Claude CodeとCodex向けに `sniper-operator` スキルをインストールします。`sniper-cli skills status --all` で導入済みファイルがこのビルドと一致しているか確認できます。デスクトップアプリは起動のたびに既定フォルダ（`~/.claude/skills` と `~/.codex/skills`、環境変数設定時は `$CLAUDE_HOME/skills` と `$CODEX_HOME/skills`）のコピーを上書きするため、そこへの直接編集は残りません。`--claude-dir` や `--codex-dir` で入れたコピーは上書きされません。OpenCodeはClaude Codeのスキルを読み込みます（[Claude Codeガイド](../integrations/claude-code.md#opencode) を参照）。

## CLI契約

- [Reconエンドポイント探索](../../integrations/recon.md)：明示的な対象と外部サービス同意を伴う探索ジョブの参照・開始・停止。
- [Nucleiテンプレート](../../integrations/nuclei-templates.md)：テンプレートライブラリ、パッシブテンプレート、手動・自動スキャン。
- [Service Map](../../integrations/service-map.md)：キャプチャ済みオリジンのパッシブマップと `scope service-map` の出力。
- [パッシブスキャナー設定](../../integrations/passive-scanner.md)：組み込み検査のオン／オフとカスタムルール管理。
- [保存済み設定の編集](../../integrations/saved-configuration-edits.md)：保存済みInterceptルールやReplayタブラベルの変更。
- [保存済みReplayタブ](../../integrations/saved-replay-tabs.md)：保存済みHTTP Replayタブの閉じる・複製・ピン留め。
- [Saved data v1](../../integrations/saved-data-v1.md)：永続的な変更レシートを伴うオプトインの `saved.v1.*` 操作。
- [HTTP履歴の保持ポリシー](../../integrations/http-history-retention.md)：既定オフの自動削除。有効時は保護されていない古い行を完全削除します。
- [観測ソケットピアの記録](../../integrations/observed-socket-peer.md)：既定オフ。有効時は以降のレスポンスのソケットピア（プロキシやCDNの場合あり）を記録します。
