# Claude Code에서 Sniper 쓰기

[English](../../integrations/claude-code.md) · **한국어** · [日本語](../../ja/integrations/claude-code.md) · [简体中文](../../zh-cn/integrations/claude-code.md) · [Español](../../es/integrations/claude-code.md)

Claude Code는 UI가 아니라 [`sniper-cli`](../guides/cli.md)로 Sniper를 조작합니다. 함께 배포되는 스킬이 명령을 알려 주고, 쓰기 전에는 `--yes`보다 `--dry-run`을 먼저 써야 한다는 점과 캡처에 실제 자격 증명이 들어 있다는 점을 알려 줍니다.

Sniper 안에서 Claude Code에 묻고 싶다면 [Agent 패널](../../integrations/agent-panel.md)(영문)을 쓰세요. 스킬이 필요 없습니다.

## 스킬 설치

```bash
sniper-cli skills install --claude --dry-run
sniper-cli skills install --claude --yes
```

`--dry-run`은 계획만 출력하고, `--yes`는 스킬을 쓰고 경로를 출력합니다. 스킬은 `$CLAUDE_HOME/skills`에 설치되며, `CLAUDE_HOME`이 없으면 `~/.claude/skills`에 설치됩니다. `--claude-dir`로 프로젝트의 `.claude/skills` 같은 다른 폴더를 고를 수 있습니다.

