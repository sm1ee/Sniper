# Sniper로 HTTP 디버깅하기

[English](../../guides/http-debugging.md) · **한국어** · [日本語](../../ja/guides/http-debugging.md) · [简体中文](../../zh-cn/guides/http-debugging.md) · [Español](../../es/guides/http-debugging.md)

Sniper는 인터셉팅 프록시다. 클라이언트가 무엇을 보냈고 무엇이 돌아왔는지 확인하고 요청을 고쳤을 때 응답이 어떻게 달라지는지 보는 과정을 다룬다. 데스크톱 UI와 `sniper-cli`는 같은 프로세스에 붙는다.

설치는 [README.ko.md](../../readme/README.ko.md), 내부 설계는 [아키텍처](../architecture.md)를 본다.

## 실행하기

`sniper-desktop`은 프록시를 내장한 데스크톱 앱이고 `sniper`는 창 없는 서버다. 둘 다 기본 프록시 포트는 `127.0.0.1:8080`이다. `sniper`의 UI·로컬 API는 `127.0.0.1:23001`이고 `sniper-desktop`은 `SNIPER_UI_ADDR`을 따로 주지 않으면 실행할 때마다 빈 포트를 골라 **Settings ▸ Runtime**의 **UI listener**에 표시한다.

Sniper는 데이터 디렉터리에 락을 걸므로 같은 디렉터리에 두 번째 인스턴스를 띄우면 `another Sniper runtime is already using data dir ...` 오류로 종료한다. 아래 예시는 내 세션을 건드리지 않도록 임시 디렉터리와 포트로 따로 띄운다. UI 주소는 `http://127.0.0.1:18901`이다.

```bash
SNIPER_DATA_DIR=/tmp/sniper-doc-http \
SNIPER_UI_ADDR=127.0.0.1:18901 \
SNIPER_PROXY_ADDR=127.0.0.1:18902 \
  ./target/release/sniper &

until curl -s -o /dev/null -m 1 http://127.0.0.1:18901/api/runtime; do sleep 0.2; done
```

남의 사이트 대신 로컬 임시 서버로 테스트 트래픽을 보낸다.

```bash
cat > /tmp/sniper-doc-http-upstream.py <<'PY'
from http.server import BaseHTTPRequestHandler, HTTPServer
import json

class Upstream(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def respond(self):
        self.rfile.read(int(self.headers.get("content-length") or 0))
        body = json.dumps({"method": self.command, "path": self.path}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = respond

    def log_message(self, *args):
        pass

HTTPServer(("127.0.0.1", 18911), Upstream).serve_forever()
PY
python3 /tmp/sniper-doc-http-upstream.py &
```

## 다른 머신에서 UI 열기

`192.168.1.10`이나 모든 인터페이스를 뜻하는 `0.0.0.0`처럼 루프백 외의 UI 주소를 지정하면 인증이 켜진다.

```bash
SNIPER_DATA_DIR=/tmp/sniper-headless \
SNIPER_UI_ADDR=192.168.1.10:23001 \
  cargo run --bin sniper
```

다른 호스트에서는 Sniper가 시작할 때 출력하는 일회성 부트스트랩 토큰이 붙은 URL로 접속한다. UI 자체는 평문 HTTP이므로 신뢰할 수 없는 네트워크를 거칠 때는 SSH 터널이나 인증이 붙은 TLS 리버스 프록시를 앞단에 둔다.

## 클라이언트 연결하기

macOS·Windows 시스템 네트워크 설정이나 브라우저 프록시 확장 프로그램에서 HTTP 프록시를 `127.0.0.1:8080`으로 맞춘다. `curl`은 `-x`를 쓴다.

```bash
unset http_proxy HTTP_PROXY https_proxy HTTPS_PROXY all_proxy ALL_PROXY no_proxy NO_PROXY

curl -s -x http://127.0.0.1:18902 'http://127.0.0.1:18911/api/orders?status=open'
curl -s -x http://127.0.0.1:18902 -X POST http://127.0.0.1:18911/api/orders \
  -H 'content-type: application/json' -d '{"sku":"A-1"}'
```

