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
sniper-cli --output compact capture http get --id <id> --source src/api/orders.ts
sniper-cli capture browser open --yes
sniper-cli capture http import traffic.har --dry-run
sniper-cli capture http import openapi.yaml --base https://example.com/api --dry-run
sniper-cli capture http export 128 131 --out orders.har
sniper-cli capture http replay --id <id> --dry-run
sniper-cli capture http replay --id <id> --yes
sniper-cli scope set-scope --pattern '*.example.com' --yes
sniper-cli scope set-scope --block-out-of-scope true --yes
sniper-cli fuzzer set-template --request-file request.txt --yes
sniper-cli fuzzer set-payloads --file payloads.txt --yes
sniper-cli fuzzer run --yes
sniper-cli findings list --limit 20
sniper-cli findings get --id <finding-uuid>
sniper-cli findings count
sniper-cli findings report <finding-uuid> <finding-uuid>
sniper-cli findings add --record <id or number> --title 'Any order can be read' --severity high --detail 'No owner check.' --yes
sniper-cli findings retest --id <finding-uuid> --yes
sniper-cli findings edit --id <finding-uuid> --severity low --note 'Only staff can reach this page.' --yes
sniper-cli findings hide --id <finding-uuid> --yes
sniper-cli event-log list --limit 20
sniper-cli --output compact tcp list --contains PING
```

`capture http replay` は、リクエストをReplayタブで開くだけで、何も送信しません。送信するのは `replay send` です。Fuzzerのテンプレートでは、ペイロードに置き換える部分の両側に `§` を付けます。

TCP・UDPリレーは `sniper-cli tcp` 配下にあります。詳細は [TCP・UDPリレーガイド](../../guides/tcp-relay.md) を参照してください。

## Scope外リクエストのブロック

`scope set-scope --block-out-of-scope true` は、Scope画面の **Block out-of-scope requests** スイッチと同じです。既定はオフで、セッションごとに設定します。Scopeが空の間は何も止めません。

オンの間、このセッションはScope外のホストに接続しません。プロキシを使うブラウザ、Replay、Fuzzer、スキャン、Recon、TCP・UDPリレーのどれが要求しても同じです。**Out of scope** に書いたホストにも接続しません。Scopeはホスト単位なので、パスを含むパターンもホスト全体に適用されます。

- 止めたリクエストには、403と理由を返します。ホストごとに最初の1件がHTTPの一覧に残ります。
- 止めたトンネルにはリクエストがないため、Loggerに残ります。
- 判定に使うのは、リクエストの送信先のサーバーです。Intercept、Replay、Replaceルールで `Host` を変えても送信先は変わりません。変えた `Host` を理由に拒否するのは、それが **Out of scope** のホストの場合だけです。
- オンにする前から開いている接続は切りません。
- OASTサーバー、Reconが使う公開アーカイブ、テンプレートのダウンロードはターゲットではないため、止めません。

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
- アクティブセッションはメインのプロキシリスナーを使うため専用ポートを持ちません。ポートが開いているセッションには切り替えも削除もできないため、先にポートを閉じてください。閉じていないと、`session switch` と `session delete` はその理由とともに409を返します。
- `capture browser open --session-id` はそのセッション専用のブラウザを開きます。ポートが閉じていれば自動で開き、他セッションと共有しないブラウザプロファイルを使います。Asideは単一ウィンドウへ向けられないため、この方法では開けません。
- `session port list` は、Sniperが開いたブラウザがそのセッションへ送信中で動作中かどうかを `browser` に示します。対象はアクティブセッションのメインポート、またはセッション専用ポートに設定されたブラウザです。UIのセッション一覧ではポートの前に地球アイコンが付きます。手動でプロキシ設定したブラウザは検知されません。
- `session port list` は各セッションで有効なTCP・UDPリレーリスナーも `tcp` に表示します（ローカルポート、ターゲット、稼働状態）。セッションは受信可能な間だけリスナーを動かします。`tcp listeners add --session-id <session-uuid>` はポートが閉じていれば自動で開き、ポートを閉じるとリスナーも停止します。
- 各コマンドで対象セッションを `--session-id <session-uuid>` で明示します。
- セッションは内部で処理が走っている間も書き込み可能です。アクティブかどうかに関係なく、Replay送信中でもメモ追記、ワークスペース保存、2件目のReplayが409になることはありません。
- `session switch` はプロキシリスナーの向き先だけを切り替えます。離れるセッションの進行中処理を待機し、`--force` 指定時は打ち切ります。切り替え先セッションでAPIから開始済みの処理は継続します。
- UIはアクティブ切替なしでセッションを表示できます。UI上の「Record :8080 here」が `session switch`、「Open a port」が `session port open` に相当します。
- セッションには作成元が記録されます。CLIは実行元のエージェント（Claude Code、Codex、または `SNIPER_ACTOR`）を記録し、UIのセッション一覧ではセッション名の前に表示します（ClaudeとCodexはアイコン、それ以外は名前）。エージェントなしで作成したセッションには何も付きません。
- セッション一覧ではグループ整理ができます。セッションのメニュー（**Move to …**、**New group…**）、一覧上部の **New group**、またはグループへのドラッグで分類でき、グループの `+` からそのグループ内にセッションを作成できます。グループに属さないセッションは **Default** の下に表示されます。これはグループなしを表す一覧上の名前で、CLIでもこの名前はグループなしとして扱います。CLIにとってグループとはその名前を持つセッション群であり、最後の1件が外れると消滅します。UI側では、作成・ドラッグした空のグループも保持します。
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

<a id="replace-rules-and-scripts"></a>
## Replaceルールとスクリプト

```bash
sniper-cli --output compact capture auto-replace list --summary
sniper-cli capture auto-replace test --script sign.js --id 128
sniper-cli capture auto-replace add-script sign.js --host api.example.com --used-in proxy,replay --yes
sniper-cli capture auto-replace test --rule sign --id 128 --place replay
sniper-cli capture auto-replace set --file rules.json --dry-run
```

`list` は、ルール全体を `set` が受け取る形式で出力します。`set` は一覧全体を置き換えます。`list --summary` は、ルールごとに短い項目を1つ出力します。項目に入るのは、名前、使う場所、オンかどうか、スクリプトの最初の行です。

`add-script` は、JavaScriptファイルをルールとして一覧の末尾に追加し、ほかのルールは変更しません。ルールの名前は `--name` の値で、指定しなければファイル名です。同じ名前のスクリプトがすでにある場合は、そのコードを新しいものに替えます。このとき、指定しなかった項目は元のままですが、`--off` を付けない限りオンになります。新しいスクリプトは、プロキシ、Replay、Fuzzerで使います。検査では、`--used-in` で指定しない限り使いません。`-` を指定すると、コードを標準入力から読み込みます。

`test` は、キャプチャ済みのリクエストとそのレスポンスに1つのルールを実行し、それぞれの変更前と変更後を表示します。何も送信せず、何も保存しません。ルールには、保存済みのもの（`--rule`）、スクリプト（`--script`）、JSONのルール（`--file`）のどれかを指定します。

エラーには、スクリプトの行番号が入ります。キャプチャした行の `notes` には、その行を変更したルール、失敗したスクリプトとその理由、届いたまま渡したレスポンスに対して実行されなかったスクリプトが入ります。スクリプトでできることは、[SniperでのHTTPデバッグ](http-debugging.md#a-rule-as-a-script) を参照してください。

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

`replay list` は、ワークスペース全体を、各タブのリクエストとレスポンスも含めて出力します。`replay list --summary` は、タブごとの短い項目だけを出力します。項目に入るのは、ID、ラベル、グループ、誰が開いたか、メソッド、URL、最後のステータス、送信回数です。

ウィンドウやほかのコマンドも、Replayタブを含むワークスペースを保存します。`replay send` と `fuzzer run` は、その保存と重なると自動でやり直します。`WORKSPACE_CONFLICT` で失敗するのは、対象のタブか下書き自体が変わっていた場合だけで、このとき何も送信していません。リクエストや攻撃を送信した後にワークスペースを保存できなかった場合、コードは `PARTIAL_APPLY` になり、結果は `error.details.record`（`--async` では `error.details.attack`）に入ります。これを理由に送り直さないでください。

## Findingsとイベントログ

`findings` と `event-log` コマンドは、`findings add`、`retest`、`check-inputs`、`guess-parameters`、`edit`、`hide`、`unhide` を除いて読み取りだけのため `--yes` は不要です。既定ではアクティブセッションを読み、`--session-id <uuid>` を付けると切り替えずに別セッションを読めます。`call` 実行時は使用したIDが `meta.session_id` に返ります。一覧は既定で最新100件を返し、`--limit` は正の整数である必要があります（ページングはありません）。`findings get` はキャプチャ時の根拠をマスクせずそのまま返すため、エージェントへ渡す前や保存前に内容を確認してください。

`findings report` は検出結果をMarkdownで出力します。内容は [Findings](http-debugging.md#findings-in-the-history) の **Copy report** と同じです。サインインに使うと名前から分かる値は `[hidden]` に置き換わり、ファイル、シークレット、エラーのボディは省かれます。

`findings add` は、キャプチャしたリクエストについて、自分で検出結果を書きます。リクエストのメニューの **Add finding…** と同じです。`--control` には、その問題が出ないはずのキャプチャ済みリクエストを指定します。`--shows` には、この2つを見分けられるレスポンスの部分を1つずつ指定します。

```bash
sniper-cli findings add --record 14 --title 'Any order can be read' --severity high \
  --detail 'Another account gets the order.' --control 12 \
  --shows '{"status":200}' --shows '{"text":"\"owner\":\"bob\""}' --yes
