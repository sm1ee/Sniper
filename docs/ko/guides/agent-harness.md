# 에이전트 하네스 안의 Sniper

[English](../../guides/agent-harness.md) · **한국어** · [日本語](../../ja/guides/agent-harness.md) · [简体中文](../../zh-cn/guides/agent-harness.md) · [Español](../../es/guides/agent-harness.md)

에이전트 하네스에 Sniper를 넣을지 판단할 때 읽는 문서입니다.

## Sniper가 하는 일

Sniper는 로컬 인터셉팅 프록시입니다. 테스트 대상 옆에서 네트워크로 오간 것을 기록하고, 사람과 에이전트에게 같은 API로 같은 기록을 줍니다.

LLM API 게이트웨이는 아닙니다. 제공자 키를 보관하지 않고 모델 라우팅, 재시도, 토큰 집계, 비용 제한도 하지 않습니다. 하네스와 모델 제공자 사이에 두면 그 호출을 기록할 뿐입니다. 리버스 프록시나 호스팅 플랫폼도 아닙니다. Sniper는 *포워드* 프록시입니다. 클라이언트가 Sniper로 트래픽을 보내면 클라이언트가 요청한 호스트로 전달합니다.

## 진입 경로 셋, 코어 하나

전체 구조는 [README](../../readme/README.ko.md)에 있는 [`web/architecture.svg`](../../../web/architecture.svg)에 나와 있습니다.

- 프록시 트래픽: 브라우저, 앱, 서비스가 프록시 리스너를 씁니다. Sniper가 자체 CA로 HTTPS를 종단하므로 코어는 평문을 봅니다.
- 데스크톱 앱(`sniper-desktop`): 운영자의 화면입니다. 네이티브 창에 웹 UI를 띄우고 같은 프로세스에서 코어를 실행합니다. 앱의 [Agent 패널](../../integrations/agent-panel.md)(영문)은 세션 옆에서 코딩 에이전트를 실행합니다.
- `sniper-cli`: 에이전트의 창구입니다. 루프백 HTTP API로 *실행 중인* 인스턴스와 통신하는 JSON 중심 CLI입니다.

데스크톱 앱과 CLI는 같은 로컬 API를 쓰므로 같은 기록을 동시에 봅니다. 코어는 세션을 여러 개 나란히 유지하고, 세션마다 기록, Scope, 상태가 따로 있습니다. 프록시 리스너는 그중 하나에 기록합니다. 다른 세션은 자기 프록시 포트를 열 수 있으므로(`sniper-cli session port open`) 에이전트와 운영자가 동시에 각자의 세션에 캡처할 수 있습니다. 코어는 세션마다 디스크의 별도 디렉터리에 기록합니다. 경계를 이렇게 나눈 이유는 [아키텍처](../architecture.md)에 있습니다.

## 동작 예시

하네스용 인스턴스는 격리해서 실행합니다. Sniper는 데이터 디렉터리마다 런타임을 하나만 허용합니다. `SNIPER_DATA_DIR`을 따로 주지 않으면 시작을 거부하거나(`another Sniper runtime is already using data dir ...`), 실행 중인 Sniper가 없을 때는 운영자의 실제 세션에 붙습니다.

아래 명령은 릴리스 빌드를 씁니다. 먼저 체크아웃에서 `cargo build --release --bins`를 실행하고, `sniper-cli` 대신 `./target/release/sniper-cli`를 쓰세요. 설치한 Sniper를 쓴다면 `./target/release/sniper` 대신 macOS에서는 `sniper-server`, 그 밖에서는 `sniper`를 쓰세요.

```bash
SNIPER_DATA_DIR=/tmp/sniper-doc-harness \
SNIPER_UI_ADDR=127.0.0.1:18927 \
SNIPER_PROXY_ADDR=127.0.0.1:18928 \
  ./target/release/sniper &

# sleep 대신 폴링합니다. 사람 없이 실행한다면 타임아웃을 추가하세요
until curl -s -m 1 -o /dev/null http://127.0.0.1:18927/api/settings; do :; done
```

