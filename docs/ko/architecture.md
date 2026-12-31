# Sniper 아키텍처

[English](../architecture.md) · **한국어** · [日本語](../ja/architecture.md) · [简体中文](../zh-cn/architecture.md) · [Español](../es/architecture.md)

## 설계

Sniper는 트래픽을 직접 캡처하는 로컬 프록시입니다.

- 트래픽은 전용 프록시 리스너로 들어옵니다.
- 캡처한 트랜잭션은 정규화해서 인메모리 저장소 하나에 모읍니다.
- 별도의 UI/API 리스너가 기록과 상세 패널을 보여 줍니다.
- 로컬 인증 기관(CA)의 인증서는 전용 호스트 `sniper`에서 받아 신뢰하도록 설정합니다.
- 세션 레지스트리가 작업 공간마다 트래픽, 규칙, 런타임 설정을 분리합니다.
- 새 기능은 소켓 로직이 아니라 공유 트랜잭션 모델의 정해진 단계(수신, 정규화, 인터셉트, 전달, 후처리, 저장/발행)에 붙입니다.

Rust를 쓰면 프록시 I/O에 메모리를 적게 쓰고 동시성을 확보하며, 바이너리 하나로 배포할 수 있습니다. 캡처, 저장, UI/API 사이의 타입 경계도 분명합니다. 트래픽이 크게 늘어도 코어를 다시 쓰지 않고 확장할 수 있습니다.

| 계층 | 기술 |
|---|---|
| 코어 | Rust: 프록시, MITM, TLS, 세션 관리 |
| HTTP | `hyper` + `tokio` 비동기 런타임 |
| TLS | `rustls` + `rcgen`(인증서 즉석 발급) |
| UI 서버 | 내장 SPA를 제공하는 `axum` |
| 프론트엔드 | 프레임워크와 빌드 단계가 없는 바닐라 JS와 CSS |
| 데스크톱 셸 | 네이티브 WebView(`wry`) |

## 시스템 구성

```mermaid
flowchart LR
    Client["Browser / CLI / Mobile App"] --> Proxy["Proxy Listener (:8080)"]
    Proxy --> Capture["Transaction Normalizer"]
    Capture --> Store["Active Session Stores"]
    SessionRegistry["Session Registry + Disk Snapshots"] --> Store
    Store --> API["UI/API Listener (:23001)"]
    API --> UI["Desktop UI + Session Workspace"]
    Proxy -. bootstrap .-> SpecialHost["sniper / certificate portal"]
    SpecialHost --> CA["Persistent Root CA"]
```

데스크톱 모드에서는 같은 코어가 네이티브 창 뒤에서 프로세스 하나로 실행됩니다. 내장 WebView는 자동으로 고른 포트의 로컬 UI/API 리스너와 통신하고, 이 리스너는 프록시와 인메모리 링 버퍼, 이벤트 버스를 공유합니다. macOS에서는 WebKit, Windows에서는 WebView2를 씁니다. WebView2 프로필은 데이터 디렉터리 아래에 있으므로 앱을 읽기 전용 폴더에 설치해도 동작합니다.

## 모듈 구성

