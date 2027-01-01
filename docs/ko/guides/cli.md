# sniper-cli 사용법

[English](../../guides/cli.md) · **한국어** · [日本語](../../ja/guides/cli.md) · [简体中文](../../zh-cn/guides/cli.md) · [Español](../../es/guides/cli.md)

`sniper-cli`는 로컬 HTTP API로 실행 중인 Sniper를 조작하고 JSON을 출력합니다. 스크립트나 Claude Code, Codex 같은 코딩 에이전트가 데스크톱 앱과 같은 트래픽을 다룰 때 씁니다.

<a id="getting-it-on-path"></a>
## PATH에 등록하기

`sniper-cli`는 macOS 앱과 Windows 패키지에 들어 있고, Homebrew로 설치하면 `PATH`에 등록됩니다. 그렇지 않으면 처음 실행할 때 나오거나 **Settings ▸ Runtime ▸ Command line**에 있는 **Add to PATH**를 누르세요. macOS에서는 `SNIPER_INSTALL_CLI_PATH=1 open -a Sniper`로 실행해도 됩니다. macOS에서는 먼저 Sniper.app을 Applications 폴더로 옮기세요. 등록하면 zsh 프로필과, 이미 있는 경우 `~/.bash_profile`이나 `~/.bashrc`에 항목이 하나 추가됩니다. Windows에서는 사용자 PATH에 앱 폴더가 추가됩니다. 포터블 폴더를 옮기기 전에 [Windows PATH 관리 안내](../../../packaging/windows/README.md#cli-and-headless-mode)를 읽으세요. 등록한 뒤에는 새 터미널을 엽니다.

## 자주 쓰는 명령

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

`capture http replay`는 요청을 Replay 탭에 열기만 하고 보내지 않습니다. 보내는 명령은 `replay send`입니다. Fuzzer 템플릿에서는 payload로 바꿀 부분의 양쪽에 `§`를 씁니다.

TCP·UDP 릴레이는 `sniper-cli tcp` 아래에 있습니다. [TCP·UDP 릴레이 가이드](../../guides/tcp-relay.md)를 참고하세요.

## Scope 밖 요청 차단

`scope set-scope --block-out-of-scope true`는 Scope 화면의 **Block out-of-scope requests** 스위치와 같습니다. 기본값은 꺼짐이고 세션마다 따로 있으며, Scope가 비어 있으면 아무것도 막지 않습니다.

켜면 그 세션은 Scope 밖의 호스트에 연결하지 않습니다. 프록시를 쓰는 브라우저, Replay, Fuzzer, 스캔, Recon, TCP·UDP 릴레이에 모두 적용됩니다. **Out of scope**에 있는 호스트도 막습니다. Scope는 호스트 단위이므로 경로가 있는 패턴도 호스트 전체에 적용됩니다.

- 막은 요청에는 403과 이유로 답합니다. 호스트마다 첫 요청이 HTTP에 나옵니다.
- 막은 터널은 보여 줄 요청이 없으므로 Logger에 나옵니다.
- 요청이 실제로 가는 서버를 기준으로 판단합니다. Intercept, Replay, Replace 규칙이 `Host`를 바꿔도 요청이 가는 곳은 바뀌지 않습니다. 바꾼 `Host`가 **Out of scope**에 있는 호스트일 때만 막습니다.
- 스위치를 켤 때 열려 있던 연결은 끊지 않습니다.
- OAST 서버, Recon이 쓰는 공개 아카이브, 템플릿 다운로드는 테스트 대상이 아니므로 막지 않습니다.

## 세션별 프록시 포트

프록시 리스너는 활성 세션 하나에 기록합니다. 에이전트나 계정마다 세션을 나누어 동시에 캡처하려면 세션마다 포트를 여세요.

```bash
sniper-cli session create --name 'agent-a' --no-activate --yes
sniper-cli session port open --id <session-uuid> --yes
curl -x http://127.0.0.1:18081 https://example.com/
sniper-cli capture browser open --session-id <session-uuid> --agent --yes
sniper-cli --output compact capture http list --session-id <session-uuid> --limit 10
sniper-cli session port list
sniper-cli session port close --id <session-uuid> --yes
```

- `--no-activate`는 세션을 만들기만 하고, 프록시 리스너가 기록하는 세션은 바꾸지 않습니다.
- `session port open`은 `proxy_addr`을 출력합니다. 이 주소로 보낸 트래픽은 어느 세션이 활성이든 그 세션에 기록됩니다.
- 세션의 포트 번호는 세션을 삭제할 때까지 유지되고, 다른 세션이 받지 않습니다. 번호는 18081부터 시작합니다. 포트는 `127.0.0.1`에서만 접속을 받습니다.
- Sniper를 다시 시작하면 열린 포트가 없습니다. 다시 열면 같은 번호를 씁니다. 동시에 16개까지 열 수 있습니다.
- 활성 세션은 프록시 리스너를 쓰므로 포트를 받지 않습니다. 포트가 열린 세션으로는 전환할 수 없고, 그 세션을 삭제할 수도 없습니다. 이때 `session switch`와 `session delete`는 409와 이유로 답하니 포트를 먼저 닫으세요.
- `capture browser open --session-id`는 그 세션용 브라우저를 엽니다. 브라우저는 세션의 포트를 거치고(닫혀 있으면 엽니다), 다른 세션과 공유하지 않는 프로필을 씁니다. Aside는 명령이 창 하나를 지정할 수 없어 이 방법으로 열지 않습니다.
- `session port list`의 `browser`는 Sniper가 연 브라우저가 그 세션으로 트래픽을 보내며 아직 실행 중인지 알려 줍니다. 세션이 트래픽을 받는 포트에 연결된 브라우저를 뜻합니다. 활성 세션은 프록시 리스너의 포트, 그 밖의 세션은 자기 포트입니다. UI의 세션 목록에서는 포트 앞에 지구본으로 나옵니다. 사람이 직접 프록시를 지정한 브라우저는 알 수 없습니다.
- `session port list`의 `tcp`는 세션마다 켜 둔 TCP·UDP 릴레이 리스너의 로컬 포트, 대상, 실행 여부를 보여 줍니다. 리스너는 세션이 트래픽을 받는 동안 실행됩니다. `tcp listeners add --session-id <session-uuid>`는 세션의 포트가 닫혀 있으면 열고, 포트를 닫으면 그 세션의 리스너도 멈춥니다.
- 명령마다 `--session-id <session-uuid>`로 세션을 지정하세요.
- 세션에서 작업이 실행 중일 때도 그 세션에 쓸 수 있습니다. Replay 전송 중에 같은 세션에 메모를 남기거나, 작업 공간을 저장하거나, Replay를 하나 더 보내도 409가 나오지 않습니다. 세션이 활성인지와는 관계없습니다.
- `session switch`는 프록시 리스너만 옮깁니다. 떠나는 세션의 작업이 끝나기를 기다리고, `--force`를 주면 끊습니다. 옮겨 갈 세션에서 API로 시작한 작업은 계속됩니다.
- UI는 전환하지 않고도 세션을 보여 줍니다. UI의 "Record :8080 here"가 `session switch`이고, "Open a port"가 `session port open`입니다.
- 세션에는 누가 만들었는지 남습니다. CLI는 자신을 실행한 에이전트(Claude Code, Codex, `SNIPER_ACTOR`)의 이름을 적고, UI의 세션 목록은 세션 이름 앞에 표시합니다. Claude와 Codex는 아이콘으로, 그 밖에는 이름으로 나옵니다. 에이전트 없이 만든 세션에는 표시가 없습니다.
- 세션 목록에서 세션을 그룹으로 묶을 수 있습니다. 세션 메뉴("Move to …", "New group…")나 목록 위의 "New group"을 쓰거나, 세션을 그룹 위로 끌어다 놓으세요. 그룹의 `+`는 그 안에 세션을 만듭니다. 그룹이 없는 세션은 "Default" 아래에 나옵니다. "Default"는 그룹이 없다는 뜻이며, CLI도 이 이름을 그룹 없음으로 처리합니다. CLI에서 그룹은 같은 그룹 이름을 가진 세션의 모음이므로, 마지막 세션이 나가면 없어집니다. 목록에서 만들었거나 끌어 옮긴 그룹은 세션이 없어도 목록에 남습니다.
- 세션과 그룹의 순서, 고정한 세션, 정렬, 이름 아래에 보이는 항목, 목록의 너비는 UI 설정이며 CLI는 읽지 않습니다.

```bash
sniper-cli session create --name 'agent-a' --no-activate --group 'example.com' --yes
sniper-cli session group set --id <session-uuid> --name 'example.com' --yes
sniper-cli session group clear --id <session-uuid> --yes
sniper-cli session group rename --from 'example.com' --to 'example.com prod' --yes
sniper-cli --output compact session group list
```

- `session group list`는 세션마다 `group`과 `created_by`를 출력합니다. `session list`의 필드는 그대로입니다.
- `session group rename`은 그룹의 모든 세션을 한 번에 옮깁니다. 새 이름의 그룹이 이미 있으면 그 그룹에 합칩니다.

## Replace 규칙과 스크립트

```bash
sniper-cli --output compact capture auto-replace list --summary
sniper-cli capture auto-replace test --script sign.js --id 128
sniper-cli capture auto-replace add-script sign.js --host api.example.com --used-in proxy,replay --yes
sniper-cli capture auto-replace test --rule sign --id 128 --place replay
sniper-cli capture auto-replace set --file rules.json --dry-run
```

`list`는 `set`이 받는 형식 그대로 규칙 전체를 출력합니다. `set`은 목록 전체를 바꿉니다. `list --summary`는 규칙마다 이름, 적용할 곳, 켜져 있는지, 스크립트의 첫 줄이 담긴 짧은 행을 하나씩 출력합니다.

`add-script`는 JavaScript 파일을 규칙으로 목록 끝에 추가하고 다른 규칙은 건드리지 않습니다. 이름은 `--name`에 준 값이고, 없으면 파일 이름입니다. 같은 이름의 스크립트가 이미 있으면 그 스크립트의 코드를 바꿉니다. 이때 주지 않은 옵션의 값은 그대로 남고, `--off`를 주지 않으면 규칙이 켜집니다. 새 스크립트는 프록시, Replay, Fuzzer에 적용되고, 점검에는 `--used-in`으로 지정해야 적용됩니다. `-`를 주면 코드를 stdin에서 읽습니다.

`test`는 캡처한 요청과 그 응답에 규칙 하나를 실행하고, 요청과 응답의 실행 전후를 보여 줍니다. 아무것도 보내거나 저장하지 않습니다. 저장된 규칙(`--rule`), 스크립트(`--script`), JSON으로 쓴 규칙(`--file`)을 쓸 수 있습니다.

오류에는 스크립트의 몇 번째 줄인지 나옵니다. 캡처에서는 행의 `notes`에 어떤 규칙이 그 행을 바꿨는지, 어떤 스크립트가 왜 실패했는지, 도착하는 대로 넘긴 응답에 어떤 스크립트가 실행되지 않았는지 나옵니다. 스크립트로 할 수 있는 일은 [Sniper로 HTTP 디버깅하기](http-debugging.md#a-rule-as-a-script)에 있습니다.

<a id="reads-writes-and-the-manifest"></a>
## 읽기, 쓰기, manifest

`sniper-cli manifest`에서 `side_effect: "write"`로 표시된 작업은 `--dry-run`으로 미리 보거나 `--yes`로 실행합니다. 서브커맨드는 API의 JSON을 그대로 출력합니다. `call`은 manifest에 있는 작업을 이름으로 실행하고 결과를 envelope로 감싸 `data`에 담습니다. `--output compact`는 JSON을 한 줄로 출력합니다.

```bash
sniper-cli manifest
sniper-cli schema input replay.send
sniper-cli examples capture.http.list
sniper-cli --output compact call capture.http.list --input '{"limit":20,"page":true}'
sniper-cli --output compact call replay.send --input '{"tab_id":"<tab-id>"}' --dry-run
sniper-cli --output compact call replay.send --input '{"tab_id":"<tab-id>"}' --yes
printf "%s" "$OAST_TOKEN" | sniper-cli capture oast configure --provider custom --url https://oast.example --token-stdin --yes
```

`replay list`는 Replay 작업 공간 전체를 출력하며, 탭마다 요청과 응답이 들어 있습니다. `replay list --summary`는 탭마다 짧은 행만 출력합니다. 행에는 ID, 이름, 그룹, 탭을 연 주체, 메서드, URL, 마지막 상태 코드, 보낸 횟수가 있습니다.

작업 공간은 앱 창과 다른 명령도 저장하며, Replay 탭도 그 안에 있습니다. `replay send`와 `fuzzer run`은 다른 쪽이 먼저 저장했으면 다시 시도합니다. 보내려던 탭이나 초안 자체가 바뀌었을 때만 `WORKSPACE_CONFLICT`로 실패하고, 이때는 아무것도 보내지 않은 상태입니다. 요청이나 공격은 나갔지만 작업 공간을 저장하지 못하면 코드는 `PARTIAL_APPLY`이고, 응답은 `error.details.record`에 있습니다(`--async`를 주면 `error.details.attack`). 이 오류 때문에 다시 보내지는 마세요.

## Findings와 이벤트 로그

`findings`와 `event-log` 명령은 읽기만 하므로 `--yes`가 필요 없습니다. `findings add`, `retest`, `check-inputs`, `guess-parameters`, `edit`, `hide`, `unhide`는 예외입니다. 활성 세션을 읽으며, `--session-id <uuid>`를 주면 전환하지 않고 다른 세션을 읽습니다. `call`은 읽은 세션의 ID를 `meta.session_id`에 담습니다. 목록은 기본으로 최신 항목 100개를 돌려줍니다. `--limit`은 양수여야 하고 페이지 기능은 없습니다. `findings get`은 근거를 캡처된 그대로, 가리지 않고 돌려주므로 에이전트에 주거나 저장하기 전에 확인하세요.

`findings report`는 Finding을 Markdown으로 출력합니다. [Findings](http-debugging.md#findings-in-the-history)의 **Copy report**가 복사하는 것과 같습니다. 이름을 보고 로그인에 쓰는 것으로 알 수 있는 값은 `[hidden]`으로 바꾸고, 파일, 비밀 값, 오류의 본문은 뺍니다.

`findings add`는 캡처한 요청에 직접 찾은 Finding을 적습니다. 요청 메뉴의 <strong>Add finding…</strong>과 같습니다. `--control`에는 버그가 나타나지 않아야 하는 캡처된 요청을 지정하고, `--shows`에는 두 응답을 구분하는 부분을 하나씩 적습니다.

```bash
sniper-cli findings add --record 14 --title 'Any order can be read' --severity high \
  --detail 'Another account gets the order.' --control 12 \
  --shows '{"status":200}' --shows '{"text":"\"owner\":\"bob\""}' --yes
```

`text`는 본문에 있는 텍스트이고, `{"header":{"name":"Location","value":"…"}}`은 헤더에 있는 텍스트입니다. 아무것도 보내지 않습니다. 시퀀스가 다른 요청에 이어서 보낸 요청이면 `--control`을 빼세요. 그러면 Finding에 그 앞의 단계가 들어가고, `findings retest`가 그 시퀀스를 다시 실행합니다. Findings에는 **You** 아래에 나오고, 에이전트가 `sniper-cli`를 조작했으면 **Agent** 아래에 나옵니다.

`findings retest`는 Finding의 요청을 다시 보내고 결과를 출력합니다. `result`는 `still_there`, `not_reproduced`, `gone`, `control_same`, `signed_out` 중 하나이고, `says`는 같은 결과를 문장으로 알려 줍니다. `sent`는 나간 요청을 모두 센 수이고, 몇 개까지 나갈 수 있는지는 `--dry-run`에 나옵니다. [대조 요청(control)](../../integrations/agent-panel.md#checking-a-finding)이 있는 Finding과 [단계](http-debugging.md#a-finding-that-needs-several-requests)가 있는 Finding에 쓸 수 있습니다. 단계가 있는 Finding은 `gone`이 되지 않습니다. Finding의 요청이나 그 앞의 단계가 POST처럼 데이터를 바꿀 수 있으면 `--once`가 필요하고, 요청마다 한 번만 보냅니다.

요청 메뉴에 있는 점검도 명령으로 실행할 수 있습니다. 각 점검이 무엇을 보내고 결과가 무슨 뜻인지는 링크에 있습니다. 출력에 `says`가 있으면 결과를 문장으로 쓴 것이고, `finding`은 점검이 적은 Finding입니다.

- [`findings check-inputs`](http-debugging.md#checking-the-values-of-a-request): POST처럼 데이터를 바꿀 수 있는 요청에는 `--can-change`가 필요합니다. `values`의 항목마다 있는 `came`은 `reacts`, `nothing`, `unclear` 중 하나입니다. `tries`와 `addresses`에는 그 밖에 무엇이 나가는지, 요청에 든 비밀번호에 어떤 위험이 있는지, 무엇을 시도하지 않는지 나옵니다.
- [`findings guess-parameters`](http-debugging.md#guessing-parameters): `values`에는 효과가 있었던 이름이 나오고, `came`은 `changes`, `comes_back`, `unclear` 중 하나입니다. `from_the_cache`는 캐시가 헤더의 값을 다른 사람에게 준 요청의 행입니다.
- [`access check`](http-debugging.md#checking-who-else-gets-the-same)와 [`access around`](http-debugging.md#trying-ways-around-a-403): `--dry-run`은 보낼 요청의 수를 셉니다.
- [`access other-site`](http-debugging.md#trying-a-request-as-another-site)와 [`access token`](http-debugging.md#checking-the-token-of-a-request): `came`은 `found`, `not_found`, `unclear` 중 하나이고, `shown_by`는 그 결과를 보여 주는 요청입니다. 쓰기 요청에서 `asks`는 OPTIONS가 나가는 횟수이고, `--ask-only`를 주면 쓰기 요청 자체는 보내지 않습니다.
- [`access change --as-another-site`](http-debugging.md#as-another-site): `says`가 없고 Finding을 적지 않습니다. `--dry-run`의 `goes`는 쓰기 요청이 어떻게 나가고 무엇이 빠지는지, `went`는 실제로 어떻게 나갔는지 알려 줍니다. `verdict`는 `sent`이고, `why`와 `changes`에 결과가 나옵니다.

`findings edit`는 Finding의 `--severity`와 `--note`를 바꿉니다. 직접 추가한 Finding이면 `--title`도 바꿀 수 있습니다. 주지 않은 옵션의 값은 그대로 남고, 빈 메모를 주면 메모가 지워집니다. 바꾸기 전의 내용은 `findings get`의 `original`에 있습니다.

`findings hide`는 Finding을 목록과 개수에서 빼며, 다시 스캔해도 돌아오지 않습니다. `findings list --hidden`은 숨긴 Finding을 보여 주고, `findings unhide`는 되돌립니다.

## 에이전트 스킬

```bash
sniper-cli skills install --all --dry-run
sniper-cli skills install --all --yes
```

Claude Code와 Codex용 `sniper-operator` 스킬을 설치합니다. `sniper-cli skills status --all`은 설치된 사본이 지금 빌드와 같은지 보여 줍니다. 데스크톱 앱은 실행할 때마다 기본 폴더(`~/.claude/skills`와 `~/.codex/skills`, 환경 변수가 있으면 `$CLAUDE_HOME/skills`와 `$CODEX_HOME/skills`)의 사본을 덮어쓰므로, 거기서 고친 내용은 남지 않습니다. `--claude-dir`이나 `--codex-dir`로 설치한 사본은 건드리지 않습니다. OpenCode는 Claude Code 스킬을 읽습니다([Claude Code 가이드](../integrations/claude-code.md#opencode)).

## 상세 계약 문서 (영문)

- [Recon endpoint discovery](../../integrations/recon.md): 탐색 작업을 읽고, 시작하고, 멈춥니다. 대상과 외부 서비스마다 동의를 받습니다.
- [Nuclei templates](../../integrations/nuclei-templates.md): 템플릿 라이브러리, 패시브 템플릿, 수동·자동 스캔입니다.
- [Service Map](../../integrations/service-map.md): 캡처한 오리진의 패시브 맵과 `scope service-map`이 돌려주는 내용입니다.
- [Passive scanner configuration](../../integrations/passive-scanner.md): 내장 점검을 켜고 끄고, 직접 만든 규칙을 관리합니다.
- [Saved configuration edits](../../integrations/saved-configuration-edits.md): 저장된 인터셉트 규칙을 고치거나 Replay 탭의 이름을 바꿉니다.
- [Saved Replay tabs](../../integrations/saved-replay-tabs.md): 저장된 HTTP Replay 탭을 닫고, 복제하고, 고정합니다.
- [Saved data v1](../../integrations/saved-data-v1.md): 변경 영수증을 디스크에 남기는 `saved.v1.*` 작업이며, 원할 때만 씁니다.
- [HTTP history retention](../../integrations/http-history-retention.md): 자동 정리이며 기본값은 꺼짐입니다. 켜면 보호되지 않은 가장 오래된 행을 영구 삭제합니다.
- [Observed socket peer capture](../../integrations/observed-socket-peer.md): 기본값은 꺼짐입니다. 켜면 이후 응답의 소켓 피어를 기록하며, 피어는 프록시나 CDN일 수 있습니다.