테스트할 앱이 프록시를 쓰게 합니다. 여기서는 요청 네 개를 `127.0.0.1:18937`의 임시 JSON 서버로 보냅니다.

```bash
for p in /api/orders /api/profile /api/missing; do
  curl -s -o /dev/null --noproxy "" -x http://127.0.0.1:18928 \
    -H 'authorization: Bearer REDACTED-TEST-VALUE' http://127.0.0.1:18937$p
done
curl -s -o /dev/null --noproxy "" -x http://127.0.0.1:18928 \
  -H 'content-type: application/json' -d '{"item":"demo"}' \
  http://127.0.0.1:18937/api/orders
```

`--noproxy ""`는 `no_proxy`에 루프백이 있어도 curl이 `-x`를 따르게 합니다. 이 옵션이 없으면 직접 연결해 아무것도 캡처되지 않을 수 있습니다.

에이전트는 CLI로 캡처를 읽습니다. 서버가 필터를 적용하므로 에이전트는 요청한 행만 받습니다. `--limit`이 없으면 한 페이지에 최대 5000행이 나옵니다.

```console
$ sniper-cli --api http://127.0.0.1:18927 --output compact capture http list --status-range 4xx --page
{"filtered_total":1,"has_more":false,"hidden_connect_total":null,"items":[{"content_type":"application/json","duration_ms":3,"has_match_replace":false,"has_response":true,"has_user_note":false,"host":"127.0.0.1:18937","id":"81cb7fc3-41b6-47e8-b719-c596e8ae056a","is_websocket":false,"kind":"http","label":"#3 GET 127.0.0.1:18937/api/missing","method":"GET","note_count":0,"path":"/api/missing","request_bytes":0,"response_bytes":22,"scheme":"http","sequence":3,"started_at":"2026-09-17T01:52:05.535326Z","status":404}],"limit":5000,"offset":0,"total":4}
```

HTTPS 행도 모양이 같고 `"scheme":"https"`로 나옵니다. 터널마다 `"scheme":"tcp"`인 `CONNECT` 행도 남으므로 행 수를 셀 때 고려하세요.

manifest에 `side_effect: "write"`로 표시된 모든 작업은 `--dry-run`이나 `--yes`가 없으면 `CONFIRMATION_REQUIRED`를 돌려줍니다. `--dry-run`은 작업 이름, 해석한 입력, API 호출 미리보기를 출력합니다. 에이전트는 `--yes`를 쓰기 전에 이 출력을 검토자에게 보여 줘야 합니다.

```console
$ sniper-cli --api http://127.0.0.1:18927 --output compact scope set-scope --pattern '127.0.0.1:18937' --dry-run
{"api":{"body":{"scope_patterns":["127.0.0.1:18937"],"session_id":null},"method":"POST","path":"/api/runtime"},"command":"scope set-scope","dry_run":true,"input":{"clear":false,"clear_excludes":false,"excludes":[],"file":null,"patterns":["127.0.0.1:18937"],"session_id":null,"stdin":false},"notes":["Use --yes to apply this side-effecting operation after reviewing the dry-run."],"operation":"scope.set","requires_confirmation":true,"side_effect":"write"}
```

`api.body`가 실제로 보내는 내용입니다. dry-run은 파일이나 stdin을 읽지 않으므로, 거기서 가져올 줄은 내용 대신 출처만 나옵니다. `--pattern`과 `--exclude`는 각각 자기 목록 전체를 바꿉니다. 호스트가 아닌 패턴은 보내기 전에 거부합니다. 패턴에는 포트도 경로도 없습니다. 위의 패턴은 `127.0.0.1`의 모든 포트에 맞으며, 실제로 적용하면 답의 `note`에 그렇게 나옵니다.

`--api` 대신 `SNIPER_API_ADDR=http://127.0.0.1:18927`을 쓸 수 있습니다. `SNIPER_DATA_DIR=/tmp/sniper-doc-harness`를 주면 CLI가 거기서 실행 중인 인스턴스를 찾습니다.

## 데이터 경계

