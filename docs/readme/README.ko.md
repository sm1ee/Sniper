<p align="center">
  <img src="../../web/sniper-logo-wide.png" width="360" alt="Sniper — macOS·Windows·Linux용 오픈소스 웹 프록시" />
</p>

<p align="center">
  <strong>macOS, Windows, Linux용 오픈소스 웹 보안 테스트용 Intercepting Proxy</strong><br/>
  One Rust binary, UI built in.
</p>

<p align="center">
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/release-latest-d4a017?style=flat-square&labelColor=1c1c1c" alt="Release" /></a>
  <img src="https://img.shields.io/badge/lang-Rust-orange?style=flat-square&logo=rust" alt="Rust" />
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-macOS-blue?style=flat-square&logo=apple" alt="macOS" /></a>
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-Windows-blue?style=flat-square&logo=windows" alt="Windows" /></a>
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-Debian_13-blue?style=flat-square&logo=debian" alt="Debian 13" /></a>
  <a href="../../LICENSE"><img src="https://img.shields.io/badge/license-MIT-green?style=flat-square" alt="MIT License" /></a>
</p>

<p align="center">
  <a href="../../README.md">English</a> ·
  <strong>한국어</strong> ·
  <a href="README.ja.md">日本語</a> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="README.es.md">Español</a>
</p>

<p align="center">
  <a href="https://smlee.io/Sniper/ko/#sniper-demo"><strong>▶ Live demo 열기</strong></a><br/>
  <sub>설치 없이 브라우저에서 Intercept, Replay, Fuzzer 등을 직접 눌러 볼 수 있습니다. mock 데이터로 동작하므로 실제 앱과 다를 수 있습니다.</sub>
</p>

<p align="center">
  <img src="../../web/screenshot.png" width="800" alt="example.com 합성 트래픽이 담긴 Sniper의 HTTP 기록: 고정한 세션과 그룹 두 개가 있는 세션 목록, 색과 메모가 붙은 POST /v1/cart 요청, 그 요청과 응답" />
</p>

<p align="center">
  <img src="../../web/screenshot-agent.png" width="800" alt="Agent 패널이 열린 HTTP: 장바구니에 관한 질문, 에이전트가 읽은 것, 답, 그리고 api.example.com으로 요청을 보내기 전에 묻는 카드" />
</p>

<p align="center">
  <img src="../../web/screenshot-map.png" width="800" alt="같은 트래픽의 Map 화면: 브라우저와 curl 클라이언트, 서버·프레임워크·로그인 방식이 표시된 쇼핑몰의 오리진들, 인스펙터에 나온 www.example.com의 엔드포인트" />
</p>

<p align="center">
  <img src="../../web/architecture.svg" width="800" alt="Sniper 구조도: 브라우저, 사용자, AI 에이전트가 MITM 프록시(세션별 포트 포함), 데스크톱 앱, 세션 옆에서 Claude Code·Codex·OMP·OpenCode를 실행하는 Agent 패널, sniper-cli를 거쳐 하나의 Sniper 코어에 붙고 코어가 여러 세션을 나란히 디스크에 기록합니다" />
</p>

---

## Sniper란?

브라우저와 테스트 대상 사이트 사이의 HTTP·HTTPS 트래픽을 잡아 멈춰서 고치고 다시 보내는 프록시입니다. macOS, Windows, Linux(Debian 13)에서 UI가 내장된 단일 Rust 바이너리로 돕니다. 같은 동작을 JSON으로 처리하는 `sniper-cli`도 함께 들어 있어 스크립트나 Claude Code, Codex 같은 코딩 에이전트에서도 바로 쓸 수 있습니다.

## 설치

### macOS

Homebrew로 설치하면 `sniper-cli`도 `PATH`에 같이 올라갑니다.

```bash
brew install --cask sm1ee/tap/sniper
```

