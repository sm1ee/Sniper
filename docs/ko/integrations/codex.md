# Codex에서 Sniper 쓰기

[English](../../integrations/codex.md) · **한국어** · [日本語](../../ja/integrations/codex.md) · [简体中文](../../zh-cn/integrations/codex.md) · [Español](../../es/integrations/codex.md)

Sniper에는 Codex용 스킬 `sniper-operator`가 들어 있습니다. 이 스킬은 Codex가 데스크톱 UI 대신 JSON CLI인 `sniper-cli`로 실행 중인 Sniper를 조작하게 합니다. Claude Code는 [claude-code.md](claude-code.md)를 참고하세요. 둘의 [차이](#where-codex-and-claude-code-differ)는 문서 끝에 있습니다.

## 스킬 설치

```bash
sniper-cli skills install --codex --dry-run
sniper-cli skills install --codex --yes
```

dry-run은 계획만 보여 주고, `--yes`는 스킬을 쓰고 경로를 출력합니다. `CODEX_HOME`이 설정되어 있고 비어 있지 않으면 `$CODEX_HOME/skills`에, 아니면 `~/.codex/skills`에 설치됩니다. `--codex-dir`은 둘보다 우선합니다.

설치되는 파일은 바이너리에 내장된 템플릿의 사본입니다. 데스크톱 앱은 실행할 때마다 기본 폴더의 사본을 덮어씁니다. 그래서 이 사본은 Sniper 업데이트를 따라가지만 직접 고친 내용은 없어집니다. `--codex-dir`로 설치한 사본은 갱신되지 않으므로 업데이트한 뒤 다시 설치하세요. `SNIPER_INSTALL_AGENT_SKILLS`가 `1`, `true`, `yes` 중 하나이면 데스크톱 앱이 스킬이 없는 곳에도 설치합니다.

## 연결할 인스턴스 지정

`--api`나 `SNIPER_API_ADDR`이 없으면 `sniper-cli`는 데이터 디렉터리에서 인스턴스를 찾습니다. 기본값은 `~/.sniper`이고, 이때는 데스크톱 앱에 열린 세션에 연결합니다. 테스트 인스턴스를 조작하려면 주소를 지정하세요.

```bash
export SNIPER_API_ADDR=http://127.0.0.1:23001
```

이때 CLI는 다른 인스턴스를 찾지 않습니다. 그 주소에 Sniper가 없으면 명령은 `API_UNAVAILABLE`과 종료 코드 `6`으로 실패합니다.

종료 코드는 `0` 성공, `1` HTTP 기록에 없는 번호 같은 CLI 오류, `2` 잘못된 입력, `5` 없는 UUID 같은 API의 4xx, `6` API에 연결할 수 없거나 API가 5xx로 답한 경우입니다. 에이전트가 가장 자주 받는 `2`는 `--dry-run`과 `--yes` 없이 쓰기를 실행했을 때의 `CONFIRMATION_REQUIRED`입니다.

`session list` 같은 서브커맨드가 HTTP 오류를 받으면 `HTTP_STATUS_ERROR`를 돌려주고, 상태 코드는 `error.details.status`에 있습니다. Sniper가 읽기를 거부하면 `error.message` 끝에 이유가 나옵니다. 읽기는 5xx일 때만 `retryable`입니다. `session create`, `rename`, `switch`, `delete`도 이유를 알려 주지만 `retryable`이 되는 일은 없고 `outcome: "unknown"`을 돌려줍니다. 상태 코드로는 변경이 적용되었는지 알 수 없으므로 다시 쓰기 전에 `session list`를 확인하세요.

## 요청 예시

플래그가 아니라 하려는 일로 요청하세요.

**"프록시에 뭐가 잡혔어?"**

```bash
sniper-cli capture http list --limit 1
```

목록에는 헤더와 본문이 없습니다. `capture http get --id <uuid>`가 기록 하나의 헤더와 본문을 돌려줍니다.

**"그 주문 요청에 표시해 줘."**

```bash
sniper-cli capture http annotate --id <uuid> --color red --note "id looks enumerable" --dry-run
```

dry-run은 실행할 API 호출을 정확히 보여 주므로, Codex가 무엇을 할지 먼저 알려 줄 수 있습니다. `--yes`를 주면 갱신된 기록 요약을 돌려줍니다.

**"테스트 대상만 보게 해 줘."**

```bash
sniper-cli --output compact scope set-scope --pattern '*.example.com' --yes
```

**"그 요청을 Replay에서 열고 다시 보내 줘."** `replay open`은 `replay send`에 쓸 탭 `id`를 돌려줍니다. 대상을 오버라이드하면 연결할 곳만 바뀌고, 요청 텍스트의 `Host:` 헤더는 바뀌지 않습니다.

`findings list`, `findings get --id <uuid>`, `findings count`, `event-log list`는 읽기만 하므로 `--yes`가 필요 없습니다. 목록은 기본으로 최신 항목 100개를 돌려주고, `--session-id`를 주면 전환하지 않고 다른 세션을 읽습니다. `findings retest`, `findings check-inputs`, `findings guess-parameters`는 요청을 보내므로 `--yes`가 필요합니다.

그 밖의 작업은 `sniper-cli manifest`에 모두 나옵니다. `sniper-cli schema input <operation>`은 작업의 JSON Schema를, `sniper-cli examples <operation>`은 입력 예시를 보여 줍니다. `sniper-cli call <operation> --input '<json>'`은 어떤 작업이든 실행하고 결과를 `data`에 담습니다. 이전부터 있던 서브커맨드는 JSON을 그대로 돌려줍니다. [CLI 계약](../guides/cli.md#reads-writes-and-the-manifest)을 참고하세요.

## 승인이 필요한 작업

모든 쓰기는 `--dry-run`으로 미리 보거나 `--yes`로 실행합니다. 스킬은 Codex가 dry-run을 먼저 검토하게 합니다. 다음 작업은 더 주의해야 합니다.

- HTTP 기록 보존 정책(`capture http retention set`): 기본값은 꺼짐입니다. keep-newest는 전체 행 수가 목표 개수(soft total)를 넘으면 보호되지 않은 가장 오래된 행을 영구 삭제하므로, 사용자가 명확히 승인해야 합니다. 정책이 저장되었다고 정리가 끝난 것은 아니고, 응답을 받지 못했다고 바뀐 것이 없는 것도 아닙니다. 자동으로 다시 시도하지 마세요. [보존 정책 계약](../../integrations/http-history-retention.md)을 참고하세요.
- 패시브 스캐너 설정(`scanner config set-enabled`, `scanner builtin set-enabled`, `scanner custom create`, `update`, `delete`): 트래픽을 보내지 않습니다. 충돌한 쓰기는 다시 시도하지 않으므로, 설정을 다시 읽은 뒤에 시도하세요. [패시브 스캐너 CLI 계약](../../integrations/passive-scanner.md)을 참고하세요.
- Recon 탐색(`recon start`): 허가된 대상을 크롤링하거나 외부 이력 서비스를 조회합니다. `--dry-run`으로 미리 보고, 정확한 대상, 소스, 0보다 큰 한도를 합의한 다음 `--yes`로 시작하세요. 모든 Recon 호출에는 세션 UUID를 직접 지정해야 합니다. 외부 이력 조회와 새 urlscan 스캔은 외부로 정보가 나간다는 점에 각각 따로 동의해야 합니다. CLI가 시간 초과로 끝나도 작업은 취소되지 않고, 이미 접수된 원격 스캔은 Stop으로 취소할 수 없습니다. 먼저 [Recon CLI 계약](../../integrations/recon.md#cli-and-operator-skill)을 읽으세요.
- Nuclei 템플릿: `templates library download`는 GitHub에 접속하므로 먼저 물어봐야 합니다. `templates passive set-enabled`는 아무것도 보내지 않습니다. `templates scan start`는 고른 템플릿의 요청을 Scope 안의 대상에 보냅니다. `templates scan preview`를 실행하고, 물어보고, `--yes`로 시작한 다음 `templates scan get`으로 진행 상황을 봅니다. [템플릿 계약](../../integrations/nuclei-templates.md)을 참고하세요.
- 소켓 피어 기록(`capture http upstream-peer set`): 기본값은 꺼짐입니다. 기록한 값은 기능을 끈 뒤에도 세션 파일, 내보낸 파일, 전체 기록 JSON에 남습니다. 피어는 프록시, CDN, 공용 엔드포인트일 수 있으므로 오리진의 소유자를 알려 주지 않습니다. 먼저 [캡처·개인정보·복구 계약](../../integrations/observed-socket-peer.md)을 읽으세요.

## Codex가 보는 데이터

캡처는 실제 트래픽입니다. `capture http get`은 `Cookie`, `Authorization`, 본문의 토큰을 포함해 전송된 그대로 돌려줍니다. `findings get`이 돌려주는 근거에도 같은 값이 있을 수 있고, Finding 메타데이터와 이벤트 로그 메시지도 민감할 수 있습니다. `recon list`에는 URL, URL의 원래 표기, 근거의 위치가 들어 있어 캡처된 본문이 없어도 경로나 쿼리 값이 드러날 수 있습니다. 이 가운데 아무것도 가리지 않습니다. Codex가 읽은 내용은 모델 제공자에게 가고, 대화 기록이나 디스크의 세션 파일에 남을 수 있습니다. 스킬은 민감한 응답을 붙여 넣지 말고 요약하라고 Codex에 지시하지만, Codex가 그 내용을 읽는 것은 같습니다.

에이전트 작업에는 전용 세션을 쓰고, 실제 사용자의 트래픽은 넣지 마세요.

## 문제가 생겼을 때

| 증상 | 원인과 해결 |
| --- | --- |
| 요청은 성공하는데 아무것도 캡처되지 않습니다 | `curl -x`는 `no_proxy`를 따릅니다. 여기에 보통 `127.0.0.1`이 들어 있어 로컬 업스트림으로 가는 요청이 프록시를 거치지 않습니다. `no_proxy`와 `http_proxy`를 확인하세요. |
| `sniper-cli: command not found` | 바이너리는 앱 번들 안에 있고, Sniper는 요청받지 않으면 셸 프로필을 고치지 않습니다. [CLI 가이드](../guides/cli.md#getting-it-on-path)를 참고하세요. |
| Codex가 스킬을 쓰지 않습니다 | `~/.codex/skills/sniper-operator/SKILL.md`가 있는지, `CODEX_HOME`이 다른 곳을 가리키지 않는지 확인하세요. |

<a id="where-codex-and-claude-code-differ"></a>
## Codex와 Claude Code의 차이

두 스킬 템플릿은 설치 예시만 다릅니다. 하나는 `--codex`, 다른 하나는 `--claude`를 씁니다. Codex는 `~/.codex/skills`(또는 `$CODEX_HOME/skills`)에, Claude Code는 `~/.claude/skills`(또는 `$CLAUDE_HOME/skills`)에 설치하며, `--codex-dir`과 `--claude-dir`로 바꿀 수 있습니다. `--all`은 둘 다 설치하지만 같은 디렉터리에는 설치하지 않습니다. CLI, dry-run 규칙, envelope, 종료 코드는 두 에이전트에서 같습니다.

## 제한 사항

- 명령은 대부분 실행 중인 `sniper-desktop`이나 headless `sniper`(macOS에서는 `sniper-server`)가 필요합니다. `skills install`, `manifest`, `schema`, `examples`는 필요 없습니다.
- Sniper는 데이터 디렉터리를 잠그므로 같은 `SNIPER_DATA_DIR`로는 두 번째 인스턴스가 시작되지 않습니다. 에이전트가 조작할 인스턴스에는 데이터 디렉터리를 따로 주세요.
- 이 문서의 경로는 macOS 기준입니다. Windows에도 같은 실행 파일 세 개가 들어 있습니다. [packaging/windows/README.md](../../../packaging/windows/README.md)를 참고하세요.
- 로컬 API는 같은 머신의 클라이언트를 인증하지 않으므로 UI는 기본으로 루프백에서만 접속을 받습니다. `SNIPER_UI_ADDR`을 루프백이 아닌 주소로 지정하면 다른 호스트를 인증합니다([아키텍처](../architecture.md)). 에이전트는 루프백 인스턴스에 연결하세요.