`unset`이 중요하다. `no_proxy`에 루프백이 들어 있으면 curl이 `-x`를 무시해 Sniper에 아무것도 잡히지 않는다.

프록시가 루프백 밖에 열려 있을 때 다른 머신의 클라이언트는 Sniper 자신이 열고 있는 모든 포트(UI, 프록시, 사전 연결 브라우저의 DevTools 포트)로 접속할 수 없다. 이 머신의 주소뿐 아니라 그 포트를 쓰는 외부 호스트명도 함께 막히므로, 프록시가 8080에 열려 있는 동안 원격 클라이언트의 `http://example.com:8080` 요청도 거절된다. 그런 사이트에 접속해야 하면 프록시 포트를 옮긴다.

<a id="or-open-a-browser-that-is-already-wired"></a>
### 프록시·CA가 미리 연결된 브라우저 열기

상단 바나 빈 기록 화면의 **Open browser**를 누르면 프록시와 인증서 신뢰가 잡힌 브라우저가 바로 열린다. 옆 화살표에서 설치된 브라우저와 기본값을 보고 **Make default**로 바꾼다. **More browsers…**는 나머지 브라우저와 설치 링크를 보여 준다. 메뉴의 체크박스 두 개는 이번 실행에만 적용된다. **Let an agent drive it**(`--agent`)과 브라우저를 끄면 지워지는 **Throwaway profile**(`--fresh`)이다.

CLI에서는 다음처럼 쓴다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser open --browser chrome --agent --yes
```

`capture browser list`는 설치 여부와 관계없이 이 플랫폼에서 Sniper가 아는 브라우저를 전부 나열한다. `"default": true`는 이름을 안 줬을 때 열리는 브라우저, `"preferred": true`는 저장된 기본값이며 `false`일 때는 키가 생략된다. 설치되지 않은 브라우저는 `"installed": false`와 벤더 다운로드 주소인 `install_url`(메뉴의 **Install** 링크)을 돌려준다. ego 명령어나 에이전트 스킬처럼 빠진 구성 요소가 있으면 `hint`에 확인 경로가 나온다. Sniper는 브라우저나 스킬을 대신 설치하지 않는다.

`capture browser prefer --browser <name|auto> --yes`는 사용자별 기본 브라우저를 저장하고 `auto`(메뉴의 **Use auto**)는 초기화한다. `--browser` 값은 `chrome`, `edge`, `brave`, `chromium`, `ego`, `aside`, `browseros-neo` 중 하나다. 저장된 값이 없으면 ego, Aside, BrowserOS neo, Chrome, Edge, Brave, Chromium 순으로 처음 발견된 브라우저를 연다. 저장한 브라우저가 지워졌으면 같은 순서로 대체하고 `warnings`에 알린다.

활성 세션이 아닌 세션에서 연 브라우저는 자기 프로필을 쓰므로 로그아웃된 상태로 시작한다. **Open browser** 메뉴의 **Share sign-ins**(`capture browser share-sign-ins --enabled true --yes`)를 켜면 같은 종류인 Sniper 브라우저 전체의 쿠키를 가지고 시작한다. 그래서 어느 브라우저에서든 한 번 로그인하면 다음에 여는 브라우저도 로그인된 상태다. 같은 쿠키가 여러 브라우저에 있으면 가장 나중에 갱신된 것을 쓴다. Windows, 그리고 `sqlite3` 명령이 없는 Linux에서는 쿠키를 가장 최근에 저장한 브라우저의 것만 가져온다. 두 체크박스와 달리 이 스위치는 저장된다. 복사는 브라우저가 시작할 때 디스크의 쿠키로 한다. Chromium은 쿠키를 약 30초마다 디스크에 쓴다. 그 뒤에 한 로그인은 그 창에만 남고, 로컬 스토리지는 복사하지 않는다. 기본값은 꺼짐이다. 두 사용자로 테스트하려면 브라우저를 분리해야 하기 때문이다. `capture browser open` 결과는 창 색(`color`, `color_name`)을 알려 주고, `session port list`는 세션마다 창 색(`browser_color`, `browser_color_name`)을 보여 준다. ego lite 0.6.5부터는 창에 색이 보이지 않는다. ego를 쓰는 에이전트는 대신 작업 공간(task space) 이름에 세션 이름을 넣는다.

| 브라우저 | 플랫폼 | 에이전트 제어 방식 |
|---|---|---|
| Chrome, Edge, Brave, Chromium | macOS, Windows, Linux | DevTools 프로토콜 (Playwright, chrome-devtools-mcp) |
| [ego](https://lite.ego.app/) | macOS | ego 전용 CLI 및 에이전트 스킬 |
| [Aside](https://aside.com/) | macOS, Windows | Aside CLI REPL |
| [BrowserOS neo](https://docs.browseros.com/neo/install) | macOS, Windows | 내장 MCP 서버 |

`capture browser open`은 프로세스를 띄우므로 `--yes`나 `--dry-run`이 필요하다. 응답에는 브라우저 접속 방법이 담긴다.

```json
{"browser":"chrome","driver":"cdp","control":{"driver":"cdp","endpoint":"http://127.0.0.1:53469"},
 "fresh":false,"pid":39189,"profile_dir":"…/browser-profiles/chrome",
 "proxy":"127.0.0.1:18902","url":"about:blank"}
