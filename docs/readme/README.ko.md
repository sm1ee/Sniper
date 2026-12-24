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
  <img src="../../web/screenshot.png" width="800" alt="example.com 테스트 트래픽이 담긴 Sniper HTTP 기록 화면: 고정 세션과 그룹이 있는 세션 목록, 태그가 붙은 POST /v1/cart 요청, 아래 요청·응답 상세 패널" />
</p>

<p align="center">
  <img src="../../web/screenshot-map.png" width="800" alt="같은 트래픽의 Map 화면: 브라우저·curl 클라이언트, 각 오리진의 서버·프레임워크·로그인 방식, 오른쪽 인스펙터의 www.example.com 엔드포인트 목록" />
</p>

<p align="center">
  <img src="../../web/architecture.svg" width="800" alt="Sniper 구조도: 브라우저, 사용자, AI 에이전트가 MITM 프록시(세션별 포트 포함), 데스크톱 앱, sniper-cli를 거쳐 하나의 Sniper 코어에 붙고 코어가 여러 세션을 나란히 디스크에 기록한다" />
</p>

---

## Sniper란?

브라우저와 테스트 대상 사이트 사이의 HTTP·HTTPS 트래픽을 잡아 멈춰서 고치고 다시 보내는 프록시다. macOS, Windows, Linux(Debian 13)에서 UI가 내장된 단일 Rust 바이너리로 돈다. 같은 동작을 JSON으로 처리하는 `sniper-cli`도 함께 들어 있어 스크립트나 Claude Code, Codex 같은 코딩 에이전트에서도 바로 쓴다.

## 설치

### macOS

Homebrew로 설치하면 `sniper-cli`도 `PATH`에 같이 올라간다.

```bash
brew install --cask sm1ee/tap/sniper
```

