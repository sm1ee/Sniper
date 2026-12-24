# Sniper 아키텍처

[English](../architecture.md) · **한국어** · [日本語](../ja/architecture.md) · [简体中文](../zh-cn/architecture.md) · [Español](../es/architecture.md)

## 설계

Sniper는 직접 캡처를 중심으로 만든 로컬 트래픽 프록시다.

- 트래픽은 전용 프록시 리스너로 들어온다.
- 캡처된 트랜잭션은 하나의 인메모리 저장소에 정규화되어 쌓인다.
- 별도 UI/API 리스너가 기록과 상세 패널을 제공한다.
- 로컬 인증 기관(CA)이 전용 `sniper` 호스트로 신뢰 설정을 돕는다.
- 세션 레지스트리가 작업 공간마다 트래픽, 규칙, 런타임 설정을 격리한다.
- 새 기능은 소켓 로직에 끼워 넣지 않고 공유 트랜잭션 모델의 명시적 단계(수신, 정규화, 인터셉트, 포워딩, 후처리, 영속화/발행)에 붙인다.

Rust를 쓴 이유는 프록시 I/O의 낮은 메모리 오버헤드와 동시성, 단일 바이너리 배포, 캡처·저장·UI/API 사이의 엄격한 타입 경계 때문이다. 트래픽이 커져도 코어를 갈아엎지 않고 확장할 수 있다.

| 계층 | 기술 |
|---|---|
| 코어 | Rust: 프록시, MITM, TLS, 세션 관리 |
| HTTP | `hyper` + `tokio` 비동기 런타임 |
| TLS | `rustls` + `rcgen` (호스트별 인증서 즉석 발급) |
| UI 서버 | 내장 SPA를 서빙하는 `axum` |
| 프론트엔드 | 프레임워크·빌드 단계 없는 바닐라 JS와 CSS |
| 데스크톱 셸 | 네이티브 WebView (`wry`) |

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

데스크톱 모드에서는 같은 코어가 네이티브 창 뒤의 단일 프로세스로 돈다. 내장 WebView가 자동 배정된 로컬 포트의 UI/API 리스너와 통신하며 이 리스너가 프록시와 인메모리 링 버퍼·이벤트 버스를 공유한다. macOS에서는 WebKit, Windows에서는 WebView2를 쓴다. WebView2 프로필은 데이터 디렉터리 아래에 두므로 읽기 전용 설치 폴더에서도 정상 동작한다.

## 모듈 구성

- `src/proxy.rs`: HTTP 프록시 트래픽 수신, 평문 HTTP 포워딩, HTTPS MITM용 `CONNECT` 종단, 인증서 포털용 `CONNECT sniper:443` 로컬 처리.
- `src/certificate.rs`, `src/special_host.rs`: 영구 루트 CA와 PEM/DER을 내려주는 `http://sniper` / `https://sniper` 포털.
- `src/store.rs`: 트랜잭션 링 버퍼와 UI 실시간 이벤트 발행.
- `src/session.rs`: 세션 메타데이터와 활성 작업 공간. 각 세션의 설정, 기록, WebSocket, 규칙, Fuzzer 기록을 `data_dir/sessions/<session-id>` 아래에 저장한다.
- `src/session_ports.rs`: 활성 세션과 무관하게 특정 세션 하나에 기록하는 루프백 프록시 포트. 열린 포트는 해당 세션의 단일 쓰기 컨텍스트를 들고 요청을 직접 기록한다. 번호는 18081부터 한 번 배정되면 세션이 삭제될 때까지 `session-ports.json`에 유지된다. Sniper 자체 리스너 목록도 여기서 관리해 자기 자신으로 되돌아오는 루프 연결을 막는다. 상세 설계는 [세션 포트 설계 문서](../superpowers/specs/2026-11-19-session-proxy-ports-design.md)에 있다.
- `src/model.rs`: 프록시, API, 주변 도구가 공유하는 트랜잭션 스키마.
- `src/scanner.rs`: 패시브 취약점 스캐너.
- `src/intercept.rs`, `src/match_replace.rs`: 요청 인터셉트 대기열과 Replace 규칙.
- `src/fuzzer.rs`, `src/websocket.rs`: payload 퍼저 엔진과 WebSocket 캡처.
- `src/tcp_capture.rs`, `web/tcp-capture.js`: TCP·UDP 릴레이. 세션별 리스너가 루프백 또는 허용된 외부 기기에서 대상 하나로 트래픽을 중계하며 Sniper CA로 TLS 복호화도 한다. 프록시는 TLS도 HTTP도 아닌 CONNECT 터널과 패스스루 터널을 여기로 넘긴다(`src/proxy.rs`의 `serve_connect_tunnel`). 양방향 읽기를 상한이 있는 미리보기로 기록하고 Intercept로 읽기 구간을 잡는다. 대화 재전송을 지원하며 연결당 파일 하나를 세션의 `tcp-history/` 아래에 저장한다.
- `src/agent.rs`, `src/agent/run.rs`, `web/agent.js`: 세션 옆에서 도는 에이전트. 설치된 Claude Code나 Codex를 자체 도구를 끈 채로 실행하고, 에이전트는 그 실행 전용 토큰으로 `sniper-cli mcp`를 거쳐서만 Sniper에 접근한다. 전송 여부는 세션 설정, Scope, 사용자의 답으로 서버가 정하고 보내기 직전에 다시 확인한다([Agent panel](../integrations/agent-panel.md)).
- `src/service_map*.rs`, `web/service-map.js`: 보존된 기록을 요청 시 계산해 보여 주는 Service Map. 네트워크 탐색을 일으키지 않고 영구 인덱스도 두지 않는다([Service Map](../integrations/service-map.md)).
- `src/api.rs`: 목록·상세 API, 내장 UI, 루트 CA 다운로드, 비-루프백 UI 리스너 인증.
- `src/bin/sniper-desktop.rs`: 프록시와 UI 리스너를 한 프로세스에서 띄우고 네이티브 창에 UI를 연다.
- `src/bin/sniper-cli.rs`: JSON 우선 CLI.
- `src/platform.rs`: 데스크톱·서버·CLI가 공유하는 데이터 디렉터리 경로, Windows 파일 락, 프로세스 식별, 영속화 보조 함수.
- `web/`: 프론트엔드 SPA. 창은 한 세션을 표시하며 기본 프록시가 기록 중인 세션과 달라도 된다. 모든 읽기·쓰기를 세션 ID 기준으로 보내므로 목록에서 세션을 눌러도 표시 대상만 바뀐다.
- `packaging/macos/`, `packaging/skills/`: `.app`/`.dmg` 패키징 스크립트와 Claude·Codex 스킬 템플릿.

