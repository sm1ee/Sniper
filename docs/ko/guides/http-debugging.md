# Sniper로 HTTP 디버깅하기

<!-- {% raw %} so that Pages shows two braces as they are -->

[English](../../guides/http-debugging.md) · **한국어** · [日本語](../../ja/guides/http-debugging.md) · [简体中文](../../zh-cn/guides/http-debugging.md) · [Español](../../es/guides/http-debugging.md)

Sniper는 인터셉팅 프록시입니다. 이 문서는 클라이언트가 보낸 요청과 돌아온 응답을 보는 방법, 요청을 고쳐 보내고 결과를 비교하는 방법을 다룹니다. 데스크톱 UI와 `sniper-cli`는 실행 중인 같은 프로세스를 조작합니다.

설치는 [README.ko.md](../../readme/README.ko.md), 내부 설계는 [아키텍처](../architecture.md)를 참고하세요.

## 실행하기

`sniper-desktop`은 프록시를 내장한 데스크톱 앱이고, `sniper`는 창이 없는 같은 서버입니다. 둘 다 `127.0.0.1:8080`에서 프록시 트래픽을 받습니다. `sniper`의 UI와 로컬 API 주소는 `127.0.0.1:23001`입니다. `sniper-desktop`은 `SNIPER_UI_ADDR`을 지정하지 않으면 실행할 때마다 빈 포트를 고르고, 그 주소를 **Settings ▸ Runtime**의 **UI listener**에 표시합니다.

Sniper는 데이터 디렉터리를 잠급니다. 같은 디렉터리로 두 번째 인스턴스를 띄우면 `another Sniper runtime is already using data dir ...` 오류를 내고 종료합니다. 아래 예시는 쓰던 세션이 아니라, 디렉터리와 포트를 따로 준 임시 인스턴스에서 실행하세요. 임시 인스턴스의 UI 주소는 `http://127.0.0.1:18901`입니다.

아래 명령은 릴리스 빌드를 씁니다. 먼저 체크아웃에서 `cargo build --release --bins`를 실행하세요. 설치한 Sniper를 쓴다면 `./target/release/sniper-cli` 대신 `sniper-cli`를, `./target/release/sniper` 대신 macOS에서는 `sniper-server`, 그 밖에서는 `sniper`를 쓰세요.

```bash
SNIPER_DATA_DIR=/tmp/sniper-doc-http \
SNIPER_UI_ADDR=127.0.0.1:18901 \
SNIPER_PROXY_ADDR=127.0.0.1:18902 \
  ./target/release/sniper &

until curl -s -o /dev/null -m 1 http://127.0.0.1:18901/api/runtime; do sleep 0.2; done
```

테스트 트래픽은 남의 사이트가 아니라 임시 서버로 보냅니다.

```bash
cat > /tmp/sniper-doc-http-upstream.py <<'PY'
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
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

ThreadingHTTPServer(("127.0.0.1", 18911), Upstream).serve_forever()
PY
python3 /tmp/sniper-doc-http-upstream.py &
```

## 다른 머신에서 UI 열기

UI 주소를 `192.168.1.10`처럼 루프백이 아닌 주소나 모든 인터페이스를 뜻하는 `0.0.0.0`으로 지정하면 인증이 켜집니다.

```bash
SNIPER_DATA_DIR=/tmp/sniper-headless \
SNIPER_UI_ADDR=192.168.1.10:23001 \
  cargo run --bin sniper
```

다른 호스트에서는 Sniper가 시작할 때 출력하는 URL로 접속합니다. 이 URL에는 일회성 부트스트랩 토큰이 들어 있습니다. UI는 평문 HTTP이므로 신뢰할 수 없는 네트워크에서는 SSH 터널이나 인증을 거치는 TLS 리버스 프록시를 쓰세요.

## 클라이언트 연결하기

macOS와 Windows의 시스템 네트워크 설정이나 브라우저 프록시 확장 프로그램에서 HTTP 프록시를 `127.0.0.1:8080`으로 지정합니다. curl에는 `-x`를 씁니다.

```bash
unset http_proxy HTTP_PROXY https_proxy HTTPS_PROXY all_proxy ALL_PROXY no_proxy NO_PROXY

curl -s -x http://127.0.0.1:18902 'http://127.0.0.1:18911/api/orders?status=open'
curl -s -x http://127.0.0.1:18902 -X POST http://127.0.0.1:18911/api/orders \
  -H 'content-type: application/json' -d '{"sku":"A-1"}'
```

`unset`을 빠뜨리지 마세요. `no_proxy`에 루프백이 들어 있으면 curl이 `-x`를 무시하고, Sniper에는 아무것도 잡히지 않습니다.

프록시가 루프백 밖에서도 접속을 받을 때, 다른 머신의 클라이언트는 Sniper가 직접 쓰는 포트에 접속할 수 없습니다. UI 포트, 프록시 포트, Sniper가 연 브라우저의 DevTools 포트가 여기에 해당하며, 이 머신의 어느 주소로도 막힙니다. 같은 포트 번호를 쓰는 호스트 이름도 막힙니다. 예를 들어 Sniper 프록시가 8080에 있으면 다른 머신에서 보낸 `http://example.com:8080` 요청은 실패합니다. 그런 사이트에 접속하려면 프록시를 다른 포트로 옮기세요.

<a id="or-open-a-browser-that-is-already-wired"></a>
### 프록시·CA가 미리 연결된 브라우저 열기

프록시와 인증서가 이미 설정된 브라우저를 Sniper에서 바로 열 수도 있습니다. 상단 바나 빈 기록 화면에서 **Open browser**를 누르세요. 옆의 화살표를 누르면 설치된 브라우저와 기본 브라우저가 보이고, **Make default**로 기본값을 바꿉니다. <strong>More browsers…</strong>는 나머지 브라우저와 설치 링크를 보여 줍니다. 체크박스 두 개는 이번에 여는 브라우저에만 적용됩니다. **Let an agent drive it**(`--agent`)은 에이전트가 브라우저를 조작하게 하고, **Throwaway profile**(`--fresh`)은 브라우저를 종료하면 지워지는 프로필을 씁니다.

CLI에서는 다음과 같이 실행합니다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser open --browser chrome --agent --yes
```

`capture browser list`는 이 플랫폼에서 Sniper가 아는 브라우저를 설치 여부와 관계없이 모두 보여 줍니다. `"default": true`는 이름을 지정하지 않았을 때 열리는 브라우저이고, `"preferred": true`는 저장해 둔 기본값입니다. 값이 `false`이면 키가 나오지 않습니다. 설치되지 않은 브라우저에는 `"installed": false`와 제조사 다운로드 페이지인 `install_url`(메뉴의 **Install** 링크)이 나옵니다. ego의 명령어나 에이전트 스킬처럼 빠진 것이 있으면 `hint`가 어디를 확인할지 알려 줍니다. Sniper는 브라우저나 스킬을 설치하지 않습니다.

`capture browser prefer --browser <name|auto> --yes`는 사용자별 기본 브라우저를 저장하고, `auto`(메뉴의 **Use auto**)는 저장한 값을 지웁니다. `--browser`에는 `chrome`, `edge`, `brave`, `chromium`, `ego`, `aside`, `browseros-neo`를 쓸 수 있습니다. 저장한 값이 없으면 ego, Aside, BrowserOS neo, Chrome, Edge, Brave, Chromium 순서로 찾아 처음 발견한 브라우저를 엽니다. 저장한 브라우저가 삭제되었으면 같은 순서로 찾고, 그 사실을 `warnings`에 적습니다.

활성 세션이 아닌 세션에서 연 브라우저는 자기 프로필을 쓰므로 로그아웃된 상태로 시작합니다. **Open browser** 메뉴의 **Share sign-ins**(`capture browser share-sign-ins --enabled true --yes`)를 켜면 Sniper가 연 같은 종류의 모든 브라우저에서 쿠키를 가져와 시작합니다. 그래서 어느 브라우저에서든 한 번 로그인하면 다음에 여는 브라우저도 로그인되어 있습니다. 같은 쿠키가 여러 브라우저에 있으면 마지막으로 갱신된 것을 씁니다. Windows, 그리고 `sqlite3` 명령이 없는 Linux에서는 쿠키를 가장 최근에 저장한 브라우저 하나의 쿠키만 가져옵니다.

두 체크박스와 달리 이 스위치는 저장됩니다. 쿠키는 브라우저가 시작할 때 디스크에서 복사하고, Chromium은 쿠키를 약 30초마다 디스크에 씁니다. 그 뒤에 한 로그인은 그 창에만 남으며, 로컬 스토리지는 복사하지 않습니다. 두 사용자로 테스트할 때는 브라우저가 분리되어 있어야 하므로 기본값은 꺼짐입니다.

`capture browser open`의 결과에는 창의 색(`color`, `color_name`)이 있고, `session port list`에는 세션마다 창의 색(`browser_color`, `browser_color_name`)이 있습니다. ego lite 0.6.5부터는 창에 색이 보이지 않습니다. 대신 ego를 조작하는 에이전트가 작업 공간(task space)에 세션 이름을 붙입니다.

| 브라우저 | 플랫폼 | 에이전트 제어 방식 |
|---|---|---|
| Chrome, Edge, Brave, Chromium | macOS, Windows, Linux | DevTools 프로토콜(Playwright, chrome-devtools-mcp) |
| [ego](https://lite.ego.app/) | macOS | ego의 CLI와 에이전트 스킬 |
| [Aside](https://aside.com/) | macOS, Windows | Aside의 CLI REPL |
| [BrowserOS neo](https://docs.browseros.com/neo/install) | macOS, Windows | 내장 MCP 서버 |

`capture browser open`은 프로세스를 띄우므로 `--yes`가 필요합니다. 요청을 먼저 보려면 `--dry-run`을 쓰세요. 결과에는 브라우저에 연결하는 방법이 들어 있습니다.

```json
{"browser":"chrome","driver":"cdp","control":{"driver":"cdp","endpoint":"http://127.0.0.1:53469"},
 "fresh":false,"pid":39189,"profile_dir":"…/browser-profiles/chrome",
 "proxy":"127.0.0.1:18902","url":"about:blank"}
```

이 브라우저에는 다음 설정이 적용됩니다.

- 프록시와 Sniper 루트 CA를 그 브라우저 프로세스에만 적용합니다. 운영체제나 인증서 저장소에는 아무것도 추가하지 않습니다.
- 루프백도 프록시를 거치므로 로컬 앱의 요청이 기록에 남습니다. Chromium은 원래 `localhost`와 `127.0.0.1`에 직접 연결합니다.
- 평소 쓰는 프로필과 분리된 프로필을 씁니다. `--fresh`는 브라우저를 종료하면 지워지는 일회용 프로필을 씁니다. macOS에서는 마지막 창을 닫아도 브라우저가 종료되지 않습니다.
- DevTools 포트는 `--agent`를 줄 때만 엽니다. 이 포트가 열려 있으면 모든 로컬 프로세스가 로그인된 브라우저를 조작할 수 있습니다. BrowserOS neo에서는 `--agent`가 포트 대신 내장 서버를 켭니다. ego와 Aside에는 포트가 없고, `control`이 항상 나옵니다.

#### 다시 열어도 로그인 유지하기

브라우저마다 `<SNIPER_DATA_DIR>/browser-profiles/<browser>`에 프로필 하나를 둡니다. Sniper가 연 창에서 한 번 로그인하세요. 같은 데이터 디렉터리를 쓰고 `--fresh`를 주지 않으면 다음에 열 때도 로그인이 유지됩니다. **Share sign-ins**를 켰을 때만 Sniper의 다른 프로필에서 로그인을 복사합니다. 사이트가 계속 로그인을 요구하면 열 때마다 `chrome://version`의 프로필 경로가 같은지 비교하세요.

깨끗한 상태로 한 번만 테스트하려면 `--fresh`를 쓰세요. 저장된 프로필은 그대로 남습니다. 저장된 로그인을 지우려면 Sniper가 연 브라우저에서 사이트 데이터를 지웁니다. Sniper에는 초기화 기능이 따로 없습니다. 로그인 요구가 반복된다고 해서 사이트 데이터나 Aside의 비밀번호 보관함을 지우지는 마세요.

Aside와 ego에는 자체 계정과 첫 실행 화면이 있습니다.