또는 [Releases](https://github.com/sm1ee/Sniper/releases/latest)에서 최신 `.dmg`를 받아 Applications 폴더에 옮긴다. ad-hoc 서명이라 공증이 되어 있지 않다. 처음 켤 때 시스템 설정 ▸ 개인정보 보호 및 보안에서 **확인 없이 열기**를 눌러야 할 수 있다.

### Windows

[Releases](https://github.com/sm1ee/Sniper/releases/latest)에서 최신 `-setup.exe`를 받아 실행하거나, 포터블 `.zip`을 풀어 `sniper-desktop.exe`(Windows x64)를 연다. 코드 서명이 없으므로 실행 전에 옆에 있는 `.sha256` 파일과 `Get-FileHash`로 먼저 대조한다. WebView2, 런타임 요구사항, HTTPS 인증서, 소스 빌드는 [Windows 설치 안내](../../packaging/windows/README.md)에 적혀 있다.

### Linux

v0.3.1부터 x86_64 X11 환경의 Debian 13(trixie)을 지원한다. [최신 릴리즈](https://github.com/sm1ee/Sniper/releases/latest)에서 `.deb`나 포터블 `.tar.gz`를 받아 `.sha256`으로 검증한다. Ubuntu나 다른 배포판·Debian 버전, ARM, 네이티브 Wayland, XWayland는 지원하지 않는다. GTK 3·WebKitGTK 4.1 요구사항과 소스 빌드는 [Linux 설치 안내](../../packaging/linux/README.md)를 본다.

### 창 없이 실행 (Headless)

창 없이 프록시만 띄우고 `http://127.0.0.1:23001`에서 UI를 연다. macOS에서는 `sniper-server`(앱 내부 및 Homebrew `PATH`), Windows와 Linux에서는 `sniper`다. `sniper-cli`는 데이터 디렉터리를 보고 실행 중인 서버를 찾는다. 포그라운드에서 도므로 백그라운드로 직접 넘긴다.

```bash
nohup sniper-server > ~/sniper-server.log 2>&1 &
```

데이터 디렉터리 하나에는 런타임 하나만 붙는다. 데스크톱 앱과 나란히 띄우려면 `SNIPER_DATA_DIR`을 따로 준다.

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

1. Sniper를 받아 실행한다.
2. 상단 바의 **Open browser**를 누른다. 프록시와 루트 CA 신뢰가 미리 잡힌 브라우저가 열린다([지원 브라우저 목록](../ko/guides/http-debugging.md#or-open-a-browser-that-is-already-wired)). 쓰던 브라우저를 그대로 쓰려면 HTTP 프록시(SOCKS 아님)를 `127.0.0.1:8080`으로 맞추고 `https://sniper`에 접속해 루트 CA를 받아 신뢰한다.
3. 사이트를 탐색하면 요청이 HTTP 기록에 쌓인다.

기본 주소는 프록시 `127.0.0.1:8080`, Headless UI `127.0.0.1:23001`이다.

## 기능

| 항목 | 내용 |
|---|---|
| **Proxy** | HTTP 포워딩, HTTPS MITM, 인증 포함 업스트림 HTTP/SOCKS5 프록시 체인, 영구 루트 CA, `https://sniper` 인증서 페이지 |
| **Browsers** | 클릭 한 번으로 프록시·CA가 연결된 브라우저를 띄우며 AI 에이전트 제어도 붙일 수 있다 |
| **Capture** | HTTP 기록, WebSocket 세션, Intercept 대기열, Match & Replace 규칙, 샌드박스 내 HTML·이미지 렌더링 |
| **TCP** | 비-HTTP 프로토콜 릴레이. 대상별 TCP/UDP 리스너(TLS 복호화 및 허용 시 외부 기기 접속 포함)와 비-TLS/비-HTTP CONNECT 터널을 잡는다. 연결마다 Hex/Text 대화로 보고 검색한다. Intercept로 읽기를 멈춰 고치거나 버리고 Replay로 다시 보낸다([가이드](../guides/tcp-relay.md)) |
| **Findings** | 민감 정보, CORS, 누락된 보안 헤더, JWT 문제, Service Map이 찾아낸 관리 엔드포인트·백엔드 주소를 패시브로 점검한다. 호스트·엔드포인트·값 단위로 중복을 묶고 **Rescan**으로 기존 트래픽을 다시 검사한다 |
| **Scan ▸ Recon** | 범위 지정 크롤러, urlscan, Wayback으로 세션별 엔드포인트를 찾는다. 외부 서비스마다 동의를 따로 받고 요청 한도도 정한다 |
| **Scan ▸ Active scan** | Nuclei 커뮤니티 템플릿. 켜 둔 패시브 템플릿은 외부 요청 없이 범위 내 트래픽만 검사하고 수동 스캔은 고른 템플릿을 지정한 대상에만 보낸다 |
| **Known vulnerabilities** | 감지된 프론트엔드 라이브러리 버전의 취약점 권고. retire.js, CISA KEV, FIRST EPSS 파일을 하루 한 번 받아 로컬에서 대조해 Info finding과 Service Map 배지로 띄운다 |
| **Replay** | 잡힌 요청을 고쳐 다시 보내고 호스트·포트를 바꿔 응답을 렌더링한다. 관련 탭은 그룹으로 묶어 접을 수 있다. **Fields**는 스키마 없이 Protobuf, MessagePack, CBOR, gRPC 본문을 읽고 Protobuf·MessagePack·CBOR 요청 필드를 편집한다. 파일 업로드 같은 바이너리 본문은 Burp Raw 뷰처럼 1바이트당 1문자로 편집하며 건드리지 않은 바이트는 그대로 보낸다. **Import cURL**은 `-F` 폼도 읽는다 |
| **Fuzzer** | 지정한 위치에 payload 목록을 보낸다(Sniper / Battering ram). 파일 업로드 같은 바이너리 본문 내부에도 넣을 수 있고 백그라운드 진행률, Stop, 요청 간 지연, 응답 일치 시 중지를 지원한다 |
| **Tools** | 디코드, 인코드, 해시, JWT 인스펙터, 데이터 변환 |
| **Sessions** | 기록·스코프·상태를 분리한 작업 공간. 모든 도구 옆 목록에서 클릭 한 번으로 전환하고 수신 포트, 보류 요청, 실행 중·완료된 작업을 바로 본다. 세션마다 전용 프록시 포트, 전용 브라우저, TCP 리스너를 따로 띄워 동시에 캡처한다. 그룹·고정·정렬과 행 하단 표시 항목(도메인, 마지막 캡처, 생성 시각, 요청 수)을 고를 수 있다 |
| **Scope** | 캡처된 호스트·경로 옆에서 호스트·와일드카드 필터를 관리하고, 스위치로 Scope 밖 요청이 나가지 않게 한다 |
| **Map** | 캡처된 오리진, 오리진 간 관계, API 구조를 패시브로 그리는 Service Map |
| **Agent** | 설치된 Claude Code나 Codex를 세션 옆 패널에서 실행. 트래픽을 읽고 Replay에 요청을 준비하며, 전송은 건마다 허용하거나 Scope 안에서만 맡김([가이드](../integrations/agent-panel.md)) |
| **Themes** | 다크 7종, 라이트 5종(총 12종) |
| **CLI** | 스크립트 자동화를 위한 JSON 중심 `sniper-cli` |
| **AI Skills** | `sniper-cli` 기반 Claude Code·Codex 스킬 |

## 스크린샷

모두 Sniper v0.4.0에서 합성 `example.com` 트래픽으로 찍은 화면이다.

### Session

열지 않고도 세션 크기, 요청 수, Finding, 스코프, 고정 탭, 규칙, 스캔 현황을 한 페이지에서 보고 옆 탭에서 전체 세션 표를 확인한다. 세션 목록 위의 톱니바퀴로 연다.

<p align="center">
  <img src="../assets/sniper-v0.4.0-session.jpg" width="800" alt="세션 목록 옆 Session 화면: 요청 수, Finding, 마지막 캡처, 크기, 스코프, 상위 호스트, 고정 Replay 탭, Replace 규칙, 수동 스캔, 심각도별 Finding 요약" />
</p>

### Replay

잡힌 요청을 고쳐 다시 보내고 응답을 나란히 읽는다.

<p align="center">
  <img src="../assets/sniper-v0.4.0-replay.jpg" width="800" alt="Cart total check 고정 탭이 열린 Replay 화면: 왼쪽 POST /v1/cart 요청과 오른쪽 201 JSON 응답" />
</p>

### Scan ▸ Active scan

지정한 대상에 Nuclei 템플릿을 돌리고 일치 항목을 근거 요청·응답과 함께 연다.

<p align="center">
  <img src="../assets/sniper-v0.4.0-scan.jpg" width="800" alt="Scan Active scan 화면: 라이브러리 내 14,224개 Nuclei 템플릿, admin.example.com 수동 스캔 일치 3건과 /actuator/health 요청·응답" />
</p>

### Intercept

나가는 요청을 붙잡아 고친 뒤 내보내거나 버린다.

<p align="center">
  <img src="../assets/sniper-v0.4.0-intercept.jpg" width="800" alt="Intercept 화면: POST /v1/cart 요청이 대기열에 잡혀 헤더·JSON 본문 편집창과 Drop·Forward 버튼이 열려 있다" />
</p>

### Fuzzer

지정한 위치에 payload 목록을 보내고 상태 코드, 길이, 응답 시간을 비교한다.
[Fuzzer 빠른 시작 (한국어)](../guides/fuzzer-assisted-workflow.ko.md)에서 붙여 넣기, 위치 표시, 전송 전 미리보기 순서를 다룬다.

<p align="center">
  <img src="../assets/sniper-v0.4.0-fuzzer.jpg" width="800" alt="page 파라미터가 표시된 Fuzzer 화면과 상태 코드순 결과: 따옴표 payload는 500, 나머지는 400 응답" />
</p>

### Findings

패시브 점검과 템플릿 일치 결과를 근거 하이라이트와 함께 본다.

<p align="center">
  <img src="../assets/sniper-v0.4.0-findings.jpg" width="800" alt="Findings 화면: Spring Boot health 엔드포인트 항목이 선택되고 응답 내 일치 문구가 강조되어 있다" />
</p>

### Map ▸ Flow

한 오리진의 요청을 페이지 로드 단위로 시간순 정리해 보여 준다.

<p align="center">
  <img src="../assets/sniper-v0.4.0-flow.jpg" width="800" alt="Map Flow 화면: 클라이언트, www.example.com, api.example.com, auth.example.org 레인에 페이지 로드별 요청과 리다이렉트가 시간순으로 그려져 있다" />
</p>

### Tools

JWT를 붙여 넣으면 JWT 도구가 바로 열려 헤더·클레임을 풀고 `alg: none` 변형을 만든다.

<p align="center">
  <img src="../assets/sniper-v0.4.0-tools.jpg" width="800" alt="Tools 화면: JWT가 붙여 넣어져 헤더·클레임 디코드 결과와 alg none 변형이 표시된다" />
</p>

## CLI와 AI 에이전트

`sniper-cli`는 실행 중인 Sniper의 모든 기능을 JSON으로 호출한다. 상태를 바꾸는 명령은 `--dry-run`으로 미리 보거나 `--yes`를 붙여 실행한다.

```bash
sniper-cli --output compact capture http list --limit 10
sniper-cli capture http replay --id <id> --dry-run
sniper-cli skills install --all --yes
```

마지막 명령은 Claude Code와 Codex용 `sniper-operator` 스킬을 설치한다. `PATH` 설정, manifest, 전체 CLI 계약은 [sniper-cli 사용법](../ko/guides/cli.md)을 본다.

## 문서

| 문서 | 다루는 내용 |
| --- | --- |
| [Sniper로 HTTP 디버깅하기](../ko/guides/http-debugging.md) | 실행, 사전 연결 브라우저, 외부 머신 UI 접속, 프록시 체인, Render, 스코프, Replay |
| [sniper-cli 사용법](../ko/guides/cli.md) | PATH 설정, 자주 쓰는 명령, 읽기/쓰기 규칙, 에이전트 스킬, CLI 계약 |
| [Service Map](../integrations/service-map.md) | 캡처된 오리진·클라이언트·API의 패시브 맵 (영문) |
| [Recon](../integrations/recon.md) | 엔드포인트 탐색, 외부 서비스 동의, 요청 한도 (영문) |
| [Nuclei 템플릿](../integrations/nuclei-templates.md) | 패시브 템플릿, 수동·자동 스캔, 실행 제외 규칙 (영문) |
| [Known vulnerabilities](../integrations/known-vulnerabilities.md) | 데이터 파일, 갱신 주기, 버전 매칭, Finding (영문) |
| [에이전트 하네스 안의 Sniper](../ko/guides/agent-harness.md) | 하네스에서 Sniper가 맡는 역할과 데이터 경계 |
| [Claude Code에서 Sniper 쓰기](../ko/integrations/claude-code.md) | 스킬 설치, 동작 확인, 요청 예시 |
| [Codex에서 Sniper 쓰기](../ko/integrations/codex.md) | Codex용 설치·사용법 및 차이점 |
| [Agent panel](../integrations/agent-panel.md) | 세션 옆에서 쓰는 Claude Code·Codex: 전송 범위, 외부로 나가는 데이터(영어) |
| [디코드 미리보기](../decoded-preview.md) | 편집기를 벗어나지 않고 인코딩된 토큰 읽기 (영문) |
| [아키텍처](../ko/architecture.md) | 설계 이유, 기술 스택, 모듈 배치 |
| [기여 가이드](../../AGENTS.md) | 빌드, 테스트, 지켜야 할 불변식 (영문) |

## 라이선스

[MIT](../../LICENSE)
