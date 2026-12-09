# Codex에서 Sniper 쓰기

[English](../../integrations/codex.md) · **한국어** · [日本語](../../ja/integrations/codex.md) · [简体中文](../../zh-cn/integrations/codex.md) · [Español](../../es/integrations/codex.md)

Sniper에는 Codex가 데스크톱 UI 대신 JSON CLI인 `sniper-cli`로 실행 중인 인스턴스를 다루게 하는 `sniper-operator` 스킬이 들어 있다. Claude Code 설정은 [claude-code.md](claude-code.md)를 보고 둘의 [차이점](#where-codex-and-claude-code-differ)은 문서 끝에 정리했다.

## 스킬 설치

```bash
sniper-cli skills install --codex --dry-run
sniper-cli skills install --codex --yes
```

`--dry-run`은 계획만 보여 주고 `--yes`는 실제로 파일을 쓴 뒤 경로를 출력한다. `CODEX_HOME`이 비어 있지 않으면 `$CODEX_HOME/skills`, 아니면 `~/.codex/skills`에 설치된다. `--codex-dir`로 경로를 바꿀 수 있다.

설치되는 파일은 바이너리에 내장된 템플릿의 사본이다. 데스크톱 앱은 켤 때마다 기본 폴더의 사본을 덮어쓰므로 Sniper 업데이트를 따라가지만 직접 고친 내용은 사라진다. `--codex-dir` 사본은 자동 갱신되지 않으니 업데이트 뒤 다시 설치한다. `SNIPER_INSTALL_AGENT_SKILLS`가 `1`, `true`, `yes`이면 데스크톱 앱이 빠진 위치에 스킬을 자동 설치한다.

### Sniper 없이 설치: npx skills

[skills](https://github.com/vercel-labs/skills) CLI로 Sniper 없이 이 저장소의 같은 파일을 설치할 수 있다.

```bash
npx skills add sm1ee/Sniper -g
```

스킬은 `~/.codex/skills`가 아니라 Codex가 읽는 `~/.agents/skills`에 설치되므로 `sniper-cli skills status --codex`에는 나오지 않는다. 업데이트는 `npx skills update -g`로 한다. 두 방법으로 모두 설치하면 Codex에 같은 이름의 스킬이 두 개 생기니 하나만 남긴다.

## 대상 인스턴스 지정

`--api`나 `SNIPER_API_ADDR`이 없으면 `sniper-cli`는 기본 데이터 디렉터리(`~/.sniper`)에서 데스크톱 앱에 열려 있는 세션을 찾는다. 테스트 인스턴스를 가리키려면 주소를 지정한다.

```bash
export SNIPER_API_ADDR=http://127.0.0.1:23001
```

주소를 직접 주면 자동 탐색으로 넘어가지 않는다. 그 주소에 Sniper가 없으면 `API_UNAVAILABLE`과 종료 코드 `6`으로 실패한다.

종료 코드: `0` 성공, `1` CLI 오류, `2` 잘못된 입력, `5` 알 수 없는 레코드 ID 같은 API 4xx, `6` API 연결 불가 또는 5xx. 에이전트가 가장 자주 만나는 `2`는 `--dry-run`과 `--yes` 없이 쓰기 명령을 돌렸을 때 나오는 `CONFIRMATION_REQUIRED`다.

`session list` 같은 서브커맨드에서 HTTP 오류가 나면 `HTTP_STATUS_ERROR`와 `error.details.status`를 반환한다. 읽기는 5xx일 때만 `retryable`이 `true`다. `session create`, `rename`, `switch`, `delete`는 `retryable`이 항상 `false`이고 `outcome: "unknown"`을 돌려준다. 적용 여부를 알 수 없으므로 다시 쓰기 전에 `session list`로 먼저 확인한다.

## 요청 예시

플래그 이름보다 작업 내용으로 요청한다.

**"프록시에 뭐가 잡혔어?"**

```bash
sniper-cli capture http list --limit 1
```

목록에는 헤더와 본문이 없다. 한 건의 전체 내용은 `capture http get --id <uuid>`로 읽는다.

**"방금 주문 요청에 빨간 태그랑 메모 남겨 줘."**

```bash
sniper-cli capture http annotate --id <uuid> --color red --note "id looks enumerable" --dry-run
```

dry-run은 정확한 API 호출을 출력하므로 Codex가 실행 전에 계획을 보여 줄 수 있다. `--yes`를 붙이면 갱신된 요약을 돌려준다.

**"테스트 대상 도메인만 보이게 스코프 잡아 줘."**

```bash
sniper-cli --output compact scope set-scope --pattern '*.example.com' --yes
```

**"그 요청을 Replay로 열어서 다시 보내 줘."** `replay open`은 `replay send`에 넘길 탭 `id`를 돌려준다. 대상 오버라이드는 연결 주소만 바꾸고 요청 본문의 `Host:` 헤더는 건드리지 않는다. 캡처된 요청의 호스트가 IP 주소이면 대상 오버라이드가 거부된다.

Finding과 이벤트 로그는 읽기 전용이라 `findings list`, `findings get --id <uuid>`, `findings count`, `event-log list`에는 `--yes`가 필요 없다. 목록은 기본 최신 100건을 반환하고 `--session-id`로 전환 없이 다른 세션을 읽는다.

그 밖의 작업은 `sniper-cli manifest`로 전체 목록을 보고 `sniper-cli schema input <operation>`으로 JSON Schema를, `sniper-cli examples <operation>`으로 입력 예시를 확인한다. `sniper-cli call <operation> --input '<json>'`은 모든 작업을 실행해 `data` 아래에 결과를 돌려주며 기존 서브커맨드는 raw JSON을 그대로 출력한다([CLI 계약](../guides/cli.md#reads-writes-and-the-manifest)).

## 승인이 필요한 작업

모든 쓰기 명령은 `--dry-run` 미리보기나 `--yes` 확인이 필요하다. 스킬은 Codex가 dry-run을 먼저 확인하도록 안내한다. 아래 작업은 더 주의한다.

- **HTTP 기록 보존 정책** (`capture http retention set`): 기본 꺼짐. keep-newest는 상한을 넘는 오래된 비보호 행을 영구 삭제하므로 명시적으로 승인한다. 정책 저장 완료가 정리 완료를 뜻하지 않으며 응답 유실이 미반영을 뜻하지도 않으니 자동 재시도하지 않는다([보존 정책 계약](../../integrations/http-history-retention.md)).
- **패시브 스캐너 설정** (`scanner config set-enabled`, `scanner builtin set-enabled`, `scanner custom create`/`update`/`delete`): 외부 트래픽을 보내지 않는다. 충돌 시 자동 재시도하지 않고 설정을 다시 읽는다([패시브 스캐너 CLI 계약](../../integrations/passive-scanner.md)).
- **Recon 탐색** (`recon start`): 허가된 대상을 크롤링하거나 외부 이력 서비스를 조회한다. `--dry-run`으로 대상, 소스, 양수 한도를 합의한 뒤 `--yes`로 시작한다. 모든 Recon 호출에는 명시적 세션 UUID가 필요하며 외부 이력 조회와 신규 urlscan 스캔은 별도 동의가 필요하다. CLI 타임아웃이 나도 작업은 취소되지 않으며 이미 접수된 원격 스캔은 Stop으로 취소할 수 없다([Recon CLI 계약](../../integrations/recon.md#cli-and-operator-skill)).
- **Nuclei 템플릿**: `templates library download`는 GitHub에 접속하므로 먼저 확인한다. `templates passive set-enabled`는 트래픽을 보내지 않는다. `templates scan start`는 고른 템플릿의 요청을 스코프 내 대상에 전송하므로 `templates scan preview`로 확인한 뒤 `--yes`로 시작하고 `templates scan get`으로 추적한다([템플릿 계약](../../integrations/nuclei-templates.md)).
- **소켓 피어 기록** (`capture http upstream-peer set`): 기본 꺼짐. 기록된 값은 기능을 꺼도 세션 파일, 내보내기, 전체 기록 JSON에 남는다. 피어는 프록시, CDN, 공용 엔드포인트일 수 있어 오리진 소유자를 증명하지 않는다([소켓 피어 계약](../../integrations/observed-socket-peer.md)).

## Codex가 보는 데이터

캡처는 실제 트래픽이다. `capture http get`은 `Cookie`, `Authorization`과 본문 속 토큰을 보낸 그대로 돌려준다. `findings get` 근거, Finding 메타데이터, 이벤트 로그 메시지에도 같은 민감 값이 들어 있을 수 있고 `recon list`는 본문 없이도 경로·쿼리 값을 드러내는 URL을 포함한다. 아무것도 자동 마스킹되지 않는다. Codex가 읽은 내용은 모델 제공자로 전송되고 대화 기록이나 로컬 세션 파일에 남을 수 있다. 스킬이 민감 응답을 붙여 넣지 말고 요약하라고 안내하더라도 읽기 자체는 일어난다.

에이전트 작업에는 전용 세션을 쓰고 실제 사용자 트래픽은 섞지 않는다.

## 문제가 생겼을 때

| 증상 | 원인과 해결 |
| --- | --- |
| 요청은 성공했는데 아무것도 안 잡힌다 | `curl -x`는 `no_proxy`를 따르는데 보통 `127.0.0.1`이 들어 있어 로컬 업스트림 요청이 프록시를 건너뛴다. `no_proxy`와 `http_proxy`를 확인한다. |
| `sniper-cli: command not found` | 바이너리는 앱 번들 안에 들어 있으며 Sniper가 요청 없이 셸 프로필을 고치지 않는다. [CLI 가이드](../guides/cli.md#getting-it-on-path)를 본다. |
| Codex가 스킬을 쓰지 않는다 | `~/.codex/skills/sniper-operator/SKILL.md` 존재 여부와 `CODEX_HOME`이 다른 곳을 가리키지 않는지 확인한다. |

<a id="where-codex-and-claude-code-differ"></a>
## Codex와 Claude Code의 차이

두 스킬 템플릿은 설치 예시의 `--codex`와 `--claude`만 다르다. Codex는 `~/.codex/skills`(또는 `$CODEX_HOME/skills`)에, Claude Code는 `~/.claude/skills`(또는 `$CLAUDE_HOME/skills`)에 설치하며 `--codex-dir`, `--claude-dir`로 바꿀 수 있다. `--all`은 둘 다 설치하되 같은 폴더에 넣지 않는다. CLI, dry-run 규칙, envelope 형식, 종료 코드는 완전히 같다.

## 제한 사항

- `skills install`, `manifest`, `schema`, `examples`를 제외한 대부분 명령은 실행 중인 `sniper-desktop`이나 headless `sniper`가 필요하다.
- Sniper는 데이터 디렉터리에 락을 거므로 같은 `SNIPER_DATA_DIR`로 두 번째 인스턴스를 띄울 수 없다. 에이전트용 인스턴스에는 별도 데이터 디렉터리를 준다.
- 이 문서의 경로는 macOS 기준이다. Windows도 같은 실행 파일 세 개를 제공하며 자세한 내용은 [packaging/windows/README.md](../../../packaging/windows/README.md)에 있다.
- 로컬 API는 같은 머신의 클라이언트를 인증하지 않으므로 기본으로 루프백에 바인딩된다. 비-루프백 `SNIPER_UI_ADDR`은 외부 호스트를 인증한다([아키텍처](../architecture.md)). 에이전트는 루프백 인스턴스에 붙인다.