- Sniper는 Aside의 계정 화면을 건너뛰지 않습니다. Aside는 계정 없는 로컬 프로필을 지원하지만([변경 내역](https://docs.aside.com/changelog/native), v1.0.728.1) [자체 AI 모델](https://docs.aside.com/help/ai)을 쓰려면 계정이 필요합니다. 다시 시작한 뒤 온보딩이 또 나오면 버전을 확인하세요. v1.0.922.1에서 고쳐진 문제입니다. `aside` CLI는 따로 로그인하며(`aside account status`), Sniper는 그 자격 증명을 건드리지 않습니다.
- ego에서 에이전트를 쓰기 전에 첫 실행 온보딩을 마치세요. 그래야 `ego-browser` 명령이 등록됩니다([빠른 시작](https://lite.ego.app/document/en/docs/quick-start)). Sniper는 ego Space를 만들지 않습니다. 에이전트가 ego의 [네이티브 API](https://github.com/citrolabs/ego-lite/blob/main/docs/native-bindings-api.md)로 Space를 만들 때는 이름이 겹칠 수 있으므로 숫자 ID로 지정해야 합니다. 작업이 끝난 Space는 사용자의 것이니 자동으로 가져가지 마세요.

#### 브라우저 제어 방식

`driver`는 브라우저에 따라 정해지고, 연결 방법은 결과의 `control`에 나옵니다.

| | `chrome`, `edge`, `brave`, `chromium` | `ego` | `aside` | `browseros-neo` |
|---|---|---|---|---|
| `driver` | `cdp` | `ego-cli` | `aside-cli` | `browseros-mcp` |
| `control` | `{"driver":"cdp","endpoint":"http://127.0.0.1:<port>"}` | `{"driver":"ego-cli","server_name":"…","command":"ego-browser --ego-server-name=… nodejs -e '<script>'"}` | `{"driver":"aside-cli","command":"aside repl '<code>'"}` | `{"driver":"browseros-mcp","endpoint":"http://127.0.0.1:<port>/mcp"}`(`--agent`를 줄 때) |
| 에이전트 동작 | 직접 준비한 CDP 클라이언트 | 내장 | 내장(REPL) | 내장(MCP) |
| `@ref` 스냅샷, 사용자에게 넘기기, 커서 표시 | 없음 | 있음 | 문서에 없음 | 문서에 없음 |
| 플랫폼 | macOS, Windows, Linux | macOS | macOS, Windows | macOS, Windows |
| 이 머신에 필요한 것 | 없음 | ego lite, ego 명령어, 에이전트 스킬 | Aside와 `aside` 명령어 | BrowserOS neo |

브라우저 이름을 지정하지 않고 연 에이전트는 DevTools 엔드포인트가 있다고 가정하지 말고 결과의 `driver`와 `control`을 읽어야 합니다.

`cdp`에서는 Playwright의 `connectOverCDP`나 `--browserUrl`을 준 chrome-devtools-mcp 같은 CDP 클라이언트를 `control.endpoint`에 연결합니다. Sniper에는 CDP 클라이언트가 들어 있지 않습니다.

`ego-cli`에서는 ego의 에이전트 스킬을 쓰고, 모든 `ego-browser` 명령에 `control`의 서버 이름을 넘깁니다.

```bash
ego-browser --ego-server-name=sniper-18902-3f2a9c1d nodejs -e '
const task = await taskSpace("check the menu");
const page = task.page("p1");
await page.goto("https://example.com/", { timeout: 40000 });
console.log(String(await page.snapshot()));
' 2>&1
```

- 서버 이름을 빼면 프록시가 없는 평소 프로필의 ego를 조작하게 되어 아무것도 잡히지 않습니다. ego의 스킬에는 이 플래그가 나와 있지 않습니다.
- `ego-browser nodejs` 안의 `console.log`는 stderr에 쓰고 stdout은 비어 있습니다. `2>&1`로 읽으세요. 준비 상태를 `2>/dev/null`로 확인하면 절대 성공하지 않습니다.
- 사람이 하듯이 클릭하세요. 스냅샷을 찍고 `@ref`나 `loc=` 로케이터로 요소를 골라 `page.click`을 호출한 다음, `waitForURL`로 기다리거나 스냅샷을 다시 찍습니다. `page.goto`는 클릭할 때 사이트 스크립트가 하는 일을 건너뛰므로 다른 요청을 보냅니다.

`aside-cli`에서는 Aside의 어시스턴트(`aside "<task>"`, `aside exec`)를 쓰지 말고 `aside repl '<code>'`로 정해진 단계를 실행합니다. `aside` 명령은 실행 중인 아무 Aside나 조작합니다. 다른 Aside를 먼저 종료하지 않으면 아무것도 잡히지 않습니다. Aside의 공용 데몬(`127.0.0.1:21420`)으로 가는 트래픽은 프록시를 거치지 않으므로 계정과 비밀번호 관리자의 트래픽은 기록에 남지 않습니다. 새 프로필로 처음 열면 Aside가 요청한 페이지를 보여 주지 않습니다. 한 번 더 열면 나옵니다.

`browseros-mcp`에서는 `--agent`로 열고 MCP 클라이언트(Streamable HTTP)를 `control.endpoint`에 연결합니다. `--agent`가 없으면 서버가 꺼져 있습니다. `--agent`를 주면 브라우저가 모든 네트워크 인터페이스에서도 접속을 받습니다(기본 포트 9010, 9011). 루프백의 DevTools 포트(기본 9110)는 항상 열려 있고 Sniper가 끌 수 없습니다. 브라우저의 페이지가 이 서버를 호출한 것은 기록에 남지 않습니다. `--fresh` 프로필에서는 `control` 대신 경고가 나올 수 있습니다. 공용 데이터베이스인 `~/.browserclaw`를 더 새로운 서버가 갱신하면 번들 서버가 이 데이터베이스를 열지 못하기 때문입니다. 이때는 새 서버를 유지하는 영구 프로필을 쓰세요.

#### 다시 열기, 한도, 경고

- 같은 프로필로 브라우저가 실행 중일 때 다시 열면 그 브라우저에 새 창이 열립니다(`"reused": true`).
- 실행 중인 브라우저가 다른 프록시로 시작했거나 지금 요청한 DevTools 포트 없이 시작했다면 열기를 거부하고 이유를 알려 줍니다. 브라우저를 완전히 종료하고 다시 열거나(포트가 필요하면 `--agent`를 붙입니다), `--agent --fresh`로 따로 여세요.
- 서로 다른 브라우저는 동시에 쓸 수 있습니다. `--fresh` 브라우저는 한 번에 8개까지 열립니다.
- 프록시가 루프백 밖에서 접속을 받는 동안에는 DevTools 포트를 열지 않습니다. 그런 프록시는 로컬 포트로 가는 요청도 중계하기 때문입니다. 이 검사는 브라우저를 열 때만 합니다. 프록시를 루프백 밖에 바인딩하기 전에 DevTools 포트가 있는 브라우저를 종료하세요.
- 브라우저가 시작하지 못하거나 바로 종료되면 출력의 끝부분과 함께 `warnings`(UI에서는 토스트)에 나옵니다. 영구 프로필은 전체 출력을 `sniper-launch.log`에 남깁니다.
- 새 브라우저는 제조사와도 통신합니다(업데이트, 브라우저 자체의 로그인 상태). 주로 새 프로필을 처음 열 때 그렇습니다. Sniper는 이런 통신을 대부분 끈 채로 브라우저를 시작하고, 남은 것은 HTTP 목록에서 숨깁니다. 보려면 **Filter**에서 **Hide browser requests**의 체크를 해제하세요. 이런 요청의 헤더에는 페이지가 보낸 것이 아니라는 표시가 있습니다. 평문 HTTP에서는 브라우저가 이 헤더를 빼므로 몇 개는 목록에 남습니다. Scope에 있는 호스트로 가는 요청과 Electron 앱의 요청은 항상 보입니다.
- Sniper가 시도한 요청을 빼고 앱이 보낸 것만 보려면 **Filter**에서 **Show requests sent by checks**의 체크를 해제하세요. 점검, Fuzzer, Active Scan이 보낸 요청이 목록에서 빠집니다.

## 다른 프록시를 거쳐 보내기

**Capture → Settings**에서 **Proxy chain**을 켜고 업스트림 프록시를 입력합니다. `http://127.0.0.1:8081`이나 `socks5h://127.0.0.1:1080` 같은 주소를 쓰고, 필요하면 사용자 이름과 비밀번호도 넣습니다. 그러면 캡처한 트래픽, Replay, Fuzzer, Sequence가 모두 그 프록시를 거칩니다. 업스트림 프록시가 실패하면 요청도 실패하며, Sniper가 직접 연결로 바꾸지 않습니다. **Connect directly to**에 넣은 호스트(`*.example.com` 같은 Scope 패턴)는 이 프록시를 거치지 않습니다.

설정은 세션마다 따로 있고, 비밀번호는 디스크의 세션 파일에 저장됩니다. `sniper-cli capture proxy`는 설정을 읽고, `sniper-cli capture proxy --stdin --yes`는 JSON으로 설정을 바꿉니다. JSON에는 `enabled`, `url`, `username`, `password`와 선택 항목인 `bypass_hosts` 배열을 넣습니다.

## 호스트를 다른 서버에 연결하기

사이트 이름을 그대로 두고 스테이징 서버나 CDN 뒤의 오리진을 테스트하려면 **Capture → Settings**의 **Connect elsewhere**에 호스트를 추가합니다. 호스트는 Scope처럼 `app.example.com`이나 `*.example.com`으로 쓰고, 연결할 서버는 `192.0.2.10`이나 `staging.example.com:8443`처럼 씁니다. 포트를 쓰지 않으면 요청의 포트를 그대로 씁니다. 한 호스트에 맞는 항목이 여럿이면 첫 번째만 적용됩니다. 연결할 서버 이름을 목록에서 다시 찾지는 않습니다.

바뀌는 것은 연결뿐이며, 세션이 보내는 모든 요청에 적용됩니다. `Host`, TLS에 쓰는 이름, 인증서 검사는 원래 호스트를 따릅니다. HTTP의 행도 원래 호스트로 남고 `Connected to 192.0.2.10:8443` 같은 메모가 붙습니다. Replay의 WebSocket 탭과 Recon 작업에도 같은 메모가 나옵니다. Scope도 원래 호스트로 판단합니다. 프록시 체인에는 평문 HTTP일 때도 새 서버로 가는 터널을 요청하고, **Connect directly to**는 새 서버와 비교합니다. TCP 리스너의 대상은 바뀌지 않습니다.

```bash
sniper-cli capture connect-elsewhere set --entry app.example.com=192.0.2.10 --yes
sniper-cli capture connect-elsewhere get
```

`set`은 목록 전체를 바꿉니다. `--entry`는 여러 번 쓸 수 있고, `--clear`는 목록을 비웁니다.

## 들어오는 요청 보기

UI에서는 **Capture** 탭의 **HTTP** 하위 탭이 현재 필터에 맞는 트래픽을 보여 줍니다. 요청을 기록하는 동안에는 **Capture** 스위치가 켜져 있습니다. 다른 상태는 스위치 옆에 글자로 나옵니다.

- **Paused**: HTTP 캡처가 꺼져 있습니다. 트래픽은 계속 통과합니다.
- **Capture unconfirmed**: Capture를 바꾼 결과를 Sniper가 확인하지 못했습니다. 기록 중일 수도 있고 아닐 수도 있습니다. 툴팁에 마지막으로 확인한 상태와 다시 누르면 무엇을 요청하는지 나옵니다. Sniper가 자동으로 다시 시도하지는 않습니다.

CLI에서는 다음과 같이 봅니다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http list --limit 10
```

결과는 JSON 배열입니다. 앞에서 보낸 요청 두 개를 줄여 쓰면 다음과 같습니다.

```
#2 POST   http://127.0.0.1:18911/api/orders -> 200 (3 ms)
#1 GET    http://127.0.0.1:18911/api/orders?status=open -> 200 (8 ms)
```

`capture http list`에는 `--host`, `--method`, `--status`, `--status-range`, `--mime`, `--since`, `--hide-browser-requests`, `--hide-sent-by-checks`, `--query`도 쓸 수 있고, `--page`를 주면 페이지 정보가 함께 나옵니다. `--query`는 메서드, 호스트, 경로, 상태 코드, MIME 타입 같은 메타데이터만 찾습니다. 헤더나 본문의 값은 `search`로 찾습니다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http search --value A-1 --side request-body
```

결과는 트랜잭션별로 묶이고 항목마다 `side`, `offset`, `context`가 있습니다. 결과가 비어 있어도 `complete`가 `true`일 때만 값이 없다는 뜻입니다. 그렇지 않으면 `--max-matches`와 `--byte-budget` 중 무엇이 한도에 닿았는지 `stopped_by`에 나옵니다. 검색은 최신 트랜잭션부터 합니다. `unsearchable`은 본문을 읽지 못한 트랜잭션의 수이고, `partly_searched`는 본문이 캡처 한도에서 잘렸거나, 압축된 채로 남았거나, 아직 열려 있는 트랜잭션의 수입니다. `side`가 `url`이면 스킴과 호스트를 포함한 전체 URL에서 찾은 것입니다.

UI에서는 요청이나 응답에서 4~200자인 값을 선택하고 우클릭 메뉴에서 <strong>Find "…"</strong>를 고릅니다. 필터를 통과한 요청 가운데 그 값이 있는 요청을 본문까지 찾아 모두 보여 줍니다. 개수 옆의 **First in #4**를 누르면 그중 가장 오래된 요청으로 이동하므로 값이 어디에서 왔는지 알 수 있습니다. 잘렸거나 읽지 못한 본문에서는 찾지 않으며, 그런 본문이 있으면 이 버튼의 툴팁에 나옵니다. 일치하는 곳이 너무 많으면 이 버튼은 나오지 않습니다.

## 파일 가져오기

HTTP의 <strong>⋯ ▸ Import…</strong>는 HAR 파일이나 Burp의 **Save items** 파일(XML)에 있는 요청을 가져옵니다. 파일은 64 MiB 이하여야 합니다. 요청마다 행이 하나 생기고, 원래 시각과 `Imported` 메모가 붙습니다. Findings, Map, 검색은 캡처한 요청과 똑같이 동작합니다. 응답이 없는 항목은 응답 없는 행이 되고, 읽지 못한 항목은 메시지에 개수로 나옵니다. 네트워크로는 아무것도 보내지 않습니다. CLI에서는 다음과 같이 가져오며, `--dry-run`을 쓰면 무엇이 들어올지 먼저 볼 수 있습니다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 capture http import traffic.har --yes
```

HAR 파일의 WebSocket 메시지는 읽지 않습니다. Java에서만 쓰는 시간대 이름도 읽지 못하므로, 그런 시각은 이 컴퓨터의 시간대로 봅니다.

<strong>Import…</strong>는 API 정의도 읽습니다. JSON이나 YAML로 된 OpenAPI 3, Swagger 2.0, Postman 컬렉션을 쓸 수 있습니다. 정의에 있는 엔드포인트는 **Map ▸ APIs ▸ Not called**에 들어갑니다([Service Map](../../integrations/service-map.md#api-lists-and-parameters)). 파일에 API 호스트가 없으면 Sniper가 기본 주소를 묻습니다(CLI에서는 `--base`). GraphQL 스키마, 즉 introspection의 응답 JSON도 읽으며, 이때는 GraphQL 주소를 묻습니다.

## 요청을 HAR 파일로 저장하기

요청 메뉴의 **Copy or save ▸ Save as HAR**는 그 요청과 응답을 HAR 1.2 파일로 저장하고, **⋯ ▸ Save list as HAR**는 목록에 보이는 요청을 모두 저장합니다. Sniper가 로그인에 쓰는 것으로 아는 값은 복사한 보고서에서처럼 `[hidden]`으로 바꿉니다. 그래도 다른 사람에게 주기 전에 파일을 직접 읽어 보세요. 그런 값이 있는지 찾아볼 수 없는 본문은 빼고, 뺐다는 것을 파일에 적습니다. 텍스트도 이미지도 소리도 폰트도 아닌 본문, 5 MB를 넘는 본문, 보고서에서도 보여 주지 않는 본문이 그렇습니다. **Save as HAR with sign-ins**는 모든 것을 캡처한 그대로 저장합니다. CONNECT 터널과 WebSocket 메시지는 어느 쪽에도 들어가지 않습니다. CLI에서는 HTTP에 보이는 행 번호나 `capture http list`의 필터로 요청을 고릅니다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 \
  capture http export --host api.example.com --status-range 5xx --out errors.har
```

## 트랜잭션 하나 읽기

UI에서 행을 누르면 상세 패널이 열립니다. CLI에서는 다음과 같이 읽습니다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id>
```

ID 대신 HTTP에 보이는 행 번호를 써도 됩니다. 아래 명령도 같습니다.

결과에는 `method`, `scheme`, `host`, `path`, `status`, `duration_ms`와 `request`, `response` 객체가 있습니다. 두 객체에는 각각 `headers`, `body_preview`, `body_size`, `body_encoding`, `content_type`, `preview_truncated`가 있습니다.

UI에서는 오른쪽 가장자리의 **Inspector**에 쿼리, 폼, 쿠키의 값과 헤더가 나옵니다. JWT처럼 JSON이나 일반 텍스트를 Base64로 인코딩한 값이면 그 아래에 풀어 쓴 내용이 나옵니다. Base64인지 확실하지 않은 값에는 나오지 않습니다.

멤버가 여러 개인 gzip 본문은 전체를 한 번에 풉니다. 손상되었거나 중간에 끝난 응답은 풀 수 있는 데까지 풀고 메모로 알립니다. 텍스트가 16 MiB를 넘는 응답은 인코딩된 바이트를 그대로 두지만, 아직 열려 있거나 중간에 끊겼으면 텍스트의 앞부분을 보여 줍니다. 손상된 요청은 인코딩된 바이트를 그대로 둡니다. `body_size`는 전송된 크기이고, 본문을 풀면 `decoded_body_size`와 `content_decoded`가 추가됩니다. 0.3.3보다 오래된 버전에서 캡처한 요청은 예전 미리보기를 그대로 씁니다. 나머지를 보려면 트래픽을 다시 캡처하세요.

## 원본 소스 읽기

앱의 코드가 든 소스 맵이나 그런 소스 맵이 안에 들어 있는 스크립트를 HTTP나 Replay에서 열면 Pretty와 Raw 옆에 **Sources** 탭이 나옵니다. 앱의 파일이 목록으로 나오고, 고른 파일의 내용을 볼 수 있습니다. 라이브러리는 스위치를 켜야 나옵니다. `↑`와 `↓`로 목록을 이동하고, 패널 아래의 검색은 열려 있는 파일에서 찾습니다. 본문이 10 MB를 넘으면 Pretty, Raw, Hex에는 처음 10 MB만 나옵니다. CLI에서는 `--sources`가 파일 목록을, `--source`가 파일 하나를 출력합니다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id> --sources
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id> --source src/api/orders.ts
```

브라우저는 개발자 도구가 열려 있을 때만 소스 맵을 요청합니다. **Map ▸ APIs ▸ Not called ▸ Get them**이나 `scope service-map get-scripts`로 캡처한 스크립트의 소스 맵을 받을 수 있습니다.

## 두 응답 비교하기

두 트랜잭션의 응답이 어떻게 다른지 보려면 먼저 온 것을 앞에 씁니다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http compare <transaction-id> <other-transaction-id>
```

`changes`에는 상태 코드, 이름별 헤더, 본문의 차이가 나옵니다. 본문은 둘 다 JSON이면 필드별로(`orders[2].owner`), 텍스트이면 단어별로, 바이너리이면 크기로 비교합니다. `grpc-status`처럼 본문 뒤에 온 헤더는 `trailer`로 나옵니다. 값이 새로 생겼거나 없어졌으면 `old`나 `new`가 없습니다. `real`은 바뀐 곳의 개수입니다. 시각, UUID, nonce, 긴 임의 값, `Date` 헤더처럼 저절로 바뀌는 값은 `"noise": true`로 표시하고 세지 않습니다. 차이가 더 있을 수 있으면 `stopped`에 `cut_body`, `long_body`, `many_changes` 중 하나로 이유가 나옵니다.

## 응답 렌더링하기

HTTP 기록, Replay, Fuzzer 결과의 **Render** 탭은 HTML과 이미지를 샌드박스 프레임에 그립니다. 스크립트, 폼, 링크, 네트워크 접근은 꺼져 있습니다. **Settings ▸ Display ▸ Load images, styles and fonts in Render**를 켜면 페이지에 적힌 이미지, 스타일시트, 폰트를 Sniper와 프록시 체인을 거쳐 가져옵니다. 이 요청은 대상과 페이지에 적힌 다른 호스트로 나가지만 사용자의 OAST 서버로는 나가지 않으며, HTTP 기록에는 남지 않습니다. 스크립트는 절대 실행하지 않습니다.

<a id="findings-in-the-history"></a>
## HTTP 기록에서 Findings 보기

HTTP의 **⋯ ▸ Mark findings**(또는 Findings의 **Mark in HTTP**)를 켜면 Finding이 있는 요청의 Notes에 심각도 배지가 붙고, 행에 색(Settings ▸ Display)이 들어가고, 근거가 강조됩니다. 이 색은 색 필터로 모아 볼 수 있습니다. 직접 단 메모나 색 태그가 우선합니다.

Findings 목록은 한 호스트의 같은 문제를 한 행으로 묶습니다. 문제가 나온 경로가 몇 개인지는 상관없고, `×42`가 그 개수입니다. 개수를 누르거나 행을 선택하고 `→`를 누르면 아래에 펼쳐지고, `←`를 누르면 접힙니다. 가장 심각한 것 가운데 최신 항목이 행을 대표합니다. 에이전트나 사용자가 추가한 항목은 묶지 않습니다.

소스 코드, 비밀번호가 든 설정, 서버가 내준 시스템 파일 등 목록에 나오는 항목은 [패시브 스캐너 문서](../../integrations/passive-scanner.md)에 있습니다.

**Error messages**는 서버에서 오류가 났을 때 응답에 나오는 내용입니다. 심각도는 그 내용으로 무엇을 할 수 있는지에 따라 정해집니다.

| 심각도 | 응답에 있는 것 |
| --- | --- |
| High | 코드를 실행하는 콘솔(Werkzeug, Rails, 개발 모드의 Struts)이나 다른 방문자의 요청이 나오는 페이지(`trace.axd`, ELMAH, Symfony 프로파일러) |
| Medium | 오류 주변의 소스가 나오는 프레임워크 페이지, 개발자용 툴바, 개발용 서버(Vite, webpack, Next.js), 스택 트레이스, 데이터베이스나 템플릿 엔진의 오류 |
| Low | 서버의 파일 경로가 들어 있는 오류 메시지 |

요청에 적힌 파일을 열지 못했다는 오류는 Medium이고, Finding에 파라미터 이름이 나옵니다. 이런 텍스트를 보여 주기만 하는 글, 이슈, AI 어시스턴트의 답은 Finding으로 적지 않습니다. 요청에 있던 내용을 그대로 돌려주는 페이지도 마찬가지입니다.

의미 없는 Finding은 **Hide**나 `Delete`로 숨깁니다. 목록, 개수, HTTP의 표시에서 모두 빠지며, 접힌 행에서 숨기면 묶인 항목이 전부 숨겨집니다. **Rescan**을 해도 다시 나타나지 않습니다. **⋯ ▸ Hidden**에서 숨긴 항목을 보고 **Show again**으로 되돌립니다. **Clear findings**를 누르면 숨긴 항목과 Finding에서 바꾼 내용도 지워집니다.

행 메뉴와 상세 내용 옆의 <strong>⋯</strong>에 있는 <strong>Edit…</strong>으로 Finding의 심각도를 바꾸고 메모를 달 수 있습니다. 규칙이 적은 내용은 규칙이 매긴 심각도와 함께 메모 위에 그대로 남습니다. 사용자나 에이전트가 추가한 Finding은 같은 방법으로 제목과 내용도 바꿀 수 있습니다. 목록, HTTP의 표시, 보고서는 바꾼 내용을 따르고, **Rescan**을 해도 유지됩니다. 나중에 규칙이나 점검이 그 Finding에 다른 심각도를 매기면 새 심각도가 나오고, 메모는 그대로 남습니다. 터미널에서는 `sniper-cli findings edit --id <finding-uuid> --severity low --note "Only staff can reach this page." --yes`로 바꿉니다.

행 메뉴의 **Copy report**는 Finding을 버그 바운티 프로그램에 낼 Markdown으로 정리합니다. 무엇이 문제인지, 보낼 요청, 문제가 드러난 응답 부분, 마지막 Retest 결과가 들어갑니다. 대조 요청이 있는 Finding이면 그 요청과 각 요청을 누가 보냈는지도 들어갑니다. 예: "What is normal: `GET /orders/1042` as omar gets 404." 접힌 행에서는 묶인 항목을 최대 100개까지 정리합니다. 이름을 보고 로그인에 쓰는 것으로 알 수 있는 값은 `[hidden]`으로 바꿉니다. 경로에서 `reset`, `verify`, `activate`, `confirm`, `password` 뒤에 오는 링크의 코드도 바꾸며, `Referer`와 `Location`에서도 같습니다. 임의 값으로 보이지 않는 코드와 다른 링크의 코드는 그대로 나옵니다. 요청과 응답에서 가린 값이 8자 이상이면 Finding의 제목과 내용에서도 가립니다. Findings에 그 응답의 파일, 비밀 값, 소스 코드, 오류, 주석, 비밀번호 폼이 올라 있으면 본문에 비밀번호가 더 있을 수 있으므로 보고서에서 본문을 뺍니다. 이때 규칙이 위치를 알면 몇 번째 줄인지 적습니다. 나머지 내용은 보내기 전에 직접 읽어 보세요.

직접 찾은 문제는 HTTP나 Replay의 요청 메뉴에서 <strong>Add finding…</strong>으로 적습니다.

<a id="a-finding-that-needs-several-requests"></a>
### 요청이 여러 개 필요한 Finding

장바구니에 물건을 담은 다음 가격을 바꾸는 것처럼, 버그가 드러나는 요청 앞에 다른 요청이 필요할 때가 있습니다. 이런 요청은 시퀀스로 보내세요. 그런 다음 **Results**에서 그 단계를 우클릭하거나, HTTP에서 그 응답의 텍스트를 선택해 우클릭하고 <strong>Add finding…</strong>을 고릅니다. Finding에는 그 단계까지의 요청이 모두 들어갑니다. **Shown by**에는 응답에 있는 텍스트를 적으며, 선택한 텍스트가 있으면 미리 채워져 있습니다.

그 텍스트가 있으면 Finding에 **Retest**가 생깁니다. **Retest**는 지금 저장되어 있는 시퀀스를 그 단계까지 실행하고, 요청을 하나씩 한 번만 보냅니다. POST처럼 데이터를 바꿀 수 있는 요청이 있으면 보내기 전에 그 목록을 보여 주고 물어봅니다. 그사이 시퀀스가 새로 저장되면 다시 물어봅니다.

| 결과 | 의미 |
| --- | --- |
| Still there | 그 단계의 응답에 텍스트가 있습니다. 전에 실행하면서 서버에서 바뀐 것 때문에 이미 고친 앱에서도 나올 수 있으므로, 바뀐 것을 먼저 되돌리세요 |
| Not shown now (403) | 응답에 텍스트가 없습니다. 비교한 대상이 없으므로, 고쳐졌다고 판단하기 전에 응답을 확인하세요 |
| Signed out | 서버가 로그인하지 않은 요청으로 보고 답했습니다 |

**Retest**가 답을 내지 못할 때도 있습니다. 그때는 이유를 알려 주고, 마지막 결과는 그대로 남습니다.

- 그 단계 앞의 요청이 실패하거나, Finding을 추가할 때와 다른 상태 코드를 받은 경우
- 서버가 꺼져 있거나 바쁜 경우
- 텍스트가 없고, 그 단계 앞의 요청이 시퀀스에서 빠진 경우

시퀀스나 그 단계가 삭제되었거나 단계의 메서드나 호스트가 달라졌으면 아무것도 보내지 않습니다. 결과 줄을 누르면 시퀀스가 열립니다.

**Copy report**에는 요청이 번호가 붙은 단계로 나옵니다. 단계마다 상태 코드와, 뒤의 단계가 그 응답에서 가져다 쓰는 값의 이름이 있습니다. 시퀀스에서 쓰는 이름이 `token`처럼 로그인에 쓰는 값임을 나타내면 그 값도 가립니다.

## CA 신뢰와 그 의미

Sniper는 TLS를 종단해 HTTPS를 읽습니다. 처음 실행할 때 루트 CA를 하나 만들어 데이터 디렉터리에 두고, 트래픽이 들어오면 호스트마다 인증서를 발급합니다. 루트 인증서는 프록시에 내장된 호스트 `sniper`에서 받습니다.

```bash
curl -s -x http://127.0.0.1:18902 http://sniper/cert/root.pem -o /tmp/sniper-doc-root-ca.pem
openssl x509 -in /tmp/sniper-doc-root-ca.pem -noout -subject -issuer -dates
```

프록시를 쓰는 브라우저에서 `http://sniper`(또는 `https://sniper`)를 열면 **Download PEM**과 **Download DER** 버튼이 있습니다. DER은 `http://sniper/cert/root.der`와 로컬 API의 `/api/certificates/root.der`에서도 받습니다. 데스크톱 UI의 **Settings ▸ Runtime ▸ Certificate authority ▸ Open folder**는 인증서 파일이 있는 폴더를 엽니다.

루트를 신뢰하는 머신은 그 개인 키를 가진 사람이 만든 *모든* 호스트의 인증서를 받아들입니다. 개인 키는 데이터 디렉터리에 암호화되지 않은 채로 있습니다. 테스트하는 머신에만 등록하고, 끝나면 제거하세요.

루트를 신뢰하지 않는 클라이언트는 연결에 실패합니다. curl은 `SSL certificate problem: self signed certificate in certificate chain`을 출력합니다. `--cacert /tmp/sniper-doc-root-ca.pem`을 주면 curl 명령 하나에서만 루트를 신뢰합니다. 복호화한 HTTPS 요청은 다른 요청처럼 기록에 나오고, 터널을 뜻하는 `CONNECT` 행이 옆에 있습니다.

## 클릭 한 번이 보낸 요청만 보기

HTTP 기록에서 **⌘E**(Windows와 Linux는 **Ctrl+E**)를 누르거나 **Filter**에서 **New from now**를 체크한 다음 클릭합니다. 그 뒤에 시작한 요청만 목록에 나오고, 옆에 **Since 21:40**이 표시됩니다. 다시 누르면 그 시점부터 새로 시작하고, Esc나 ×를 누르면 끝납니다. 시점은 세션마다 따로 있고 창을 닫을 때까지 유지됩니다. CLI에서는 `capture http list --since`에 `30s`나 `1h`, 또는 `2026-12-30T21:40:00+09:00`처럼 시간대가 있는 시각을 줍니다.

## Scope로 거르기

UI의 **Scope** 탭에는 캡처한 호스트와 경로 옆에 포함 목록과 제외 목록이 있습니다. 요청 메뉴의 **Add host to Scope**는 그 요청의 호스트를 저장된 포함 목록에 더하며, 두 목록 어디에도 해당하지 않는 호스트에만 나옵니다. HTTP 기록 위의 **In scope** 버튼은 Scope에 맞는 행만 보여 줍니다. CLI에서는 다음과 같이 설정합니다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  scope set-scope --pattern '127.0.0.1' --dry-run
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  scope set-scope --pattern '127.0.0.1' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact scope get-scope
```

모든 쓰기 명령에 `--dry-run`을 쓸 수 있습니다. 실제로 할 API 호출을 `"dry_run":true`와 함께 출력하고 아무것도 바꾸지 않습니다. `--yes`를 주면 적용합니다.

Scope는 호스트만 비교합니다.

- `*.example.com`은 도메인 자체와 그 아래 전부에 맞습니다.
- `log-*.example.com`은 glob입니다.
- `api.example.com`은 정확히 그 호스트입니다.
- 패턴의 포트와 경로는 버립니다. `127.0.0.1:18911/api/*`는 `127.0.0.1`로 저장되고, 그 호스트의 모든 포트와 경로에 맞습니다. 이 사실은 입력칸 아래에 나오고, `set-scope`에서는 `note`에 나옵니다.
- ASCII가 아닌 이름은 브라우저가 보내는 형태로 저장합니다. `bücher.example.com`은 `xn--bcher-kva.example.com`이 됩니다.
- 한 항목에 쉼표나 공백으로 호스트를 여러 개 쓸 수 있습니다.
- 호스트가 아닌 항목과 `192.0.2.0/24` 같은 네트워크는 거부합니다. 이때는 아무것도 저장하지 않습니다.

API에서는 `in_scope_only`로 Scope 안의 행만 받습니다. `capture http list`에는 이런 플래그가 없으니 `--host`로 거르세요.

## Replace 규칙으로 메시지 바꾸기

**Capture ▸ Replace**에는 오가는 메시지를 바꾸는 규칙이 있습니다. 규칙은 요청이나 응답의 한 부분에서 텍스트나 정규식을 찾아 다른 텍스트로 바꿉니다. **Host and path**는 규칙을 일부 주소에만 적용하고, **Note and color**는 규칙이 바꾼 행을 표시합니다. **Test**는 저장하지 않은 내용까지 지금 편집기에 있는 그대로 규칙을 실행하고, 무엇이 바뀌는지 보여 줍니다. HTTP에서 선택한 요청에 실행하며, 선택한 요청이 없으면 규칙에 해당하는 최신 요청에 실행합니다. 아무것도 보내지 않고 행도 추가하지 않습니다.

### 규칙을 적용할 곳

**Used in**에는 체크박스가 네 개 있습니다. 새 규칙은 모두 체크되어 있습니다.

| 체크박스 | 적용되는 요청 |
| --- | --- |
| **Proxy** | 브라우저, 앱, 그 밖의 클라이언트가 프록시를 거쳐 보내는 요청 |
| **Replay** | Replay, Send at once, Sequence, 에이전트 |
| **Fuzzer** | Fuzzer |
| **Checks** | Check access와 그 밖의 점검, Retest, Active Scan, Get scripts |

점검은 돌아온 응답으로 판정합니다. **Checks**를 체크하면 규칙이 바꾼 응답으로 판정합니다. 스크립트가 403을 200으로 바꾸면 Check access는 다른 계정이 데이터를 받는다고 알려 줍니다. 그래서 규칙을 스크립트로 바꾸면 **Checks**가 꺼집니다. 서명처럼 그 규칙이 없으면 서버가 요청을 받지 않을 때만 체크하세요.

<a id="a-rule-as-a-script"></a>
### 스크립트로 규칙 쓰기

**Target**에서 **Script**를 고르면 규칙을 JavaScript로 쓸 수 있습니다. 스크립트에는 함수 두 개 중 하나나 둘 다 들어가고, **Examples**에는 바탕으로 쓸 예제가 다섯 개 있습니다. 다음 스크립트는 요청마다 서명합니다.

```js
const key = "my-key";

function onRequest(request) {
  request.headers["X-Timestamp"] = String(Date.now());
  request.headers["X-Signature"] = hmacSha256(key, request.method + request.path + request.body);
}
```

다음 스크립트는 로그인 응답의 토큰을 그 뒤의 요청에 넣습니다.

```js
let token = null;

function onResponse(response, request) {
  if (request.path === "/login") token = JSON.parse(response.body).access_token;
}

function onRequest(request) {
  if (token) request.headers["Authorization"] = "Bearer " + token;
}
```

| | 스크립트에서 쓸 수 있는 것 |
| --- | --- |
| `request` | `method`, 쿼리를 포함한 `path`, `headers`, 텍스트인 `body`, `bytes`를 읽고 쓸 수 있습니다. `scheme`, `host`, `port`는 읽기만 합니다. 어떤 규칙도 요청을 다른 서버로 옮기지 않습니다. `onResponse`에서는 실제로 보낸 요청이며 읽기만 합니다 |
| `response` | `status`, `headers`, `body`, `bytes`를 읽고 쓸 수 있습니다. 압축된 본문은 먼저 풉니다 |
| `headers` | `headers["x-sign"]`은 대소문자를 가리지 않고, 없으면 `null`입니다. `delete headers["x-sign"]`, `headers.add(name, value)`, `headers.all(name)`, `for (const [name, value] of headers)`도 쓸 수 있습니다 |
| `return reply({ status, headers, body })` | `onRequest`에서 씁니다. Sniper가 응답하고 아무것도 보내지 않습니다 |
| `return drop()` | `onRequest`에서 씁니다. 아무것도 보내지 않고, 클라이언트는 Intercept의 **Drop**처럼 Sniper에서 403을 받습니다. Replay에서는 오류에 규칙 이름이 나옵니다 |
| `md5` `sha1` `sha256` `sha512` | `sha256(data)`는 hex입니다. `sha256(data, "base64")`와 `"bytes"`도 됩니다 |
| `hmacSha1` `hmacSha256` `hmacSha512` | `hmacSha256(key, data)`이고, 세 번째 값은 위와 같습니다 |
| `aesEncrypt` `aesDecrypt` | `aesEncrypt({ mode: "cbc", key, iv, data, as: "base64" })`이고, `ecb`와 `gcm`도 됩니다. GCM의 태그는 데이터 끝에 있습니다 |
| `base64Encode` `base64UrlEncode` `hexEncode` | 짝이 되는 `…Decode`도 있으며 바이트를 돌려줍니다. 예: `toText(base64Decode(text))`. `atob`와 `btoa`도 있습니다 |
| `toBytes` `toText` `URLSearchParams` `uuid()` | 이름 그대로입니다 |
| `console.log` | **Test**의 결과와 행의 Notes에 나옵니다 |

데이터와 키는 텍스트나 바이트(`Uint8Array`)입니다. 함수 밖의 변수는 다음 메시지에서도 값을 유지하며, 코드를 바꿔 저장하거나 세션을 닫으면 없어집니다.

스크립트가 실패하면 메시지는 원래대로 전달되고, 행에 이유와 몇 번째 줄인지가 나옵니다. 스크립트가 실행되지 못할 때도 같습니다.

- 호출 한 번에 1초와 64 MB까지 쓸 수 있습니다. 앞선 호출이 끝나기를 5초 넘게 기다린 메시지는 스크립트 없이 전달됩니다.
- 본문은 16 MB까지이고, 응답은 끝이 있어야 합니다. 길이가 적혀 있지 않고 10초 안에 끝나지 않는 응답과 server-sent events는 스크립트 없이 전달됩니다. WebSocket과 gRPC에는 적용하지 않습니다.
- 세션 하나에 켜 둘 수 있는 스크립트는 20개이고, 코드는 하나에 256 KB까지입니다.
- 파일, 네트워크, 타이머, import는 쓸 수 없습니다.
- Fuzzer, 점검, Send at once에서 `reply`와 `drop`은 서버의 응답이 아니라 그 요청의 오류가 됩니다.

## 요청을 고쳐 다시 보내기

UI에서는 기록의 행을 우클릭해 **Send to Replay**(⌘R)를 고르고, Replay 탭에서 원문을 고친 다음 **Send**를 누릅니다. 두 번째 전송부터는 응답 위의 **Changes**가 바로 앞 응답과 달라진 곳을 표시합니다. 메뉴에서 첫 응답과 비교하도록 바꿀 수도 있습니다. CLI도 같은 세 단계를 거칩니다.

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

`replay open`은 탭과 그 `id`, 캡처에서 가져온 대상을 돌려주고, UI에도 같은 탭이 나옵니다. 보낼 때마다 기록에 새 행이 생깁니다.

멀티파트 업로드의 파일처럼 텍스트가 아닌 본문은 Replay와 Intercept에서 Burp의 Raw 뷰처럼 바이트마다 글자 하나로 보입니다. `filename="a.png"`을 그 자리에서 고쳐도 건드리지 않은 바이트는 그대로 나갑니다. 탭이 없는 Replay 화면과 요청의 우클릭 메뉴에 있는 **Import cURL**은 `-F` 폼을 읽습니다. 로컬 파일은 읽지 않으므로 `@file`이나 `<file`로 쓴 파트는 비어 있습니다.

`text/plain; charset=euc-kr`처럼 `Content-Type`에 문자 집합이 적힌 텍스트는 Replay, Intercept, Fuzzer, Sequence에서 텍스트로 보이고, 그 문자 집합으로 나갑니다. 그 문자 집합에 없는 글자는 UTF-8로 보내고, 어떤 글자인지 메시지로 알려 줍니다. Fuzzer payload는 이런 본문에도 UTF-8로 들어갑니다.

`replay open`과 `replay update`의 `--host`, `--port`, `--scheme`은 `Host:` 헤더를 건드리지 않고 요청이 갈 곳만 바꿉니다. `--host`를 주거나 Replay 탭의 필드에 서버를 쓰면 요청에 `Host:`가 없거나, 비어 있거나, 서버 이름이 아니어도 됩니다. `fuzzer set-template`과 Fuzzer의 요청도 같습니다.

`--request-file`이나 `--stdin`으로 읽은 요청에는 스킴이 없습니다. `--scheme`이나 `--host`에 준 URL의 스킴으로 정하며, 오버라이드로 보지는 않습니다. 둘 다 없으면 포트와 관계없이 HTTPS로 보내므로, 평문 HTTP를 쓰는 로컬 서버에는 `--scheme http`를 주세요.

`replay open`과 `replay update`의 `--label`은 탭에 이름을 붙입니다. 에이전트가 요청을 여러 개 보낼 때 각각 무엇을 테스트하는지 표시할 수 있습니다. 예: `replay update --tab-id <tab-id> --label "closed orders" --yes`. `--label ""`은 이름을 지웁니다. 이름만 바꾸는 명령은 저장된 WebSocket 탭에서도 동작하고, 요청을 보내지 않습니다. 연속된 공백은 하나로 줄이고 최대 80자까지 쓸 수 있습니다. `--label`을 요청이나 대상 옵션과 함께 쓰려면 HTTP 탭이어야 합니다.

같은 명령의 `--group`은 탭을 그 이름의 그룹에 넣고, 없는 이름이면 그룹을 새로 만듭니다. 예: `replay open --request-file login.txt --group "login" --yes`. `--group ""`은 탭을 그룹에서 뺍니다. HTTP 탭에만 쓸 수 있습니다. 앱에서는 탭을 우클릭해 그룹으로 옮기거나 끌어다 넣고, 그룹 이름을 눌러 접습니다. Cmd+클릭(Windows와 Linux는 Ctrl+클릭)이나 Shift+클릭으로 탭을 여러 개 골라 함께 옮깁니다.

### 다른 Host로 보내기

서버가 자기 이름이 아닌 `Host`를 받으면 어떻게 답하는지 보려면 헤더를 바꾸세요. Replay, Fuzzer, Sequence, Intercept가 붙잡은 요청, Replace 규칙에서 바꿀 수 있습니다. 요청은 여전히 원래 서버로 가고 TLS에도 그 서버의 이름을 씁니다. 바뀌는 것은 `Host`뿐입니다. HTTP/2에서는 `:authority`가 이 역할을 합니다. HTTP 목록에는 원래 서버로 나오고, 상세 화면에 실제로 보낸 `Host`가 나옵니다. 규칙이 두 번째 `Host`를 추가하면 둘 다 보냅니다. HTTP/2에서는 첫 번째만 나가고, 행에 그렇게 표시됩니다.

대상이 IP 주소이고 HTTPS이면 다릅니다. 이때는 TLS에서 `Host`에 있는 이름을 요청합니다. CDN 뒤의 서버에 특정 사이트를 요청할 때 이렇게 합니다. WebSocket 탭도 같습니다.

WebSocket 탭은 **Handshake headers**를 쓴 그대로 보내되, 콜론 뒤에 공백을 하나씩 둡니다. Sniper는 압축된 프레임을 읽지 못하므로 `Sec-WebSocket-Extensions`는 뺍니다. `Sec-WebSocket-Key`처럼 업그레이드에 필요한 헤더가 없으면 추가합니다. 무엇을 바꿨는지는 탭의 헤더 아래에 나옵니다.

### 같은 순간에 요청 보내기

한 번만 쓸 수 있는 쿠폰도 두 요청이 확인과 기록 사이에 겹치면 두 번 쓰일 수 있습니다. **Send** 옆 메뉴의 <strong>Send at once…</strong>는 탭의 요청을 2~50번 보내며, 기본값은 20번입니다. 탭 그룹 메뉴의 같은 항목은 그룹의 탭을 한 번씩 보냅니다. CLI에서는 다음과 같이 실행합니다.

```bash
sniper-cli replay at-once --tab-id <tab-id> --count 20 --dry-run
sniper-cli replay at-once --tab-id <tab-id> --count 20 --look 118 --yes
sniper-cli replay at-once --group "checkout" --dry-run
```

Sniper는 각 요청의 끝부분을 붙잡아 두었다가 나머지가 모두 도착하면 한꺼번에 보냅니다. HTTP/2에서는 한 연결에 마지막 프레임들을 한 번에 쓰고, HTTP/1.1에서는 연결마다 마지막 바이트를 보냅니다. 서버가 동시에 받는 HTTP/2 요청이 더 적으면 그 수만큼만 보내고 결과에 알립니다. 응답은 `18 × 200, 2 × 409`처럼 종류별로 셉니다. 하나를 누르면 그중 한 행이 HTTP에서 열립니다. 10초를 기다린 끝부분은 다른 요청을 더 기다리지 않고 나갑니다.

응답만으로는 경쟁 상태(race condition)를 알 수 없습니다. 한 번만 세는 좋아요라면 200이 스무 번 와도 정상입니다. **Look at**은 잔액처럼 요청의 결과를 보여 주는 GET이나 GraphQL 쿼리입니다. 쿠키나 다른 로그인 정보가 있고 2xx를 받은, 캡처된 요청이어야 합니다. 요청을 보내기 전에 두 번, 보내고 2초 뒤에 한 번 조회하며, 조회한 내용이 결과에 나옵니다. 예: `10 of 10 gave 200. balance: 100 → -500.` 처음 두 조회 사이에 달라진 것은 빼지만, 숫자는 `stock: 497 → 96, by itself -1 each time`처럼 보여 줍니다. 캐시에서 온 페이지는 **Unclear**입니다. Sniper는 몇 번이 맞는지 모르므로 판정하지 않습니다. 기본으로 고르는 것은 요청을 보내는 계정의 GET 가운데 같은 경로나 한 단계 위 경로의 최신 요청입니다. **None**을 고르면 조회 없이 요청만 나갑니다. 첫 조회가 실패하면 요청을 하나도 보내지 않습니다. `--dry-run`은 조회할 수 있는 요청을 보여 줍니다.

### 다른 사용자로 보내기

사용자 B로 테스트하려면 그 사용자용 세션의 브라우저에서 로그인하고, HTTP 기록에서 그 브라우저의 요청 하나를 우클릭해 <strong>Save sign-in…</strong>을 고릅니다. 그 요청의 쿠키와 로그인 헤더가 요청을 받은 호스트용으로 저장되고 이름이 붙습니다. 다른 호스트로 간 요청에서 같은 이름으로 다시 저장하면 그 호스트가 추가됩니다. 이름은 저장한 세션에 속하지만 모든 세션에서 쓸 수 있습니다.

Replay의 Pretty나 Raw에서 요청을 우클릭하면 **Sign in as**에 그 호스트용으로 저장한 이름이 나옵니다. **Signed out**은 쿠키와 로그인 헤더를 뺍니다. WebSocket 탭에서는 **Connect** 옆 메뉴에 있고, 핸드셰이크에 적용됩니다. 응답 위에 `user B looks signed out`이 나오면 그 세션의 브라우저에서 다시 로그인하고 **Update**를 누르세요. Sniper는 로그인 정보를 저장한 호스트로 가는 요청에만 넣습니다. 값은 세션 폴더에 있고 세션을 지우면 함께 지워집니다.

계정이 적힌 토큰(JWT)을 쓰는 로그인은 그 세션의 브라우저를 저절로 따라갑니다. 브라우저가 새 토큰을 받으면 Sniper가 그다음에 로그인 정보를 넣는 요청부터 새 토큰을 씁니다. Fuzzer 공격이나 점검이 진행 중일 때도 같습니다. 그 밖의 로그인과 직접 고쳐 쓴 값은 사용자가 바꿀 때까지 그대로입니다.

오래된 GET이나 HEAD를 점검하면 같은 계정의 가장 새로운 토큰으로 보내고, 대화 상자에 그 로그인의 이름이 나옵니다. 이전 토큰을 발급한 응답이 HTTP에 있어야 합니다. **Retest**도 Finding의 토큰이 만료되었고 대조 요청이 같은 토큰으로 로그인한 것이면 이렇게 하며, 결과에 `with a newer token`이 나옵니다. 나머지는 모두 캡처한 그대로 보냅니다. 데이터를 쓰거나 로그아웃하는 요청, 시도해 본 토큰, 토큰에 관한 Finding, 주소에도 토큰이 있는 요청이 그렇습니다. 점검이 로그아웃 상태로 끝났는데 HTTP에 더 새로운 로그인이 있고 같은 계정인지 Sniper가 알 수 없으면, 그 요청을 알려 줍니다. 누구의 것인지 확인한 다음 **Update**를 누르세요.

Entra ID나 Keycloak의 토큰처럼 매번 새로 바뀌는 값이 든 토큰은 같은 계정의 것인지 알 수 없습니다. 이런 토큰이 있는 오래된 요청은 캡처한 그대로 나가고, 더 새로운 토큰이 있다고 알려 주지도 않습니다. 저장한 로그인으로 요청을 보낸 다음 그 요청을 점검하세요.

```bash
sniper-cli sign-in save --request <id> --name "user B" --session-id <session-id> --yes
sniper-cli replay open --transaction-id <transaction-id> --sign-in "user B" --yes
```

`capture http replay`, `replay open`, `replay update`, `fuzzer set-template`에 `--sign-in <name>`이나 `--signed-out`을 쓸 수 있습니다. `sign-in list`는 이름, 호스트, 헤더 이름을 보여 주고 값은 보여 주지 않습니다.

### GraphQL 요청 구분하기

GraphQL 서비스는 모든 요청을 경로 하나에서 처리합니다. 그래서 HTTP 기록은 `/graphql · query GetOrder`처럼 경로 뒤에 오퍼레이션 이름을 붙입니다. 세 개가 더 있는 배치는 `/graphql · query GetOrder +3`입니다. 검색 필드로 이 이름을 찾을 수 있고, **Map ▸ APIs**에는 오퍼레이션마다 행이 있습니다. 이름 없는 오퍼레이션은 `query {order, me}`처럼 필드로 구분합니다. 이전 버전에서 캡처한 요청에는 이름이 없습니다.

<a id="checking-who-else-gets-the-same"></a>
### 다른 계정도 같은 데이터를 받는지 확인하기

**Check access**는 한 사용자의 데이터를 다른 계정이나 로그아웃한 사람에게도 주는 엔드포인트를 찾습니다. 한 사용자로 서비스를 둘러본 다음, HTTP 기록에서 요청을 우클릭하고 <strong>Check ▸ Check access…</strong>를 고릅니다. 그 요청만 확인하거나 목록에 보이는 요청을 모두 확인할 수 있습니다. 그 호스트용으로 저장한 로그인과 **Signed out**이 체크되어 있으니, 요청을 보내지 않을 쪽은 체크를 해제하세요. **Check**를 누르기 전에 요청이 몇 개 나가는지 대화 상자에 나옵니다.

Scope 안의 호스트로 가는 GET, HEAD, GraphQL 쿼리를 보냅니다. 엔드포인트는 최대 2,000개이고, 엔드포인트마다 2xx를 받은 최신 요청을 소유자로 두 번, 고른 항목마다 한 번씩 보냅니다. 다음은 보내지 않습니다.

- GraphQL 뮤테이션, 로그아웃하는 경로, 키나 일회용 코드가 있는 URL
- 정적 파일, WebSocket, 로그인 정보가 없는 요청, 쿼리의 해시만 있는 GraphQL POST, Sniper가 직접 시도했지만 2xx를 받지 못한 요청

**Scan ▸ Access**에 계정마다 열이 하나씩 나옵니다.

| 판정 | 응답 |
| --- | --- |
| **Same** | 소유자의 데이터입니다. 상태 코드가 같고, 의미 있는 차이가 없습니다 |
| **Different** | 2xx이지만 데이터가 다릅니다. 계정마다 자기 정보를 주는 `/me`가 그렇습니다 |
| **Refused** | 401, 403, 404, 405, 로그인 페이지, 데이터 없는 GraphQL 오류입니다 |
| **Unclear** | 그 밖의 모든 경우입니다. 응답이 없거나, 잘렸거나, 비어 있습니다 |

소유자로 보낸 두 응답 사이에서 달라진 것은 세지 않습니다. 칸을 누르면 소유자와 그 계정의 응답이 달라진 곳과 함께 나옵니다. `←`와 `→`로 옆 계정으로, `↑`와 `↓`로 위아래 행으로 넘어갑니다.

어떤 계정이 **Same**이면 행이 강조됩니다. 다만 로그아웃 상태로도 데이터를 받으면 강조되지 않습니다. 강조된 행은 단서일 뿐이며, 모든 사용자에게 보여 주려는 데이터일 수도 있습니다. 로그아웃 상태도 **Same**이거나 거의 같으면 공개 페이지입니다. **Owner** 열에 이름이 없으면 누구의 데이터인지 확인하세요. 함께 체크한 계정의 것일 수 있습니다. 소유자가 로그아웃된 것으로 보이거나 2xx를 받지 못하면 다른 계정으로도, 로그아웃 상태로도 보내지 않습니다. 강조된 행이 맨 앞에 나오고, 그중에서도 계정이 좀처럼 받지 못하는 데이터가 먼저 나옵니다. 동료 계정은 거의 모든 곳에서 같은 데이터를 받기 때문입니다.

세션마다 최근 확인 20개를 보관하며, 엔드포인트가 모두 합쳐 5,000개를 넘으면 더 적게 보관합니다. 여기와 아래의 점검이 보낸 요청은 모두 HTTP 기록에 남습니다.

아래에 나오는 점검이나 **Send at once**의 결과에서 줄을 누르면 그 요청이 열립니다. 그러면 Capture의 탭 옆에 **Back to Check inputs**처럼 그 점검의 이름이 붙은 버튼이 나오고, 누르면 결과가 아까 그대로 다시 나옵니다. 이 버튼은 다른 점검을 시작하거나 세션을 바꿀 때까지 있습니다.

`sniper-cli`로 실행하거나 [에이전트](../../integrations/agent-panel.md#what-it-may-send)에게 맡길 수도 있습니다.

```bash
sniper-cli access check --host app.example.com --as "user B" --signed-out --dry-run
sniper-cli access check --host app.example.com --as "user B" --signed-out --yes
sniper-cli access show --id <check-id>
```

**Through a cache**는 캐시가 소유자의 페이지를 누구나 읽을 수 있는 곳에 저장하는지 확인합니다. 앱은 `/me;x.css`를 `/me`로 읽는데 CDN은 `.css`로 끝나는 것을 모두 저장할 때 그런 일이 생깁니다. 이 체크박스는 그 호스트에서 캡처한 응답에 `Age`, `X-Cache`, `CF-Cache-Status` 같은 캐시 헤더가 있을 때만 나옵니다.

**캐시가 저장하면 그 계정의 페이지 사본이 임의의 이름으로 캐시에 남으므로, 테스트 계정을 쓰세요.**

로그아웃 상태로 데이터를 받지 못한 GET마다 요청을 최대 17개 보냅니다. 먼저 소유자로 `/me/<name>.css`, `/me;<name>.css`, `/me%0a<name>.css`처럼 임의의 이름을 넣은 주소에 보내고, 같은 주소에 로그아웃 상태로 보냅니다. 로그아웃 상태로도 데이터를 받으면 **Cache** 열이 **Same**이 되고 행이 강조됩니다("Anybody can read it at `/me;<name>.css`"). 소유자가 요청한 적 없는 새 이름에서도 로그아웃 상태로 데이터를 받으면 캐시와 상관없이 열려 있는 것이므로 **Unclear**입니다.

```bash
sniper-cli access check --host app.example.com --through-cache --dry-run
sniper-cli access check --host app.example.com --through-cache --yes
```

### 변경이 실제로 반영되었는지 확인하기

200이 왔다고 해서 사용자 B가 사용자 A의 주문을 바꿨다고 단정할 수는 없습니다. 쓰기 요청을 무시하고 200으로 답하는 서버도 있고, 반영하고 404로 답하는 서버도 있습니다. <strong>Check change…</strong>는 소유자가 받는 데이터로 확인합니다. Replay의 **Send** 옆 메뉴에 있으며, POST, PUT, PATCH, DELETE 요청에 나옵니다.

1. 보낼 값을 Replay 탭에 씁니다.
2. **Send as**에서 그 호스트용으로 저장한 로그인, **Signed out**, **As written**, [**Another site**](#as-another-site) 중 하나를 고릅니다. **As written**은 직접 추가한 필드를 확인할 때 씁니다.
3. **Look at**에서 바뀌는 대상을 보여 주는 GET이나 GraphQL 쿼리를 고릅니다. 송금한 결과가 `/me`에 나온다면 `/me`를 고르세요. 목록에 없으면 앱에서 그 페이지를 먼저 여세요.

**Send**를 누르면 소유자로 두 번 조회하고, 쓰기 요청을 보내고, 다시 조회합니다. 바뀐 것이 없으면 2초 뒤에 한 번 더 조회합니다. 쓰기 요청은 응답이 오지 않아도 한 번만 보냅니다. 그 전의 조회가 실패하거나 로그아웃된 것으로 보이면 아예 보내지 않습니다. **바뀐 것은 그대로 남습니다.** 결과에 이전 값이 나오지만 Sniper가 되돌려 놓지는 않습니다.

| 판정 | 의미 |
| --- | --- |
| **Changed** | 소유자가 받는 것이 달라졌습니다. `status: "open" → "cancelled"`처럼 값이 바뀌었거나 404나 410이 나옵니다. 쓰기 요청이 받은 응답은 따지지 않습니다 |
| **Unchanged** | 쓰기 요청은 2xx를 받았고, 소유자는 전과 같은 것을 받습니다 |
| **Refused** | 쓰기 요청이 401, 403, 404, 405, 로그인 페이지, GraphQL 오류 중 하나를 받았고, 소유자는 전과 같은 것을 받습니다 |
| **Unclear** | 결과에 이유가 나옵니다. 쓰기 요청이 202, 302, 500을 받았거나, 마지막 조회가 실패했거나, 보낸 값이 모두 전부터 있던 경우입니다 |

조회수처럼 저절로 바뀌는 값은 세지 않으며, 그런 숫자가 평소보다 훨씬 많이 바뀌면 **Unclear**입니다. 로그인에 쓰는 값은 보여 주지 않습니다. <strong>Add finding…</strong>을 누르면 바뀐 내용이 채워진 Finding 작성 창이 열립니다.

**Also send**는 앱의 어느 폼에도 없는 필드를 더해 보냅니다. 받은 것을 무엇이든 저장하는 서버가 있기 때문입니다. 목록에는 `role`이나 `price`처럼 조회한 페이지에는 있고 쓰기 요청에는 없는 필드가 나옵니다. 다른 값을 입력하면 그 필드가 쓰기 요청의 본문에 들어갑니다. 본문이 폼이면 `tags[]`나 두 번 쓴 `tags`처럼 폼에 목록이 이미 있을 때만 목록을 넣을 수 있습니다. **Look at**은 쓰기 요청을 보내는 계정의 페이지로 바뀌고, 추가한 필드만 판정합니다.

- **Changed**: 조회한 페이지에서 다른 값이 있던 자리에 입력한 값이 그대로 나옵니다. 예: `role: "member" → "admin"`.
- **Unchanged**: 필드의 값이 전과 같습니다. 그리고 조회한 페이지에 쓰기 요청의 다른 새 값이 보이거나, 그 페이지가 PUT이나 PATCH로 바꾸는 바로 그 대상의 페이지이고 쓰기 요청을 보낸 계정으로 연 것입니다.
- **Unclear**: 조회한 페이지에 그 필드가 없거나, 쓰기 요청의 다른 값이 보이지 않거나, 서버가 다른 값으로 바꿨거나, 입력한 값이 전부터 있었거나, 새로 생긴 것에만 그 값이 있습니다.

**Leave out**은 쓰기 요청에 있는 것 하나를 빼고 보냅니다. 위조 방지 토큰, `approved_by`, `price` 같은 것을 서버가 요구하는지 알 수 있습니다. 목록에는 본문의 필드, 쿼리의 값, 앱이 추가하는 헤더, 쿠키가 이름으로 나오고, 이름이 비밀일 수 있으면 `part 2 of the body`처럼 나옵니다. 이때 **Changed**는 그것이 없어도 쓰기가 반영된다는 뜻입니다. **`id`처럼 대상을 가리키는 것을 빼면 쓰기 요청이 그 대상 말고 다른 것까지 바꿀 수 있습니다.** 신중하게 고르세요. 필드를 더하는 것과 하나를 빼는 것은 한 번에 같이 할 수 없습니다.

```bash
sniper-cli access change --tab-id <tab-id> --as "user B" --dry-run
sniper-cli access change --tab-id <tab-id> --look 118 --as "user B" --yes
sniper-cli access change --tab-id <tab-id> --look 118 --also role=admin --yes
sniper-cli access change --tab-id <tab-id> --look 118 --leave-out approved_by --yes
```

`--dry-run`은 조회할 수 있는 요청을 보여 주며, `--look`이 없으면 그중 첫 번째를 씁니다. 에이전트에게 맡길 수도 있습니다.

<a id="as-another-site"></a>
#### 다른 사이트의 페이지처럼 쓰기 요청 보내기

**Send as**의 **Another site**는 다른 사이트의 페이지가 사용자의 브라우저로 쓰기 요청을 보내게 하면(CSRF) 어떻게 되는지 보여 줍니다. 쿠키로 인증하는 POST에만 나옵니다.

**쓰기 요청은 한 번 나가고, 바뀐 것은 그대로 남습니다.** 요청에는 브라우저가 그런 페이지에서 보내는 쿠키와 다른 사이트의 `Origin`(폼이면 `null`)이 있고, `Referer`는 없습니다. 쿼리와 본문은 위조 방지 토큰까지 쓴 그대로 나갑니다. JSON은 `text/plain`으로 나가고, 앱이 추가하는 헤더는 뺍니다. **그러면 JSON만 읽는 서버는 본문을 비어 있는 것으로 보고, 하나를 지우는 요청을 전부 지우는 요청으로 받아들일 수 있습니다.**

다음 경우에는 아무것도 보내지 않습니다.

- PUT, PATCH, DELETE이거나 본문이 폼, 일반 텍스트, JSON이 아닌 경우. 브라우저가 보내기 전에 서버에 먼저 물어보기 때문입니다.
- HTTP 기록에서 로그인 쿠키가 `SameSite=Lax`나 `Strict`인 경우.
- `Idempotency-Key`, `If-Match`, 메서드 오버라이드처럼 그런 페이지가 보낼 수 없는 헤더가 있고, 그 헤더가 없으면 서버가 더 많은 일을 할 수 있는 경우.

판정은 없고, Finding도 자동으로 적지 않습니다. 결과에는 다음 내용이 나옵니다.

- 쓰기 요청이 받은 응답: `The write answers 302 to /account.`
- 바뀐 것: `email: ada@example.com → eve@example.com` 또는 `Nothing changed in /account.` 바뀐 값에 `The page showed it once`가 붙어 있으면 2초 뒤에는 그 값이 사라진 것입니다.
- 그런 페이지가 알아야 하거나 보낼 수 없는 것: `"_token" went out with its value and was not tried without it. It went without x-team.`

복구 코드처럼 비밀일 수 있는 새 값은 `(hidden)`으로 나옵니다. 값을 보려면 마지막으로 조회한 요청을 여세요.

바뀐 것이 있고 그런 페이지가 알아야 할 비밀이 없으면, 어느 사이트든 이 변경을 일으킬 수 있습니다. <strong>Add finding…</strong>을 누르면 Finding 작성 창이 열리며, 심각도는 직접 고릅니다. 함께 나간 토큰을 서버가 요구하는지 보려면 결과 아래의 <strong>Leave out…</strong>을 고르고 **Send**를 누르세요. 같은 쓰기 요청이 토큰 없이 한 번 더 나갑니다. 첫 요청으로 바뀐 것이 있으면 먼저 탭에 다른 값을 쓰세요. 조회로는 같은 변경을 두 번 확인할 수 없기 때문입니다.

```bash
sniper-cli access change --tab-id <tab-id> --as-another-site --dry-run
sniper-cli access change --tab-id <tab-id> --as-another-site --yes
sniper-cli access change --tab-id <tab-id> --as-another-site --leave-out _token --yes
```

`--look`이 없으면 요청이 바꾸는 대상을 보여 주는 캡처된 GET을 씁니다. HTTP에 그런 GET이 없으면 아무것도 보내지 않습니다. 브라우저에서 그 페이지를 먼저 열거나 다른 GET을 지정하세요.

<a id="trying-ways-around-a-403"></a>
### 403을 우회할 수 있는지 확인하기

403은 앱이 아니라 앞에 있는 프록시가 보낼 때가 많고, 프록시와 앱은 같은 주소를 다르게 읽을 수 있습니다. **Try ways around**는 프록시가 막아야 할 요청에 앱이 답하는지 알려 줍니다. HTTP 기록이나 **Scan ▸ Access**에서 401이나 403을 받은 GET 또는 HEAD를 우클릭하고 <strong>Check ▸ Try ways around…</strong>를 고릅니다. 호스트가 Scope 안에 있어야 합니다.

**Try**를 누르면 거부된 요청을 보내고, 같은 요청을 최대 24가지로 다르게 써서 보냅니다. 모두 같은 로그인으로 하나씩 차례로 보내며, 요청은 많아도 52개입니다.

- 경로를 바꿉니다. 끝에 `/`, `;`, `.json`, `%20`을 붙이거나, 슬래시를 `//`, `/./`, `/x/..;/`로 바꾸거나, 글자 하나를 `%61`로 쓰거나, 대문자로 쓰거나, 경로에 든 더 높은 버전을 `v1`로 바꾸는 식입니다.
- `X-Original-URL`과 `X-Rewrite-URL`에 경로를 넣고 `/`를 요청합니다.
- `X-Forwarded-For`처럼 클라이언트 주소를 알리는 헤더에 `127.0.0.1`을 넣습니다.

메서드, 호스트, `Host`는 바꾸지 않습니다. 2xx를 받아도, 존재하지 않는 경로가 같은 방법으로 다른 응답을 받을 때만 통과한 것으로 봅니다.

| 결과 | 의미 |
| --- | --- |
| **Same as #118** | 다른 로그인이 #118에서 받은 응답과 같습니다 |
| 그 표시 없이 나온 항목 | 통과했습니다. 무엇이 보이는지 확인하고 <strong>Add finding…</strong>을 누르세요 |
| `3 answer so for any path` | 존재하지 않는 경로도 같은 응답을 받습니다 |
| `2 unclear` | 5xx이거나, 응답이 없거나, 비어 있거나, 매번 달라지는 페이지이거나, 상태 코드는 200인데 내용은 거부입니다. 어떤 방법인지는 `sniper-cli`에 나옵니다 |

통과한 방법이 있으면 거부된 요청을 최대 여덟 번 더 보냅니다. 이 요청도 통과하면 거부가 저절로 풀린 것이므로 결과를 내지 않습니다. 429를 받거나 세 방법이 연달아 응답을 받지 못하면 확인을 멈춥니다.

`sniper-cli`로 실행하거나 에이전트에게 맡길 수도 있습니다.

```bash
sniper-cli access around --request 12 --dry-run
sniper-cli access around --request 12 --yes
```

<a id="trying-a-request-as-another-site"></a>
### 다른 사이트의 페이지처럼 요청해 보기

어느 사이트의 페이지든 브라우저가 사용자의 쿠키로 요청을 보내게 할 수 있습니다. **Try as another site**는 그런 페이지가 응답까지 읽을 수 있는지(CORS), 또는 WebSocket을 열 수 있는지 알려 줍니다. HTTP 기록에서 로그인 상태로 보내 2xx를 받은 GET이나 상태 코드가 101인 WebSocket을 우클릭하고 <strong>Check ▸ Try as another site…</strong>를 고릅니다. CORS Finding의 **⋯** 메뉴에도 있습니다. 호스트가 Scope 안에 있어야 합니다. POST, PUT, PATCH, DELETE는 [아래](#a-write-as-another-site)를 참고하세요.

**Try**를 누르면 요청을 최대 15개 보냅니다. 요청을 그대로 보내고, 로그아웃 상태로 보내고, 앱이 추가하는 헤더를 뺀 다음 아래의 페이지에서 보내는 것처럼 보냅니다.

- 아무 관계 없는 다른 사이트와 샌드박스 프레임(`null`)
- 이 사이트처럼 보이는 사이트: `https://app.example.com.<random>.example.net`, `https://<random>example.com`, `https://appxexample.com`
- 다른 서브도메인과 http로 연 같은 사이트

JSONP나 `var user = {…}`처럼 응답이 스크립트이면 스크립트로도 요청합니다. 스크립트는 어느 페이지든 실행할 수 있기 때문입니다. WebSocket은 핸드셰이크만 보내고 프레임은 보내지 않습니다. Sniper는 서버가 먼저 보내는 메시지를 1초 동안 기다립니다.

그런 페이지가 사용자 본인의 데이터를 받고 로그아웃한 사람은 받지 못하면 Finding으로 적습니다.

- **High**: 아무 사이트나 받을 수 있습니다. 이 사이트처럼 보이기만 하는 사이트도 여기에 들어갑니다.
- **Medium**: 응답에 필요한 쿠키의 `Set-Cookie`가 HTTP 기록에 없습니다. 이때는 브라우저가 그 쿠키를 보내는지 알 수 없습니다.
- **Low**: 서브도메인이나 http 페이지가 받거나, 로그아웃 상태의 응답과 다른 값이 true나 false뿐입니다.

다음은 알려 주지 못합니다.

- `SameSite=Lax`나 `Strict`인 쿠키, `SameSite`가 없는 쿠키, `Partitioned` 쿠키는 Chrome에서처럼 보내지 않습니다. 응답에 이런 쿠키가 필요하면 서브도메인에서 되는 경우까지만 찾을 수 있습니다.
- 로그아웃 상태에서도 똑같이 동작하는 WebSocket은 Unclear입니다. 공개된 것이거나 연결한 뒤에 로그인하는 것입니다. 다른 사이트에 다른 내용을 보내거나 더 적게 보내는 WebSocket도 Unclear입니다.
- `var isLoggedIn = true;`처럼 다르게 시작하는 스크립트는 시도하지 않습니다. 다른 사이트에서 요청해도 로그인 쿠키가 함께 나가는 스크립트라면 결과는 Unclear입니다.
- 헤더로만 인증하는 요청은 보내지 않습니다. 브라우저가 그런 헤더를 스스로 붙이지 않기 때문입니다. `Basic`, `Digest`, `NTLM`, `Negotiate`는 브라우저가 붙이지만 이 점검은 시도하지 않습니다.

429나 503을 받으면 점검을 멈춥니다. 이 Finding에는 **Retest**를 쓸 수 있습니다.

`sniper-cli`로 실행하거나 에이전트에게 맡길 수도 있습니다.

```bash
sniper-cli access other-site --request 12 --dry-run
sniper-cli access other-site --request 12 --yes
```

<a id="a-write-as-another-site"></a>
#### 다른 사이트의 페이지가 쓰기 응답을 읽을 수 있는지 확인하기

POST, PUT, PATCH, DELETE는 데이터를 바꿀 수 있으므로 **많아도 한 번만** 보냅니다. 그 전에 Sniper는 브라우저처럼 위의 오리진마다 OPTIONS로 서버에 물어봅니다. 이 질문은 아무것도 바꾸지 않습니다. 쓰기 요청은 서버가 처음으로 허용한 오리진에서 보내는 것처럼 나갑니다.

- 서버가 아무 오리진도 허용하지 않으면 브라우저는 쓰기 요청을 보내지 않으며, Sniper도 보내지 않습니다. 본문이 폼이나 일반 텍스트이고 앱이 추가한 헤더가 없는 POST만 물어볼 필요가 없으므로, 서버의 답과 상관없이 나갑니다.
- 그 밖의 POST도 페이지가 본문을 일반 텍스트로 하고 앱의 헤더를 빼면 물어보지 않고 보낼 수 있습니다. 서버가 그런 요청을 받아들이는지는 시도하지 않았으므로 결과는 Unclear입니다.
- 쓰기 요청의 내용은 모두 그대로 둡니다. 대상을 가리키는 것이 빠지면 그 대상 말고 다른 것까지 바꿀 수 있기 때문입니다. 브라우저가 보내지 않는 쿠키는 빼며, 어떤 쿠키인지는 시작하기 전에 대화 상자와 `--dry-run`의 `goes`에 나옵니다.
- 쓰기 요청의 응답도 그 오리진을 허용하고, 시각이나 임의 값을 빼면 사용자가 받았던 응답과 같고, 같은 쓰기 요청이 로그아웃 상태에서 거부된 기록이 HTTP에 있으면 Finding으로 적습니다. 심각도는 **Medium**이고, 서브도메인이나 http 페이지이거나 응답에 true나 false만 있으면 **Low**입니다. 쓰기 요청을 한 번 더 보내게 되므로 **Retest**는 없습니다.
- 이 점검은 쓰기 요청을 로그아웃 상태로 보내지 않습니다. HTTP에 그렇게 거부된 기록이 없으면 누구나 그 응답을 받을 수도 있으므로 결과는 Unclear입니다. 로그아웃 상태로 같은 응답을 받은 기록이 HTTP에 있으면 아무것도 보내지 않습니다.
- 주소, 본문, 또는 `X-CSRF-Token` 같은 헤더에 있는 토큰도 함께 나갑니다. 그런 페이지가 토큰을 알아야 하므로 이때 결과는 Unclear이고, 토큰의 이름이 나옵니다.

**Leave the POST out**을 고르면 OPTIONS로 물어보기만 합니다. 이때 허용된 오리진은 단서일 뿐 Finding이 아닙니다. 결과는 응답을 읽을 수 있는지에 관한 것입니다. 쓰기가 반영되었는지는 [Check change](#as-another-site)로 확인하세요.

```bash
sniper-cli access other-site --request 21 --ask-only --yes
```

<a id="checking-the-token-of-a-request"></a>
### 요청의 토큰 점검하기

**Check token**은 아무도 서명하지 않은 JWT를 서버가 받아들이는지 알려 줍니다. 2xx를 받은 GET이나 HEAD 가운데 헤더나 쿠키의 JWT로 인증하는 요청을 우클릭하고 <strong>Check ▸ Check token…</strong>을 고릅니다. Replay에서는 **Send** 옆 메뉴에 있습니다. 호스트가 Scope 안에 있어야 합니다. 요청이 최대 몇 개 나가는지 대화 상자에 나옵니다.

**Check**를 누르면 요청을 그대로 보내고, 토큰 외에 로그인에 쓰일 수 있는 값을 빼고 보낸 다음, 토큰을 빼고 보냅니다. 이어서 위조한 토큰으로 보내고, 서명된 토큰으로 다시 보냅니다.

| 토큰 | Finding |
| --- | --- |
| 서명의 비트 하나를 바꾼 토큰 | JWT accepted with a broken signature (Medium) |
| 서명이 없는 토큰, `alg`가 `none`, `None`, `NONE`, `nOnE`인 토큰 | JWT accepted without a signature (High) |
| RS, PS, ES 토큰을 공개 키로 HS256 서명한 토큰 | JWT accepted with the public key as its secret (High) |
| 원래 서명은 그대로 두고 클레임을 하나 더한 토큰 | 없음 |

위조한 토큰이 두 번 모두 서명된 토큰과 같은 응답을 받고, 토큰 없는 요청은 그러지 못하면 Finding으로 적습니다. 서버가 깨진 서명을 받아들이면 표의 다음 두 가지는 시도하지 않습니다. 깨진 서명이 통한다고 보고하기 전에 응답에 그 사용자의 데이터가 있는지 확인하세요. 토큰이 있는 사람 모두에게 똑같은 페이지도 이런 결과를 냅니다.

공개 키는 HTTP 기록에 있는 그 사이트나 발급자(issuer)의 JWKS, 인증서, PEM에서 가져옵니다. 공개 키를 시도하지 않았다고 결과에 나오면 발급자의 JWKS처럼 키가 있는 주소를 연 다음 다시 점검하세요.

점검은 요청 하나만 확인하며, 같은 호스트라도 폴더가 다르면 토큰을 검증하는 곳이 다를 수 있습니다. HTTP에 같은 계정의 토큰을 쓰는 다른 폴더가 있으면 결과 아래에 최대 세 개까지 나옵니다. 예: `The same token also signs in /api/v1 (12 requests). Not checked there.` 누르면 그 요청 가운데 하나가 열립니다.

다음은 하지 않습니다.

- 다른 사람 이름의 토큰은 보내지 않습니다. 서명을 확인하지 않는 앱이 그 계정을 만들거나 바꿀 수 있기 때문입니다.
- 토큰 옆에 로그인에도 쓰일 수 있는 쿠키나 헤더가 있고 그 값이 8자 이상이면, 위조한 토큰과는 절대 함께 보내지 않습니다. 응답에 그 값이 필요하면 결과는 Unclear입니다.
- 토큰이 여러 개이면 최대 세 개만 시도하고, 나머지는 "Not tried" 뒤에 이름을 적습니다.
- 토큰이 만료되었는데 옆에 있는 값이 토큰을 갱신할 수 있거나, 토큰과 그런 값이 한 쿠키에 있거나, 토큰이 주소에도 있으면 시작하지 않습니다.

서버가 클레임을 더한 토큰만 받아들이거나, 마지막에 다시 보낸 서명된 토큰을 거부해도 결과는 Unclear입니다. 429나 503을 받으면 점검을 멈춥니다.

공개된 예제처럼 알려진 비밀 값으로 서명한 토큰이면 그 사실도 결과에 나옵니다. Finding에는 헤더나 쿠키의 이름과 클레임이 나오고, 토큰은 절대 넣지 않습니다. **Retest**는 문제가 고쳐진 것과 토큰이 만료된 것을 구분합니다.

`sniper-cli`로 실행하거나 에이전트에게 맡길 수도 있습니다.

```bash
sniper-cli access token --request 12 --dry-run
sniper-cli access token --request 12 --yes
```

<a id="checking-the-values-of-a-request"></a>
### 요청의 값 점검하기

**Check inputs**는 요청의 값 가운데 서버가 단순한 텍스트로 다루지 않는 것을 찾습니다. 쿼리, 템플릿, 경로, 주소에 들어가는 값입니다. HTTP 기록에서 요청을 우클릭하고 <strong>Check ▸ Check inputs…</strong>를 고릅니다. 호스트가 Scope 안에 있어야 합니다. 대화 상자에 점검할 값의 이름과 나갈 요청 수가 나옵니다.

**Check**를 누르기 전에 다음을 확인하세요.

- **데이터가 바뀔 수 있습니다.** POST, PUT, PATCH, DELETE는 요청마다 데이터를 바꿀 수 있습니다. 새로 만들어진 것은 서버에 그대로 남으며, 201을 받은 응답이 몇 개인지 결과에 나옵니다.
- **계정이 잠길 수 있습니다.** 요청에 든 비밀번호, PIN, 코드는 캡처한 그대로 몇 번이고 다시 나가며, 지금은 틀린 값일 수 있습니다.
- 로그인 요청을 점검하면 값을 바꿔 보내는 요청은 모두 실패한 로그인이 됩니다. IP 주소별로 실패를 세는 서버는 비밀번호가 맞아도 사용자의 IP 주소를 차단할 수 있습니다.

비밀번호, PIN, 코드가 있는 요청은 캡처한 응답이 4xx이거나 없으면 아무것도 보내지 않습니다. 이런 요청은 첫 응답이 캡처한 응답과 다르면 점검도 멈춥니다.

점검하는 값은 쿼리, 폼, JSON, XML의 값과 경로의 ID이며 모두 합쳐 최대 10개입니다. XML의 값은 경로가 이름입니다. `order/item`은 텍스트이고 `order/@id`는 속성이며, SOAP에서는 경로가 Body 안에서 시작합니다. plist처럼 `<key>` 뒤에 오는 값은 키가 비밀일 수 있으므로 `dict/string[2]`처럼 경로에 순서로 나옵니다. 쿠키와 헤더는 시도하지 않습니다. 다음 값도 시도하지 않으며, 대화 상자에 `Not tried: pin`처럼 이름이 나옵니다.

- 이름으로 알 수 있는 비밀번호, PIN, 일회용 코드, API 키, 토큰
- 로그인 요청에서 사용자 이름을 뺀 모든 값
- `signOn`이나 `checkPassword` 같은 XML 오퍼레이션의 `arg0`, `arg1` 등. 다른 오퍼레이션에서는 이런 값에 이름이 없다고 대화 상자에 나옵니다. 그중에 비밀번호가 있을 수 있기 때문입니다.
- 데이터를 바꿀 수 있는 요청에 있는 4~8자리 숫자. 이름이 개수를 뜻하면 시도합니다.
- JSON의 숫자, 멀티파트 폼의 모든 값
- SOAP의 헤더, 그리고 자체 DTD가 있거나 UTF-8이 아닌 인코딩을 쓰거나 오류가 있는 XML 본문

요청은 그대로 세 번, 페이지가 저절로 바뀌면 여섯 번 나가고, 반응이 있으면 최대 일곱 번 더 나갑니다. 여기에 값마다 그 값을 바꾼 요청이 최대 18개, 비밀번호가 있는 로그인에서는 최대 22개 나갑니다. 값을 경로(16개), 리다이렉트(11개), 헤더(3개), OAST 서버의 주소(2개, 점검 전체로 1개 더, 서버가 주소를 호출했으면 4개 더)로도 시도하면 그만큼 늘어납니다. XML 본문에는 최대 11개가 더 나가고, OAST가 켜져 있으면 거기에 3~7개가 더해집니다. 요청이 데이터를 바꿀 수 있거나, 요청에 사용자 이름, 비밀번호, 코드, 키가 있으면 값을 바꾼 요청을 두 개 보낼 때마다 원래 요청도 그대로 한 번 보냅니다.

| 보내는 것 | 찾는 것 |
| --- | --- |
| `'`와 `''`, `"`와 `""`, `\`와 `\\` | Medium: 값이 쿼리나 스크립트의 따옴표 사이에 들어갑니다 |
| 숫자 뒤의 `/0`과 `/1` | High: 따옴표 없는 쿼리처럼 서버가 값을 계산합니다 |
| 그 밖의 값 뒤의 `/*x*/`와 `/x*/` | High: `ORDER BY`에서처럼 서버가 주석을 건너뜁니다 |
| ID 자리의 `x/../1002` | Medium: 서버가 보내는 다른 요청의 주소에 값이 들어갑니다 |
| `{{ }}`, `${ }`, `#{ }`, `<%= %>` 안의 계산식 | High: 템플릿 엔진이 계산합니다 |
| 비밀번호가 있는 로그인에서 사용자 이름 자리의 `{"$eq":"bob"}`이나 `name[$eq]=bob` | High: MongoDB 같은 데이터베이스가 연산자로 읽습니다. `$ne`를 쓰면 이름 없이 로그인됩니다 |
| `<`, `"`, `'`, `</script` | Medium: 이스케이프되지 않고 페이지에 다시 나옵니다. XML에서는 시도하지 않습니다 |
| 경로 자리의 `/etc/passwd`, `win.ini`, `/proc/version` | High: 서버가 정해진 폴더 밖의 파일을 엽니다 |
| 응답이 브라우저를 보내는 주소 자리의 `example.com` 주소 | Low, 로그인에서는 Medium: 값에 적힌 사이트라면 어디로든 리다이렉트합니다 |
| 줄바꿈과 그 뒤의 헤더 | Medium: 그 헤더가 응답의 헤더로 돌아옵니다 |
| OAST 서버의 주소 | High: 서버가 그 주소를 엽니다. Low: 호스트를 조회하기만 합니다 |
| XML 본문의 `DOCTYPE`. 엔티티가 `/etc/passwd`나 `win.ini`, 또는 OAST 서버의 주소를 가리킵니다 | High: 파서가 외부 엔티티를 엽니다(XXE). Low: 호스트를 조회하기만 합니다 |

표의 마지막 다섯 가지는 해당하는 값에만 보냅니다.

- **경로**: 값이 `invoice.pdf`처럼 경로로 보이거나 이름이 `file` 같을 때 보냅니다. 요청이 그 파일을 바꿀 수 있으면 무엇으로도 바꿀 수 없는 `/proc/version`을 보냅니다.
- **리다이렉트**나 **헤더**: 캡처한 응답이 브라우저를 그 값으로 보내거나 헤더에 그 값이 있을 때 보냅니다. Sniper가 그 주소를 열지는 않습니다.
- **OAST**가 켜져 있고, 값이 주소이거나 이름이 `webhook` 같을 때 보냅니다. 점검은 10초 동안 콜백을 기다립니다. 콜백이 오면 그 주소를 두 번 더 보내고 10초씩 기다리며, 매번 아무도 호출하지 않아야 하는 주소도 보내 비교합니다. 필터가 눈에 띄는 주소를 자기 차례에 모두 호출할 수도 있기 때문입니다. 나중에 온 콜백은 **Capture ▸ OAST**에 나옵니다.
- **`DOCTYPE`**: 본문이 XML일 때 보냅니다. 먼저 지어낸 단어가 든 엔티티를 한 번에 값 하나씩, 최대 다섯 개의 자리에 넣습니다. 그 단어가 응답에 돌아온 곳에서만 파일을 요청합니다. 파일의 내용이 나오거나 서버가 주소를 호출해야 Finding으로 적습니다. 본문에서 쓰지 않는 엔티티에도 주소를 넣어, 주소를 모두 호출하는 필터를 구분합니다. 서버가 지어낸 단어를 넣어 주는 것만으로는 결함이 아니며, 결과에도 그렇게 나옵니다.

`$eq`는 비밀번호가 있는 로그인에만 보냅니다. 텍스트를 기대하는 앱이 필터 전체를 무시할 수 있고, 그러면 계정 하나를 닫는 요청이 모든 계정을 닫습니다. 시도해 보려면 Replay에서 `name[$eq]=bob`을 직접 쓰세요.

매번 같은 방식으로 반응한 값은 **Findings**에 들어가고, 대화 상자의 줄을 누르면 열립니다. 다른 결과는 다음과 같습니다.

| 결과 | 의미 |
| --- | --- |
| `Nothing reacted` | 그래도 값이 안전하지 않을 수 있습니다. 앱이 실패한 쿼리에 결과가 없을 때와 똑같이 답할 수 있기 때문입니다 |
| `2 values unclear` | 아무것도 적지 않습니다. 페이지가 저절로 너무 많이 바뀌거나 방화벽이 앱 대신 답하는 경우 등입니다 |
| `Each request got 401` 또는 `the request as it is gets another answer now` | 세션이 끝났거나, 링크를 이미 썼거나, 서버가 점검을 막습니다. 요청을 다시 캡처하세요 |
| `The server refuses a DOCTYPE` | 엔티티가 전혀 들어가지 않습니다. 앞에 있는 방화벽이 거부한 것일 수도 있습니다 |
| `file is read as a path` | 서버가 값을 경로로 읽지만, 폴더 밖의 파일은 주지 않았습니다. 아무것도 적지 않습니다 |

429나 503을 받거나 요청 세 개가 연달아 응답을 받지 못하면 점검을 멈춥니다. **Stop**을 누르면 그때까지 찾은 파일, 리다이렉트, 헤더만 **Findings**에 들어갑니다.

**Retest**는 비교한 두 응답의 상태 코드가 달랐던 경우와 템플릿, 파일, 리다이렉트, 헤더에 쓸 수 있습니다. 나머지는 <strong>Check inputs…</strong>를 다시 고르세요. POST는 문제가 나타난 요청만 한 번 보냅니다. 그래서 **Gone**이어도 세션이 끝났는데 응답이 캡처한 것과 비슷할 뿐일 수 있고, **Still there**여도 서버가 매번 같은 응답으로 실패하는 것일 수 있습니다.

`sniper-cli`에서 `--yes`는 비밀번호가 다시 나가도 된다는 뜻이기도 합니다. 데이터를 바꿀 수 있는 요청에는 `--can-change`가 필요합니다. 에이전트는 GET과 HEAD만 점검할 수 있습니다.

```bash
sniper-cli findings check-inputs --request 12 --dry-run
sniper-cli findings check-inputs --request 12 --yes
sniper-cli findings check-inputs --request 14 --can-change --yes
```

<a id="guessing-parameters"></a>
### 파라미터 추측하기

**Guess parameters**는 `debug`나 `include_deleted`처럼 엔드포인트가 받지만 페이지, 스크립트, 응답 어디에도 나오지 않는 이름을 찾습니다. HTTP 기록에서 GET이나 HEAD를 우클릭하고 <strong>Check ▸ Guess parameters…</strong>를 고른 다음 **Query**나 **Headers**를 선택합니다. 호스트가 Scope 안에 있어야 합니다. 대화 상자에 이름 몇 개가 요청 몇 개로 나가는지 나옵니다.

- **Query**는 이 세션이 그 사이트에서 알게 된 이름을 보내고, 그다음에 앱에 흔한 이름 약 1,450개를 보냅니다. `debug`와 `is_admin` 같은 플래그 32개는 `1`과 `true`로도 보냅니다.
- **Headers**는 `X-Forwarded-Host`처럼 서버와 프레임워크가 읽는 헤더 약 100개를 보냅니다. 캐시가 이 응답을 저장했다가 다른 사람에게 주지는 않습니다.
- `expand=tags,uploader`처럼 쿼리의 값이 필드 목록이면, 캡처한 JSON 응답의 다른 필드도 최대 30개까지 넣어 보냅니다. 어느 값에 넣는지 대화 상자에 나옵니다.
- 로그인에 쓰는 이름과 `delete`처럼 동작을 뜻하는 이름은 제외합니다.

한 요청에 이름을 여러 개 넣고, 이름마다 `7-k3f0a9c41b7d2e85` 같은 임의의 값을 줍니다. 앱이 `lang`이나 `per_page` 같은 이름의 값을 사용자의 계정에 저장할 수 있습니다. 요청에 든 비밀번호, PIN, 코드는 매번 나가며, [Check inputs](#checking-the-values-of-a-request)와 마찬가지로 계정을 잠글 수 있습니다.

이름이 다섯 번 모두 같은 결과를 내고, 따로 보낸 지어낸 이름은 아무 효과가 없어야 찾은 것으로 봅니다. 결과의 줄을 누르면 HTTP 기록에서 그 요청이 열리고, 쿼리에서 찾은 이름 옆의 **Check inputs**를 누르면 그 요청으로 값을 점검합니다. 터미널에서는 `sniper-cli findings check-inputs --request`에 그 이름의 `number`를 줍니다. 결과는 다음과 같습니다.

- `include_deleted changes the answer` 또는 `debug=1 changes the answer`: 응답이 달라집니다.
- `lang comes back in the page`: 보낸 값이 페이지에 나오므로 어떻게 이스케이프되는지 확인하세요.
- `expand also takes owner: password_hash, totp_secret and 4 more fields`: 목록에 `owner`를 넣으면 응답에 이 필드들이 나옵니다. 값은 이 줄을 눌러 열리는 요청에 있습니다.
- `X-Forwarded-Prefix comes back in the page, and the cache gives that page to others`: 응답에 캐시의 흔적이 있으면, 이 헤더를 임의의 이름이 든 주소로 한 번 더 보냅니다. 그다음 로그아웃한 상태로 헤더 없이 같은 주소를 요청했는데, 캐시가 그 값이 든 페이지를 준 경우입니다.

**Findings**에는 쿼리에서 찾은 이름을 모두 적은 Info Finding이 하나 생기고, 헤더에서 찾은 이름은 별도의 Info Finding에 적습니다. 캐시가 다른 사람에게 주는 페이지는 따로 Medium Finding이 됩니다. 다시 실행해서 도중에 멈추지 않으면 같은 종류의 Finding이 새 결과로 바뀝니다.

다음은 알려 주지 못합니다.

- 여럿이 함께 있을 때만 효과가 있는 이름은 밝히지 못합니다. 그런 이름이 있을 수 있으면 결과에 나옵니다.
- 페이지가 저절로 바뀌면 바뀌는 부분과 모든 숫자를 비교에서 뺍니다. 그대로인 부분이 페이지의 절반보다 적으면 상태 코드만 비교합니다.
- 모르는 이름을 모두 거부하는 서버에서는 아무것도 찾을 수 없습니다.
- 목록에서는 그 필드 아래나, 그 필드의 ID가 가리키는 항목의 목록에 새로 나온 필드만 알려 줍니다. 앱이 다른 곳에 넣은 필드는 나오지 않습니다.
- 응답에 캐시의 흔적이 있으면, 캐시가 주소에 든 이름을 구분하는지 먼저 확인합니다. 구분하지 않으면 실행을 멈춥니다. 여러 번 요청해야 저장하는 캐시나 번갈아 답하는 여러 캐시에서는, 추측에 대한 응답이 다른 사람에게 갈 수 있습니다.

429나 503을 받거나, 요청 세 개가 연달아 응답을 받지 못하거나, 방화벽의 페이지처럼 전과 다른 페이지가 나오면 추측을 멈춥니다.

`sniper-cli`로 실행하거나 에이전트에게 맡길 수도 있습니다.

```bash
sniper-cli findings guess-parameters --request 12 --dry-run
sniper-cli findings guess-parameters --request 12 --yes
sniper-cli findings guess-parameters --request 12 --in headers --yes
```

### 콜백을 일으킨 요청 찾기

OAST가 켜져 있을 때(**Capture ▸ Settings ▸ OAST**) Replay나 Fuzzer에서 요청을 우클릭하고 **Insert OAST payload**를 고릅니다. 새 payload가 커서 위치에 들어가거나 선택한 부분을 바꿉니다. 콜백이 오면 **Capture ▸ OAST**에서 선택하세요. 데이터 위에 payload를 보낸 요청이 `Sent in #123 POST /api/import`처럼 나오고, 누르면 그 요청이 열립니다. 여러 번 보낸 payload는 요청마다 줄이 하나씩 있습니다. BOAST는 세션에 ID를 하나만 주므로 그 세션의 payload가 들어간 요청이 모두 나옵니다.

## 디스크의 세션 저장 위치

세션마다 캡처한 트래픽, Scope, Replay 탭, 설정이 따로 있습니다. 세션은 데이터 디렉터리 아래에 저장됩니다. 기본값은 `~/.sniper`이고 `SNIPER_DATA_DIR`로 바꿉니다. `session list`에 세션마다 `storage_path`가 나옵니다. 새 세션은 빈 상태로 시작하고 바로 활성 세션이 됩니다. 모든 도구 왼쪽에 있는 세션 목록에서 한 번 클릭하면 세션이 열리고, 상단 바 왼쪽 끝의 버튼으로 목록을 숨깁니다. 이름을 바꾸려면 Session 화면에서 이름을 더블클릭하거나, 목록에서 우클릭해 Rename session을 고르고 Enter를 누르거나, `session rename --id <id> --name <name> --yes`를 실행합니다.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  session create --name 'orders-api' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session switch --id <id> --yes
```

데이터 디렉터리에는 `certificates/`, `sessions/`, `runtime-state.json`, `startup-settings.json`, `ui-settings.json`이 있습니다. 세션 디렉터리마다 `snapshot.json`, `state.json`, `workspace.json`, `fuzzer.json`, `transactions.ndjson`, `transactions.meta.ndjson`과 `.journal` 파일 두 개가 있습니다. 해당 기능을 쓰면 저장한 로그인은 `sign-ins.json`에, Agent 패널의 대화는 `agent.json`에, 릴레이한 연결은 `tcp-history/`에 있습니다. Sniper는 `transactions.ndjson`에서 바이트 오프셋으로 본문을 읽으므로 실행 중에는 이 파일들을 고치지 마세요.

## CLI가 돌려주는 데이터

캡처는 전송된 그대로 저장하며, 아무것도 가리지 않습니다. `capture http get`은 쿠키, `Authorization` 헤더, 요청 본문을 출력이 가는 곳에 그대로 넘깁니다. 로그 파일, 붙여 넣은 글, 코딩 에이전트가 모두 해당합니다. 무엇을 머신 밖으로 내보낼지는 사용자가 정합니다.

로컬 API는 기본값인 루프백에서 인증하지 않으므로, 같은 사용자로 실행되는 모든 프로세스가 캡처를 읽을 수 있습니다. `SNIPER_UI_ADDR`을 루프백이 아닌 주소로 지정하면 다른 호스트의 클라이언트에는 Sniper가 시작할 때 출력하는 일회성 부트스트랩 토큰이 필요합니다.

`--api`가 없으면 `sniper-cli`는 데이터 디렉터리의 `runtime-state.json`에 적힌 인스턴스에 연결합니다. 데이터 디렉터리는 `$SNIPER_DATA_DIR`이고, 이 변수가 없으면 기본 디렉터리입니다. 기본 디렉터리의 인스턴스는 직접 띄운 것이 아닐 수 있으므로, 여러 개를 실행할 때는 `--api`를 지정하세요.

## 하지 않는 일

- 프록시를 쓰는 클라이언트의 트래픽만 캡처합니다.
- 인증서를 피닝한 앱은 Sniper의 루트를 거부합니다. **Capture ▸ Settings**의 **TLS passthrough**에 호스트를 추가하면 트래픽을 읽지 않고 통과시킵니다. IP 주소로 접속하는 클라이언트도 TLS에서 요청하는 이름으로 판단합니다. 목록에 IP 주소를 넣으면 그 주소의 모든 이름이 통과합니다. Sniper가 터널을 읽지 않으므로 **Out of scope**에 있는 이름도 통과합니다. HTTP 기록의 요청 수 옆에 있는 **hosts not read**는 앱이 인증서를 거부했거나 연결을 끊은 호스트를 보여 주며, 버튼으로 하나씩 통과시킬 수 있습니다. `sniper-cli capture http unread`도 같은 목록을 출력합니다.
- MITM은 클라이언트와 HTTP/1.1로 통신합니다. gRPC 클라이언트처럼 HTTP/2만 제시하는 클라이언트는 예외입니다. 따라서 브라우저의 HTTP/2 문제를 디버깅하는 데는 맞지 않습니다.
- CLI로 할 수 있는 일은 `sniper-cli manifest`에 나옵니다. 기록의 In scope 버튼과 Tools 탭은 여기에 없습니다.
- 패시브 점검의 Findings는 이미 지나간 트래픽에서만 나옵니다. 스스로 대상을 크롤링하거나 탐색하지 않습니다. 문제는 호스트, 엔드포인트, 값마다 한 번만 나오고, 처음 드러난 요청으로 연결됩니다.

## 정리하기

임시 인스턴스를 멈추고 그 `SNIPER_DATA_DIR`을 지웁니다. 캡처, 루트 CA, 세션 파일이 모두 그 안에 있습니다. 이 디렉터리 밖에 쓰는 명령도 있습니다. `sniper-cli skills install`은 Claude와 Codex의 스킬 디렉터리에 쓰고, `SNIPER_INSTALL_CLI_PATH=1`은 셸 프로필을 고칩니다.

<!-- {% endraw %} -->