- `src/proxy.rs`: HTTP 프록시 트래픽을 받고, 평문 HTTP를 업스트림으로 전달하고, HTTPS MITM을 위해 `CONNECT`를 종단합니다. `CONNECT sniper:443`은 로컬에서 종단해 인증서 포털을 보여 줍니다.
- `src/certificate.rs`, `src/special_host.rs`: 영구 루트 CA와, 이를 PEM과 DER로 내려주는 `http://sniper` / `https://sniper` 포털입니다.
- `src/store.rs`: 크기가 제한된 트랜잭션 링 버퍼입니다. UI에 실시간 이벤트를 보냅니다.
- `src/session.rs`: 세션 메타데이터와 활성 작업 공간입니다. 세션마다 설정, 기록, WebSocket, 규칙, Fuzzer 기록을 `data_dir/sessions/<session-id>` 아래에 저장합니다.
- `src/session_ports.rs`: 어느 세션이 활성이든 세션 하나에 기록하는 루프백 프록시 포트입니다. 이 포트로 여러 세션이 동시에 캡처합니다. 열린 포트는 그 세션의 유일한 쓰기 컨텍스트를 쥐고 있고, 포트로 온 요청은 이 컨텍스트를 바로 씁니다. 번호는 18081부터 한 번씩만 배정하며, 세션을 삭제할 때까지 `session-ports.json`에 보관합니다. Sniper 자신의 리스너 목록도 이 모듈에만 있습니다. Sniper로 되돌아오는 연결을 막는 검사는 모두 이 목록을 읽습니다. 설계는 [세션 포트 설계 문서](../superpowers/specs/2026-11-19-session-proxy-ports-design.md)에 있습니다.
- `src/model.rs`: 프록시, API, 다른 도구가 함께 쓰는 트랜잭션 스키마입니다.
- `src/unread.rs`: 세션이 HTTPS로 읽어야 했지만 읽지 못한 호스트와 그 이유입니다. 행이 들어올 때마다 저장소가 갱신합니다.
- `src/graphql.rs`: GraphQL 요청에 든 오퍼레이션의 이름과 종류입니다. 저장소가 요청을 기록할 때 한 번 읽어 두고, HTTP, Map, Check access, Not called가 그 결과를 씁니다.
- `src/scanner.rs`: 패시브 취약점 스캐너입니다.
- `src/intercept.rs`, `src/match_replace.rs`: 요청 인터셉트 대기열과 Replace 규칙입니다.
- `src/fuzzer.rs`, `src/websocket.rs`: payload 퍼저 엔진과 WebSocket 캡처입니다. `src/fuzzer/odd.rs`는 다른 것과 다르게 답한 결과를 찾습니다.
- `src/import.rs`, `src/import/`: 사용자가 세션으로 가져오는 파일입니다. HAR 파일이나 Burp의 Save items에 든 요청은 캡처한 요청처럼 저장소에 넣고, API 정의나 GraphQL 스키마의 엔드포인트는 아무도 호출하지 않은 엔드포인트 목록에 넣습니다.
- `src/access.rs`, `src/access/`, `web/access.js`: Check access입니다. `plan.rs`가 엔드포인트마다 요청 하나를 고르고, `access.rs`가 계정마다 보내고, `verdict.rs`가 `response_changes.rs`로 응답을 판정합니다. `cache.rs`는 캐시가 저장할 만한 임의 주소에 소유자로 요청한 다음, 같은 주소와 소유자가 요청한 적 없는 주소에 로그아웃 상태로 요청합니다.
- `src/access/change.rs`, `web/check-change.js`: Replay의 Check change입니다. 소유자로 두 번 조회하고, 다른 계정으로 한 번 쓰고, 다시 조회합니다. 쓰기가 반영되었는지는 쓰기의 응답이 아니라 소유자가 받는 데이터로 판단합니다. `src/access/change/also.rs`는 역할처럼 조회에는 나오고 쓰기에는 없는 필드를 더해 보내며, 이때는 그 필드만 판정합니다. `src/access/change/forged.rs`는 다른 사이트의 페이지가 브라우저로 보내게 할 수 있는 형태로 쓰기를 보냅니다. 이때는 판정하지 않고, 쓰기가 받은 응답과 바뀐 것, 그런 페이지가 알아야 하는 것을 알려 줍니다.
- `src/access/around.rs`, `web/around.js`: Try ways around입니다. 거부된 GET의 경로를 다르게 써서 보내고, 존재하지 않는 경로도 같은 방법으로 보냅니다. 두 응답이 다를 때만 우회한 것으로 봅니다.
- `src/access/other_site.rs`, `web/other-site.js`: Try as another site입니다. 로그인된 요청을 다른 사이트의 페이지가 보내는 것처럼 보냅니다. 응답이 허용하는 오리진, 쿠키의 `Set-Cookie`, 로그아웃 상태의 응답을 함께 보고 그런 페이지가 데이터를 받는지 판단합니다. 쓰기 요청은 `src/access/other_site/writes.rs`가 먼저 OPTIONS로 물어보고, 많아도 한 번만 보냅니다.
- `src/access/token.rs`, `web/check-token.js`: Check token입니다. JWT로 로그인하는 GET을 아무도 서명하지 않은 토큰으로 보냅니다. 서버가 그런 토큰을 받아들여도, 토큰 없이는 그 응답을 받을 수 없고 깨진 토큰이나 토큰 없는 요청이 거부될 때만 인정합니다.
- `src/access/inputs.rs`, `web/inputs.js`: Check inputs입니다. 요청의 값마다 기호 하나를 붙여 보내고, 같은 기호 두 개를 붙여 보냅니다. 기호를 텍스트 이상으로 읽는 서버만 두 요청에 다르게 답합니다. 요청에 든 비밀번호나 코드는 사용자가 동의한 뒤에 캡처한 그대로 나가며, 그대로 보낸 요청이 캡처한 응답과 다른 응답을 받으면 점검을 끝냅니다. 값을 경로로 읽는 곳에는 `/etc/passwd`를 요청하고, 응답에 그 파일이 있으면 증거로 봅니다. 데이터를 바꿀 수 있는 요청에서는 무엇으로도 바꿀 수 없는 `/proc/version`을 씁니다. 로그인에서는 `{"$eq":"bob"}` 같은 연산자와 어떤 데이터베이스도 모르는 연산자를 함께 보내 비교합니다. 응답이 값에 적힌 곳으로 이동시키면 브라우저가 다른 호스트로 가는 것이 증거이고, 값이 헤더에 있으면 줄바꿈으로 새 헤더가 생기는 것이 증거입니다. OAST가 켜져 있으면 주소가 될 수 있는 값에는 OAST 서버의 주소도 넣어 보내며, 콜백이 오면 서버가 그 주소를 호출한 것입니다. XML 본문은 DOCTYPE을 넣어서도 보내며, 그 안의 엔티티는 시스템의 파일이나 주소를 가리킵니다. 응답에 그 파일이 있거나, 아무 데서도 쓰지 않는 엔티티의 주소에는 오지 않는 콜백이 오면 증거로 봅니다.
- `src/access/params.rs`: Guess parameters입니다. Check inputs와 같은 대화 상자를 씁니다. 한 요청에 이름을 여러 개 넣어 보내고, 응답이 달라진 묶음은 이름이 하나 남을 때까지 절반으로 나눕니다. 지어낸 이름을 함께 보내, 아무 이름이나 같은 결과를 내는 것은 아닌지 확인합니다.
- `src/at_once.rs`, `web/at-once.js`: Replay의 Send at once입니다. 요청은 Replay와 같은 방법으로 나갑니다. 소스 트리에 함께 둔 reqwest의 훅이 다른 요청이 모두 도착할 때까지 끝부분을 붙잡아 둡니다. `src/access/change/at_once.rs`는 요청을 보내기 전과 후에 페이지를 조회하고, 무엇이 바뀌었는지 알려 줍니다.
- `src/report.rs`: Finding을 Markdown으로 만듭니다. Findings의 메뉴, `sniper-cli`, 에이전트가 씁니다.
- `src/response_changes.rs`, `web/replay-changes.js`: 두 응답의 차이를 구합니다. Replay의 Changes 버튼, `sniper-cli`, 에이전트가 같은 함수를 쓰고, 창은 화면의 텍스트에서 바뀐 위치를 찾기만 합니다.
- `src/tcp_capture.rs`, `web/tcp-capture.js`: TCP·UDP 릴레이입니다. 세션의 리스너마다 대상 하나로 중계합니다. 루프백에서 접속을 받으며, 허용한 기기가 있으면 모든 인터페이스에서 받습니다. Sniper의 CA로 TLS를 복호화할 수 있습니다. 프록시는 HTTP가 아닌 CONNECT 터널을 여기로 넘기고, TLS이면 복호화해서 넘깁니다. 패스스루 터널도 넘깁니다(`src/proxy.rs`의 `serve_connect_tunnel`). 방향마다 읽은 데이터를 크기가 제한된 미리보기와 함께 기록하고, Intercept를 위해 읽은 구간을 붙잡고, 대화를 다시 보냅니다. 연결마다 기록 하나를 세션의 `tcp-history/`에 둡니다.
- `src/agent.rs`, `src/agent/`, `web/agent.js`: 세션 옆의 에이전트입니다. 설치된 Claude Code, Codex, OMP, OpenCode를 자체 도구를 끈 채로 실행합니다. 에이전트는 그 실행에만 쓰는 토큰으로 `sniper-cli mcp`를 거쳐 Sniper에 접근합니다. 무엇을 보내도 되는지는 서버가 세션 설정, Scope, 사용자의 답으로 정하고, 보내기 직전에 다시 확인합니다. [Agent panel](../integrations/agent-panel.md)을 참고하세요.
- `src/service_map*.rs`, `web/service-map.js`: Service Map입니다. 보관된 기록을 필요할 때 제한된 범위에서 계산해 보여 줍니다. 네트워크 탐색을 시작하지 않고, 디스크에 인덱스를 두지 않습니다. [Service Map](../integrations/service-map.md)을 참고하세요.
- `src/api.rs`: 기록과 상세 API, 내장 UI, 루트 CA 다운로드, 루프백이 아닌 UI 리스너의 인증을 맡습니다.
- `src/bin/sniper-desktop.rs`: 프록시와 UI 리스너를 한 프로세스에서 실행하고 네이티브 창에 UI를 엽니다.
- `src/bin/sniper-cli.rs`: JSON 중심 CLI입니다.
- `src/platform.rs`: 데스크톱 앱, 서버, CLI가 함께 쓰는 데이터 디렉터리와 Windows의 파일 잠금, 프로세스 식별, 저장 작업을 맡습니다.
- `web/`: 프론트엔드 SPA입니다. 창은 세션 하나를 보여 주며, 프록시 리스너가 기록하는 세션과 다를 수 있습니다. 읽기와 쓰기는 세션 ID로 합니다. 세션을 클릭하면 창에 보이는 것만 바뀝니다.
- `packaging/macos/`, `packaging/skills/`: `.app`과 `.dmg` 패키징 스크립트, Claude와 Codex의 스킬 템플릿입니다.

