# sniper-cli 사용법

[English](../../guides/cli.md) · **한국어** · [日本語](../../ja/guides/cli.md) · [简体中文](../../zh-cn/guides/cli.md) · [Español](../../es/guides/cli.md)

`sniper-cli`는 로컬 HTTP API로 실행 중인 Sniper를 조작하고 JSON을 출력한다. 스크립트나 Claude Code, Codex 같은 코딩 에이전트가 데스크톱 앱과 같은 캡처 트래픽을 다룰 때 쓴다.

<a id="getting-it-on-path"></a>
## PATH에 올리기

`sniper-cli`는 macOS 앱과 Windows 패키지에 함께 들어 있고 Homebrew로 설치하면 `PATH`에 자동 등록된다. 직접 올리려면 처음 켤 때나 **Settings ▸ Runtime ▸ Command line**의 **Add to PATH**를 누르거나, macOS에서는 `SNIPER_INSTALL_CLI_PATH=1 open -a Sniper`로 실행한다. macOS는 먼저 `Sniper.app`을 Applications 폴더로 옮긴 뒤 등록한다. 등록하면 zsh 프로필과 기존 `~/.bash_profile` 또는 `~/.bashrc`에 항목 하나가 들어간다. Windows에서는 사용자 PATH에 앱 폴더가 추가된다. 포터블 폴더를 옮기기 전에는 [Windows PATH 관리 안내](../../../packaging/windows/README.md#cli-and-headless-mode)를 먼저 확인하고 등록 뒤 새 터미널을 연다.

## 자주 쓰는 명령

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

TCP·UDP 릴레이는 `sniper-cli tcp` 아래에 있다. 자세한 내용은 [TCP·UDP 릴레이 가이드](../../guides/tcp-relay.md)를 본다.

## Scope 밖 요청 차단

`scope set-scope --block-out-of-scope true`는 Scope 화면의 **Block out-of-scope requests** 스위치와 같다. 기본값은 꺼짐이고 세션마다 따로 저장하며, Scope가 비어 있으면 아무것도 막지 않는다. 켜면 브라우저, Replay, Fuzzer, 스캔, Recon, TCP·UDP 릴레이 모두 Scope 밖 호스트에 연결하지 않는다. 제외한 호스트도 밖으로 본다. 막은 요청은 이유와 함께 403으로 답하고 호스트마다 첫 요청을 History에 남긴다. 막은 터널은 Logger에 남는다. 켜기 전에 열린 연결은 끊지 않는다.

## 세션별 프록시 포트

기본 프록시 리스너는 활성 세션 하나에만 기록한다. 에이전트나 계정별로 여러 세션에 동시에 캡처하려면 세션마다 전용 포트를 연다.

```bash
sniper-cli session create --name 'agent-a' --no-activate --yes
sniper-cli session port open --id <session-uuid> --yes
curl -x http://127.0.0.1:18081 https://example.com/
sniper-cli capture browser open --session-id <session-uuid> --agent --yes
sniper-cli --output compact capture http list --session-id <session-uuid> --limit 10
sniper-cli session port list
sniper-cli session port close --id <session-uuid> --yes
```

- `--no-activate`는 새 세션을 만들되 기본 프록시 리스너의 기록 대상은 바꾸지 않는다.
- `session port open`은 `proxy_addr`을 출력한다. 어느 세션이 활성이든 그 주소로 보낸 트래픽은 해당 세션에 기록된다.
- 세션에 배정된 포트 번호는 세션이 삭제될 때까지 유지되며 다른 세션에 넘어가지 않는다. 번호는 18081부터 시작하고 `127.0.0.1`에만 바인딩된다.
- Sniper를 재시작하면 열린 포트는 모두 닫힌다. 다시 열면 같은 번호를 그대로 받는다. 동시에 최대 16개까지 열 수 있다.
- 활성 세션은 기본 프록시 리스너를 쓰므로 별도 포트를 받지 않는다. 포트가 열린 세션은 전환하거나 삭제할 수 없으니 포트를 먼저 닫는다. 포트가 열린 채로 `session switch`나 `session delete`를 치면 409가 돌아오고 CLI는 상태 코드만 알리므로 `session port list`로 확인한다.
- `capture browser open --session-id`는 해당 세션의 포트를 거쳐(닫혀 있으면 연 뒤) 독립 브라우저 프로필로 브라우저를 띄운다. Aside는 명령으로 단일 창을 지정할 수 없어 이 방식으로 열지 않는다.
- `session port list`의 `browser` 필드는 Sniper가 띄운 브라우저가 그 세션으로 트래픽을 보내며 아직 실행 중인지 알려 준다. 활성 세션은 기본 프록시 포트, 그 외는 세션 전용 포트 기준이며 UI 세션 목록의 포트 앞에 지구본 아이콘으로 표시된다. 수동으로 프록시를 지정한 브라우저는 잡히지 않는다.
- `session port list`의 `tcp` 필드는 각 세션에 켜 둔 TCP·UDP 릴레이 리스너(로컬 포트, 대상, 실행 여부)를 보여 준다. 세션 리스너는 세션이 트래픽을 받는 동안만 돈다. `tcp listeners add --session-id <session-uuid>`는 세션 포트가 닫혀 있으면 같이 열고 포트를 닫으면 리스너도 멈춘다.
- 명령마다 `--session-id <session-uuid>`로 대상 세션을 지정한다.
- 작업이 도는 중에도 세션에 쓸 수 있다. Replay 전송 중에 같은 세션에 메모를 남기거나 작업 공간을 저장하거나 두 번째 Replay를 보내도 활성 여부와 상관없이 409가 나지 않는다.
- `session switch`는 기본 프록시 리스너만 옮긴다. 떠나려는 세션의 진행 중인 작업을 기다리며 `--force`를 주면 끊는다. 옮겨 가는 세션에서 API로 시작한 작업은 그대로 이어진다.
- UI는 세션을 전환하지 않고 화면에 띄운다. UI의 "Record :8080 here"가 `session switch`, "Open a port"가 `session port open`에 해당한다.
- 세션에는 만든 주체가 기록된다. CLI가 실행 주체(Claude Code, Codex, 또는 `SNIPER_ACTOR`)를 남기며 UI 세션 목록 이름 앞에 아이콘이나 이름으로 표시된다. 에이전트 없이 만든 세션에는 표시가 없다.
- 세션 목록은 세션을 그룹으로 묶는다. 세션 메뉴("Move to …", "New group…"), 목록 상단 "New group", 드래그 앤 드롭으로 묶고 그룹의 `+`로 바로 새 세션을 만든다. 그룹이 없는 세션은 "Default" 아래에 놓이는데, 이는 UI 표기일 뿐 CLI가 설정하는 그룹 이름이 아니다. CLI 기준에서 그룹은 그 이름을 가진 세션들의 집합이므로 마지막 세션이 빠지면 끝난다. UI 목록은 빈 그룹도 유지한다.
- 세션·그룹 순서, 고정 세션, 정렬, 행 하단 표시 항목, 목록 너비는 UI 전용 설정이며 CLI는 읽지 않는다.

```bash
sniper-cli session create --name 'agent-a' --no-activate --group 'example.com' --yes
sniper-cli session group set --id <session-uuid> --name 'example.com' --yes
sniper-cli session group clear --id <session-uuid> --yes
sniper-cli session group rename --from 'example.com' --to 'example.com prod' --yes
sniper-cli --output compact session group list
```

- `session group list`는 각 세션의 `group`과 `created_by`를 출력한다. `session list` 출력 형식은 기존과 같다.
- `session group rename`은 그룹 안의 모든 세션을 한 번에 옮긴다. 새 이름의 그룹이 이미 있으면 그쪽으로 합쳐진다.

<a id="reads-writes-and-the-manifest"></a>
## 읽기, 쓰기, manifest

`sniper-cli manifest`에서 `side_effect: "write"`로 표시된 작업은 `--dry-run`으로 미리 보거나 `--yes`를 붙여 실행한다. 일반 서브커맨드는 API의 raw JSON을 그대로 출력한다. `call`은 manifest에 있는 모든 작업을 이름으로 실행하고 결과를 envelope로 감싸 `data`에 담아 돌려준다. `--output compact`는 한 줄 JSON으로 출력한다.

```bash
sniper-cli manifest
sniper-cli schema input replay.send
sniper-cli examples capture.http.list
sniper-cli --output compact call capture.http.list --input '{"limit":20,"page":true}'
sniper-cli --output compact call replay.send --input '{"tab_id":"<tab-id>"}' --dry-run
sniper-cli --output compact call replay.send --input '{"tab_id":"<tab-id>"}' --yes
printf "%s" "$OAST_TOKEN" | sniper-cli capture oast configure --provider custom --url https://oast.example --token-stdin --yes
```

## Findings와 이벤트 로그

`findings`와 `event-log` 명령은 `findings retest`, `hide`, `unhide`를 빼면 읽기만 하므로 `--yes`가 필요 없다. 기본으로 활성 세션을 읽고 `--session-id <uuid>`를 주면 전환 없이 다른 세션을 읽는다. `call`은 실제 조회한 세션 ID를 `meta.session_id`로 돌려준다. 목록은 기본으로 최신 100건을 반환하고 `--limit`은 양수여야 하며 페이징은 없다. `findings get`은 캡처된 근거를 가리지 않고 그대로 돌려주므로 에이전트에 넘기거나 저장하기 전에 직접 확인한다.

## 에이전트 스킬

```bash
sniper-cli skills install --all --dry-run
sniper-cli skills install --all --yes
```

Claude Code와 Codex용 `sniper-operator` 스킬을 설치한다. `sniper-cli skills status --all`은 설치된 파일이 현재 빌드와 일치하는지 보여 준다. 데스크톱 앱은 켤 때마다 기본 경로(`~/.claude/skills`, `~/.codex/skills`, 또는 설정 시 `$CLAUDE_HOME/skills`, `$CODEX_HOME/skills`)의 복사본을 덮어쓰므로 그 안에서 직접 고친 내용은 남지 않는다. `--claude-dir`이나 `--codex-dir`로 따로 설치한 복사본은 건드리지 않는다. OpenCode도 Claude Code 스킬을 그대로 읽는다([Claude Code 가이드](../integrations/claude-code.md#opencode)).

## 상세 계약 문서 (영문)

- [Recon endpoint discovery](../../integrations/recon.md): 대상·외부 서비스 동의를 거치는 엔드포인트 탐색 조회·시작·중지
- [Nuclei templates](../../integrations/nuclei-templates.md): 템플릿 라이브러리, 패시브 템플릿, 수동·자동 스캔
- [Service Map](../../integrations/service-map.md): 캡처된 오리진의 패시브 맵과 `scope service-map` 응답 형식
- [Passive scanner configuration](../../integrations/passive-scanner.md): 내장 점검 on/off 및 커스텀 규칙 관리
- [Saved configuration edits](../../integrations/saved-configuration-edits.md): 저장된 인터셉트 규칙 및 Replay 탭 라벨 수정
- [Saved Replay tabs](../../integrations/saved-replay-tabs.md): 저장된 HTTP Replay 탭 닫기·복제·고정
- [Saved data v1](../../integrations/saved-data-v1.md): 영구 변경 영수증이 붙는 opt-in `saved.v1.*` 작업
- [HTTP history retention](../../integrations/http-history-retention.md): 자동 정리 정책(기본 꺼짐). 켜면 보호되지 않은 오래된 행을 영구 삭제한다
- [Observed socket peer capture](../../integrations/observed-socket-peer.md): 기본 꺼짐. 켜면 이후 응답의 소켓 피어(프록시나 CDN일 수 있음)를 기록한다