## UI 접근 제어

같은 머신의 UI 클라이언트는 신뢰하므로 데스크톱 셸과 `sniper-cli`에는 인증이 필요 없다. 비-루프백 UI 리스너는 다른 호스트의 요청에 애셋이나 API를 열기 전에 인증을 요구한다. 메모리에서 만든 일회성 부트스트랩 토큰을 시작 시 한 번 출력하고 첫 사용 시 소비해 서버 프로세스 수명 동안 유효한 `HttpOnly`, `SameSite` 세션 쿠키로 바꾼다.

## 영속성

파일을 교체하기 전에 내용을 디스크에 동기화한다. Unix는 부모 디렉터리까지 동기화하고 Windows는 동등한 호출이 없어 write-through rename을 쓴다. Windows에서는 열린 저널 핸들이 세션 삭제 시 디렉터리 이름 변경을 막으므로 저널 워커가 명령 응답 전에 핸들을 닫는다. 로테이션은 append 전용 핸들로 파일을 자를 수 없어 별도 쓰기 핸들을 연다. 스냅샷 재작성은 교체 전에 원본 리더를 닫는다.

### 중단된 세션 삭제

세션을 삭제할 때는 저장 디렉터리를 `.deleted-<session UUID>-<UUID>` 격리 폴더로 먼저 옮긴 뒤 레지스트리 톰스톤을 기록한다. 그 사이에 Sniper가 끝나거나 레지스트리 쓰기와 롤백이 둘 다 실패하면 레지스트리에는 세션이 남는다. 이 삭제는 확정되지 않았으므로 다음 시작 때 폴더를 제자리로 돌려놓는다. 세션에 자기 폴더가 이미 다시 있으면 그 폴더를 그대로 두고, 옮겨 둔 폴더는 복구된 세션으로 돌아온다. 확정된 삭제의 격리 폴더는 정리한다.

레지스트리가 없거나 손상되었거나 불완전하면 삭제가 확정되었는지 알 수 없다. 이때는 시작을 거부하고 아무것도 바꾸지 않는다. 복구하려면 먼저 Sniper를 멈추고 전체 `sessions` 디렉터리를 백업한다. 그다음 세션을 살리려면 격리 폴더 이름을 `<session UUID>`로 되돌리고, 아니면 다른 곳으로 옮긴다.

열리지 않는 세션 하나가 다른 세션을 막지 않는다. 그 세션이 활성 세션이었다면 Sniper는 그 전에 마지막으로 연 세션으로 시작한다. 창은 뜰 때 이 사실을 알리고, 열리지 않은 세션의 이름은 Logger에도 남는다. 그 사이에 다른 세션을 활성화하지 않았다면 다음 시작 때 그 세션을 가장 먼저 다시 연다.

## HTTP 기록 검색

데스크톱 기록은 페이지 조회에 `search_headers=true`를 붙여 빠른 검색과 고급 검색에서 요청·응답 헤더 이름과 값까지 함께 찾는다. 일치는 메타데이터와 헤더 경계를 넘지 않는다. 일반 헤더 검색은 대소문자 구분 옵션이 꺼져 있으면 ASCII 대소문자를 무시한다. 저장소는 본문을 읽지 않고도 검색할 수 있도록 레코드마다 원문·소문자 헤더 문자열을 헤더 크기에 비례한 비용으로 캐시한다. UI 페이지와 실시간 요약이 이 텍스트를 실어 나르고 인증된 UI 이벤트 스트림은 로컬 필터링을 위해 전체 헤더를 보낸다. 이 캐시 텍스트는 디스크나 이벤트 로그에 쓰지 않으며 기본 목록 API 응답은 메타데이터만 유지한다.

## 부트스트랩과 인증서 신뢰 흐름

```mermaid
flowchart LR
    User["User in browser/device"] --> Proxy["Sniper proxy"]
    Proxy --> Special["http://sniper or https://sniper"]
    Special --> Download["PEM / DER root CA download"]
    Download --> Trust["Trust certificate in OS/browser"]
    Trust --> MITM["HTTPS MITM for target hosts"]
```

Sniper는 로컬 루트 CA 하나를 만들어 재시작 뒤에도 재사용한다. GUI와 `sniper` 호스트 양쪽에서 내보낼 수 있으며 신뢰가 잡히면 모든 호스트의 HTTPS MITM에 바로 쓰인다.

## 알려진 트레이드오프

- 요청 본문은 업스트림으로 넘기기 전에 메모리에 전부 모은다.
- HTTPS MITM의 클라이언트 구간은 HTTP/1.1로 통신한다. gRPC 클라이언트처럼 HTTP/2만 제시하는 클라이언트는 예외다.