```

이 브라우저에는 아래 설정이 적용된다.

- 해당 브라우저 프로세스에만 프록시와 Sniper 루트 CA를 붙이며 OS나 시스템 인증서 저장소는 건드리지 않는다.
- 루프백 트래픽도 프록시를 거치게 해 로컬 앱 요청이 기록에 남는다(Chromium 기본값은 `localhost`와 `127.0.0.1`을 우회한다).
- 평소 쓰던 프로필과 분리된 전용 프로필을 쓴다. `--fresh`는 브라우저 종료 시 삭제되는 일회용 프로필을 쓴다(macOS에서는 마지막 창을 닫아도 앱이 종료되지 않는다).
- DevTools 포트는 `--agent`를 줬을 때만 열린다. 이 포트는 로그인 상태가 담긴 브라우저를 로컬 프로세스가 제어할 수 있게 연다. BrowserOS neo는 대신 자체 서버를 켠다. ego와 Aside는 별도 포트가 없으며 `control`이 항상 반환된다.

#### 재실행 후에도 로그인 유지하기

브라우저마다 `<SNIPER_DATA_DIR>/browser-profiles/<browser>` 경로에 프로필 하나를 둔다. Sniper가 연 창에서 한 번 로그인하면 같은 데이터 디렉터리에서 `--fresh` 없이 다시 열 때 로그인이 유지된다. 다른 프로필의 로그인을 복사해 오지는 않는다. 자꾸 로그인을 다시 묻는다면 실행마다 `chrome://version`의 프로필 경로가 같은지 확인한다.

깨끗한 상태로 한 번만 테스트할 때는 `--fresh`를 쓰면 기존 프로필이 남는다. 저장된 로그인을 지우려면 Sniper가 연 브라우저 안에서 사이트 데이터를 직접 지운다. 반복 로그인 문제를 잡으려고 사이트 데이터나 Aside 비밀번호 보관함을 무작정 지우지는 않는다.

Aside와 ego에는 자체 계정과 첫 실행 화면이 있다.

