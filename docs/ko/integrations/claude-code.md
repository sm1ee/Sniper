# Claude Code에서 Sniper 쓰기

[English](../../integrations/claude-code.md) · **한국어** · [日本語](../../ja/integrations/claude-code.md) · [简体中文](../../zh-cn/integrations/claude-code.md) · [Español](../../es/integrations/claude-code.md)

Claude Code는 UI 대신 [`sniper-cli`](../guides/cli.md)로 Sniper를 조작한다. 내장 스킬은 사용 가능한 명령, 쓰기 작업 전 `--dry-run` 확인 규칙, 캡처에 실제 인증 정보가 담길 수 있다는 점을 안내한다.

## 스킬 설치

```bash
sniper-cli skills install --claude --dry-run
sniper-cli skills install --claude --yes
```

`--dry-run`은 계획만 출력하고 `--yes`는 실제로 스킬을 쓴 뒤 경로를 출력한다. `CLAUDE_HOME`이 설정되어 있으면 `$CLAUDE_HOME/skills`, 없으면 `~/.claude/skills`에 설치된다. `--claude-dir`로 프로젝트의 `.claude/skills` 같은 다른 폴더를 지정할 수 있다.

설치되는 파일은 [`skills/sniper-operator/SKILL.md`](../../../skills/sniper-operator/SKILL.md)의 사본이다. 데스크톱 앱은 켤 때마다 기본 폴더의 사본을 덮어쓰므로 Sniper 업데이트를 자동으로 따라가지만 직접 고친 내용은 사라진다. `--claude-dir`로 설치한 사본은 자동 갱신되지 않으니 업데이트 뒤 다시 설치한다. `skills install`은 Sniper가 켜져 있지 않아도 돌며 `PATH`는 건드리지 않는다([CLI 가이드](../guides/cli.md#getting-it-on-path)).

<a id="opencode"></a>
### Sniper 없이 설치: npx skills

[skills](https://github.com/vercel-labs/skills) CLI로 Sniper 없이 이 저장소의 같은 파일을 설치할 수 있다.

```bash
npx skills add sm1ee/Sniper -g
```

스킬은 `~/.agents/skills`에 설치되고 `~/.claude/skills`에 링크된다. 업데이트는 `npx skills update -g`로 한다. 같은 컴퓨터에서 데스크톱 앱을 실행하면, 링크가 같은 파일을 가리키므로 앱이 켤 때 이 사본도 함께 업데이트한다.

### OpenCode

OpenCode도 같은 스킬을 읽으므로 위 설치만으로 바로 쓸 수 있다. [OpenCode 문서](https://opencode.ai/docs/skills/)에 따르면 `~/.claude/skills`, `~/.config/opencode/skills`, `~/.agents/skills`와 프로젝트의 `.claude/skills`, `.opencode/skills`, `.agents/skills`에서 `<name>/SKILL.md`를 찾는다. `~/.claude`를 건드리지 않고 OpenCode 전용 사본만 두려면 다음처럼 설치한다.

```bash
sniper-cli skills install --claude --claude-dir ~/.config/opencode/skills --yes
```

두 곳에 모두 설치하면 같은 이름의 스킬이 중복되어 OpenCode가 경고할 수 있다.

## Claude Code 인식 확인

```bash
ls ~/.claude/skills/sniper-operator/SKILL.md
claude -p "Answer in one line. Is a skill named sniper-operator available to you?" < /dev/null
```

설치 전에 열어 둔 Claude Code 세션은 다시 시작한다.

## 대상 인스턴스 지정

`--api`가 없으면 `sniper-cli`는 데이터 디렉터리(`$SNIPER_DATA_DIR`, 기본값 `~/.sniper`)의 `runtime-state.json`을 읽는다. 테스트용 임시 인스턴스를 쓰려면 실행할 때 준 데이터 디렉터리를 CLI에도 같이 넘긴다.

```bash
# 소스 체크아웃에서 /tmp/sniper-test를 쓰는 임시 인스턴스 실행
SNIPER_DATA_DIR=/tmp/sniper-test \
SNIPER_UI_ADDR=127.0.0.1:18903 \
SNIPER_PROXY_ADDR=127.0.0.1:18904 \
  cargo run --bin sniper &

# 같은 디렉터리를 가리키는 CLI 호출
SNIPER_DATA_DIR=/tmp/sniper-test sniper-cli --output compact session list
```

해당 디렉터리를 점유한 인스턴스가 없으면 CLI는 `could not discover`와 함께 종료 코드 `6`으로 끝난다. macOS에서 headless `sniper` 바이너리는 소스 체크아웃에서 직접 빌드해 쓰며 앱 번들에는 `sniper-desktop`과 `sniper-cli`가 들어 있다.

`--api http://127.0.0.1:PORT` 또는 같은 값의 `SNIPER_API_ADDR`을 쓰면 탐색을 건너뛰고 지정한 주소에 바로 접속한다. Claude Code에 포트를 한 번 알려 주면 이후 호출마다 `--api`를 붙여 쓴다.

## 요청 예시

**"프록시에 뭐가 잡혔어?"** `capture http list`는 메타데이터만 돌려주므로 세션을 가볍게 훑을 때 쓴다.

```bash
sniper-cli --output compact capture http list --limit 2
```

**"테스트 대상만 스코프에 넣고 잡음을 빼 줘."**

```bash
sniper-cli scope set-scope --pattern '*.example.com' --dry-run
sniper-cli --output compact scope set-scope --pattern '*.example.com' --yes
```

스코프는 화면과 인터셉트만 거르고 캡처 자체를 멈추지 않는다. 패턴은 정규화되어 `127.0.0.1:18913`은 `127.0.0.1`로 저장된다.

**"다음 요청을 잡아서 나가기 전에 보게 해 줘."**

```bash
sniper-cli --output compact capture intercept on --yes
sniper-cli --output compact capture intercept list
sniper-cli --output compact capture intercept forward --id <uuid> --yes
```

`intercept_scope_only`의 기본값은 `true`다. 스코프 밖 요청은 오류 없이 그대로 통과하므로 대상 스코프를 먼저 잡는다. `capture intercept off`는 UI 스위치와 마찬가지로 남아 있는 보류 요청을 전부 내보낸다.

**"방금 404 응답을 다시 보내서 똑같이 나오는지 확인해 줘."**

```bash
sniper-cli --output compact replay open --transaction-id <uuid> --yes
sniper-cli --output compact replay send --tab-id <tab-id> --yes
```

`replay open`은 `request_text`와 별도의 `target_host`/`target_port`가 담긴 탭을 만든다. target은 연결 주소일 뿐이며 요청 원문의 `Host:` 헤더와는 독립적이다. `replay send`는 `"notes": ["Sent from Replay."]`가 붙은 전체 트랜잭션 기록을 돌려준다.

Finding과 이벤트 로그는 읽기 전용이라 `findings list`, `findings get --id <uuid>`, `findings count`, `event-log list`에는 `--yes`가 필요 없다. 목록은 기본 최신 100건을 반환하고 `--session-id`로 전환 없이 다른 세션을 읽는다([CLI 계약](../guides/cli.md#reads-writes-and-the-manifest)).

## 승인이 필요한 작업

모든 쓰기 명령은 `--dry-run` 미리보기나 `--yes` 확인이 필요하다. 스킬은 Claude Code가 dry-run을 먼저 검토하도록 안내한다. 아래 작업은 특히 주의한다.

- **HTTP 기록 보존 정책** (`capture http retention set`): 기본 꺼짐. keep-newest는 지정 상한을 넘는 오래된 비보호 행을 영구 삭제하므로 명시적으로 승인한다. 정책 저장 완료가 정리 완료를 뜻하지 않으며 응답 유실이 미반영을 뜻하지도 않으니 자동 재시도하지 않는다([보존 정책 계약](../../integrations/http-history-retention.md)).
- **패시브 스캐너 설정** (`scanner config set-enabled`, `scanner builtin set-enabled`, `scanner custom create`/`update`/`delete`): 외부 트래픽을 보내지 않는다. 충돌이 나면 자동 재시도하지 않고 설정을 다시 읽는다([패시브 스캐너 CLI 계약](../../integrations/passive-scanner.md)).
- **Recon 탐색** (`recon start`): 허가된 대상을 크롤링하거나 외부 이력 서비스를 조회한다. `--dry-run`으로 대상, 소스, 양수 한도를 합의한 뒤 `--yes`로 시작한다. 모든 Recon 호출에는 명시적 세션 UUID가 필요하며 외부 이력 조회와 신규 urlscan 스캔은 별도 동의가 필요하다. CLI 타임아웃이 나도 작업은 취소되지 않으며 이미 접수된 원격 스캔은 Stop으로 취소할 수 없다([Recon CLI 계약](../../integrations/recon.md#cli-and-operator-skill)).
- **Nuclei 템플릿**: `templates library download`는 GitHub에 접속하므로 먼저 확인한다. `templates passive set-enabled`는 트래픽을 보내지 않는다. `templates scan start`는 고른 템플릿의 요청을 스코프 내 대상에 전송하므로 `templates scan preview`로 확인한 뒤 `--yes`로 시작하고 `templates scan get`으로 추적한다([템플릿 계약](../../integrations/nuclei-templates.md)).
- **소켓 피어 기록** (`capture http upstream-peer set`): 기본 꺼짐. 한 번 기록된 값은 기능을 꺼도 세션 파일, 내보내기, 전체 기록 JSON에 남는다. 피어는 프록시, CDN, 공용 엔드포인트일 수 있어 오리진 소유자를 증명하지 않는다([소켓 피어 계약](../../integrations/observed-socket-peer.md)).

## 에이전트가 보는 데이터

`capture http list`에는 헤더와 본문이 없다. 반면 `capture http get`, `replay open`, `replay send`는 둘 다 원문 그대로 돌려준다. 캡처 안의 쿠키, `Authorization` 헤더, 토큰은 그대로 모델 컨텍스트와 Claude Code 대화 로그에 들어간다. `findings get`의 저장 근거, Finding 메타데이터, 이벤트 로그 메시지에도 민감 정보가 들어 있을 수 있고 `recon list`는 본문이 없어도 경로와 쿼리 값을 드러내는 URL을 포함한다. Sniper는 이를 자동으로 가리지 않으며 스킬이 붙여 넣기 대신 요약하도록 권고할 뿐이다. 어떤 캡처를 에이전트에 열지 직접 판단한다.

`--session-id`를 넘기지 않는 한 다른 세션 트래픽이나 데스크톱 창 상태는 보이지 않는다. 단 `replay list`는 Replay 작업 공간의 모든 탭 원문과 전송 이력을 반환한다. 마스킹되어 돌아오는 값은 설정된 OAST 토큰(`********`)뿐이다.

## 문제가 생겼을 때

아래 오류는 모두 `API_UNAVAILABLE`과 종료 코드 `6`을 반환한다.

- `failed to probe Sniper API at ...`: 지정한 `--api` 주소에서 Sniper가 돌고 있지 않다.
- `could not discover Sniper API address`: `--api`가 없고 데이터 디렉터리를 점유한 인스턴스도 없다.
- `Sniper API probe returned 404 Not Found`: `--api` 주소가 HTTP 응답은 하지만 Sniper가 아니다.

`sniper-cli`가 `PATH`에 없으면 종료 코드 `127`로 끝난다. 스킬은 이 경우 UI로 돌아가지 말고 그대로 알리도록 지시한다. Claude Code가 `sniper-cli`를 쓰지 않고 Sniper 질문에 답한다면 스킬이 로드되지 않은 것이므로 다시 설치하고 위 `claude -p` 명령으로 확인한다.

`session create`, `rename`, `switch`, `delete`에서 HTTP 오류가 나면 `HTTP_STATUS_ERROR`와 `outcome: "unknown"`이 돌아온다. 변경이 실제로 반영됐는지 상태 코드만으로는 알 수 없으므로 다시 쓰기 전에 `session list`로 확인한다.

## 제한 사항

이 문서의 경로는 macOS 기준이다. headless `sniper` 바이너리도 `sniper-desktop`과 같은 API를 연다. 로컬 API는 설계상 루프백에서 인증 없이 동작한다([아키텍처](../architecture.md)). 원격 headless 리스너는 부트스트랩 토큰 인증을 켜지만 에이전트는 루프백 인스턴스에 붙이는 편이 안전하다.