## UI 접근 제어

같은 머신의 UI 클라이언트는 신뢰하므로 데스크톱 셸과 `sniper-cli`에는 자격 증명이 필요 없습니다. 루프백이 아닌 UI 리스너는 다른 호스트의 클라이언트를 인증한 뒤에 애셋과 API를 제공합니다. 부트스트랩 토큰은 메모리에서 만들어 시작할 때 한 번 출력하고, 처음 쓰면 없어집니다. 토큰은 서버 프로세스가 끝나면 만료되는 HttpOnly, SameSite 세션 쿠키로 바뀝니다.

## 영속성

파일은 내용을 디스크에 동기화한 뒤에 교체합니다. Unix에서는 상위 디렉터리도 동기화합니다. Windows에는 같은 기능이 없어 write-through 방식으로 이름을 바꿉니다. Windows에서는 열린 저널이 있으면 세션을 삭제할 때 디렉터리 이름을 바꿀 수 없습니다. 그래서 저널 워커는 명령에 응답하기 전에 핸들을 닫습니다. 추가 전용 핸들로는 파일을 자를 수 없으므로 로테이션에는 별도의 쓰기 핸들을 씁니다. 스냅샷을 다시 쓸 때는 원본 리더를 닫고 파일을 교체합니다.

### 작업 공간과 환경 설정 복구