```

`text` はボディ内のテキスト、`{"header":{"name":"Location","value":"…"}}` はヘッダー内のテキストです。何も送信しません。シーケンスがほかのリクエストの後に送ったリクエストでは、`--control` を省きます。検出結果にはその前のステップも入り、`findings retest` はそのシーケンスをもう一度実行します。Findingsでは **You** の下に並びます。エージェントが `sniper-cli` を操作している場合は、**Agent** の下に並びます。

`findings retest` は、検出結果のリクエストをもう一度送り、結果を出力します。`result` は `still_there`、`not_reproduced`、`gone`、`control_same`、`signed_out` のどれかで、`says` に同じ内容の文が入ります。`sent` は送ったリクエストの総数です。`--dry-run` を付けると、送信する最大件数が分かります。対象は、[対照リクエスト](../../integrations/agent-panel.md#checking-a-finding) 付きの検出結果と、[ステップ](http-debugging.md#a-finding-that-needs-several-requests) 付きの検出結果です。ステップ付きの場合、`gone` になることはありません。検出結果のリクエストか、その前のステップに、POSTのようにデータを変える可能性があるものが含まれる場合は `--once` が必要で、どのリクエストも1回だけ送ります。

リクエストのメニューにある検査には、コマンドもあります。それぞれが何を送るかと、結果の意味は、リンク先を参照してください。出力に `says` があれば、それが結果を文で表したものです。`finding` は、その検査が記録した検出結果です。

- [`findings check-inputs`](http-debugging.md#checking-the-values-of-a-request)：POSTのようにデータを変える可能性があるリクエストには `--can-change` が必要です。`values` の各項目に付く `came` は、`reacts`、`nothing`、`unclear` のどれかです。`tries` と `addresses` には、ほかに何を送るか、リクエスト内のパスワードにどのような危険があるか、何を試さないかが入ります。
- [`findings guess-parameters`](http-debugging.md#guessing-parameters)：`values` には効果のあった名前が入り、`came` は `changes`、`comes_back`、`unclear` のどれかです。`from_the_cache` は、ヘッダーの値をキャッシュがほかの人に返したときの、HTTP履歴の行です。
- [`access check`](http-debugging.md#checking-who-else-gets-the-same) と [`access around`](http-debugging.md#trying-ways-around-a-403)：`--dry-run` は、送信する件数を示します。
- [`access other-site`](http-debugging.md#trying-a-request-as-another-site) と [`access token`](http-debugging.md#checking-the-token-of-a-request)：`came` は `found`、`not_found`、`unclear` のどれかで、`shown_by` はそれを示すリクエストです。書き込みの場合、`asks` はOPTIONSを送る回数です。`--ask-only` を付けると、書き込み自体は送りません。
- [`access change --as-another-site`](http-debugging.md#as-another-site)：`says` はなく、検出結果も記録しません。`--dry-run` の `goes` は書き込みの送り方と外すものを、`went` は実際の送り方を示します。`verdict` は `sent` で、結果は `why` と `changes` に入ります。

`findings edit` は、検出結果の重要度（`--severity`）とメモ（`--note`）を変更します。誰かが追加した検出結果では、タイトル（`--title`）も変更できます。指定しなかったものはそのまま残り、空のメモを指定するとメモが消えます。変更前の内容は、`findings get` の `original` に入ります。

`findings hide` は、検出結果を一覧と件数から外します。再スキャンしても戻りません。`findings list --hidden` で非表示のものを一覧し、`findings unhide` で1件ずつ戻します。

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