- Sniper는 Aside의 계정 화면을 건너뛰지 않는다. Aside는 계정 없는 로컬 프로필을 지원하지만([변경 내역](https://docs.aside.com/changelog/native), v1.0.728.1) [내장 AI 모델](https://docs.aside.com/help/ai)은 계정이 필요하다. 재시작 후 온보딩이 다시 뜬다면 v1.0.922.1 이상인지 확인한다. `aside` CLI는 따로 로그인하며(`aside account status`) Sniper는 그 자격 증명을 건드리지 않는다.
- ego 에이전트 흐름을 쓰기 전에 첫 실행 온보딩을 마쳐야 `ego-browser` 명령어가 등록된다([빠른 시작](https://lite.ego.app/document/en/docs/quick-start)). Sniper는 ego Space를 만들지 않는다. ego [네이티브 API](https://github.com/citrolabs/ego-lite/blob/main/docs/native-bindings-api.md)로 Space를 만드는 에이전트는 이름이 겹칠 수 있으니 숫자 ID로 다뤄야 하며 끝난 Space를 임의로 점유하지 않는다.

#### 브라우저 제어 방식

브라우저에 따라 `driver`가 정해지고 `control`에 연결 방법이 나온다.

| | `chrome`, `edge`, `brave`, `chromium` | `ego` | `aside` | `browseros-neo` |
|---|---|---|---|---|
| `driver` | `cdp` | `ego-cli` | `aside-cli` | `browseros-mcp` |
| `control` | `{"driver":"cdp","endpoint":"http://127.0.0.1:<port>"}` | `{"driver":"ego-cli","server_name":"…","command":"ego-browser --ego-server-name=… nodejs -e '<script>'"}` | `{"driver":"aside-cli","command":"aside repl '<code>'"}` | `{"driver":"browseros-mcp","endpoint":"http://127.0.0.1:<port>/mcp"}` (`--agent` 시) |
| 에이전트 동작 | 별도 CDP 클라이언트 연결 | 내장 | REPL로 내장 | MCP로 내장 |
| `@ref` 스냅샷, 사용자 인계, 커서 표시 | 없음 | 있음 | 미문서화 | 미문서화 |
| 플랫폼 | macOS, Windows, Linux | macOS | macOS, Windows | macOS, Windows |
| 사전 준비 | 없음 | ego lite, 명령어, 에이전트 스킬 | Aside와 `aside` 명령어 | BrowserOS neo |

브라우저 이름을 지정하지 않고 연 에이전트는 DevTools 포트를 가정하지 말고 응답의 `driver`와 `control`을 읽어야 한다.

`cdp`는 Playwright의 `connectOverCDP`나 `chrome-devtools-mcp --browserUrl` 같은 CDP 클라이언트를 `control.endpoint`에 붙인다. Sniper에 클라이언트가 내장되어 있지는 않다.

`ego-cli`는 ego 자체 에이전트 스킬을 쓰되 모든 `ego-browser` 명령에 `control`에서 받은 서버 이름을 넘긴다.

```bash
ego-browser --ego-server-name=sniper-18902-3f2a9c1d nodejs -e '
const task = await taskSpace("check the menu");
const page = task.page("p1");
await page.goto("https://example.com/", { timeout: 40000 });
console.log(String(await page.snapshot()));
' 2>&1
```

- 서버 이름을 빼먹으면 프록시가 없는 평소 ego 프로필을 조작하게 되어 아무것도 잡히지 않는다. ego 기본 스킬에는 이 플래그가 적혀 있지 않다.
- `ego-browser nodejs` 안의 `console.log`는 stdout이 아니라 stderr로 나간다. `2>&1`로 읽어야 하며 `2>/dev/null`로 준비 상태를 확인하면 절대 성공하지 않는다.
- 사람처럼 클릭한다. 스냅샷을 찍고 `@ref`나 `loc=`로 요소를 골라 `page.click`을 호출한 뒤 `waitForURL`이나 새 스냅샷을 찍는다. `page.goto`는 클릭 시 사이트 스크립트가 하는 일을 건너뛰어 다른 요청을 보낸다.

`aside-cli`는 자체 어시스턴트(`aside "<task>"`, `aside exec`)가 아니라 `aside repl '<code>'`로 단계를 명시해 제어한다. `aside` 명령어는 실행 중인 Aside에 붙으므로 다른 Aside가 켜져 있다면 먼저 끝내야 트래픽이 잡힌다. Sniper는 Aside 공용 데몬(`127.0.0.1:21420`)을 직접 연결해 계정·비밀번호 관리자 트래픽이 기록에 섞이지 않게 한다. 새 프로필 첫 실행에서는 요청한 페이지가 안 열릴 수 있으므로 한 번 더 연다.

`browseros-mcp`는 `--agent`로 열고 Streamable HTTP MCP 클라이언트를 `control.endpoint`에 붙인다. `--agent`가 없으면 서버가 꺼져 있다. 켜면 브라우저가 모든 네트워크 인터페이스(기본 포트 9010, 9011)에도 열리며 루프백 DevTools 포트(기본 9110)는 항상 열려 Sniper가 끌 수 없다. 페이지에서 MCP 서버로 가는 호출은 기록에서 빠진다. `--fresh` 프로필은 새 서버가 `~/.browserclaw` 공용 DB를 갱신한 뒤 번들 서버가 못 열어 `control` 대신 경고가 나올 수 있으니 영구 프로필을 쓴다.

#### 재실행, 한도, 경고

- 같은 프로필로 브라우저가 이미 돌고 있을 때 다시 열면 새 창을 띄운다(`"reused": true`).
- 이미 켜진 브라우저가 다른 프록시로 떴거나 지금 요청한 DevTools 포트 없이 떴다면 거절되며 이유가 출력된다. 브라우저를 완전히 종료한 뒤 다시 열거나(포트가 필요하면 `--agent` 포함), `--agent --fresh`로 별도 창을 띄운다.
- 서로 다른 브라우저는 나란히 돌고 `--fresh` 브라우저는 동시에 최대 8개까지 열 수 있다.
- 프록시가 루프백 밖에 열려 있으면 로컬 포트로 중계될 수 있어 DevTools 포트를 거부한다. 검사는 브라우저를 열 때만 하므로 프록시를 외부에 바인딩하기 전에 DevTools 포트가 열린 브라우저를 닫는다.
- 브라우저 시작 실패나 즉시 종료는 출력 끝부분과 함께 `warnings`(UI 토스트)에 뜬다. 영구 프로필은 전체 출력을 `sniper-launch.log`에 남긴다.
- 새 프로필 첫 실행 때는 브라우저 자체 벤더 통신(업데이트, 실험 설정, 크래시 리포트)이 섞여 나온다. 대상 호스트로 필터링해 가린다.

## 다른 프록시로 트래픽 넘기기

**Capture → Settings**에서 **Proxy chain**을 켜고 `http://127.0.0.1:8081`이나 `socks5h://127.0.0.1:1080` 같은 업스트림 프록시와 선택적 계정을 넣는다. 그러면 캡처, Replay, Fuzzer, Sequence가 모두 그 프록시를 거친다. 업스트림이 실패하면 요청도 실패하며 직접 연결로 빠지지 않는다. **Connect directly to**에 넣은 호스트(`*.example.com` 같은 스코프 패턴)는 체인을 건너뛴다.

설정은 세션별이며 비밀번호는 디스크의 세션 파일에 저장된다. `sniper-cli capture proxy`로 조회하고 `sniper-cli capture proxy --stdin --yes`에 `enabled`, `url`, `username`, `password`, 선택적 `bypass_hosts` 배열 JSON을 넘겨 교체한다.

## 요청 도착 확인하기

UI에서는 **Capture** 탭의 **HTTP** 하위 탭에 현재 필터와 맞는 트래픽이 표시된다. 상단 캡처 상태 표시는 셋 중 하나다.

- **Capturing**: HTTP 캡처가 켜져 있다.
- **Paused**: HTTP 캡처가 꺼져 있다. 트래픽은 계속 통과한다.
- **Capture unconfirmed**: 캡처 전환 결과를 확인하지 못해 켜졌는지 꺼졌는지 확실하지 않다. 툴팁에 마지막 확인 상태와 다시 눌렀을 때 요청할 동작이 나온다. Sniper는 전환을 자동 재시도하지 않는다.

CLI에서는 다음처럼 조회한다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http list --limit 10
```

결과는 JSON 배열이다. 앞서 보낸 두 요청은 이렇다.

```
#2 POST   http://127.0.0.1:18911/api/orders -> 200 (3 ms)
#1 GET    http://127.0.0.1:18911/api/orders?status=open -> 200 (8 ms)
```

`capture http list`는 `--host`, `--method`, `--status`, `--status-range`, `--mime`, `--since`, `--query`와 페이지 정보를 주는 `--page`를 받는다. `--query`는 메서드, 호스트, 경로, 상태, MIME 같은 메타데이터만 검색한다. 헤더나 본문 안의 값을 찾으려면 `search`를 쓴다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http search --value A-1 --side request-body
```

일치 결과는 트랜잭션별로 묶여 `side`, `offset`, `context`가 함께 나온다. `complete`가 `true`일 때만 빈 결과가 "없음"을 뜻하며 아니면 `stopped_by`에 `--max-matches`나 `--byte-budget` 도달 여부가 적힌다. `unsearchable`은 본문을 읽지 못한 트랜잭션 수이고, `partly_searched`는 본문이 캡처 한도에서 잘렸거나 압축된 채로 남은 트랜잭션 수다. 최신 트랜잭션부터 찾는다.

## 단일 트랜잭션 읽기

UI에서 행을 누르면 상세 패널이 열린다. CLI는 `get`을 쓴다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id>
```

응답에는 `method`, `scheme`, `host`, `path`, `status`, `duration_ms`와 `request`·`response` 객체가 들어 있다. 각 객체는 `headers`, `body_preview`, `body_size`, `body_encoding`, `content_type`, `preview_truncated`를 갖는다.

여러 멤버가 이어진 gzip 본문은 전체를 한꺼번에 푼다. 멤버가 손상됐거나 디코딩 결과가 16 MiB 한도를 넘으면 부분 결과를 쓰지 않고 원본 인코딩 바이트를 유지한다. `body_size`는 전송 바이트 크기 그대로 남고 디코딩된 본문에는 `decoded_body_size`와 `content_decoded`가 추가된다.

## 응답 렌더링

HTTP 기록, Replay, Fuzzer 결과의 **Render** 탭은 스크립트, 폼, 링크, 네트워크 접근이 차단된 샌드박스 프레임에 HTML과 이미지를 그린다. **Settings ▸ Display ▸ Load images, styles and fonts in Render**를 켜면 페이지가 참조하는 이미지·스타일시트·폰트를 Sniper와 프록시 체인을 거쳐 가져온다. 이 요청들은 대상과 페이지가 가리키는 외부 호스트로 전송되며 HTTP 기록에는 남지 않는다. 스크립트는 절대 실행되지 않는다.

## HTTP 기록에서 Finding 표시

HTTP 탭의 **Findings**(또는 Findings 탭의 **Mark in HTTP**)를 켜면 Finding이 있는 요청의 Notes에 심각도 배지가 붙고 행 배경색(Settings ▸ Display)이 들어가며 근거가 강조된다. 사용자가 직접 남긴 메모나 색상 태그가 우선한다.

## 루트 CA 신뢰와 주의점

Sniper는 TLS를 종단해 HTTPS를 읽는다. 첫 실행 때 루트 CA를 하나 만들어 데이터 디렉터리에 두고 트래픽이 들어올 때마다 호스트별 인증서를 발급한다. 프록시 내장 호스트 `sniper`에서 루트 인증서를 받을 수 있다.

```bash
curl -s -x http://127.0.0.1:18902 http://sniper/cert/root.pem -o /tmp/sniper-doc-root-ca.pem
openssl x509 -in /tmp/sniper-doc-root-ca.pem -noout -subject -issuer -dates
```

프록시에 연결된 브라우저에서 `http://sniper`(또는 `https://sniper`)를 열면 **Download PEM**과 **Download DER** 버튼이 있다. DER은 `http://sniper/cert/root.der`와 로컬 API의 `/api/certificates/root.der`에서도 받는다. 데스크톱 UI의 **Settings ▸ Runtime ▸ Certificate authority ▸ Open folder**는 인증서 폴더를 열어 준다.

루트 CA를 신뢰한 머신은 그 개인 키를 가진 쪽이 발급한 *모든* 호스트 인증서를 받아들이며 개인 키는 데이터 디렉터리에 암호화 없이 저장된다. 테스트 머신에만 등록하고 작업이 끝나면 제거한다.

루트를 신뢰하지 않은 클라이언트는 연결이 실패하며 curl은 `SSL certificate problem: self signed certificate in certificate chain`을 출력한다. `--cacert /tmp/sniper-doc-root-ca.pem`으로 명령 한 번에만 신뢰를 줄 수 있다. 복호화된 HTTPS 요청은 터널을 뜻하는 `CONNECT` 행 옆에 일반 요청처럼 쌓인다.

## 스코프 필터링

UI의 **Scope** 탭은 캡처된 호스트·경로 옆에 포함 목록과 제외 목록을 보여 준다. HTTP 기록 상단의 **In scope** 버튼으로 스코프에 맞는 행만 거른다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  scope set-scope --pattern '127.0.0.1' --dry-run
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  scope set-scope --pattern '127.0.0.1' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact scope get-scope
```

쓰기 명령은 모두 `--dry-run`을 지원해 `"dry_run":true`와 함께 API 호출 계획만 출력하고 아무것도 바꾸지 않는다. `--yes`를 주면 적용된다.

스코프는 호스트만 매칭한다.

- `*.example.com`: 도메인 자체와 모든 하위 도메인 일치
- `log-*.example.com`: glob 패턴
- `api.example.com`: 정확 일치
- 포트나 경로는 버리고 저장(`127.0.0.1:18911/api/*` → `127.0.0.1`)
- ASCII가 아닌 이름은 브라우저가 보내는 형태로 저장(`bücher.example.com` → `xn--bcher-kva.example.com`)
- 한 줄에 쉼표나 공백으로 여러 호스트를 적을 수 있음
- 호스트가 아닌 줄이나 `192.0.2.0/24` 같은 네트워크는 거부하고, 이때 아무것도 저장하지 않음

API에는 `in_scope_only`가 있지만 `capture http list`에는 이 플래그가 없으므로 `--host`로 거른다.

## 요청 수정 후 재전송 (Replay)

UI에서는 기록 행을 우클릭해 **Send to Replay**(⌘R)를 누르고 Replay 탭에서 요청을 고친 뒤 **Send**를 누른다. CLI도 같은 세 단계다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  replay open --transaction-id <transaction-id> --yes

printf 'GET /api/orders?status=closed HTTP/1.1\r\nhost: 127.0.0.1:18911\r\naccept: */*\r\n\r\n' \
  > /tmp/sniper-doc-http-replay.txt
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  replay update --tab-id <tab-id> --request-file /tmp/sniper-doc-http-replay.txt --yes

./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  replay send --tab-id <tab-id> --yes
```

`replay open`은 탭 `id`와 캡처에서 가져온 연결 대상을 반환하며 UI에도 같은 탭이 열린다. 전송할 때마다 기록에 새 행이 추가된다.

멀티파트 파일 업로드 같은 바이너리 본문은 Replay와 Intercept에서 Burp Raw 뷰처럼 1바이트당 1문자로 보인다. `filename="a.png"`만 고치면 건드리지 않은 바이트는 그대로 전송된다. 빈 Replay 탭과 탭 메뉴의 **Import cURL**은 `-F` 폼을 읽지만 로컬 파일은 읽지 않으므로 `@file`이나 `<file` 파트는 비어 있다.

`replay open`과 `replay update`의 `--host`, `--port`, `--scheme`은 요청 원문의 `Host:` 헤더를 건드리지 않고 연결 대상만 바꾼다. `Host:`가 IP 주소인 요청은 HTTP/1.1로만 다른 대상에 보낼 수 있다.

`--request-file`이나 `--stdin`으로 읽은 요청에는 스킴이 없다. 이때 `--scheme`이나 `--host` URL의 스킴은 오버라이드가 아니라 스킴 지정으로 처리되므로, `--host`와 `--port`가 `Host:` 헤더와 일치하면 `127.0.0.1` 평문 HTTP로도 보낼 수 있다.

`--label`은 Replay 탭에 이름을 붙여 여러 요청을 테스트할 때 구분한다(`replay update --tab-id <tab-id> --label "closed orders" --yes`). `--label ""`은 이름을 비운다. 라벨만 바꾸는 업데이트는 저장된 WebSocket 탭에서도 동작하며 요청을 보내지 않는다. 공백은 하나로 합쳐지고 최대 80자다. 요청이나 대상 옵션과 함께 `--label`을 쓰려면 HTTP 탭이어야 한다.

같은 명령의 `--group`은 탭을 그 이름의 그룹에 넣는다. 없는 이름이면 그룹이 새로 생긴다(`replay open --request-file login.txt --group "login" --yes`). `--group ""`은 탭을 그룹에서 뺀다. HTTP 탭에만 쓸 수 있다. 앱에서는 탭을 우클릭해 그룹으로 옮기거나 끌어다 넣고, 그룹 이름을 클릭해 접는다. Cmd+클릭(Windows와 Linux는 Ctrl+클릭)이나 Shift+클릭으로 여러 탭을 골라 함께 옮긴다.

## 디스크의 세션 저장 위치

세션은 캡처 트래픽, 스코프, Replay 탭, 설정을 따로 보관한다. 기본 경로는 `~/.sniper`이며 `SNIPER_DATA_DIR`로 바꿀 수 있다. `session list`가 각 세션의 `storage_path`를 보여 준다. 새 세션은 빈 상태로 만들어져 바로 활성 세션이 된다. 모든 도구 왼쪽의 세션 목록에서 클릭 한 번으로 세션을 열고 상단 바 왼쪽 버튼으로 목록을 숨긴다. 세션 이름은 Session 화면에서 이름을 더블클릭하거나, 목록에서 우클릭 → Rename session 후 Enter를 누르거나, `session rename --id <id> --name <name> --yes`로 바꾼다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  session create --name 'orders-api' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session switch --id <id> --yes
```

데이터 디렉터리에는 `certificates/`, `sessions/`, `runtime-state.json`, `startup-settings.json`, `ui-settings.json`이 있고 각 세션 디렉터리에는 `snapshot.json`, `state.json`, `workspace.json`, `transactions.ndjson`, `transactions.meta.ndjson`, `.journal` 파일 두 개가 있다. Sniper는 `transactions.ndjson`에서 바이트 오프셋으로 본문을 읽으므로 실행 중에 이 파일들을 직접 수정하면 안 된다.

## CLI가 반환하는 민감 데이터

캡처는 전송된 그대로 저장되며 마스킹되지 않는다. `capture http get`은 쿠키, `Authorization` 헤더, 요청 본문을 로그 파일이나 붙여 넣기, 코딩 에이전트로 그대로 내보낸다. 머신 밖으로 무엇을 내보낼지는 사용자가 판단한다.

기본 루프백 로컬 API에는 인증이 없으므로 같은 계정으로 실행되는 로컬 프로세스는 캡처를 읽을 수 있다. `SNIPER_UI_ADDR`을 비-루프백에 바인딩하면 다른 호스트 클라이언트는 시작 시 출력되는 일회성 부트스트랩 토큰이 필요하다.

`--api`가 없으면 `sniper-cli`는 기본 데이터 디렉터리의 `runtime-state.json`에 적힌 인스턴스에 붙는다. 인스턴스를 여러 개 띄웠다면 `--api`를 명시한다.

## 하지 않는 일

- 프록시를 쓰도록 설정되지 않은 클라이언트의 트래픽은 잡지 않는다.
- 인증서 피닝 앱은 Sniper 루트를 거부한다. **Capture ▸ Settings**의 **TLS passthrough**에 호스트를 넣어 복호화 없이 통과시킨다. HTTP 기록의 요청 수 옆 **hosts not read**가 앱이 인증서를 거부하거나 연결을 끊은 호스트를 보여 주고, 여기서 바로 통과시킬 수 있다. `sniper-cli capture http unread`도 같은 목록을 출력한다.
- MITM 클라이언트 구간은 HTTP/1.1로 통신한다. gRPC 클라이언트처럼 HTTP/2만 제시하는 클라이언트는 예외다. 그래서 브라우저의 HTTP/2 전용 문제를 디버깅하는 용도는 아니다.
- CLI가 지원하는 작업 목록은 `sniper-cli manifest`에 있다. UI의 in-scope 토글과 Tools 탭은 CLI에 없다.
- Findings는 이미 지나간 트래픽에 대한 패시브 점검 결과이며 스스로 대상을 크롤링하거나 프로빙하지 않는다. 호스트·엔드포인트·값당 한 번만 기록하고 처음 나타난 요청으로 연결한다.

## 정리하기

임시 인스턴스를 멈추고 캡처, 루트 CA, 세션 파일이 들어 있는 `SNIPER_DATA_DIR`을 지운다. 이 디렉터리 밖에 쓰는 명령도 일부 있다. `sniper-cli skills install`은 Claude·Codex 스킬 디렉터리에 쓰고 `SNIPER_INSTALL_CLI_PATH=1`은 셸 프로필을 수정한다.
