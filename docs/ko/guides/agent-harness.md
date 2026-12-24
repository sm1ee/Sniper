# 에이전트 하네스 안의 Sniper

[English](../../guides/agent-harness.md) · **한국어** · [日本語](../../ja/guides/agent-harness.md) · [简体中文](../../zh-cn/guides/agent-harness.md) · [Español](../../es/guides/agent-harness.md)

에이전트 하네스에 Sniper를 넣을지 판단할 때 보는 문서다.

## Sniper가 하는 일

Sniper는 로컬 인터셉팅 프록시다. 테스트 대상 옆에 붙어 네트워크를 오간 요청·응답을 기록하고 사람과 에이전트가 같은 API로 같은 기록을 읽게 해 준다.

LLM API 게이트웨이가 아니다. 제공자 키를 보관하지 않고 모델 라우팅, 재시도, 토큰 계량, 비용 제한도 하지 않는다. 하네스와 모델 제공자 사이에 두더라도 호출만 기록한다. 리버스 프록시나 호스팅 플랫폼도 아니다. 클라이언트가 트래픽을 Sniper로 보내면 요청한 호스트로 그대로 넘겨 주는 *포워드* 프록시다.

## 진입 경로 셋, 코어 하나

[README](../../readme/README.ko.md)에 실린 [`web/architecture.svg`](../../../web/architecture.svg)가 전체 구조다.

- 프록시 트래픽: 브라우저, 앱, 서비스가 프록시 리스너를 바라본다. Sniper가 자체 CA로 HTTPS를 종단하므로 코어가 평문을 본다.
- 데스크톱 앱(`sniper-desktop`): 운영자 화면이다. 네이티브 창이 웹 UI를 띄우고 같은 프로세스 안에서 코어를 돌린다. 앱의 [Agent 패널](../../integrations/agent-panel.md)(영문)은 세션 옆에서 코딩 에이전트를 실행한다.
- `sniper-cli`: 에이전트 인터페이스다. 루프백 HTTP API로 *실행 중인* 인스턴스에 붙는 JSON 우선 CLI다.

데스크톱 앱과 CLI가 같은 로컬 API를 쓰므로 같은 기록을 동시에 본다. 코어는 기록, 스코프, 상태가 분리된 세션을 여러 개 나란히 유지한다. 기본 프록시 리스너는 그중 하나에 기록하고 나머지 세션도 전용 프록시 포트(`sniper-cli session port open`)를 열어 에이전트와 사람이 각자 세션에 동시에 캡처할 수 있다. 코어는 세션마다 디스크의 자기 디렉터리에 기록한다. 경계를 이렇게 나눈 이유는 [아키텍처](../architecture.md)에 적혀 있다.

## 동작 예시

하네스 인스턴스는 격리해서 띄운다. Sniper는 데이터 디렉터리당 런타임 하나만 허용한다. 전용 `SNIPER_DATA_DIR`을 주지 않으면 이미 실행 중인 인스턴스와 충돌(`another Sniper runtime is already using data dir ...`)하거나, 실행 중인 앱이 없을 때 운영자의 실제 세션에 붙어 버린다.

```bash
SNIPER_DATA_DIR=/tmp/sniper-doc-harness \
SNIPER_UI_ADDR=127.0.0.1:18927 \
SNIPER_PROXY_ADDR=127.0.0.1:18928 \
  ./target/release/sniper &

# 고정 sleep 대신 폴링한다(무인 실행 시 타임아웃 추가)
until curl -s -m 1 -o /dev/null http://127.0.0.1:18927/api/settings; do :; done
```

테스트 대상 앱이 프록시를 쓰게 한다. 아래 예시는 `127.0.0.1:18937`의 임시 JSON 서버로 요청 네 개를 보낸다.

```bash
for p in /api/orders /api/profile /api/missing; do
  curl -s -o /dev/null --noproxy "" -x http://127.0.0.1:18928 \
    -H 'authorization: Bearer REDACTED-TEST-VALUE' http://127.0.0.1:18937$p
done
curl -s -o /dev/null --noproxy "" -x http://127.0.0.1:18928 \
  -H 'content-type: application/json' -d '{"item":"demo"}' \
  http://127.0.0.1:18937/api/orders
```

`--noproxy ""`를 주지 않으면 루프백이 포함된 `no_proxy` 때문에 curl이 `-x`를 무시하고 직접 연결해 아무것도 잡히지 않는다.

에이전트는 CLI로 캡처를 읽는다. 필터링은 서버 쪽에서 처리되므로 요청한 행만 받는다. `--limit`이 없으면 한 페이지에 최대 5000행을 돌려준다.

```console
$ sniper-cli --api http://127.0.0.1:18927 --output compact capture http list --status-range 4xx --page
{"filtered_total":1,"has_more":false,"hidden_connect_total":null,"items":[{"content_type":"application/json","duration_ms":3,"has_match_replace":false,"has_response":true,"has_user_note":false,"host":"127.0.0.1:18937","id":"81cb7fc3-41b6-47e8-b719-c596e8ae056a","is_websocket":false,"kind":"http","label":"#3 GET 127.0.0.1:18937/api/missing","method":"GET","note_count":0,"path":"/api/missing","request_bytes":0,"response_bytes":22,"scheme":"http","sequence":3,"started_at":"2026-09-17T01:52:05.535326Z","status":404}],"limit":5000,"offset":0,"total":4}
```