`capture http list`는 메서드, 호스트, 경로, 상태 코드, 크기, 소요 시간, MIME 타입 같은 메타데이터만 돌려줍니다. `capture http get`은 전체 기록을 돌려줍니다. 요청과 응답의 모든 헤더와 그 값, 본문 미리보기가 들어 있습니다. `Authorization` 헤더, 쿠키, 세션 토큰, API 키도 그대로 나오며, 에이전트가 읽은 내용은 모델의 컨텍스트가 가는 곳으로 함께 갑니다.

캡처는 `SNIPER_DATA_DIR` 아래의 세션 디렉터리에 있고 다시 시작해도 남습니다. `session delete`를 실행하거나 데이터 디렉터리를 지울 때까지 없어지지 않습니다.

운영자가 할 일은 다음과 같습니다.

- Scope를 정하고, 다른 호스트로 나가면 안 될 때는 Scope 밖을 막습니다.
- 에이전트에게 `list`만 줄지 `get`도 줄지 정합니다.
- 데이터 디렉터리를 공유 스토리지에 두지 않습니다.
- `--yes`를 쓰기 전에 `--dry-run` 계획을 검토합니다.

루프백 UI 리스너는 기본값이고 하네스에도 맞지만 인증이 없습니다. 이 호스트에서 프로세스를 실행할 수 있으면 누구든 캡처를 읽을 수 있습니다. UI를 루프백이 아닌 주소에 바인딩하면 다른 호스트의 클라이언트에만 인증이 추가됩니다. 이 클라이언트에는 Sniper가 시작할 때 출력하는 일회성 토큰이 필요합니다.

## Sniper가 필요 없는 경우

- 양쪽을 모두 제어하고 로그를 남길 수 있을 때. 클라이언트나 서버에서 구조화된 요청 로그를 남기는 편이 간단하고 CA도 필요 없습니다.
- 관찰이 아니라 고정된 응답이 필요할 때. 스텁 서버나 녹화한 카세트는 항상 같은 응답을 줍니다. Sniper는 실제 트래픽을 기록할 뿐, 응답을 대신 재생하지 않습니다.
- LLM 호출만 필요할 때. 제공자 SDK와 게이트웨이가 이미 요청과 응답을 토큰 사용량과 함께 기록합니다.
- 트래픽이 HTTP도 WebSocket도 아닐 때. Sniper는 다른 TCP와 UDP도 중계하지만([가이드](../../guides/tcp-relay.md)) 바이트와 텍스트로만 보여 줍니다.
- 트래픽을 만드는 클라이언트가 없을 때. 패시브 캡처는 클라이언트가 보낸 것만 기록합니다. [Recon](../../integrations/recon.md)은 허가된 대상을 크롤링할 수 있지만, 동의가 따로 필요한 별도 작업입니다. 에이전트가 캡처의 빈 곳을 채우려고 Recon을 자동으로 시작해서는 안 됩니다.

## 제한 사항

- 하네스에서는 headless `sniper` 바이너리(macOS에서는 `sniper-server`)를 쓰세요.
- `sniper-cli`는 인스턴스를 시작하지 않습니다. 접속을 받는 인스턴스가 없으면 `API_UNAVAILABLE`로 종료합니다.
- 하네스 인스턴스를 동시에 실행하려면 인스턴스마다 데이터 디렉터리와 포트 한 쌍이 필요합니다.
- Scope 패턴은 스킴, 포트, 경로를 뺀 호스트로 저장합니다. `--pattern '127.0.0.1:18937'`은 `127.0.0.1`로 저장됩니다. 비교할 때도 포트, 대소문자, 끝에 붙은 DNS 루트 점은 무시합니다.
- HTTPS를 캡처하려면 클라이언트가 Sniper의 루트 CA를 신뢰해야 합니다. 인증서를 피닝한 클라이언트는 캡처되지 않고 연결에 실패합니다.

에이전트가 쓸 CLI 명령은 함께 배포되는 스킬 템플릿 [`packaging/skills/claude/sniper-operator/SKILL.md`](../../../packaging/skills/claude/sniper-operator/SKILL.md)에 있습니다. 이 내용을 바꾸기 전에 [AGENTS.md](../../../AGENTS.md)를 읽으세요.