세션을 불러올 때 작업 공간의 사본을 리비전이 높은 것부터 확인하고, 처음 나온 유효한 사본을 씁니다. 리비전이 같으면 `workspace.json`, `state.json`, `snapshot.json` 순서입니다. `state.json`에는 `workspace.json`이 없거나 오래되었을 때만 사본이 있습니다. `snapshot.json`보다 오래된 `state.json`은 이전 빌드와의 호환을 위해 계속 제외합니다. 더 새로운 유효한 작업 공간에 탭이 없으면 탭은 닫힌 채로 둡니다.

쓰기 가능하게 불러올 때는 손상된 `workspace.json`을 `.workspace.corrupt-<UUID>.json`으로 보존한 뒤 다른 사본을 씁니다. 읽기 전용으로 불러올 때는 파일을 그대로 둡니다. 세션 JSON 파일을 읽다가 I/O 오류가 나거나 백업에 실패하면 불러오기를 멈춥니다. 이후의 저장이 하나뿐인 사본을 덮어쓰지 않게 하려는 것입니다.

`ui-settings.json`은 창의 연결이 끊겨도 파일 교체, 메모리 반영, 디렉터리 동기화까지 저장을 시작한 쪽이 끝냅니다. 디렉터리 동기화에 실패하면 호출한 쪽에 알립니다. 그 뒤의 변경은 이미 디스크에 보이는 리비전을 기준으로 합니다.