설치되는 파일은 [`packaging/skills/claude/sniper-operator/SKILL.md`](../../../packaging/skills/claude/sniper-operator/SKILL.md)의 사본입니다. 데스크톱 앱은 실행할 때마다 기본 폴더의 사본을 덮어씁니다. 그래서 이 사본은 Sniper 업데이트를 따라가지만 직접 고친 내용은 없어집니다. `--claude-dir`로 설치한 사본은 갱신되지 않으므로 업데이트한 뒤 다시 설치하세요. `skills install`은 Sniper가 실행 중이 아니어도 동작하고, `PATH`는 바꾸지 않습니다([CLI 가이드](../guides/cli.md#getting-it-on-path)).

<a id="opencode"></a>
### OpenCode

OpenCode도 같은 스킬을 읽으므로 위의 설치로 충분합니다. [OpenCode 문서](https://opencode.ai/docs/skills/)에 따르면 `~/.claude/skills`, `~/.config/opencode/skills`, `~/.agents/skills`와 프로젝트의 `.claude/skills`, `.opencode/skills`, `.agents/skills`에서 `<name>/SKILL.md`를 찾습니다. `~/.claude`를 건드리지 않고 OpenCode에만 사본을 주려면 다음과 같이 설치합니다.

```bash
sniper-cli skills install --claude --claude-dir ~/.config/opencode/skills --yes
```

두 곳에 모두 설치하면 이름이 같은 스킬이 두 개가 되어 OpenCode가 경고할 수 있습니다.

## Claude Code가 스킬을 읽었는지 확인

```bash
ls ~/.claude/skills/sniper-operator/SKILL.md
claude -p "Answer in one line. Is a skill named sniper-operator available to you?" < /dev/null
```

설치 전에 열려 있던 Claude Code 세션은 다시 시작하세요.

## 연결할 인스턴스 지정

`--api`가 없으면 `sniper-cli`는 데이터 디렉터리의 `runtime-state.json`을 읽습니다. 데이터 디렉터리는 `$SNIPER_DATA_DIR`이고, 없으면 데스크톱 앱이 쓰는 `~/.sniper`입니다. 임시 인스턴스를 쓸 때는 시작할 때 준 데이터 디렉터리를 CLI에도 주세요.

```bash
# 소스 체크아웃에서 /tmp/sniper-test를 쓰는 인스턴스를 실행합니다
SNIPER_DATA_DIR=/tmp/sniper-test \
SNIPER_UI_ADDR=127.0.0.1:18903 \
SNIPER_PROXY_ADDR=127.0.0.1:18904 \
  cargo run --bin sniper &

# CLI가 같은 디렉터리를 쓰게 합니다
SNIPER_DATA_DIR=/tmp/sniper-test sniper-cli --output compact session list
```

그 디렉터리를 쓰는 인스턴스가 없으면 CLI는 `could not discover`를 출력하고 종료 코드 `6`으로 끝납니다. 설치한 Sniper에도 headless 서버가 있습니다. macOS에서는 `sniper-server`이고, 앱 안에 있으며 Homebrew로 설치하면 `PATH`에도 있습니다. Windows와 Linux에서는 `sniper`입니다.

`--api http://127.0.0.1:PORT`나 같은 값의 `SNIPER_API_ADDR`을 주면 인스턴스를 찾지 않고 그 주소에 바로 연결합니다. Claude Code에 포트를 한 번 알려 주면 호출할 때마다 `--api`를 붙입니다.

## 요청 예시

**"프록시에 뭐가 잡혔어?"** `capture http list`는 메타데이터만 돌려주므로 세션을 가볍게 훑어볼 때 알맞습니다.

```bash
sniper-cli --output compact capture http list --limit 2
```

**"내 대상만 Scope에 넣고 나머지는 빼 줘."**

```bash
sniper-cli scope set-scope --pattern '*.example.com' --dry-run
sniper-cli --output compact scope set-scope --pattern '*.example.com' --yes
```

Scope는 화면에 보일 것과 붙잡을 요청을 거를 뿐, 캡처를 멈추지 않습니다. 패턴은 정규화되어 `127.0.0.1:18913`은 `127.0.0.1`로 저장됩니다. 다른 호스트로 요청이 나가는 것까지 막으려면 `--block-out-of-scope true`를 추가하세요.

**"다음 요청을 붙잡아서 나가기 전에 보여 줘."**

```bash
sniper-cli --output compact capture intercept on --yes
sniper-cli --output compact capture intercept list
sniper-cli --output compact capture intercept forward --id <uuid> --yes
```

`intercept_scope_only`의 기본값은 `true`입니다. Scope 밖의 요청은 오류 없이 그대로 통과하므로 먼저 대상을 Scope에 넣으세요. 요청을 내보내면 다음에는 그 응답을 붙잡습니다. `capture response-intercept list`와 `capture response-intercept forward --id <uuid> --yes`로 내보내거나, 붙잡기를 끄세요. `capture intercept off --yes`는 UI의 스위치처럼 아직 붙잡고 있는 것을 모두 내보냅니다.

**"그 404 요청을 다시 보내서 똑같이 나오는지 알려 줘."**

```bash
sniper-cli --output compact replay open --transaction-id <uuid> --yes
sniper-cli --output compact replay send --tab-id <tab-id> --yes
```

`replay open`은 `request_text`와 별도의 `target_host`/`target_port`가 있는 탭을 돌려줍니다. 대상은 연결할 곳일 뿐이며, 요청 텍스트의 `Host:` 헤더와는 별개입니다. `replay send`는 `"notes": ["Sent from Replay."]`가 붙은 전체 트랜잭션 기록을 돌려줍니다.

`findings list`, `findings get --id <uuid>`, `findings count`, `event-log list`는 읽기만 하므로 `--yes`가 필요 없습니다. 목록은 기본으로 최신 항목 100개를 돌려주고, `--session-id`를 주면 전환하지 않고 다른 세션을 읽습니다. `findings retest`, `findings check-inputs`, `findings guess-parameters`는 요청을 보내므로 `--yes`가 필요합니다. [CLI 계약](../guides/cli.md#reads-writes-and-the-manifest)을 참고하세요.

## 승인이 필요한 작업

모든 쓰기는 `--dry-run`으로 미리 보거나 `--yes`로 실행합니다. 스킬은 Claude Code가 dry-run을 먼저 검토하게 합니다. 다음 작업은 더 주의해야 합니다.

- HTTP 기록 보존 정책(`capture http retention set`): 기본값은 꺼짐입니다. keep-newest는 전체 행 수가 목표 개수(soft total)를 넘으면 보호되지 않은 가장 오래된 행을 영구 삭제하므로, 사용자가 명확히 승인해야 합니다. 정책이 저장되었다고 정리가 끝난 것은 아니고, 응답을 받지 못했다고 바뀐 것이 없는 것도 아닙니다. 자동으로 다시 시도하지 마세요. [보존 정책 계약](../../integrations/http-history-retention.md)을 참고하세요.
- 패시브 스캐너 설정(`scanner config set-enabled`, `scanner builtin set-enabled`, `scanner custom create`, `update`, `delete`): 트래픽을 보내지 않습니다. 충돌한 쓰기는 다시 시도하지 않으므로, 설정을 다시 읽은 뒤에 시도하세요. [패시브 스캐너 CLI 계약](../../integrations/passive-scanner.md)을 참고하세요.
- Recon 탐색(`recon start`): 허가된 대상을 크롤링하거나 외부 이력 서비스를 조회합니다. `--dry-run`으로 미리 보고, 정확한 대상, 소스, 0보다 큰 한도를 합의한 다음 `--yes`로 시작하세요. 모든 Recon 호출에는 세션 UUID를 직접 지정해야 합니다. 외부 이력 조회와 새 urlscan 스캔은 외부로 정보가 나간다는 점에 각각 따로 동의해야 합니다. CLI가 시간 초과로 끝나도 작업은 취소되지 않고, 이미 접수된 원격 스캔은 Stop으로 취소할 수 없습니다. 먼저 [Recon CLI 계약](../../integrations/recon.md#cli-and-operator-skill)을 읽으세요.
- Nuclei 템플릿: `templates library download`는 GitHub에 접속하므로 먼저 물어봐야 합니다. `templates passive set-enabled`는 아무것도 보내지 않습니다. `templates scan start`는 고른 템플릿의 요청을 Scope 안의 대상에 보냅니다. `templates scan preview`를 실행하고, 물어보고, `--yes`로 시작한 다음 `templates scan get`으로 진행 상황을 봅니다. [템플릿 계약](../../integrations/nuclei-templates.md)을 참고하세요.
- 소켓 피어 기록(`capture http upstream-peer set`): 기본값은 꺼짐입니다. 기록한 값은 기능을 끈 뒤에도 세션 파일, 내보낸 파일, 전체 기록 JSON에 남습니다. 피어는 프록시, CDN, 공용 엔드포인트일 수 있으므로 오리진의 소유자를 알려 주지 않습니다. 먼저 [캡처·개인정보·복구 계약](../../integrations/observed-socket-peer.md)을 읽으세요.

## 에이전트가 보는 데이터

`capture http list`에는 헤더와 본문이 없습니다. `capture http get`, `replay open`, `replay send`는 헤더와 본문을 모두 원문 그대로 돌려줍니다. 캡처에 있는 쿠키, `Authorization` 헤더, 토큰은 모델의 컨텍스트에 들어가고, Claude Code 설정에 따라 대화 기록이나 로그에도 남습니다. `findings get`이 돌려주는 근거에도 같은 값이 있을 수 있고, Finding 메타데이터와 이벤트 로그 메시지도 민감할 수 있습니다. `recon list`에는 URL, URL의 원래 표기, 근거의 위치가 들어 있어 캡처된 본문이 없어도 경로나 쿼리 값이 드러날 수 있습니다. Sniper는 이 가운데 아무것도 가리지 않습니다. 스킬은 붙여 넣지 말고 요약하라고 에이전트에게 요청할 뿐입니다. 에이전트가 어떤 캡처를 열어도 되는지는 사용자가 정합니다.

에이전트는 `--session-id`를 주지 않으면 다른 세션의 트래픽을 보지 못하고, 데스크톱 창은 전혀 보지 못합니다. Replay 작업 공간은 볼 수 있습니다. `replay list`는 모든 탭을 요청 텍스트, 전송 이력과 함께 돌려줍니다. 가려져서 나오는 값은 설정한 OAST 토큰(`********`)뿐입니다.

## 문제가 생겼을 때

다음은 모두 `API_UNAVAILABLE`이며 종료 코드 `6`으로 끝납니다.

- `failed to probe Sniper API at ...`: `--api` 주소에서 Sniper가 실행 중이 아닙니다.
- `could not discover Sniper API address`: `--api`가 없고, 데이터 디렉터리를 쓰는 인스턴스도 없습니다.
- `Sniper API probe returned 404 Not Found`: `--api` 주소가 HTTP로 답하지만 Sniper가 아닙니다.

`sniper-cli`가 `PATH`에 없으면 명령이 `127`로 끝납니다. 스킬은 이때 UI로 돌아가지 말고 그 사실을 알리라고 에이전트에게 지시합니다. Claude Code가 `sniper-cli`를 실행하지 않고 Sniper에 관한 질문에 답하면 스킬을 읽지 못한 것입니다. 다시 설치하고 위의 `claude -p`로 확인하세요.

`session create`, `rename`, `switch`, `delete`가 HTTP 오류를 받으면 `HTTP_STATUS_ERROR`와 `outcome: "unknown"`을 돌려줍니다. 상태 코드로는 변경이 적용되었는지 알 수 없으므로 다시 쓰기 전에 `session list`를 확인하세요.

## 제한 사항

이 문서의 경로는 macOS 기준입니다. headless `sniper` 바이너리는 `sniper-desktop`과 같은 API를 제공합니다. 로컬 API는 의도적으로 루프백에만 바인딩하고 인증하지 않습니다([아키텍처](../architecture.md)). 원격 headless 리스너에는 부트스트랩 토큰이 추가되지만, 에이전트는 루프백 인스턴스에 연결하세요.