또는 [Releases](https://github.com/sm1ee/Sniper/releases/latest)에서 최신 `.dmg`를 받아 Applications 폴더로 옮깁니다. ad-hoc 서명이라 공증되어 있지 않습니다. 처음 켤 때 시스템 설정 ▸ 개인정보 보호 및 보안에서 **확인 없이 열기**를 눌러야 할 수 있습니다.

### Windows

[Releases](https://github.com/sm1ee/Sniper/releases/latest)에서 최신 `-setup.exe`를 받아 실행하거나, 포터블 `.zip`을 풀어 `sniper-desktop.exe`(Windows x64)를 엽니다. 코드 서명이 없으므로 실행 전에 옆에 있는 `.sha256` 파일과 `Get-FileHash`로 먼저 대조하세요. WebView2, 런타임 요구사항, HTTPS 인증서, 소스 빌드는 [Windows 설치 안내](../../packaging/windows/README.md)에 있습니다.

### Linux

v0.3.1부터 x86_64 X11 환경의 Debian 13(trixie)을 지원합니다. [최신 릴리즈](https://github.com/sm1ee/Sniper/releases/latest)에서 `.deb`나 포터블 `.tar.gz`를 받아 `.sha256`으로 검증하세요. Ubuntu나 다른 배포판·Debian 버전, ARM, 네이티브 Wayland, XWayland는 지원하지 않습니다. GTK 3·WebKitGTK 4.1 요구사항과 소스 빌드는 [Linux 설치 안내](../../packaging/linux/README.md)를 참고하세요.

### 창 없이 실행 (Headless)

창 없이 프록시만 띄우고 `http://127.0.0.1:23001`에서 UI를 엽니다. macOS에서는 `sniper-server`(앱 내부 및 Homebrew `PATH`), Windows와 Linux에서는 `sniper`입니다. `sniper-cli`는 데이터 디렉터리를 보고 실행 중인 서버를 찾습니다. 포그라운드에서 도므로 백그라운드로 직접 넘기세요.

```bash
nohup sniper-server > ~/sniper-server.log 2>&1 &
```

데이터 디렉터리 하나에는 런타임 하나만 붙습니다. 데스크톱 앱과 나란히 띄우려면 `SNIPER_DATA_DIR`을 따로 지정하세요.

### 소스에서 빌드

```bash
cargo run --bin sniper-desktop   # 데스크톱 앱
cargo run --bin sniper           # Headless 프록시 + UI 서버
cargo run --bin sniper-cli       # CLI
cargo test                       # 테스트
node --test tests/*.test.cjs      # 프론트엔드 회귀 테스트 (Node.js 18+)
./packaging/macos/release-macos.sh   # macOS .app + .dmg
```

## 빠른 시작

1. Sniper를 받아 실행합니다.
2. 상단 바의 **Open browser**를 누릅니다. 프록시와 루트 CA 신뢰가 미리 잡힌 브라우저가 열립니다([지원 브라우저 목록](../ko/guides/http-debugging.md#or-open-a-browser-that-is-already-wired)). 쓰던 브라우저를 그대로 쓰려면 HTTP 프록시(SOCKS 아님)를 `127.0.0.1:8080`으로 맞추고 `https://sniper`에 접속해 루트 CA를 받아 신뢰하도록 설정하세요.
3. 사이트를 탐색하면 요청이 HTTP 기록에 쌓입니다.

기본 주소는 프록시 `127.0.0.1:8080`, Headless UI `127.0.0.1:23001`입니다.

## 기능

| 항목 | 내용 |
|---|---|
| **Proxy** | HTTP 포워딩, HTTPS MITM, gRPC 호출, 로그인을 지원하는 업스트림 HTTP/SOCKS5 프록시 체인, 영구 루트 CA, `https://sniper` 인증서 페이지. **Connect elsewhere**는 요청과 TLS의 이름은 그대로 두고 호스트를 다른 서버로 연결합니다 |
| **Browsers** | 클릭 한 번으로 프록시와 CA가 연결된 브라우저를 엽니다. AI 에이전트도 이 브라우저를 조작할 수 있습니다 |
| **Capture** | HTTP 기록, 프레임을 검색할 수 있는 WebSocket 세션, Intercept 대기열, 샌드박스 안에서의 HTML·이미지 렌더링. **hosts not read**는 HTTPS를 읽지 못한 호스트와 그 이유를 보여 줍니다. <strong>Import…</strong>는 HAR 파일이나 Burp에서 저장한 요청을 가져오고, <strong>Save as HAR</strong>는 Sniper가 아는 로그인 정보를 가린 HAR 파일로 저장합니다. **Replace**는 규칙으로 메시지를 바꿉니다. 텍스트를 찾아 바꾸거나, JavaScript [스크립트](../ko/guides/http-debugging.md#a-rule-as-a-script)로 서명하고, 복호화하고, 직접 응답하거나 요청을 버립니다 |
| **TCP** | HTTP가 아닌 프로토콜을 위한 릴레이입니다. 대상별 TCP·UDP 리스너(TLS 복호화, 허용하면 다른 기기 접속)와 HTTP를 나르지 않는 CONNECT 터널(TLS면 복호화해서)을 기록합니다. 연결마다 Hex나 Text 대화로 읽고 메시지 단위로 검색합니다. Intercept로 멈춰 고치거나 보내거나 버리고, Replay로 다시 보냅니다([가이드](../guides/tcp-relay.md)) |
| **Findings** | 민감 정보, 노출된 소스코드와 파일, 언어별 오류와 디버그 화면, CORS, 빠진 헤더, JWT 문제, Service Map이 찾아낸 관리 엔드포인트와 백엔드 주소를 패시브로 점검합니다. 사이트·호스트·엔드포인트·값마다 한 번만 기록하고, 한 호스트의 같은 문제는 펼칠 수 있는 한 행으로 묶습니다. **Rescan**은 이미 캡처한 트래픽을 다시 점검합니다. 요청 메뉴의 <strong>Check inputs…</strong>는 값마다 해롭지 않은 기호를 보내고, 서버가 잘못 처리하는 값을 보여 줍니다. 서버의 파일을 열거나, 다른 사이트로 리다이렉트하거나, 응답 헤더를 만들거나, 데이터베이스 연산자로 읽히는 값도 찾습니다. <strong>Guess parameters…</strong>는 GET 요청에 파라미터 이름 약 1,450개나 헤더 104개를 넣어 보고, 응답이 달라지는 것을 보여 줍니다. <strong>Add finding…</strong>은 직접 찾은 것을 적어 둡니다. **Copy report**는 finding을 요청과 함께 보고서로 만들고 로그인 정보는 뺍니다 |
| **Scan ▸ Recon** | Scope 안의 크롤러, urlscan, Wayback으로 세션별 엔드포인트를 찾습니다. 외부 서비스마다 동의를 따로 받고 한도를 정할 수 있습니다 |
| **Scan ▸ Active scan** | Nuclei 커뮤니티 템플릿입니다. 켜 둔 템플릿은 아무것도 보내지 않고 Scope 안의 캡처된 트래픽을 점검하고, 수동 스캔은 고른 템플릿을 지정한 대상에 보냅니다 |
| **Scan ▸ Access** | 요청 메뉴의 <strong>Check access…</strong>는 그 요청이나 목록의 엔드포인트마다 요청 하나씩을 다른 계정과 로그아웃 상태로 보내고, 누가 같은 데이터를 받는지 알려 줍니다. GET, HEAD, GraphQL 쿼리만 보냅니다. **Through a cache**는 캐시가 내 페이지를 아무에게나 내주는지도 확인합니다. 401이나 403을 받은 요청의 <strong>Try ways around…</strong>는 주소를 최대 24가지로 다르게 써서 보내고, 거부를 지나간 것만 보여 줍니다. <strong>Try as another site…</strong>는 다른 사이트의 페이지가 내 쿠키로 응답을 읽을 수 있는지, <strong>Check token…</strong>은 서버가 아무도 서명하지 않은 JWT를 받아들이는지 알려 줍니다 |
| **Sign-ins** | <strong>Save sign-in…</strong>은 요청의 쿠키와 로그인 헤더를 이름으로 저장합니다. Replay, Check access, `sniper-cli`, 에이전트가 그 이름으로 계정을 씁니다 |
| **Known vulnerabilities** | 감지된 프론트엔드 라이브러리 버전의 취약점 권고입니다. retire.js, CISA KEV, FIRST EPSS 파일을 하루 한 번 받아 로컬에서 대조하고, 확인할 단서로 Info finding과 Service Map 배지를 보여 줍니다 |
| **Replay** | 캡처한 요청을 고쳐 다시 보내고, 호스트와 포트를 바꾸고, 응답을 렌더링합니다. HTTP/1.x에서는 쓴 그대로 모든 바이트를 보냅니다. **Changes**는 이전 응답과 달라진 곳을 표시합니다. 관련 탭은 접을 수 있는 그룹으로 묶습니다. Send 옆 메뉴의 <strong>Send at once…</strong>는 요청 하나를 최대 50번, 또는 그룹의 탭을 한 번씩 같은 순간에 도착하도록 보내고, 그 앞뒤로 페이지가 보여 주는 값도 알려 줍니다. 같은 메뉴의 <strong>Check change…</strong>는 쓰기 요청을 다른 계정이나 다른 사이트로서 한 번 보내고, 그 뒤 소유자가 받는 데이터가 바뀌었는지 알려 줍니다. 그 안의 **Also send**는 `role`처럼 페이지에 보이는 필드를 더해 보내고, 서버가 받아들였는지 알려 줍니다. **Fields**는 Protobuf(스키마 없이), MessagePack, CBOR, gRPC, gRPC-Web 본문을 읽고 Protobuf·MessagePack·CBOR 요청 필드를 고칩니다. **GraphQL**은 요청의 쿼리를 줄바꿈 그대로, 변수와 함께 보여 주고 고친 내용을 요청에 다시 씁니다. 파일 업로드처럼 텍스트가 아닌 본문은 Burp의 Raw 뷰처럼 바이트마다 글자 하나로 고치고, 건드리지 않은 바이트는 그대로 보냅니다. EUC-KR처럼 타입에 적힌 문자 집합의 텍스트는 텍스트로 고치고 그 문자 집합으로 보냅니다. **Import cURL**은 `-F` 폼도 읽습니다 |
| **Fuzzer** | 표시한 위치에 payload 목록을 보냅니다(Sniper, Battering ram, 위치마다 목록이 따로 있는 Pitchfork). 파일 업로드 같은 바이너리 본문 안에도 넣을 수 있습니다. 백그라운드에서 돌며 진행률, Stop, 요청 사이 지연, 일치하는 응답에서 멈추기를 지원합니다. 결과를 Odd로 정렬하면 다른 것과 다르게 답한 결과가 먼저 나오고, 응답에서 값을 고르면 모든 결과의 그 값을 열로 보여 줍니다 |
| **Tools** | 디코드, 인코드, 해시, JWT 읽기와 서명, 데이터 변환 |
| **Sessions** | 기록, Scope, 상태를 따로 갖는 작업 공간이며 모든 도구 옆에 목록이 있습니다. 클릭 한 번으로 세션을 보고, 행에서 수신 포트, 보류된 요청, 실행 중이거나 끝난 작업을 확인합니다. 세션마다 자기 프록시 포트, 브라우저, TCP 리스너로 다른 세션과 동시에 캡처할 수 있습니다. 목록에서 세션을 묶고 고정하고 정렬하며, 이름 아래에 보일 항목(도메인, 마지막 캡처, 생성 시각, 요청 수)을 고릅니다 |
| **Scope** | 캡처된 호스트와 경로 옆에서 호스트·와일드카드 필터를 관리합니다. 스위치를 켜면 다른 호스트로 가는 요청이 나가지 않습니다 |
| **Map** | 캡처된 오리진, 오리진 사이의 관계, 제공하는 API를 그리는 패시브 Service Map입니다. **Not called**는 캡처된 스크립트, 폼, OpenAPI 문서, GraphQL 스키마, 가져온 API 정의에 이름이 있지만 요청이 간 적 없는 엔드포인트를 보여 줍니다. **Get them**은 앱이 이름만 남기고 불러오지 않은 스크립트와 그 소스 맵을 받습니다. GraphQL은 오퍼레이션마다 한 줄입니다 |
| **Agent** | 설치된 Claude Code, Codex, OMP, OpenCode를 세션 옆 패널에서 실행합니다. 할 일을 말하면 트래픽을 읽고, 요청을 보내고, 브라우저에서 페이지를 열고, Scope, Sequence, Fuzzer와 다른 화면을 대신 씁니다. 변경과 전송은 건마다 허용하거나 Scope 안에서는 맡길 수 있습니다([가이드](../integrations/agent-panel.md)) |
| **Themes** | 다크 7종, 라이트 5종(총 12종) |
| **CLI** | 스크립트 자동화를 위한 JSON 중심 `sniper-cli` |
| **AI Skills** | `sniper-cli` 기반 Claude Code·Codex 스킬 |

## 스크린샷

모두 Sniper v0.5.5에서 합성 `example.com` 트래픽으로 찍은 화면입니다.

### Session

세션의 크기, 요청 수, Findings, Scope, 고정 탭, 규칙, 스캔을 한 페이지에서 보여 주고, 옆 탭에는 모든 세션의 표가 있습니다. 세션 목록 위의 톱니바퀴로 엽니다.

<p align="center">
  <img src="../assets/sniper-v0.5.5-session.jpg" width="800" alt="세션 목록 옆의 Session 화면: 열린 세션의 요청 수, Findings, 마지막 캡처, 크기, Scope, 요청이 많은 호스트, 표시한 요청, 수동 스캔, 심각도별 Findings. 목록에는 고정한 세션, 그룹 두 개, Default가 있고 세션마다 수신 포트가 보입니다" />
</p>

### Replay

캡처한 요청을 고쳐 다시 보내고 응답을 옆에서 읽습니다. **Changes**는 이전 응답과 달라진 곳을 표시합니다.

<p align="center">
  <img src="../assets/sniper-v0.5.5-replay.jpg" width="800" alt="Orders 그룹의 탭 두 개와 에이전트가 연 탭이 있는 Replay: 왼쪽에는 쿠폰을 바꾼 POST /v1/cart 요청, 오른쪽에는 달라진 값 두 개가 표시된 201 JSON 응답" />
</p>

### Scan ▸ Active scan

지정한 대상에 Nuclei 템플릿을 실행합니다. 일치한 항목은 근거가 된 요청·응답과 함께 열립니다.

<p align="center">
  <img src="../assets/sniper-v0.5.5-scan.jpg" width="800" alt="Scan의 Active scan: 템플릿 여덟 개로 admin.example.com을 수동 스캔해 네 개가 일치한 결과와, 일치한 /actuator/env 요청과 응답" />
</p>

### Scan ▸ Access

다른 계정과 로그아웃 상태로 요청을 보내 누가 같은 데이터를 받는지 확인합니다.

<p align="center">
  <img src="../assets/sniper-v0.5.5-access.jpg" width="800" alt="Scan의 Access: Alice의 엔드포인트 아홉 개를 Bob과 로그아웃 상태로 확인한 결과. Bob이 Alice의 주문과 그 청구서에서 같은 데이터를 받으며, 두 응답이 나란히 열려 있습니다" />
</p>

### Intercept

나가는 요청을 멈춰 고친 뒤 보내거나 버립니다.

<p align="center">
  <img src="../assets/sniper-v0.5.5-intercept.jpg" width="800" alt="요청 세 개를 잡아 둔 Intercept: 헤더와 JSON 본문을 고칠 수 있게 열린 POST /v1/cart와 Drop·Forward 버튼" />
</p>

### Fuzzer

표시한 위치에 payload 목록을 보내고 상태 코드, 길이, 응답 시간을 비교합니다.
[Fuzzer 빠른 시작 (한국어)](../guides/fuzzer-assisted-workflow.ko.md)에서 붙여 넣기, 위치 표시, 전송 전 미리보기를 안내합니다.

<p align="center">
  <img src="../assets/sniper-v0.5.5-fuzzer.jpg" width="800" alt="주문 번호를 표시한 Fuzzer와 Odd로 정렬한 결과: 다른 것보다 긴 응답이 맨 위에, 다음에 404가 있고, 주문마다 고객 이름이 열로 나옵니다" />
</p>

### Findings

패시브 점검과 템플릿 일치 결과를 근거를 강조해 보여 줍니다. 에이전트가 찾은 항목은 다시 보낼 수 있습니다. **Retest**가 아직 남아 있는지 알려 줍니다([방법](../integrations/agent-panel.md#checking-a-finding)).

<p align="center">
  <img src="../assets/sniper-v0.5.5-findings.jpg" width="800" alt="심각한 것부터 나오는 Findings: 세 곳에서 나온 같은 문제는 ×3이 붙은 한 행이고, 에이전트가 찾은 항목이 “Reproduced 3 of 3”과 함께 열려 응답에서 일치한 부분이 강조되어 있습니다" />
</p>

### Map ▸ Flow

한 오리진의 요청을 페이지 로드별로 시간순으로 보여 줍니다.

<p align="center">
  <img src="../assets/sniper-v0.5.5-flow.jpg" width="800" alt="Map의 Flow: 클라이언트, www.example.com, api.example.com, auth.example.org, static.example.net 레인에 페이지 로드별 요청과 리다이렉트를 시간순으로 그린 화면" />
</p>

### Tools

JWT를 붙여 넣으면 JWT 도구가 열립니다. 디코드한 헤더와 클레임, 입력한 키로 서명한 토큰, `alg: none` 변형이 나옵니다.

<p align="center">
  <img src="../assets/sniper-v0.5.5-tools.jpg" width="800" alt="JWT를 붙여 넣은 Tools: 디코드한 헤더와 클레임, 아래에 넣은 키로 서명한 토큰, alg none 변형" />
</p>

## CLI와 AI 에이전트

`sniper-cli`는 실행 중인 Sniper의 모든 기능을 JSON으로 호출합니다. 상태를 바꾸는 명령은 `--dry-run`으로 미리 보거나 `--yes`를 붙여 실행합니다.

```bash
sniper-cli --output compact capture http list --limit 10
sniper-cli capture http replay --id <id> --dry-run
sniper-cli skills install --all --yes
```

마지막 명령은 Claude Code와 Codex용 `sniper-operator` 스킬을 설치합니다. `PATH` 설정, manifest, 전체 CLI 계약은 [sniper-cli 사용법](../ko/guides/cli.md)을 참고하세요.

## 문서

| 문서 | 다루는 내용 |
| --- | --- |
| [Sniper로 HTTP 디버깅하기](../ko/guides/http-debugging.md) | 실행, 사전 연결 브라우저, 외부 머신 UI 접속, 프록시 체인, Render, Scope, Replay |
| [sniper-cli 사용법](../ko/guides/cli.md) | PATH 설정, 자주 쓰는 명령, 읽기/쓰기 규칙, 에이전트 스킬, CLI 계약 |
| [Service Map](../integrations/service-map.md) | 캡처된 오리진·클라이언트·API의 패시브 맵 (영문) |
| [Recon](../integrations/recon.md) | 엔드포인트 탐색, 외부 서비스 동의, 요청 한도 (영문) |
| [Nuclei 템플릿](../integrations/nuclei-templates.md) | 패시브 템플릿, 수동·자동 스캔, 실행 제외 규칙 (영문) |
| [Known vulnerabilities](../integrations/known-vulnerabilities.md) | 데이터 파일, 갱신 주기, 버전 매칭, Finding (영문) |
| [에이전트 하네스 안의 Sniper](../ko/guides/agent-harness.md) | 하네스에서 Sniper가 맡는 역할과 데이터 경계 |
| [Claude Code에서 Sniper 쓰기](../ko/integrations/claude-code.md) | 스킬 설치, 동작 확인, 요청 예시 |
| [Codex에서 Sniper 쓰기](../ko/integrations/codex.md) | Codex용 설치·사용법 및 차이점 |
| [Agent panel](../integrations/agent-panel.md) | 세션 옆에서 쓰는 Claude Code, Codex, OMP, OpenCode: 보낼 수 있는 것, 컴퓨터 밖으로 나가는 것 (영문) |
| [디코드 미리보기](../decoded-preview.md) | 편집기를 벗어나지 않고 인코딩된 토큰 읽기 (영문) |
| [아키텍처](../ko/architecture.md) | 설계 이유, 기술 스택, 모듈 배치 |
| [기여 가이드](../../AGENTS.md) | 빌드, 테스트, 지켜야 할 불변식 (영문) |

## 라이선스

[MIT](../../LICENSE)