HTTPS 행도 같은 모양이며 `"scheme":"https"`로 찍힌다. 터널마다 `"scheme":"tcp"`인 `CONNECT` 행도 하나 남으므로 행 수를 셀 때 감안한다.

manifest에 `side_effect: "write"`로 표시된 모든 작업은 `--dry-run`이나 `--yes`가 없으면 `CONFIRMATION_REQUIRED`를 돌려준다. `--dry-run`은 작업 이름, 해석된 입력, API 호출 미리보기를 출력한다. 에이전트는 `--yes`를 실행하기 전에 이 출력을 검토자에게 보여 줘야 한다.

```console
$ sniper-cli --api http://127.0.0.1:18927 --output compact scope set-scope --pattern '127.0.0.1:18937' --dry-run
{"api":{"body":{"scope_patterns":null,"session_id":null},"method":"POST","path":"/api/runtime"},"command":"scope set-scope","dry_run":true,"input":{"clear":false,"file":null,"patterns":["127.0.0.1:18937"],"session_id":null,"stdin":false},"notes":["Use --yes to apply this side-effecting operation after reviewing the dry-run."],"operation":"scope.set","requires_confirmation":true,"side_effect":"write"}
```

검토할 때는 `api.body`가 아니라 `input`을 본다. 미리보기 `api.body`는 요청 구조만 보여 주므로 `scope_patterns`가 `null`이지만 실제 패턴은 `input`에 들어 있다.

`--api` 대신 `SNIPER_API_ADDR=http://127.0.0.1:18927`을 주거나 `SNIPER_DATA_DIR=/tmp/sniper-doc-harness`를 지정해 실행 중인 인스턴스를 찾게 할 수도 있다.

## 데이터 경계

`capture http list`는 메서드, 호스트, 경로, 상태 코드, 크기, 소요 시간, MIME 타입 같은 메타데이터만 반환한다. `capture http get`은 모든 요청·응답 헤더 값과 본문 미리보기까지 전체 기록을 돌려준다. `Authorization` 헤더, 쿠키, 세션 토큰, API 키도 그대로 나가며 에이전트가 읽은 내용은 모델 컨텍스트가 가는 곳으로 함께 전달된다.

캡처는 `SNIPER_DATA_DIR` 아래 세션 디렉터리에 재시작 뒤에도 남아 있으며 `session delete`나 데이터 디렉터리 삭제 전까지 지워지지 않는다.

운영자가 챙겨야 할 항목:

- 의도한 호스트만 다루도록 스코프 설정
- 에이전트에 `list`만 줄지 `get`까지 허용할지 결정
- 데이터 디렉터리를 공유 스토리지에 두지 않기
- `--yes` 실행 전 `--dry-run` 계획 검토

기본 루프백 UI 리스너(하네스에 맞는 설정)는 인증이 없으므로 같은 호스트에서 프로세스를 띄울 수 있는 주체라면 캡처를 읽을 수 있다. UI를 비-루프백 주소에 바인딩하면 다른 호스트 클라이언트에 한해 시작 시 출력되는 일회성 부트스트랩 토큰 인증이 켜진다.

## Sniper가 필요 없는 경우

- 클라이언트와 서버 양쪽을 제어하고 로깅할 수 있을 때. 구조화 로그를 찍는 편이 단순하고 CA도 필요 없다.
- 실제 관측이 아니라 고정 응답이 필요할 때. 결정적 응답은 스텁 서버나 녹화 카세트가 맞다. Sniper는 실제 트래픽을 기록하며 모의 응답을 대신 재생하지 않는다.
- LLM 호출만 보고 싶을 때. 제공자 SDK와 게이트웨이가 토큰 집계까지 포함해 이미 로깅한다.
- HTTP 계열 트래픽이 아닐 때(HTTP, HTTPS, WebSocket 중심).
- 트래픽을 일으키는 클라이언트가 없을 때. 패시브 캡처는 클라이언트가 보낸 요청만 기록한다. [Recon](../../integrations/recon.md)이 허가된 대상을 크롤링할 수는 있지만 별도 동의가 필요한 작업이므로 에이전트가 빈 기록을 채우려고 자동 실행해서는 안 된다.

## 제한 사항

- 하네스에서는 headless `sniper` 바이너리를 쓴다.
- `sniper-cli`는 서버를 직접 띄우지 않으며 대기 중인 인스턴스가 없으면 `API_UNAVAILABLE`로 종료한다.
- 하네스 인스턴스를 병렬로 띄울 때는 각각 별도 데이터 디렉터리와 포트 쌍을 준다.
- 스코프 패턴은 스킴, 포트, 경로를 떼고 호스트만 저장한다(`--pattern '127.0.0.1:18937'` → `127.0.0.1`). 매칭할 때도 포트, 대소문자, 끝점(`.`)은 무시한다.
- HTTPS 캡처를 하려면 클라이언트가 Sniper 루트 CA를 신뢰해야 한다. 인증서 피닝을 쓰는 클라이언트는 캡처 대신 연결이 실패한다.

에이전트가 쓸 CLI 규격은 내장 스킬 템플릿 [`packaging/skills/claude/sniper-operator/SKILL.md`](../../../packaging/skills/claude/sniper-operator/SKILL.md)에 있다. 코드를 고치기 전에는 [AGENTS.md](../../../AGENTS.md)를 먼저 읽는다.