### 중단된 세션 삭제

세션을 삭제하면 저장 폴더를 격리 폴더 `.deleted-<session UUID>-<UUID>`로 옮긴 다음, 레지스트리에 삭제 표시를 기록합니다. 두 단계 사이에 Sniper가 끝나거나 레지스트리 쓰기와 되돌리기가 모두 실패하면 레지스트리에는 세션이 남아 있습니다. 이 삭제는 확정되지 않았으므로 다음에 시작할 때 폴더를 제자리에 돌려놓습니다. 그사이 세션에 새 폴더가 생겼으면 그 폴더를 그대로 쓰고, 옮겨 둔 폴더는 복구된 세션으로 돌아옵니다. 확정된 삭제의 격리 폴더는 지웁니다.

레지스트리가 없거나, 손상되었거나, 불완전하면 삭제가 확정되었는지 알 수 없습니다. 이때 Sniper는 시작을 거부하고 아무것도 바꾸지 않습니다. 복구하려면 먼저 Sniper를 멈추고 세션 디렉터리 전체를 백업하세요. 그다음 세션을 살리려면 격리 폴더의 이름을 `<session UUID>`로 되돌리고, 필요 없으면 다른 곳으로 옮깁니다.

세션 하나가 열리지 않아도 다른 세션은 열립니다. 그 세션이 활성 세션이었으면 Sniper는 그 전에 마지막으로 연 세션으로 시작합니다. 창을 열면 이 사실이 나오고, Logger에는 열리지 않은 세션의 이름이 남습니다. 그사이 다른 세션을 활성화하지 않았으면 다음에 시작할 때 그 세션을 먼저 다시 엽니다.

## HTTP 기록 검색

데스크톱 기록은 페이지를 읽을 때 `search_headers=true`를 붙입니다. 그래서 빠른 검색과 고급 검색이 요청·응답 헤더의 이름과 값 전체에서도 찾습니다. 메타데이터와 헤더에 걸친 문자열은 일치로 보지 않습니다. 대소문자 구분 검색을 켜지 않으면 헤더의 일반 검색은 ASCII 대소문자를 무시합니다. 저장소는 기록마다 원래 헤더 문자열과 ASCII 소문자로 바꾼 문자열을 캐시하며, 본문은 읽지 않습니다. 메모리와 전송량은 헤더 크기에 비례해 늘어납니다. UI의 페이지와 실시간 요약에 이 텍스트가 들어 있습니다. UI가 행을 직접 거르므로, 인증된 UI 이벤트 스트림에도 전체 헤더가 있습니다. 이 텍스트는 디스크나 이벤트 로그에 쓰지 않으며, 기본 목록 응답에는 메타데이터만 있습니다.

## 부트스트랩과 인증서 신뢰

```mermaid
flowchart LR
    User["User in browser/device"] --> Proxy["Sniper proxy"]
    Proxy --> Special["http://sniper or https://sniper"]
    Special --> Download["PEM / DER root CA download"]
    Download --> Trust["Trust certificate in OS/browser"]
    Trust --> MITM["HTTPS MITM for target hosts"]
```

Sniper는 로컬 루트 CA를 하나 만들어 다시 시작해도 계속 씁니다. GUI와 `sniper` 호스트에서 내려받을 수 있고, 모든 호스트의 HTTPS MITM에 바로 쓰입니다.

## 알려진 트레이드오프

- 요청 본문은 전부 모은 뒤에 전달합니다. gRPC 호출의 본문은 Intercept나 Replace 규칙이 필요로 할 때만 모읍니다.
- HTTPS MITM은 클라이언트와 HTTP/1.1로 통신합니다. gRPC 클라이언트처럼 HTTP/2만 제시하는 클라이언트는 예외입니다.
- HTTP/2 클라이언트 하나의 호출은 서버로 가는 연결 하나를 함께 씁니다. 서버의 한도를 넘은 호출은 거기서 기다리며, 응답을 받거나 클라이언트가 포기할 때까지 행이 없습니다.
